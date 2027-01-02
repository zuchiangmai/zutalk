//! The hub: pure state machine over one bounded mailbox (`P1.md` §3.8, `P1-19`, `P1-20`).
//!
//! No disk IO, no network IO, no key-store calls, no device queries, and no tasks started here: every
//! external action is handed to [`Work`] and its result arrives back as a [`Msg`]. The only
//! `.await` in this file receives the next message from the mailbox.

use crate::ai::titles::{ModelAction, TitleModelStatus};
pub(crate) use crate::app::core::Voice;
pub use crate::app::core::{
    CheckUpdate, Clip, Config, Core, Devices, Install, Outlet, UpdateReport,
};
use crate::app::diagnostics::{DiagnosticFile, Diagnostics};
pub use crate::app::proto::Notices;
use crate::app::proto::{
    AuthFlow, Change, CitySpace, Command, Device, FEEDBACK_NOTE_MAX_CHARS, FeedbackState, From,
    HostState, IMPORT_BATCH_MAX_FILES, Level as SoundLevel, LocalShelf, Quality, Quota, Session,
    Sound, State, Status, UpdateStatus, VenuePhase, VenueStatus,
};
pub use crate::app::recording::{DRAFT_QUEUE_LINES, TAPE_QUEUE_BLOCKS};
use crate::app::reporting::{ReportingMode, reporting_mode};
pub use crate::app::work::DESK_QUEUE_JOBS;
use crate::app::work::{BootOut, ImportSpec, OwnKeyOut, Refreshed, SignedOut, Survey, Work};
use crate::capture::audio::{SYSTEM_AUDIO_UNSUPPORTED, Source};
use crate::capture::clock::wall_ms;
use crate::id::identity::{self, AuthEvent, auth_step};
use crate::id::keys::Service;
use crate::id::quota;
use crate::knowledge::topic;
use crate::live::frame::{Frame, MAX_COLUMNS};
use crate::live::lane::{self, Mode};
use crate::out::city::{self, Calendar, Filing};
use crate::out::export::{EXPORTERS, Make};
use crate::out::host::{HostStepEvent, host_step};
use crate::record::migrate;
use crate::record::shelf::{About, TitleBy, TitleCandidate};
use crate::record::takes::RefineStatus;
use crate::rt::queue::Rx;
use crate::rt::signal::Register;
use crate::rt::stats::{Counter, Spread};
use crate::rt::supervise::{End, Tree};
use crate::rt::water::{Gauge, Water};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use tokio::sync::watch;
use zutalk_log::{info, warn};

/// The hub's mail. 256: a burst of clicks is a few dozen; the hub answers each in under a millisecond.
pub const HUB_MAIL_MSGS: usize = 256;
/// One turn of the hub (PLAN.md §4.1): a command should take under a millisecond.
pub const HUB_TURN_BUDGET_US: u64 = 1_000;

/// Lifecycle phase of the hub (`P1.md` §3.13.11, `P1-20`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Boot {
    Starting,
    Ready,
    Installing,
}

impl Boot {
    /// Stable plain code for `hub.boot` log events.
    pub const fn code(self) -> &'static str {
        match self {
            Boot::Starting => "Starting",
            Boot::Ready => "Ready",
            Boot::Installing => "Installing",
        }
    }

    /// Whether `command` may be accepted in this boot phase (`P1-20`).
    pub fn accepts(self, command: &Command) -> Result<(), &'static str> {
        match self {
            Boot::Starting => Err("starting"),
            Boot::Ready => Ok(()),
            Boot::Installing => match command {
                Command::Start
                | Command::VenueStart
                | Command::Import { .. }
                | Command::CheckUpdate => Err("update.installing"),
                _ => Ok(()),
            },
        }
    }
}

/// Transition input for [`boot_step`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootEvent {
    Ready,
    Install,
    InstallFailed,
}

/// Pure transition table for [`Boot`] (`P1.md` §3.13.11).
pub fn boot_step(boot: Boot, event: BootEvent) -> Boot {
    match (boot, event) {
        (Boot::Starting, BootEvent::Ready) => Boot::Ready,
        (Boot::Ready, BootEvent::Install) => Boot::Installing,
        (Boot::Installing, BootEvent::InstallFailed) => Boot::Ready,
        (same, _) => same,
    }
}

/// Pure coalescing decision for library refreshes: returns `Some(dirty)` when no refresh is in
/// flight and `dirty` has advanced past `synced`, else `None`.
pub fn next_refresh(dirty: u64, in_flight: Option<u64>, synced: u64) -> Option<u64> {
    if in_flight.is_none() && dirty > synced { Some(dirty) } else { None }
}

pub(crate) enum Msg {
    Do(Command),
    ReserveExitUpdate(tokio::sync::oneshot::Sender<bool>),
    Booted(Box<BootOut>),
    Devices(Vec<Device>),
    MicEnded(Arc<()>, Option<&'static str>),
    Ended(String),
    Wrote { id: String, epoch: u64, ok: bool },
    ImportSealed { id: String, epoch: u64 },
    ImportFailed { id: String, epoch: u64, code: &'static str },
    ImportCancelled { id: String, epoch: u64 },
    RefineReady { id: String, from: RefineStatus },
    SignInPending { auth_gen: u64, did: String, handle: Option<String>, code: Option<String> },
    SignInFailed { auth_gen: u64, code: &'static str },
    Signed(Result<SignedOut, &'static str>),
    QuotaUpdated { epoch: Arc<()>, left: u64, quota: Quota, notify: bool },
    QuotaMerged(Arc<()>),
    QuotaFailed(Arc<()>, &'static str),
    HandleResolved(Arc<()>, Option<String>),
    LocalShelf(LocalShelf),
    LocalDiscarded(Result<LocalShelf, &'static str>),
    Copied,
    Diagnosed(Result<DiagnosticFile, &'static str>),
    FeedbackDone(Result<String, &'static str>),
    RotationSaved,
    TopicsChanged,
    TopicRemembered,
    TopicRemoved(String),
    InstallFailed(&'static str),
    Refreshed(Result<Refreshed, &'static str>),
    DeskFailed(&'static str),
    HostReady { host_gen: u64, link: String },
    HostFailed { host_gen: u64, code: &'static str },
    HostViewers { host_gen: u64, viewers: u32 },
    HostGone { host_gen: u64, code: &'static str },
    HostStopped { host_gen: u64 },
    TitleDownloadProgress(u32),
    TitleModelChanged(TitleModelStatus),
    UpdateReported(UpdateReport),
    City { job: u64, result: Result<Calendar, End> },
    FilingReady(String, Filing),
    Filed { id: String, epoch: u64, said: Option<&'static str> },
    Claimed(Arc<()>, Result<(), &'static str>),
    Moved(String, Result<Vec<(String, String)>, &'static str>),
    OwnKeyDone(Result<OwnKeyOut, &'static str>),
    VenueSpaces(Result<(String, i64, Vec<CitySpace>), End>),
    VenueStatus(Box<VenueStatus>),
}

impl Msg {
    fn kind(&self) -> &'static str {
        match self {
            Msg::Do(command) => command.kind(),
            Msg::ReserveExitUpdate(_) => "ReserveExitUpdate",
            Msg::Booted(_) => "Booted",
            Msg::Devices(_) => "Devices",
            Msg::MicEnded(..) => "MicEnded",
            Msg::Ended(_) => "Ended",
            Msg::Wrote { .. } => "Wrote",
            Msg::ImportSealed { .. } => "ImportSealed",
            Msg::ImportFailed { .. } => "ImportFailed",
            Msg::ImportCancelled { .. } => "ImportCancelled",
            Msg::RefineReady { .. } => "RefineReady",
            Msg::SignInPending { .. } => "SignInPending",
            Msg::SignInFailed { .. } => "SignInFailed",
            Msg::Signed(_) => "Signed",
            Msg::QuotaUpdated { .. } => "QuotaUpdated",
            Msg::QuotaMerged(_) => "QuotaMerged",
            Msg::QuotaFailed(..) => "QuotaFailed",
            Msg::HandleResolved(..) => "HandleResolved",
            Msg::LocalShelf(_) => "LocalShelf",
            Msg::LocalDiscarded(_) => "LocalDiscarded",
            Msg::Copied => "Copied",
            Msg::Diagnosed(_) => "Diagnosed",
            Msg::FeedbackDone(_) => "FeedbackDone",
            Msg::RotationSaved => "RotationSaved",
            Msg::TopicsChanged => "TopicsChanged",
            Msg::TopicRemembered => "TopicRemembered",
            Msg::TopicRemoved(_) => "TopicRemoved",
            Msg::InstallFailed(_) => "InstallFailed",
            Msg::Refreshed(_) => "Refreshed",
            Msg::DeskFailed(_) => "DeskFailed",
            Msg::HostReady { .. } => "HostReady",
            Msg::HostFailed { .. } => "HostFailed",
            Msg::HostViewers { .. } => "HostViewers",
            Msg::HostGone { .. } => "HostGone",
            Msg::HostStopped { .. } => "HostStopped",
            Msg::TitleDownloadProgress(_) => "TitleDownloadProgress",
            Msg::TitleModelChanged(_) => "TitleModelChanged",
            Msg::UpdateReported(_) => "UpdateReported",
            Msg::City { .. } => "City",
            Msg::FilingReady(_, _) => "FilingReady",
            Msg::Filed { .. } => "Filed",
            Msg::Claimed(..) => "Claimed",
            Msg::Moved(_, _) => "Moved",
            Msg::OwnKeyDone(_) => "OwnKeyDone",
            Msg::VenueSpaces(_) => "VenueSpaces",
            Msg::VenueStatus(_) => "VenueStatus",
        }
    }
}

fn code(end: End) -> &'static str {
    if let End::Retry(code) | End::Fatal(code) = end { code } else { "done" }
}

fn now() -> i64 {
    wall_ms() as i64
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecordingPhase {
    Sealing,
    Requested,
    Writing,
}

pub(crate) struct Hub {
    work: Work,
    tree: Tree,
    state_reg: Register<State>,
    state_sent: Counter,
    commands_done: Counter,
    hub_turns: Counter,
    hub_turns_slow: Counter,
    hub_turn_us: Spread,
    refresh_merged: Counter,
    frame_reg: Register<Frame>,
    session_reg: Register<Option<Session>>,
    level_reg: Register<SoundLevel>,
    water_reg: Register<Water>,
    shell: Arc<Gauge>,
    screen: Arc<Gauge>,
    next_snap: Arc<AtomicU64>,
    said: Voice,
    boot: Boot,
    state: State,
    sent: Option<State>,
    recording: Option<(String, u64, watch::Sender<Mode>, watch::Sender<u64>)>,
    /// The sound the recording under way froze when it started and the microphone its capture
    /// is told to hold: set while a recording with a microphone runs.
    recording_mic: Option<(Sound, watch::Sender<Option<String>>)>,
    importing: BTreeMap<String, u64>,
    refining: BTreeMap<String, (u64, RecordingPhase)>,
    filing: BTreeMap<String, u64>,
    pending_filings: BTreeMap<String, Filing>,
    moving: bool,             // the 0.8 library is being moved in
    shelf_by: Option<String>, // active shelf DID (did:zu when signed in, did:key when local)
    dirty: u64,
    refresh_in_flight: Option<u64>,
    refresh_synced: u64,
    need_retain: bool,
    account_epoch: Arc<()>,
    caption_tree: Option<Tree>,
    key_writes: usize,
    reconnect_after_key: bool,
    auth_gen: u64,
    host_gen: u64,
    calendar_job: u64,
    job_gen: u64,
    update_manual: bool,
    update_told_fail: bool,
    venue_active: bool,
}

impl Hub {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        work: Work,
        tree: Tree,
        state_reg: Register<State>,
        frame_reg: Register<Frame>,
        session_reg: Register<Option<Session>>,
        level_reg: Register<SoundLevel>,
        water_reg: Register<Water>,
        shell: Arc<Gauge>,
        screen: Arc<Gauge>,
        said: Voice,
    ) -> Self {
        let stats = tree.stats();
        let state_sent = stats.counter("state.sent");
        let commands_done = stats.counter("commands.done");
        let hub_turns = stats.counter("hub.turns");
        let hub_turns_slow = stats.counter("hub.turns.slow");
        let hub_turn_us = stats.spread("hub.turn_us");
        let refresh_merged = stats.counter("refresh.merged");
        let state = State {
            version: env!("CARGO_PKG_VERSION").into(),
            languages: crate::live::lang::ALL.iter().map(|profile| profile.lang.into()).collect(),
            exporters: EXPORTERS.iter().map(|exporter| exporter.id.into()).collect(),
            system_audio: work.system_audio(),
            ..State::default()
        };
        Self {
            work,
            tree,
            state_reg,
            state_sent,
            commands_done,
            hub_turns,
            hub_turns_slow,
            hub_turn_us,
            refresh_merged,
            frame_reg,
            session_reg,
            level_reg,
            water_reg,
            shell,
            screen,
            next_snap: Arc::new(AtomicU64::new(1)),
            said,
            boot: Boot::Starting,
            state,
            sent: None,
            recording: None,
            recording_mic: None,
            importing: BTreeMap::new(),
            refining: BTreeMap::new(),
            filing: BTreeMap::new(),
            pending_filings: BTreeMap::new(),
            moving: false,
            shelf_by: None,
            dirty: 0,
            refresh_in_flight: None,
            refresh_synced: 0,
            need_retain: false,
            account_epoch: Arc::new(()),
            caption_tree: None,
            key_writes: 0,
            reconnect_after_key: false,
            auth_gen: 0,
            host_gen: 0,
            calendar_job: 0,
            job_gen: 0,
            update_manual: false,
            update_told_fail: false,
            venue_active: false,
        }
    }

    fn venue_running(&self) -> bool {
        self.venue_active || self.state.venue.phase != VenuePhase::Off
    }

    fn next_auth_gen(&self) -> u64 {
        let next = self.auth_gen.wrapping_add(1);
        if next == 0 { 1 } else { next }
    }

    fn bump_auth_gen(&mut self) -> u64 {
        self.auth_gen = self.next_auth_gen();
        self.auth_gen
    }

    fn bump_host_gen(&mut self) -> u64 {
        let next = self.host_gen.wrapping_add(1);
        self.host_gen = if next == 0 { 1 } else { next };
        self.host_gen
    }

    fn bump_job_gen(&mut self) -> u64 {
        let next = self.job_gen.wrapping_add(1);
        self.job_gen = if next == 0 { 1 } else { next };
        self.job_gen
    }

    pub(crate) async fn run(mut self, mut mail: Rx<Msg>) {
        while let Some(msg) = mail.recv().await {
            let is_command = matches!(&msg, Msg::Do(_));
            let kind = msg.kind();
            let started = std::time::Instant::now();
            let result = self.take(msg);
            let took_us = started.elapsed().as_micros() as u64;
            self.hub_turn_us.note(took_us);
            self.hub_turns.add(1);
            if is_command {
                match result {
                    Ok(()) => info!("command.done", kind = kind, code = "ok", took_us = took_us),
                    Err(code) => warn!("command.done", kind = kind, code = code, took_us = took_us),
                }
                self.commands_done.add(1);
            }
            if took_us > HUB_TURN_BUDGET_US {
                warn!("hub.turn.slow", kind = kind, took_us = took_us);
                self.hub_turns_slow.add(1);
            }
            if let Err(code) = result {
                self.said.say(code);
            }
            self.publish();
        }
        self.tree.cancel();
    }

    fn set_boot(&mut self, event: BootEvent, why: &'static str) {
        let from = self.boot;
        let to = boot_step(from, event);
        if to != from {
            info!("hub.boot", from = from.code(), to = to.code(), why = why);
            self.boot = to;
        }
    }

    fn set_auth(&mut self, event: AuthEvent, why: &'static str) {
        let is_fail = matches!(event, AuthEvent::Failed);
        let from = self.state.auth.code();
        let next = auth_step(&self.state.auth, event);
        let to = next.code();
        if next != self.state.auth {
            if is_fail {
                warn!("identity.auth", from = from, to = to, why = why);
            } else {
                info!("identity.auth", from = from, to = to, why = why);
            }
            self.state.auth = next;
        }
    }

    fn set_host(&mut self, event: HostStepEvent, why: &'static str) {
        let is_fail = matches!(event, HostStepEvent::RoomFailed);
        let from_code = self.state.host.code();
        let from_outbound = self.state.host.is_outbound();
        let next = host_step(&self.state.host, event);
        let to_code = next.code();
        let to_outbound = next.is_outbound();
        let viewers = next.viewers();
        if from_code != to_code || from_outbound != to_outbound {
            if is_fail {
                warn!(
                    "host.state",
                    from = from_code,
                    to = to_code,
                    why = why,
                    outbound = to_outbound,
                    viewers = viewers,
                );
            } else {
                info!(
                    "host.state",
                    from = from_code,
                    to = to_code,
                    why = why,
                    outbound = to_outbound,
                    viewers = viewers,
                );
            }
        }
        self.state.host = next;
    }

    fn refresh_host_event(&mut self, calendar: &Calendar) {
        let live = matches!(self.state.host, HostState::Live { .. });
        let selected = match &mut self.state.host {
            HostState::Arming { event, .. }
            | HostState::Armed { event, .. }
            | HostState::Live { event, .. } => event,
            HostState::Idle | HostState::Stopping => return,
        };
        if let Some(event) = selected
            && event.city == calendar.address
            && let Some(fresh) = calendar.events.iter().find(|e| e.path == event.event)
        {
            event.title.clone_from(&fresh.title);
            event.start = fresh.start;
            if live {
                self.session_reg.change(|cur| {
                    let s = cur.as_ref()?;
                    (s.event_title.as_ref() != Some(&fresh.title)).then(|| {
                        Some(Session { event_title: Some(fresh.title.clone()), ..s.clone() })
                    })
                });
            }
        }
    }

    fn restart_busy(&self) -> bool {
        self.recording.is_some()
            || !self.importing.is_empty()
            || self.venue_running()
            || self.state.host != HostState::Idle
            || !self.filing.is_empty()
            || !self.refining.is_empty()
            || !self.pending_filings.is_empty()
            || self
                .state
                .venue
                .transfers
                .iter()
                .any(|t| t.state == super::proto::VenueTransferState::Uploading)
    }

    fn publish(&mut self) {
        if self.boot == Boot::Starting {
            return;
        }
        if self.state.me.is_some()
            && let Some((left, quota)) = self.work.live_balance(&self.account_epoch)
        {
            self.state.left = Some(left);
            self.state.quota = Some(quota);
        }
        self.state.restart_busy = self.state.update.is_some() && self.restart_busy();
        if self.sent.as_ref() != Some(&self.state) {
            self.sent = Some(self.state.clone());
            self.state_reg.set(self.state.clone());
            self.state_sent.add(1);
        }
    }

    fn mark_dirty(&mut self) {
        self.dirty += 1;
        if self.refresh_in_flight.is_some() {
            self.refresh_merged.add(1);
        } else {
            self.maybe_refresh();
        }
    }

    fn maybe_refresh(&mut self) {
        if let Some(rev) = next_refresh(self.dirty, self.refresh_in_flight, self.refresh_synced) {
            let retain = self.need_retain.then_some(self.state.setup.keep);
            let protected = if retain.is_some() { self.protected_audio_ids() } else { Vec::new() };
            if self.work.refresh(rev, retain, protected).is_ok() {
                self.refresh_in_flight = Some(rev);
                self.need_retain = false;
            }
        }
    }

    fn apply_refreshed(&mut self, refreshed: Refreshed) {
        self.state.keys = refreshed.keys;
        self.state.left = refreshed.left;
        if self.state.me.is_some() {
            if let Some(quota) = refreshed.quota {
                self.state.quota = Some(quota);
            }
        } else {
            self.state.quota = None;
        }
    }

    fn apply_survey(&mut self, survey: Survey) {
        let mut unsealed = Vec::new();
        for id in survey.unsealed {
            if !self.busy(&id) {
                let epoch = self.bump_job_gen();
                self.refining.insert(id.clone(), (epoch, RecordingPhase::Sealing));
                unsealed.push((id, epoch));
            }
        }
        if survey.sweep || !unsealed.is_empty() {
            self.work.recover(unsealed, survey.sweep);
        }
    }

    fn disconnect_captions(&mut self) {
        self.reconnect_after_key = false;
        if let Some(tree) = self.caption_tree.take() {
            tree.cancel();
            self.state.captions = false;
            self.frame_reg.set(Frame::default());
            self.session_reg.change(|cur| {
                let s = cur.as_ref()?;
                if s.status == Status::Paused {
                    return None;
                }
                Some(Some(Session {
                    status: Status::AudioOnly { why: "captions.off".into() },
                    ..s.clone()
                }))
            });
        }
    }

    fn apply_signed(&mut self, out: SignedOut) {
        if self.state.me.is_some() && self.state.me != out.me {
            self.disconnect_captions();
            self.state.setup.topics.clear();
        }
        self.account_epoch = out.epoch;
        self.state.quota = None;
        self.state.unmoved.clear();
        for c in out.say {
            self.said.say(c);
        }
        self.set_auth(AuthEvent::Completed, "signed");
        self.state.me = out.me;
        self.shelf_by = out.shelf_by;
        self.state.handle = out.handle;
        self.state.rotation_unsaved = out.rotation_unsaved;
        self.state.local_shelf = out.local_shelf;
        self.apply_refreshed(out.refreshed);
        self.apply_survey(out.survey);
        self.migrate();
    }

    fn maybe_warm_live(&self) {
        if self.boot != Boot::Ready
            || self.recording.is_some()
            || (self.venue_active && !self.state.setup.venue.live_captions)
            || self.state.me.is_none()
            || self.state.left == Some(0)
        {
            return;
        }
        if let Ok(streams) = self.caption_streams(false) {
            self.work.warm_live_keys(streams.len());
        }
    }

    fn take(&mut self, msg: Msg) -> Result<(), &'static str> {
        match msg {
            Msg::Do(command) => self.command(command)?,
            Msg::ReserveExitUpdate(reply) => {
                let idle = self.boot == Boot::Ready
                    && matches!(self.state.update_status, UpdateStatus::Ready { .. })
                    && !self.restart_busy();
                if reply.send(idle).is_ok() && idle {
                    self.set_boot(BootEvent::Install, "update.exit");
                    self.state.update_status = UpdateStatus::Installing;
                }
            }
            Msg::Booted(out) => {
                let BootOut { mut setup, signed, diagnostics, first_run } = *out;
                let unconfigured =
                    first_run
                        && signed.me.is_none()
                        && signed.local_shelf.recordings == 0
                        && !signed.refreshed.keys.iter().any(|(service, source)| {
                            service == "soniox" && *source != From::Nowhere
                        });
                self.state.first_run = unconfigured.then_some(true);
                if unconfigured {
                    setup.record_only = true;
                }
                self.state.diagnostics = diagnostics;
                if setup.sound.needs_system_audio() && !self.state.system_audio {
                    setup.sound = Sound::Mic;
                    self.said.say(SYSTEM_AUDIO_UNSUPPORTED);
                }
                setup.topics = topic::normalize_selected_topics(setup.topics);
                setup.venue = setup.venue.normalized();
                self.state.setup = setup;
                self.apply_signed(signed);
                self.set_boot(BootEvent::Ready, "boot");
                let _ = self.work.configure_venue(&self.state.setup, self.venue_active); // dropped: venue command queue shutting down
                if self.state.setup.venue.enabled && !self.state.setup.venue.city.is_empty() {
                    self.work.venue_spaces(self.state.setup.venue.city.clone());
                }
                self.maybe_warm_live();
            }
            Msg::Devices(devices) => self.state.devices = devices,
            Msg::MicEnded(id, error) => {
                if self.work.end_mic_check(Some(&id)) {
                    self.state.mic_check = error.map(str::to_owned);
                }
            }
            Msg::Ended(id) if self.under_way(&id) => {
                self.stop();
            }
            Msg::Ended(_) => {} // from a recording that has stopped
            Msg::Wrote { id, epoch, ok } => {
                if let Some(&(pending, phase)) = self.refining.get(&id)
                    && pending == epoch
                {
                    self.refining.remove(&id);
                    self.need_retain = true;
                    self.mark_dirty();
                    if ok {
                        if phase == RecordingPhase::Requested {
                            self.work.refine(id.clone())?;
                        }
                        if let Some(filing) = self.pending_filings.remove(&id)
                            && let Err(c) = self.start_filing(id.clone(), filing.clone())
                        {
                            self.work.fail_filing(id, filing, c);
                            self.said.say(c);
                        }
                    } else if let Some(filing) = self.pending_filings.remove(&id) {
                        self.work.fail_filing(id, filing, "recording.writing");
                    }
                }
            }
            Msg::ImportSealed { id, epoch } => {
                if self.importing.get(&id) == Some(&epoch) {
                    self.importing.remove(&id);
                    self.need_retain = true;
                    self.mark_dirty();
                    if let Some(filing) = self.pending_filings.remove(&id)
                        && let Err(c) = self.start_filing(id, filing)
                    {
                        self.said.say(c);
                    }
                }
            }
            Msg::ImportFailed { id, epoch, code } => {
                if self.importing.get(&id) == Some(&epoch) {
                    self.importing.remove(&id);
                    if let Some(filing) = self.pending_filings.remove(&id) {
                        self.work.fail_filing(id, filing, code);
                    }
                    self.said.say(code);
                }
            }
            Msg::ImportCancelled { id, epoch } => {
                if self.importing.get(&id) == Some(&epoch) {
                    self.importing.remove(&id);
                    self.pending_filings.remove(&id);
                }
            }
            Msg::RefineReady { id, from } => {
                if self.under_way(&id) {
                    return Err("recording.under_way");
                }
                if self.busy(&id) {
                    return Err("recording.writing");
                }
                let epoch = self.bump_job_gen();
                self.refining.insert(id.clone(), (epoch, RecordingPhase::Writing));
                self.work.write_manual(id, epoch, from);
            }
            Msg::SignInPending { auth_gen, did, handle, code } => {
                if auth_gen != self.auth_gen {
                    let _ = (did, handle, code); // dropped: stale auth attempt superseded by newer sign-in or cancel
                } else {
                    self.set_auth(AuthEvent::Received { did, handle, code }, "received");
                }
            }
            Msg::SignInFailed { auth_gen, code } => {
                if auth_gen != self.auth_gen {
                    let _ = code; // dropped: stale auth attempt superseded by newer sign-in or cancel
                } else {
                    self.set_auth(AuthEvent::Failed, code);
                    return Err(code);
                }
            }
            Msg::Signed(res) => match res {
                Ok(out) => self.apply_signed(out),
                Err(c) => {
                    if matches!(
                        self.state.auth,
                        AuthFlow::Confirming { .. } | AuthFlow::Creating | AuthFlow::Recovering
                    ) {
                        self.set_auth(AuthEvent::Failed, c);
                    }
                    return Err(c);
                }
            },
            Msg::QuotaUpdated { epoch, left, quota, notify } => {
                if Arc::ptr_eq(&epoch, &self.account_epoch) {
                    self.work.sync_current_limit(&epoch);
                    self.state.left = Some(left);
                    self.state.quota = Some(quota);
                    if notify {
                        self.said.say("quota.refreshed");
                    } else {
                        self.maybe_warm_live();
                    }
                }
            }
            Msg::QuotaMerged(epoch) => {
                if Arc::ptr_eq(&epoch, &self.account_epoch) {
                    self.work.sync_current_limit(&epoch);
                    self.mark_dirty();
                }
            }
            Msg::QuotaFailed(epoch, c) => {
                if Arc::ptr_eq(&epoch, &self.account_epoch) {
                    return Err(c);
                }
            }
            Msg::HandleResolved(epoch, handle) => {
                if Arc::ptr_eq(&epoch, &self.account_epoch) {
                    self.state.handle = handle;
                }
            }
            Msg::LocalShelf(local_shelf) => self.state.local_shelf = local_shelf,
            Msg::LocalDiscarded(res) => match res {
                Ok(local_shelf) => {
                    self.state.local_shelf = local_shelf;
                    self.said.say("local.discarded");
                }
                Err(c) => return Err(c),
            },
            Msg::Copied => self.said.say("copied"),
            Msg::Diagnosed(result) => match result {
                Ok(file) => {
                    self.state.diagnostics = Diagnostics::Ready { file };
                    self.said.say("diagnose.done");
                }
                Err(code) => {
                    self.state.diagnostics = Diagnostics::Failed;
                    self.said.say(code);
                }
            },
            Msg::FeedbackDone(result) => match result {
                Ok(receipt) => {
                    self.state.feedback = FeedbackState::Sent { receipt };
                }
                Err(code) => {
                    self.state.feedback = FeedbackState::Failed { code: code.into() };
                }
            },
            Msg::RotationSaved => self.state.rotation_unsaved = false,
            Msg::TopicsChanged => {
                let _ = self.work.configure_venue(&self.state.setup, self.venue_active); // dropped: venue command queue shutting down
            }
            Msg::TopicRemembered => {
                self.said.say("topic.remembered");
                let _ = self.work.configure_venue(&self.state.setup, self.venue_active); // dropped: venue command queue shutting down
            }
            Msg::TopicRemoved(id) => {
                if self.state.setup.topics.iter().any(|t| t == &id) {
                    self.state.setup.topics.retain(|t| t != &id);
                    let _ = self.work.save_setup(self.state.setup.clone()); // dropped: desk queue busy; next setup save persists cleaned topics
                }
                let _ = self.work.configure_venue(&self.state.setup, self.venue_active); // dropped: venue command queue shutting down
            }
            Msg::InstallFailed(c) => {
                self.set_boot(BootEvent::InstallFailed, "update.install");
                self.state.update_status = self
                    .state
                    .update
                    .clone()
                    .map_or(UpdateStatus::Failed, |version| UpdateStatus::Ready { version });
                return Err(c);
            }
            Msg::Refreshed(res) => {
                self.refresh_in_flight = None;
                match res {
                    Ok(refreshed) => {
                        self.refresh_synced = self.refresh_synced.max(refreshed.rev);
                        self.apply_refreshed(refreshed);
                        self.maybe_refresh();
                    }
                    Err(c) => {
                        self.maybe_refresh();
                        return Err(c);
                    }
                }
            }
            Msg::DeskFailed(c) => {
                self.maybe_refresh();
                return Err(c);
            }
            Msg::HostReady { host_gen, link } => {
                if host_gen != self.host_gen {
                    let _ = link; // dropped: stale host room superseded or cancelled
                } else {
                    self.set_host(HostStepEvent::RoomMade { link }, "ready");
                    if self.venue_running() {
                        self.set_host(HostStepEvent::RecordingStarted, "venue");
                        if self.state.host.is_outbound() {
                            self.work.host_live(true);
                        }
                    }
                }
            }
            Msg::HostFailed { host_gen, code } => {
                if host_gen != self.host_gen {
                    let _ = code; // dropped: stale host room superseded or cancelled
                } else {
                    self.set_host(HostStepEvent::RoomFailed, code);
                    return Err(code);
                }
            }
            Msg::HostViewers { host_gen, viewers } => {
                if host_gen != self.host_gen {
                    let _ = viewers; // dropped: stale host room superseded or cancelled
                } else {
                    self.set_host(HostStepEvent::Viewers(viewers), "viewers");
                    if self.recording.is_some() && self.state.host.is_outbound() {
                        self.session_reg.change(|cur| {
                            let s = cur.as_ref()?;
                            (s.viewers != viewers).then(|| Some(Session { viewers, ..s.clone() }))
                        });
                    }
                }
            }
            Msg::HostGone { host_gen, code } => {
                if host_gen != self.host_gen {
                    let _ = code; // dropped: stale room gone from superseded host session
                } else {
                    let event = match &self.state.host {
                        HostState::Armed { event: None, .. } => {
                            HostStepEvent::Cancel { wait_gone: false }
                        }
                        _ => HostStepEvent::StopOutbound,
                    };
                    self.set_host(event, code);
                    if self.recording.is_some() {
                        self.session_reg.change(|cur| {
                            let s = cur.as_ref()?;
                            (s.outbound || s.viewers != 0)
                                .then(|| Some(Session { outbound: false, viewers: 0, ..s.clone() }))
                        });
                    }
                }
            }
            Msg::HostStopped { host_gen } => {
                if host_gen != self.host_gen {
                    // dropped: stale room teardown superseded by a newer host session
                } else {
                    self.set_host(HostStepEvent::Stopped, "stopped");
                }
            }
            Msg::TitleDownloadProgress(bytes) => {
                if self.state.title_model == TitleModelStatus::Downloading {
                    self.state.title_download_bytes = Some(bytes);
                }
            }
            Msg::TitleModelChanged(status) => {
                self.state.title_model = status;
                self.state.title_download_bytes = None;
            }
            Msg::UpdateReported(_) if self.boot == Boot::Installing => {}
            Msg::UpdateReported(report) => match report {
                UpdateReport::Disabled => {
                    self.update_manual = false;
                    self.state.update_status = UpdateStatus::Disabled;
                }
                UpdateReport::Checking => {
                    if self.state.update.is_none() {
                        self.state.update_status = UpdateStatus::Checking;
                    }
                }
                UpdateReport::Downloading(version) => {
                    if self.state.update.is_none() {
                        self.state.update_status = UpdateStatus::Downloading { version };
                    }
                }
                UpdateReport::Ready { version, notes } => {
                    self.state.update_notes = notes;
                    self.update_told_fail = false;
                    self.state.update = Some(version.clone());
                    self.state.update_status = UpdateStatus::Ready { version };
                    if std::mem::take(&mut self.update_manual) {
                        self.said.say("update.ready");
                    }
                }
                UpdateReport::UpToDate => {
                    self.update_told_fail = false;
                    if self.state.update.is_none() {
                        self.state.update_status = UpdateStatus::UpToDate;
                    }
                    if std::mem::take(&mut self.update_manual) {
                        self.said.say("update.none");
                    }
                }
                UpdateReport::Failed(c) => {
                    let manual = std::mem::take(&mut self.update_manual);
                    if self.state.update.is_none() {
                        self.state.update_status = UpdateStatus::Failed;
                    }
                    if manual || !self.update_told_fail {
                        self.update_told_fail = true;
                        return Err(c);
                    }
                }
            },
            Msg::City { job, result } => {
                if job == self.calendar_job {
                    let calendar = result.map_err(code)?;
                    self.refresh_host_event(&calendar);
                    self.work.publish_calendar(calendar);
                }
            }
            Msg::FilingReady(id, filing) => {
                if self.busy(&id) {
                    self.pending_filings.insert(id, filing);
                } else {
                    self.start_filing(id, filing)?;
                }
            }
            Msg::Filed { id, epoch, said } => {
                if self.filing.get(&id) == Some(&epoch) {
                    self.filing.remove(&id);
                    if let Some(code) = said {
                        self.said.say_about(code, &id);
                    }
                    if self.state.setup.keep.is_some() {
                        self.need_retain = true;
                        self.mark_dirty();
                    }
                }
            }
            Msg::Claimed(epoch, done) => {
                if Arc::ptr_eq(&epoch, &self.account_epoch) {
                    done?;
                    self.work.sync_current_limit(&epoch);
                    self.mark_dirty();
                }
            }
            Msg::Moved(by, skipped) => {
                self.moving = false;
                if self.shelf_by.as_deref() != Some(by.as_str()) {
                    let _ = skipped; // dropped: stale migration result from previous identity
                    self.migrate();
                } else {
                    self.state.unmoved = migrate::cap_unmoved(skipped?);
                }
            }
            Msg::OwnKeyDone(res) => {
                self.key_writes = self.key_writes.saturating_sub(1);
                match res {
                    Ok(out) => {
                        self.state.keys = out.keys;
                        self.state.left = out.left;
                        if let Some(survey) = out.survey {
                            self.apply_survey(survey);
                        }
                        self.maybe_warm_live();
                        if self.key_writes == 0 && std::mem::take(&mut self.reconnect_after_key) {
                            self.reconnect()?;
                        }
                    }
                    Err(c) => {
                        self.reconnect_after_key = false;
                        self.mark_dirty();
                        return Err(c);
                    }
                }
            }
            Msg::VenueSpaces(res) => match res {
                Ok((city_did, clock_offset_ms, spaces)) => {
                    self.work.venue_set_spaces(city_did, clock_offset_ms, spaces)?;
                }
                Err(end) => return Err(code(end)),
            },
            Msg::VenueStatus(status) => {
                let next = *status;
                if !next.space.is_empty() && self.state.setup.venue.space.is_empty() {
                    self.state.setup.venue.space = next.space.clone();
                    self.state.setup.venue.space_name = next.space_name.clone();
                    let _ = self.work.save_setup(self.state.setup.clone()); // dropped: desk busy; persisted on next setup save
                }
                self.state.venue = next;
            }
        }
        Ok(())
    }

    fn command(&mut self, command: Command) -> Result<(), &'static str> {
        self.boot.accepts(&command)?;
        if command.needs_person() && self.state.me.is_none() {
            return Err("sign_in.first");
        }
        match command {
            Command::MicCheck { on, device } => {
                if on
                    && (self.recording.is_some()
                        || self.venue_running()
                        || self.boot != Boot::Ready)
                {
                    return Err("recording.under_way");
                }
                self.stop_mic_check();
                if on {
                    self.work.check_mic(device);
                    self.state.mic_check = Some("checking".into());
                }
            }
            Command::Start => {
                if self.venue_running() {
                    return Err("recording.under_way");
                }
                let device = self.state.setup.device.clone();
                self.start(match self.state.setup.sound {
                    Sound::Mic => Source::Mic { device },
                    Sound::System => Source::System,
                    Sound::Both => Source::Both { device },
                })?
            }
            Command::Import { paths } => self.import(paths)?,
            Command::Pause => self.mode(Mode::Paused)?,
            Command::Resume => self.mode(Mode::Recording)?,
            Command::Stop => self.stop(),
            Command::Reconnect => self.reconnect()?,
            Command::Setup { mut setup } => {
                if setup.shown.len() > MAX_COLUMNS {
                    return Err("captions.columns");
                }
                if setup.sound.needs_system_audio() && !self.state.system_audio {
                    return Err(SYSTEM_AUDIO_UNSUPPORTED);
                }
                setup.caption = setup.caption.normalized();
                setup.topics = topic::normalize_selected_topics(setup.topics);
                setup.venue = setup.venue.normalized();
                let was_venue = self.state.setup.venue.enabled;
                let was_running = self.venue_running();
                let city_changed = setup.venue.city != self.state.setup.venue.city;
                if !setup.venue.enabled && was_running {
                    self.venue_active = false;
                    self.state.captions = false;
                }
                self.state.setup = setup.clone();
                self.choose_recording_mic();
                self.work.save_setup(setup)?;
                self.work.configure_venue(&self.state.setup, self.venue_active)?;
                if self.state.setup.venue.enabled
                    && (!was_venue || city_changed)
                    && !self.state.setup.venue.city.is_empty()
                {
                    self.work.venue_spaces(self.state.setup.venue.city.clone());
                }
                if was_running && !self.state.setup.venue.enabled && self.state.host.is_stoppable()
                {
                    let stop_gen = self.bump_host_gen();
                    let wait_gone = self.work.host_stop_room(stop_gen);
                    self.set_host(HostStepEvent::Cancel { wait_gone }, "venue.off");
                }
                self.maybe_warm_live();
            }
            // A line is corrected on the record, not on a draft about to be replaced.
            Command::Change { id, change: Change::Line { .. } } if self.busy(&id) => {
                return Err("recording.writing");
            }
            Command::Change { id, change } => self.work.change(id, change)?,
            Command::Note { id, op } => self.work.note(id, op)?,
            Command::Refine { id } => {
                if self.under_way(&id) {
                    return Err("recording.under_way");
                }
                if let Some((_, phase @ RecordingPhase::Sealing)) = self.refining.get_mut(&id) {
                    *phase = RecordingPhase::Requested;
                } else if self.busy(&id) {
                    return Err("recording.writing");
                } else {
                    self.work.refine(id)?;
                }
            }
            Command::Remove { id } => {
                if self.under_way(&id) {
                    self.stop();
                }
                self.importing.remove(&id);
                self.refining.remove(&id);
                self.filing.remove(&id);
                self.pending_filings.remove(&id);
                self.work.cancel_recording_jobs(&id);
                self.work.remove(id)?;
            }
            Command::Restore { id } => self.work.restore(id)?,
            Command::Export { id, exporter, languages, to } => {
                let exporter = EXPORTERS.iter().find(|e| e.id == exporter).ok_or("export.which")?;
                match exporter.make {
                    Make::Text { .. } => self.work.export(id, exporter.id, languages, to)?,
                    Make::Audio if self.under_way(&id) => return Err("recording.under_way"),
                    Make::Audio if self.importing.contains_key(&id) => {
                        return Err("recording.writing");
                    }
                    Make::Audio => self.work.export_audio(id, to.into()),
                }
            }
            Command::CopyTranscript { id, take, languages } => {
                self.work.copy_transcript(id, take, languages)?;
            }
            Command::HostArm { event, captions } => {
                if self.recording.is_some()
                    || (self.venue_running() && (event.is_some() || !captions))
                {
                    return Err("recording.under_way");
                }
                if matches!(self.state.host, HostState::Stopping) {
                    return Err("host.busy");
                }
                let had_room = matches!(
                    self.state.host,
                    HostState::Arming { .. } | HostState::Armed { captions: true, .. }
                );
                if !had_room && captions {
                    let host_gen = self.bump_host_gen();
                    self.work.host_make(host_gen)?;
                    self.set_host(HostStepEvent::Arm { event, captions: true }, "arm");
                    self.maybe_warm_live();
                } else if had_room && !captions {
                    let stop_gen = self.bump_host_gen();
                    let _ = self.work.host_stop_room(stop_gen); // dropped: room teardown runs asynchronously while staying armed without captions
                    self.set_host(HostStepEvent::Arm { event, captions: false }, "captions.off");
                } else {
                    self.set_host(HostStepEvent::Arm { event, captions }, "arm");
                    if captions {
                        self.maybe_warm_live();
                    }
                }
            }
            Command::HostCancel if !self.state.host.is_stoppable() => {}
            Command::HostCancel => {
                let stop_gen = self.bump_host_gen();
                let wait_gone = self.work.host_stop_room(stop_gen);
                self.set_host(HostStepEvent::Cancel { wait_gone }, "host.cancelled");
                if self.recording.is_some() {
                    self.session_reg.change(|cur| {
                        let s = cur.as_ref()?;
                        (s.outbound || s.viewers != 0)
                            .then(|| Some(Session { outbound: false, viewers: 0, ..s.clone() }))
                    });
                }
            }
            Command::StopOutbound => {
                if self.state.host.is_outbound()
                    || matches!(self.state.host, HostState::Arming { .. })
                {
                    let stop_gen = self.bump_host_gen();
                    let _ = self.work.host_stop_room(stop_gen); // dropped: room teardown runs asynchronously while recording continues
                    self.set_host(HostStepEvent::StopOutbound, "host.stopped");
                    if self.recording.is_some() {
                        self.session_reg.change(|cur| {
                            let s = cur.as_ref()?;
                            (s.outbound || s.viewers != 0)
                                .then(|| Some(Session { outbound: false, viewers: 0, ..s.clone() }))
                        });
                    }
                    self.said.say("host.stopped");
                }
            }
            Command::SignIn => {
                if matches!(
                    self.state.auth,
                    AuthFlow::Confirming { .. } | AuthFlow::Creating | AuthFlow::Recovering
                ) {
                    return Err("busy");
                }
                let next_gen = self.next_auth_gen();
                let (url, expires_at) = self.work.sign_in(next_gen)?;
                self.auth_gen = next_gen;
                self.set_auth(AuthEvent::BeginScan { url, expires_at }, "sign_in");
            }
            Command::ConfirmSignIn => {
                if !matches!(self.state.auth, AuthFlow::Confirm { .. }) {
                    return Err("id.no_pending");
                }
                self.work.confirm_sign_in(self.auth_gen, self.state.setup.keep, self.busy_ids())?;
                self.set_auth(AuthEvent::BeginConfirm, "confirm");
            }
            Command::CancelSignIn => {
                if matches!(
                    self.state.auth,
                    AuthFlow::Confirming { .. } | AuthFlow::Creating | AuthFlow::Recovering
                ) {
                    return Err("busy");
                }
                self.bump_auth_gen();
                self.work.cancel_sign_in();
                self.set_auth(AuthEvent::Cancelled, "id.cancelled");
            }
            Command::CreateIdentity { handle } => {
                if self.state.me.is_some() {
                    return Err("id.signed_in");
                }
                if matches!(
                    self.state.auth,
                    AuthFlow::Confirming { .. } | AuthFlow::Creating | AuthFlow::Recovering
                ) {
                    return Err("busy");
                }
                let normalized = match handle {
                    Some(raw) => identity::normalize_handle(&raw)?,
                    None => None,
                };
                let auth_gen = self.bump_auth_gen();
                self.work.create_identity(normalized, auth_gen);
                self.set_auth(AuthEvent::BeginCreate, "create");
            }
            Command::RecoverIdentity { did, key } => {
                if self.state.me.is_some() {
                    return Err("id.signed_in");
                }
                if matches!(
                    self.state.auth,
                    AuthFlow::Confirming { .. } | AuthFlow::Creating | AuthFlow::Recovering
                ) {
                    return Err("busy");
                }
                let auth_gen = self.bump_auth_gen();
                self.work.recover_identity(did, key, auth_gen);
                self.set_auth(AuthEvent::BeginRecover, "recover");
            }
            Command::RefreshQuota => self.work.refresh_quota()?,
            Command::RefreshDevices => self.work.refresh_devices(),
            Command::DiscardLocal => {
                if self.recording.is_some() || !self.importing.is_empty() {
                    return Err("discard.busy");
                }
                self.work.discard_local()?;
            }
            Command::SignOut => {
                self.work.sign_out(self.state.setup.keep, self.busy_ids())?;
                self.account_epoch = Arc::new(());
                self.disconnect_captions();
                if self.venue_running() {
                    self.venue_active = false;
                    self.state.captions = false;
                    let _ = self.work.configure_venue(&self.state.setup, false); // dropped: venue command queue shutting down
                }
                if self.state.host.is_stoppable() {
                    let stop_gen = self.bump_host_gen();
                    let wait_gone = self.work.host_stop_room(stop_gen);
                    self.set_host(HostStepEvent::Cancel { wait_gone }, "sign_out");
                    if self.recording.is_some() {
                        self.session_reg.change(|cur| {
                            let s = cur.as_ref()?;
                            (s.outbound || s.viewers != 0)
                                .then(|| Some(Session { outbound: false, viewers: 0, ..s.clone() }))
                        });
                    }
                }
                self.bump_auth_gen();
                self.set_auth(AuthEvent::Cancelled, "sign_out");
                self.state.handle = None;
                self.state.quota = None;
                self.state.unmoved.clear();
            }
            Command::CopyRotation => self.work.copy_rotation()?,
            Command::RotationSaved => self.work.rotation_saved()?,
            Command::OwnKey { service, key } => {
                let service = Service::ALL.into_iter().find(|s| s.name() == service);
                let service = service.ok_or("keys.which")?;
                let next_from = From::of(key.is_some(), self.state.me.is_some());
                self.work.own_key(service, key, self.busy_ids())?;
                self.key_writes += 1;
                if let Some((_, from)) =
                    self.state.keys.iter_mut().find(|(name, _)| name == service.name())
                {
                    *from = next_from;
                } else {
                    self.state.keys.push((service.name().into(), next_from));
                }
            }
            Command::Captions { show } => self.state.captions = show,
            Command::CaptionLock { locked } => {
                let personal = &mut self.state.setup.caption.scenes.self_view;
                if personal.click_through != locked {
                    personal.click_through = locked;
                    self.work.save_setup(self.state.setup.clone())?;
                }
            }
            Command::CaptionGeometry { scene, rect } => {
                let clamped = rect.clamp();
                let style = self.state.setup.caption.style_mut(scene);
                if style.geometry != Some(clamped) {
                    style.geometry = Some(clamped);
                    self.work.save_setup(self.state.setup.clone())?;
                }
            }
            Command::DestroyAudio { id } => {
                if self.under_way(&id) {
                    return Err("recording.under_way");
                }
                if self.busy(&id) || self.filing.contains_key(&id) {
                    return Err("recording.writing");
                }
                let under_way = self.recording.as_ref().map(|(rec, _, _, _)| rec.clone());
                self.work.destroy_audio(id, under_way)?;
            }
            Command::Term { said, written } => self.work.term(said, written)?,
            Command::SaveTopic { topic } => self.work.save_topic(topic)?,
            Command::RemoveTopic { id } => self.work.remove_topic(id)?,
            Command::ImportTopicFile { id, path } => self.work.import_topic_file(id, path)?,
            Command::RememberTerm { topic_id, said, written } => {
                self.work.remember_term(topic_id, said, written)?
            }
            Command::GenerateTitle { id } => {
                if self.under_way(&id) {
                    return Err("recording.under_way");
                }
                self.work.generate_title(id)?;
            }
            Command::PickTitle { id, title, by } => self.work.pick_title(id, title, by)?,
            Command::DownloadTitleModel => {
                self.work.manage_titles(ModelAction::Download)?;
                self.state.title_model = TitleModelStatus::Downloading;
                self.state.title_download_bytes = Some(0);
            }
            Command::CancelTitleDownload => self.work.cancel_title_download(),
            Command::RemoveTitleModel => self.work.manage_titles(ModelAction::Remove)?,
            Command::SetAutoTitles { enabled } => {
                self.work.manage_titles(ModelAction::Automatic(enabled))?
            }
            Command::CheckUpdate if self.state.update_status == UpdateStatus::Disabled => {}
            Command::CheckUpdate => {
                if let Some(version) = self.state.update.clone() {
                    self.state.update_status = UpdateStatus::Ready { version };
                    self.said.say("update.ready");
                } else if matches!(
                    self.state.update_status,
                    UpdateStatus::Checking | UpdateStatus::Downloading { .. }
                ) {
                    self.update_manual = true;
                } else {
                    self.update_manual = true;
                    self.state.update_status = UpdateStatus::Checking;
                    self.work.request_update_check();
                }
            }
            Command::Update
                if self.recording.is_some()
                    || !self.importing.is_empty()
                    || self.venue_running() =>
            {
                return Err("update.recording");
            }
            Command::Update if self.boot == Boot::Installing => return Err("update.installing"),
            Command::Update if self.restart_busy() => return Err("update.busy"),
            Command::Update => {
                self.set_boot(BootEvent::Install, "update");
                self.state.update_status = UpdateStatus::Installing;
                self.work.install();
            }
            Command::City { address } => self.calendar_job = self.work.city(address),
            Command::File { id, .. } if self.under_way(&id) => return Err("recording.under_way"),
            Command::File { id, event, audio } => {
                self.work.begin_file(id, event, audio)?;
            }
            Command::CancelFile { id } => {
                if let Some(filing) = self.pending_filings.remove(&id) {
                    let (said, kept) = city::withdrawn(filing, false);
                    self.work.fail_filing(id.clone(), kept, said);
                    self.said.say_about(said, &id);
                } else if self.filing.contains_key(&id) {
                    self.work.cancel_file(&id)?;
                } else {
                    return Err("city.file.none");
                }
            }
            Command::RetryFile { id } => {
                if !self.filing.contains_key(&id) {
                    return Err("city.file.none");
                }
                self.work.hurry_file(&id)?;
            }
            Command::VenueSpaces { address } => self.work.venue_spaces(address),
            Command::VenueSwitchSpace { space, space_name } => {
                let trimmed_space = space.trim().to_owned();
                let trimmed_name = space_name.trim().to_owned();
                if trimmed_space.is_empty() {
                    return Err("city.bad");
                }
                self.state.setup.venue.space = trimmed_space.clone();
                self.state.setup.venue.space_name = trimmed_name.clone();
                self.work.save_setup(self.state.setup.clone())?;
                self.work.venue_switch_space(trimmed_space, trimmed_name)?;
            }
            Command::VenueStart => {
                self.stop_mic_check();
                if self.recording.is_some() {
                    return Err("recording.under_way");
                }
                if self.state.setup.venue.space.trim().is_empty()
                    && !self.state.venue.space.trim().is_empty()
                {
                    self.state.setup.venue.space = self.state.venue.space.trim().to_owned();
                    self.state.setup.venue.space_name =
                        self.state.venue.space_name.trim().to_owned();
                }
                if self.state.setup.venue.city.trim().is_empty()
                    || self.state.setup.venue.space.trim().is_empty()
                {
                    return Err("city.none");
                }
                if !self.state.setup.venue.enabled {
                    self.state.setup.venue.enabled = true;
                    self.work.save_setup(self.state.setup.clone())?;
                }
                if self.state.host.is_stoppable() {
                    if self.state.host.event().is_some() {
                        let stop_gen = self.bump_host_gen();
                        let wait_gone = self.work.host_stop_room(stop_gen);
                        self.set_host(HostStepEvent::Cancel { wait_gone }, "venue.start");
                    } else if self.state.host.is_active() {
                        self.set_host(HostStepEvent::RecordingStarted, "venue");
                        if self.state.host.is_outbound() {
                            self.work.host_live(true);
                        }
                    }
                }
                self.venue_active = true;
                self.work.configure_venue(&self.state.setup, true)?;
                self.maybe_warm_live();
            }
            Command::VenueStop => {
                self.venue_active = false;
                self.state.captions = false;
                self.work.configure_venue(&self.state.setup, false)?;
                if self.state.host.is_stoppable() {
                    let stop_gen = self.bump_host_gen();
                    let wait_gone = self.work.host_stop_room(stop_gen);
                    self.set_host(HostStepEvent::Cancel { wait_gone }, "venue.off");
                }
            }
            Command::VenuePause { minutes } => {
                if self.venue_running() {
                    self.work.venue_pause(minutes)?;
                }
            }
            Command::VenueResume => {
                if self.venue_running() {
                    self.work.venue_resume()?;
                }
            }
            Command::VenueSeal => {
                if self.venue_running() {
                    self.work.venue_seal()?;
                }
            }
            Command::Diagnose => {
                if matches!(self.state.diagnostics, Diagnostics::Preparing) {
                    return Err("busy");
                }
                self.work.diagnose(
                    self.state.setup.spoken.clone(),
                    self.state.setup.shown.clone(),
                    self.state.setup.sound,
                    self.state.captions,
                )?;
                self.state.diagnostics = Diagnostics::Preparing;
            }
            Command::SendFeedback { note, include_diagnostics } => {
                if matches!(self.state.feedback, FeedbackState::Sending) {
                    return Err("busy");
                }
                let valid_note = note.chars().count() <= FEEDBACK_NOTE_MAX_CHARS
                    && note.chars().all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'));
                if !valid_note || (note.trim().is_empty() && !include_diagnostics) {
                    return Err("feedback.invalid");
                }
                let attach_install = reporting_mode(&self.state.setup) == ReportingMode::Telemetry;
                self.work.send_feedback(
                    note,
                    include_diagnostics,
                    attach_install,
                    self.state.setup.spoken.clone(),
                    self.state.setup.shown.clone(),
                    self.state.setup.sound,
                    self.state.captions,
                )?;
                self.state.feedback = FeedbackState::Sending;
            }
            Command::ClearFeedback => {
                if !matches!(self.state.feedback, FeedbackState::Sending) {
                    self.state.feedback = FeedbackState::Idle;
                }
            }
            Command::CopyFeedbackReceipt => {
                if let FeedbackState::Sent { receipt } = &self.state.feedback {
                    self.work.copy_text(receipt.clone())?;
                }
            }
            Command::ResetTelemetryId => {
                self.work.reset_telemetry_id();
                self.said.say("telemetry.reset");
            }
        }
        Ok(())
    }

    fn start_filing(&mut self, id: String, filing: Filing) -> Result<(), &'static str> {
        if self.filing.contains_key(&id) {
            return Ok(()); // it is on its way
        }
        let epoch = self.bump_job_gen();
        self.work.file(id.clone(), epoch, filing)?;
        self.filing.insert(id, epoch);
        Ok(())
    }

    fn under_way(&self, id: &str) -> bool {
        self.recording.as_ref().is_some_and(|(under_way, _, _, _)| under_way == id)
    }

    fn busy(&self, id: &str) -> bool {
        self.under_way(id) || self.importing.contains_key(id) || self.refining.contains_key(id)
    }

    fn busy_ids(&self) -> Vec<String> {
        let mut ids: BTreeSet<String> =
            self.importing.keys().chain(self.refining.keys()).cloned().collect();
        if let Some((id, _, _, _)) = &self.recording {
            ids.insert(id.clone());
        }
        ids.into_iter().collect()
    }

    fn protected_audio_ids(&self) -> Vec<String> {
        let mut ids: BTreeSet<String> = self
            .importing
            .keys()
            .chain(self.refining.keys())
            .chain(self.filing.keys())
            .chain(self.pending_filings.keys())
            .cloned()
            .collect();
        if let Some((id, _, _, _)) = &self.recording {
            ids.insert(id.clone());
        }
        ids.into_iter().collect()
    }

    fn caption_streams(&self, file: bool) -> Result<Vec<lane::Stream>, &'static str> {
        let setup = &self.state.setup;
        if !file && setup.record_only {
            return Err("captions.off");
        }
        let service = Service::Soniox;
        let from = self
            .state
            .keys
            .iter()
            .find(|(name, _)| name == service.name())
            .map_or(From::Nowhere, |(_, from)| *from);
        let streams = lane::captions_for(file, &setup.spoken, &setup.shown, from != From::Nowhere)?;
        if from == From::Granted {
            if self.state.left == Some(0)
                && self.state.quota.as_ref().is_none_or(|q| q.held_micros.unwrap_or_default() <= 0)
            {
                return Err("captions.quota");
            }
            if self.state.quota.as_ref().is_some_and(|q| quota::is_exhausted(q, service, now())) {
                return Err("captions.quota.daily");
            }
        }
        Ok(streams)
    }

    fn import(&mut self, paths: Vec<String>) -> Result<(), &'static str> {
        if paths.is_empty() {
            return Ok(());
        }
        if paths.len() > IMPORT_BATCH_MAX_FILES {
            return Err("import.too_many");
        }
        if paths.iter().any(|p| p.trim().is_empty()) {
            return Err("audio.file.open");
        }
        let started = now();
        let setup = self.state.setup.clone();
        let mut allocated = BTreeSet::new();
        let mut specs = Vec::with_capacity(paths.len());
        for path in paths {
            let mut id = String::new();
            for _ in 0..8 {
                let candidate =
                    format!("{started:011x}{:08x}", getrandom::u32().map_err(|_| "random")?);
                if !allocated.contains(&candidate) && !self.busy(&candidate) {
                    id = candidate;
                    break;
                }
            }
            if id.is_empty() {
                return Err("random");
            }
            allocated.insert(id.clone());
            let title = Path::new(&path)
                .file_stem()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let title_by = if !title.trim().is_empty() { TitleBy::File } else { TitleBy::None };
            let epoch = self.bump_job_gen();
            specs.push(ImportSpec {
                id,
                epoch,
                path,
                about: About {
                    started,
                    title,
                    title_by,
                    spoken: setup.spoken.clone(),
                    shown: setup.shown.clone(),
                    source: "file".into(),
                    topics: setup.topics.clone(),
                    ..About::default()
                },
            });
        }
        let tracking: Vec<(String, u64)> = specs.iter().map(|s| (s.id.clone(), s.epoch)).collect();
        self.work.start_imports(specs)?;
        for (id, epoch) in tracking {
            self.importing.insert(id, epoch);
        }
        Ok(())
    }

    /// A recording from the sound the person chose, or from a file: a file has no live
    /// captions, and its name is the recording's title.
    fn stop_mic_check(&mut self) {
        self.work.end_mic_check(None);
        self.state.mic_check = None;
    }

    fn start(&mut self, source: Source) -> Result<(), &'static str> {
        self.stop_mic_check();
        if self.recording.is_some() {
            return Err("recording.under_way");
        }
        let (started, setup) = (now(), self.state.setup.clone());
        let id = format!("{started:011x}{:08x}", getrandom::u32().map_err(|_| "random")?);
        let file = matches!(source, Source::File(_));
        let source_name = source.code().into();
        let title = match &source {
            Source::File(path) => {
                path.file_stem().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
            }
            _ => String::new(),
        };
        let title_by = if file && !title.trim().is_empty() { TitleBy::File } else { TitleBy::None };
        let title_candidates = if !file
            && let Some(ev) = self.state.host.event()
            && !ev.title.trim().is_empty()
        {
            vec![TitleCandidate { by: TitleBy::Event, text: ev.title.clone() }]
        } else {
            Vec::new()
        };
        let captions = self.caption_streams(file);
        let (spoken, shown, topics) = (setup.spoken, setup.shown, setup.topics);
        let initial = match &captions {
            Ok(_) => Status::Connecting,
            Err(why) => Status::AudioOnly { why: (*why).into() },
        };
        let about = About {
            started,
            title,
            title_by,
            title_candidates,
            spoken,
            shown,
            record_only: !file && setup.record_only,
            source: source_name,
            topics,
            ..About::default()
        };
        let (mode, watching) = watch::channel(Mode::Recording);
        let (reconnect, reconnect_rx) = watch::channel(0u64);
        let (sound, device) = match &source {
            Source::Mic { device } => (Some(Sound::Mic), device.clone()),
            Source::Both { device } => (Some(Sound::Both), device.clone()),
            Source::System | Source::File(_) => (None, None),
        };
        let (mic, mic_rx) = watch::channel(device);
        let recording_mic = sound.map(|sound| (sound, mic));
        let refine_gen = self.bump_job_gen();
        let caption_tree = self.tree.child("captions");
        self.work.start_recording(
            id.clone(),
            refine_gen,
            about,
            source,
            if file { Quality::default() } else { self.state.setup.quality }.format(),
            captions,
            watching,
            reconnect_rx,
            mic_rx,
            caption_tree.clone(),
            self.frame_reg.clone(),
            self.session_reg.clone(),
            self.level_reg.clone(),
            self.water_reg.clone(),
            self.shell.clone(),
            self.screen.clone(),
            self.next_snap.clone(),
        )?;
        let (outbound, viewers, event_title) = if !file && self.state.host.is_active() {
            if matches!(self.state.host, HostState::Arming { .. }) {
                let stop_gen = self.bump_host_gen();
                let _ = self.work.host_stop_room(stop_gen); // dropped: cancel in-flight room make before starting local-only recording
            }
            self.set_host(HostStepEvent::RecordingStarted, "start");
            let outbound = self.state.host.is_outbound();
            if outbound {
                self.work.host_live(true);
            }
            (outbound, self.state.host.viewers(), self.state.host.event().map(|e| e.title.clone()))
        } else {
            (false, 0, None)
        };
        self.session_reg.set(Some(Session {
            id: id.clone(),
            started,
            status: initial,
            outbound,
            viewers,
            event_title,
        }));
        self.caption_tree = Some(caption_tree);
        self.recording = Some((id, refine_gen, mode, reconnect));
        self.recording_mic = recording_mic;
        Ok(())
    }

    /// A recording under way follows the setup's microphone for as long as the setup's sound
    /// is the one it started with: the same sources, another device in one of them. A setup
    /// with another sound is for the next recording, and this one keeps what it has.
    fn choose_recording_mic(&self) {
        if let Some((sound, mic)) = &self.recording_mic
            && *sound == self.state.setup.sound
        {
            mic.send_if_modified(|device| {
                let changed = *device != self.state.setup.device;
                if changed {
                    device.clone_from(&self.state.setup.device);
                }
                changed
            });
        }
    }

    fn mode(&self, mode: Mode) -> Result<(), &'static str> {
        self.recording.as_ref().ok_or("recording.none")?.2.send_replace(mode);
        Ok(())
    }

    fn reconnect(&mut self) -> Result<(), &'static str> {
        if self.recording.is_some() && self.caption_tree.is_none() {
            return Err("captions.off");
        }
        let recording = self.recording.as_ref().ok_or("recording.none")?;
        if self.key_writes > 0 {
            self.reconnect_after_key = true;
        } else {
            recording.3.send_modify(|n| *n += 1);
        }
        Ok(())
    }

    fn stop(&mut self) {
        self.reconnect_after_key = false;
        if let Some((id, refine_gen, mode, _)) = self.recording.take() {
            self.recording_mic = None;
            self.caption_tree = None;
            mode.send_replace(Mode::Stopped);
            self.state.captions = false;
            self.session_reg.set(None);
            self.frame_reg.set(Frame::default());
            self.level_reg.set(SoundLevel::default());
            self.water_reg.change(|current| (*current != Water::default()).then(Water::default));
            self.refining.insert(id, (refine_gen, RecordingPhase::Sealing));
            if self.state.host.is_stoppable() {
                let stop_gen = self.bump_host_gen();
                let wait_gone = self.work.host_stop_room(stop_gen);
                self.set_host(HostStepEvent::RecordingStopped { wait_gone }, "stop");
            }
        }
    }

    /// The library the 0.8 app left here moves in on first boot without requiring `did:zu`
    /// sign-in: onto the active local `did:key` shelf (later adopted cleanly on sign-in) or
    /// directly onto the signed-in `did:zu` shelf. `moved.json` records the single first recipient.
    fn migrate(&mut self) {
        let Some(by) = self.shelf_by.clone() else { return };
        if self.moving {
            return;
        }
        if self.work.migrate(by) {
            self.moving = true;
        }
    }
}
