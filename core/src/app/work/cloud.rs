//! Network and cloud background tasks (`cloud_bg` refinement, `title_bg` AI titling, quota/profile
//! refresh, invite claim, identity creation, and hosted room slot publishing).

use super::desk::Job;
use super::local::{ProgressBook, ProgressLane, writing};
use super::{
    ActiveHost, Desk, IndexSync, REFINE_CITY_DEFAULT_JOBS, REFINE_MAX_JOBS, REFINE_OWN_JOBS,
    RecordingSealOutcome, clear_active_if_gen, clear_host_busy_if_idle, code, now, replace_signing,
};
use crate::ai::titles::{self, TitleAction, TitleInput};
use crate::ai::write::{self, MAX_TRANSCRIBE_WAIT_MS};
use crate::app::core::{Config, Voice};
use crate::app::hub::Msg;
use crate::app::proto::{From, Quota, Writing};
use crate::app::recording;
use crate::capture::tape;
use crate::id::identity;
use crate::id::keys::{self, Chain, Ours, Secret, Service, Who};
use crate::id::quota;
use crate::knowledge::topic;
use crate::live::frame::Frame;
use crate::live::lines::Line;
use crate::out::city::Filing;
use crate::out::host::{self, HOST_ARM_POLL_MS, HOST_KEEPALIVE_MS, HOST_SLOT_MS, Write};
use crate::record::shelf::{FILING, Shelf, TitleBy};
use crate::record::takes::{self, RefineEvent, RefineFailure, RefineStatus, refine_step};
use crate::rt::queue::Tx;
use crate::rt::signal::{Reading, Register};
use crate::rt::stats::Counter;
use crate::rt::supervise::{End, Tree, again, again_wait_ms};
use crate::view::query::ViewEngine;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::{Notify, oneshot};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;
use zutalk_log::{Id, info, warn};

const WHOLE: &str = "stt-async-v6";
/// Short quiet retry wait in ms when a refine attempt already checkpointed new progress on disk.
const PROGRESS_RETRY_MS: u64 = 15_000;
/// Margin in ms added past host cooldown expiry so an immediate retry is not locally throttled.
const PROGRESS_RETRY_MARGIN_MS: u64 = 250;

/// Computes the target concurrent `refine_bg` slot limit from the active Soniox key source and
/// cached server quota (`maxAsyncPerUser`, clamped to `1..=REFINE_MAX_JOBS`).
pub fn refine_limit_for(from: From, quota: Option<&Quota>) -> usize {
    match from {
        From::Own => REFINE_OWN_JOBS,
        From::Granted | From::Nowhere => quota
            .and_then(|q| q.max_async_per_user)
            .unwrap_or(REFINE_CITY_DEFAULT_JOBS as u32)
            .clamp(1, REFINE_MAX_JOBS as u32) as usize,
    }
}

pub(super) enum RefineMode {
    Write,
    Recovered,
}

pub(super) struct RefineJob {
    pub ctx: WriteCtx,
    pub mode: RefineMode,
    pub queued_at: tokio::time::Instant,
}

struct RefineGateState {
    in_flight: usize,
    spawned: usize,
    limit: usize,
    queue: VecDeque<RefineJob>,
}

/// Elastic concurrency gate and bounded dispatch queue for background transcription/refinement
/// (`refine_bg`), capping live `job.write` tasks on `Tree` at `REFINE_MAX_JOBS`.
pub(super) struct RefineGate {
    state: Mutex<RefineGateState>,
    notify: Notify,
    settled: Notify,
}

impl RefineGate {
    pub(super) fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(RefineGateState {
                in_flight: 0,
                spawned: 0,
                limit: limit.clamp(1, REFINE_MAX_JOBS),
                queue: VecDeque::new(),
            }),
            notify: Notify::new(),
            settled: Notify::new(),
        })
    }

    pub(super) fn notify_settled(&self) {
        self.settled.notify_waiters();
    }

    pub(super) async fn wait_settled(&self) {
        self.settled.notified().await;
    }

    pub(super) fn set_limit(self: &Arc<Self>, next: usize) {
        let clamped = next.clamp(1, REFINE_MAX_JOBS);
        let ready = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.limit == clamped {
                return;
            }
            state.limit = clamped;
            self.drain_ready(&mut state)
        };
        self.spawn_ready(ready);
        self.notify.notify_waiters();
    }

    pub(super) fn enqueue(self: &Arc<Self>, job: RefineJob) {
        let ready = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.queue.push_back(job);
            self.drain_ready(&mut state)
        };
        self.spawn_ready(ready);
    }

    pub(super) fn cancel(&self, id: &str) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.queue.retain(|job| job.ctx.id != id);
    }

    fn drain_ready(
        self: &Arc<Self>,
        state: &mut RefineGateState,
    ) -> Vec<(RefineJob, RefinePermit)> {
        let mut ready = Vec::new();
        while state.in_flight < state.limit && state.spawned < REFINE_MAX_JOBS {
            let Some(job) = state.queue.pop_front() else {
                break;
            };
            if job.ctx.work_tree.is_cancelled() {
                state.queue.clear();
                break;
            }
            if job.ctx.cancel.is_cancelled() {
                job.ctx.clear_cancel_slot();
                job.ctx.progress.remove(ProgressLane::Refine, &job.ctx.id);
                job.ctx.views.set_active_refine(job.ctx.id.clone(), None);
                continue;
            }
            state.in_flight += 1;
            state.spawned += 1;
            ready.push((job, RefinePermit { gate: self.clone() }));
        }
        ready
    }

    fn spawn_ready(self: &Arc<Self>, ready: Vec<(RefineJob, RefinePermit)>) {
        for (job, permit) in ready {
            let tree = job.ctx.work_tree.clone();
            let gate = self.clone();
            tree.spawn("job.write", async move {
                let _task_guard = RefineTaskGuard { gate };
                let id = job.ctx.id.clone();
                let epoch = job.ctx.epoch;
                let results = job.ctx.results.clone();
                let (ok, refile) = match job.mode {
                    RefineMode::Write => job.ctx.write_job(permit, job.queued_at).await,
                    RefineMode::Recovered => job.ctx.finish_recovered(permit, job.queued_at).await,
                };
                let sent = results.send(Msg::Wrote { id, epoch, ok, refile }).await;
                let _ = sent; // dropped: the hub has ended
            });
        }
    }

    pub(super) async fn acquire_retry(
        self: &Arc<Self>,
        cancel: &CancellationToken,
    ) -> Option<RefinePermit> {
        loop {
            if cancel.is_cancelled() {
                return None;
            }
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                if guard.in_flight < guard.limit {
                    guard.in_flight += 1;
                    return Some(RefinePermit { gate: self.clone() });
                }
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => return None,
                () = &mut notified => {}
            }
        }
    }
}

pub(super) struct RefinePermit {
    gate: Arc<RefineGate>,
}

impl Drop for RefinePermit {
    fn drop(&mut self) {
        let ready = {
            let mut state = self.gate.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.in_flight = state.in_flight.saturating_sub(1);
            self.gate.drain_ready(&mut state)
        };
        self.gate.spawn_ready(ready);
        self.gate.notify.notify_waiters();
    }
}

struct RefineTaskGuard {
    gate: Arc<RefineGate>,
}

impl Drop for RefineTaskGuard {
    fn drop(&mut self) {
        let ready = {
            let mut state = self.gate.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.spawned = state.spawned.saturating_sub(1);
            self.gate.drain_ready(&mut state)
        };
        self.gate.spawn_ready(ready);
        self.gate.notify.notify_waiters();
    }
}

pub(super) fn sync_refine_limit(gate: &Arc<RefineGate>, keys: &Chain) {
    gate.set_limit(refine_limit_for(keys.from(Service::Soniox), keys.quota().as_ref()));
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_create_net(
    tree: &Tree,
    signing: &Mutex<Option<CancellationToken>>,
    next_seq: &Arc<AtomicU64>,
    jobs_done: &Counter,
    jobs_failed: &Counter,
    http: reqwest::Client,
    directory: String,
    desk: Desk<Job>,
    keep_hint: Arc<Mutex<Option<u32>>>,
    results: Tx<Msg>,
) {
    let cancel = replace_signing(signing);
    let seq = next_seq.fetch_add(1, Ordering::Relaxed);
    let jobs_done = jobs_done.clone();
    let jobs_failed = jobs_failed.clone();
    tree.spawn("net.create", async move {
        info!("job.start", kind = "create", job = seq, waited_ms = 0u64);
        let started = std::time::Instant::now();
        let outcome = tokio::select! {
            () = cancel.cancelled() => None,
            res = again(|| keys::create(&http, &directory), |why, wait_ms, n| {
                warn!("job.again", kind = "create", why = why, wait_ms = wait_ms, n = n);
            }) => Some(res),
        };
        let ms = started.elapsed().as_millis() as u64;
        match outcome {
            None => {
                info!("job.done", kind = "create", job = seq, code = "cancelled", ms = ms);
            }
            Some(Ok(me)) => {
                info!("job.done", kind = "create", job = seq, code = "ok", ms = ms);
                jobs_done.add(1);
                let keep = *keep_hint.lock().unwrap_or_else(PoisonError::into_inner);
                let job = Job::Sign {
                    who: Who::Person(me),
                    why: "sign_in",
                    made: false,
                    keep,
                    busy: Vec::new(),
                    initial_handle: None,
                };
                let _ = desk.send(job).await; // dropped: desk ended on shutdown
            }
            Some(Err(end)) => {
                let c = code(end);
                warn!("job.done", kind = "create", job = seq, code = c, ms = ms);
                jobs_failed.add(1);
                let _ = results.send(Msg::SignInFailed { auth_gen: 0, code: c }).await; // dropped: the hub has ended
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_quota_net(
    tree: &Tree,
    next_seq: &Arc<AtomicU64>,
    jobs_done: &Counter,
    jobs_failed: &Counter,
    ours: Ours,
    chain: Arc<Chain>,
    refine_bg: Arc<RefineGate>,
    results: Tx<Msg>,
    notify: bool,
) {
    let seq = next_seq.fetch_add(1, Ordering::Relaxed);
    let jobs_done = jobs_done.clone();
    let jobs_failed = jobs_failed.clone();
    tree.spawn("net.quota", async move {
        info!("job.start", kind = "quota", job = seq, waited_ms = 0u64);
        let started = std::time::Instant::now();
        chain.flush_pending_settle().await;
        if notify {
            chain.retire_idle_warm().await;
        }
        let outcome = chain.fetch_quota_serialized(&ours).await;
        let ms = started.elapsed().as_millis() as u64;
        match outcome {
            Ok((left, quota_info)) => {
                let applied = if notify {
                    chain.set_quota(left, quota_info.clone());
                    true
                } else {
                    chain.set_opening_quota(left, &quota_info)
                };
                sync_refine_limit(&refine_bg, &chain);
                let now_ms = now();
                let soniox_left =
                    quota::remaining_for(&quota_info, Service::Soniox, now_ms).unwrap_or(0);
                let openrouter_left =
                    quota::remaining_for(&quota_info, Service::OpenRouter, now_ms).unwrap_or(0);
                info!(
                    "quota.updated",
                    soniox_left = soniox_left,
                    openrouter_left = openrouter_left,
                    code = "ok"
                );
                info!("job.done", kind = "quota", job = seq, code = "ok", ms = ms);
                jobs_done.add(1);
                let update = if applied {
                    Msg::QuotaUpdated { left, quota: quota_info, notify }
                } else {
                    Msg::QuotaMerged
                };
                let _ = results.send(update).await; // dropped: the hub has ended
            }
            Err(end) => {
                let c = code(end);
                warn!("quota.updated", soniox_left = 0u32, openrouter_left = 0u32, code = c);
                warn!("job.done", kind = "quota", job = seq, code = c, ms = ms);
                jobs_failed.add(1);
                if notify {
                    let _ = results.send(Msg::QuotaFailed(c)).await; // dropped: the hub has ended
                }
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_profile_net(
    tree: &Tree,
    next_seq: &Arc<AtomicU64>,
    jobs_done: &Counter,
    jobs_failed: &Counter,
    http: reqwest::Client,
    directory: String,
    did: String,
    shelf_root: PathBuf,
    results: Tx<Msg>,
) {
    let seq = next_seq.fetch_add(1, Ordering::Relaxed);
    let run_tree = tree.clone();
    let jobs_done = jobs_done.clone();
    let jobs_failed = jobs_failed.clone();
    tree.spawn("net.profile", async move {
        info!("job.start", kind = "profile", job = seq, waited_ms = 0u64);
        let started = std::time::Instant::now();
        let outcome = identity::fetch_handle(&http, &directory, &did).await;
        let ms = started.elapsed().as_millis() as u64;
        match outcome {
            Ok(handle) => {
                let to_cache = handle.clone();
                let write_res = run_tree
                    .blocking("profile.write", move || {
                        identity::write_cached_handle(&shelf_root, to_cache.as_deref())
                    })
                    .await;
                let _ = write_res; // dropped: best-effort offline handle cache
                info!("job.done", kind = "profile", job = seq, code = "ok", ms = ms);
                jobs_done.add(1);
                let _ = results.send(Msg::HandleResolved(handle)).await; // dropped: the hub has ended
            }
            Err(end) => {
                let c = code(end);
                warn!("job.done", kind = "profile", job = seq, code = c, ms = ms);
                jobs_failed.add(1);
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_claim_net(
    tree: &Tree,
    signing: &Mutex<Option<CancellationToken>>,
    invite: &Arc<Mutex<Option<Secret>>>,
    next_seq: &Arc<AtomicU64>,
    jobs_done: &Counter,
    jobs_failed: &Counter,
    chain: Arc<Chain>,
    refine_bg: Arc<RefineGate>,
    token: Secret,
    results: Tx<Msg>,
) {
    let cancel = replace_signing(signing);
    let seq = next_seq.fetch_add(1, Ordering::Relaxed);
    let invite = invite.clone();
    let jobs_done = jobs_done.clone();
    let jobs_failed = jobs_failed.clone();
    tree.spawn("net.claim", async move {
        info!("job.start", kind = "claim", job = seq, waited_ms = 0u64);
        let started = std::time::Instant::now();
        let outcome = tokio::select! {
            () = cancel.cancelled() => None,
            res = again(|| chain.claim(&token), |why, wait_ms, n| {
                warn!("job.again", kind = "claim", why = why, wait_ms = wait_ms, n = n);
            }) => Some(res),
        };
        let ms = started.elapsed().as_millis() as u64;
        let Some(claimed) = outcome else {
            info!("job.done", kind = "claim", job = seq, code = "cancelled", ms = ms);
            return;
        };
        // Gone over, or refused for good: either way it is not sent again.
        let done = keys::carried(&token).and(claimed).map_err(code);
        *invite.lock().unwrap_or_else(PoisonError::into_inner) = None;
        match done {
            Ok(()) => {
                sync_refine_limit(&refine_bg, &chain);
                info!("job.done", kind = "claim", job = seq, code = "ok", ms = ms);
                jobs_done.add(1);
            }
            Err(c) => {
                warn!("job.done", kind = "claim", job = seq, code = c, ms = ms);
                jobs_failed.add(1);
            }
        }
        let _ = results.send(Msg::Claimed(done)).await; // dropped: the hub has ended
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_host_recover(
    tree: &Tree,
    next_seq: &Arc<AtomicU64>,
    jobs_done: &Counter,
    jobs_failed: &Counter,
    data: PathBuf,
    ours: Ours,
    room_id: String,
) {
    let seq = next_seq.fetch_add(1, Ordering::Relaxed);
    let run_tree = tree.clone();
    let jobs_done = jobs_done.clone();
    let jobs_failed = jobs_failed.clone();
    tree.spawn("net.host_recover", async move {
        info!("job.start", kind = "host.recover", job = seq, waited_ms = 0u64);
        let started = std::time::Instant::now();
        let outcome = host::write(&ours, &room_id, None, Write::Gone).await;
        let ms = started.elapsed().as_millis() as u64;
        match outcome {
            Ok(_) => {
                let clear_data = data.clone();
                let clear_id = room_id.clone();
                let res = run_tree
                    .blocking("host.lock", move || host::clear_lock_if(&clear_data, &clear_id))
                    .await;
                let _ = res; // dropped: lock cleared after crash recovery
                info!("host.recover", code = "ok");
                info!("job.done", kind = "host.recover", job = seq, code = "ok", ms = ms);
                jobs_done.add(1);
            }
            Err(End::Fatal("room.gone")) => {
                let clear_data = data.clone();
                let clear_id = room_id.clone();
                let res = run_tree
                    .blocking("host.lock", move || host::clear_lock_if(&clear_data, &clear_id))
                    .await;
                let _ = res; // dropped: room already gone on server
                info!("host.recover", code = "gone");
                info!("job.done", kind = "host.recover", job = seq, code = "ok", ms = ms);
                jobs_done.add(1);
            }
            Err(end) => {
                let c = code(end);
                warn!("host.recover", code = c);
                warn!("job.done", kind = "host.recover", job = seq, code = c, ms = ms);
                jobs_failed.add(1);
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_host_slot(
    tree: &Tree,
    next_seq: &Arc<AtomicU64>,
    jobs_done: &Counter,
    host_gen: u64,
    data: PathBuf,
    ours: Ours,
    room_id: String,
    key: Zeroizing<[u8; 32]>,
    live_flag: Arc<AtomicBool>,
    live_notify: Arc<Notify>,
    cancel: CancellationToken,
    frame: Reading<Frame>,
    voice: Voice,
    host_live: Arc<Mutex<Option<ActiveHost>>>,
    host_ops: Arc<AtomicUsize>,
    host_busy: Register<bool>,
    results: Tx<Msg>,
) {
    let seq = next_seq.fetch_add(1, Ordering::Relaxed);
    let jobs_done = jobs_done.clone();
    let slot_tree = tree.clone();
    tree.spawn("host.slot", async move {
        info!("job.start", kind = "host.slot", job = seq, waited_ms = 0u64);
        let started = std::time::Instant::now();
        host_slot_loop(
            slot_tree,
            host_gen,
            data,
            ours,
            room_id,
            key,
            live_flag,
            live_notify,
            cancel,
            frame,
            voice,
            host_live,
            host_ops,
            host_busy,
            results,
        )
        .await;
        let ms = started.elapsed().as_millis() as u64;
        info!("job.done", kind = "host.slot", job = seq, code = "ok", ms = ms);
        jobs_done.add(1);
    });
}

#[allow(clippy::too_many_arguments)]
async fn finish_host_fatal(
    tree: &Tree,
    host_gen: u64,
    data: PathBuf,
    room_id: String,
    c: &'static str,
    host_live: &Mutex<Option<ActiveHost>>,
    host_ops: &AtomicUsize,
    host_busy: &Register<bool>,
    results: &Tx<Msg>,
) {
    clear_active_if_gen(host_live, host_gen);
    clear_host_busy_if_idle(host_ops, host_live, host_busy);
    let res = tree.blocking("host.lock", move || host::clear_lock_if(&data, &room_id)).await;
    let _ = res; // dropped: best-effort lock cleanup after fatal room error
    let _ = results.send(Msg::HostGone { host_gen, code: c }).await; // dropped: the hub has ended
}

#[allow(clippy::too_many_arguments)]
async fn host_slot_loop(
    tree: Tree,
    host_gen: u64,
    data: PathBuf,
    ours: Ours,
    room_id: String,
    key: Zeroizing<[u8; 32]>,
    live_flag: Arc<AtomicBool>,
    live_notify: Arc<Notify>,
    cancel: CancellationToken,
    mut live: Reading<Frame>,
    voice: Voice,
    host_live: Arc<Mutex<Option<ActiveHost>>>,
    host_ops: Arc<AtomicUsize>,
    host_busy: Register<bool>,
    results: Tx<Msg>,
) {
    let mut said: Option<End> = None;

    while !live_flag.load(Ordering::Acquire) {
        tokio::select! {
            () = cancel.cancelled() => return,
            () = live_notify.notified() => break,
            () = tokio::time::sleep(Duration::from_millis(HOST_ARM_POLL_MS)) => {
                match host::write(&ours, &room_id, Some(&key), Write::Slot(None)).await {
                    Ok(viewers) => {
                        said = None;
                        let _ = results.send(Msg::HostViewers { host_gen, viewers }).await; // dropped: the hub has ended
                    }
                    Err(end @ End::Fatal(c)) => {
                        if said != Some(end) {
                            voice.say(c);
                        }
                        finish_host_fatal(
                            &tree, host_gen, data, room_id, c, &host_live, &host_ops, &host_busy,
                            &results,
                        )
                        .await;
                        return;
                    }
                    Err(end) => {
                        if said != Some(end) {
                            voice.say(code(end));
                            said = Some(end);
                        }
                    }
                }
            }
        }
    }

    let (_, mut current) = live.now();
    loop {
        if cancel.is_cancelled() {
            return;
        }
        let bytes =
            serde_json::to_vec(&current.columns).ok().filter(|_| !current.columns.is_empty());
        match host::write(&ours, &room_id, Some(&key), Write::Slot(bytes.as_deref())).await {
            Ok(viewers) => {
                said = None;
                let _ = results.send(Msg::HostViewers { host_gen, viewers }).await; // dropped: the hub has ended
            }
            Err(end @ End::Fatal(c)) => {
                if said != Some(end) {
                    voice.say(c);
                }
                finish_host_fatal(
                    &tree, host_gen, data, room_id, c, &host_live, &host_ops, &host_busy, &results,
                )
                .await;
                return;
            }
            Err(end) => {
                if said != Some(end) {
                    voice.say(code(end));
                    said = Some(end);
                }
            }
        }
        tokio::select! {
            () = cancel.cancelled() => return,
            () = tokio::time::sleep(Duration::from_millis(HOST_SLOT_MS)) => {}
        }
        tokio::select! {
            () = cancel.cancelled() => return,
            next = live.next() => {
                let Some((_, next_frame)) = next else { return };
                current = next_frame;
            }
            () = tokio::time::sleep(Duration::from_millis(HOST_KEEPALIVE_MS)) => {}
        }
    }
}

pub(super) struct TitleTask {
    pub id: String,
    pub manual: bool,
    pub shelf: Arc<Shelf>,
    pub keys: Arc<Chain>,
    pub http: reqwest::Client,
    pub openrouter: String,
    pub work_tree: Tree,
    pub desk: Desk<Job>,
    pub progress: Arc<ProgressBook>,
    pub said: Voice,
    pub next_seq: Arc<AtomicU64>,
    pub jobs_done: Counter,
    pub jobs_failed: Counter,
}

struct TitlePoolState {
    active: usize,
    titling: BTreeSet<String>,
    queue: VecDeque<(TitleTask, tokio::time::Instant)>,
}

/// Bounded worker pool for background AI title/tag generation (`title_bg`), keeping at most
/// `TITLE_AT_ONCE_JOBS` `job.titles` tasks spawned on `Tree`.
pub(super) struct TitlePool {
    limit: usize,
    state: Mutex<TitlePoolState>,
}

impl TitlePool {
    pub(super) fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit: limit.max(1),
            state: Mutex::new(TitlePoolState {
                active: 0,
                titling: BTreeSet::new(),
                queue: VecDeque::new(),
            }),
        })
    }

    pub(super) fn enqueue(self: &Arc<Self>, task: TitleTask) {
        let mut to_spawn = Vec::new();
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !state.titling.insert(task.id.clone()) {
                return;
            }
            task.progress.queue(ProgressLane::Title, &task.id);
            state.queue.push_back((task, tokio::time::Instant::now()));
            while state.active < self.limit {
                let Some(next) = state.queue.pop_front() else {
                    break;
                };
                if next.0.work_tree.is_cancelled() {
                    state.queue.clear();
                    state.titling.clear();
                    break;
                }
                state.active += 1;
                to_spawn.push(next);
            }
        }
        for (next, queued_at) in to_spawn {
            spawn_title_worker(self.clone(), next, queued_at);
        }
    }

    pub(super) fn cancel(&self, id: &str) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let before = state.queue.len();
        state.queue.retain(|(task, _)| task.id != id);
        if state.queue.len() < before {
            state.titling.remove(id);
            true
        } else {
            false
        }
    }

    pub(super) fn drain_auto(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut kept = VecDeque::with_capacity(state.queue.len());
        while let Some((task, queued_at)) = state.queue.pop_front() {
            if task.manual {
                kept.push_back((task, queued_at));
            } else {
                state.titling.remove(&task.id);
                task.progress.remove(ProgressLane::Title, &task.id);
            }
        }
        state.queue = kept;
    }

    fn release_and_pump(self: &Arc<Self>, finished_id: &str) {
        let mut to_spawn = Vec::new();
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.titling.remove(finished_id);
            state.active = state.active.saturating_sub(1);
            while state.active < self.limit {
                let Some(next) = state.queue.pop_front() else {
                    break;
                };
                if next.0.work_tree.is_cancelled() {
                    state.queue.clear();
                    state.titling.clear();
                    break;
                }
                state.active += 1;
                to_spawn.push(next);
            }
        }
        for (next, queued_at) in to_spawn {
            spawn_title_worker(self.clone(), next, queued_at);
        }
    }
}

struct TitlingGuard {
    pool: Arc<TitlePool>,
    id: String,
    progress: Arc<ProgressBook>,
}

impl Drop for TitlingGuard {
    fn drop(&mut self) {
        self.progress.remove(ProgressLane::Title, &self.id);
        self.pool.release_and_pump(&self.id);
    }
}

fn spawn_title_worker(pool: Arc<TitlePool>, task: TitleTask, queued_at: tokio::time::Instant) {
    let work_tree = task.work_tree.clone();
    work_tree.spawn("job.titles", async move {
        let _guard = TitlingGuard {
            pool: pool.clone(),
            id: task.id.clone(),
            progress: task.progress.clone(),
        };
        let waited_ms = queued_at.elapsed().as_millis() as u64;
        let read_shelf = task.shelf.clone();
        let read_id = task.id.clone();
        let loaded = task
            .work_tree
            .blocking("titles.read", move || {
                let rec = read_shelf.read(&read_id).map_err(|_| "shelf")?;
                let topics = topic::list(&read_shelf).unwrap_or_default();
                Ok::<_, &'static str>((rec, topics))
            })
            .await;
        let (rec, all_topics) = match loaded {
            Ok(Ok((Some(rec), topics))) => (rec, topics),
            Ok(Ok((None, _))) => {
                info!(
                    "titles.done",
                    rec = Id(&task.id),
                    code = "gone",
                    applied = false,
                    tags = 0usize,
                    ms = 0u64
                );
                return;
            }
            _ => return,
        };

        let has_lines = rec.lines.iter().any(|(_, s)| !s.line.text.trim().is_empty());
        let has_key = task.keys.from(Service::OpenRouter) != From::Nowhere;
        let title_empty = rec.about.title.trim().is_empty();
        let tags_empty = rec.about.tags.is_empty();
        match titles::title_plan(
            has_lines,
            has_key,
            rec.about.title_by,
            title_empty,
            tags_empty,
            task.manual,
        ) {
            TitleAction::Skip(why) => {
                info!(
                    "titles.done",
                    rec = Id(&task.id),
                    code = "skipped",
                    applied = false,
                    tags = 0usize,
                    ms = 0u64
                );
                if task.manual {
                    task.said.say(why);
                }
                return;
            }
            TitleAction::Generate { .. } => {}
        }

        let seq = task.next_seq.fetch_add(1, Ordering::Relaxed);
        info!("job.start", kind = "titles", job = seq, waited_ms = waited_ms);
        task.progress.set(
            ProgressLane::Title,
            Writing { id: task.id.clone(), step: "titling".into(), done: 0, of: 1 },
        );

        let line_refs: Vec<&Line> = rec.lines.iter().map(|(_, s)| &s.line).collect();
        let excerpt = titles::sample_transcript(&line_refs);
        let max_t_ms = line_refs.iter().map(|l| l.t1).max().unwrap_or(rec.about.length_ms);
        let first_line =
            line_refs.iter().map(|l| l.text.trim()).find(|t| !t.is_empty()).map(str::to_owned);
        let file_or_event: Option<(TitleBy, String)> =
            if matches!(rec.about.title_by, TitleBy::File | TitleBy::Event)
                && !rec.about.title.trim().is_empty()
            {
                Some((rec.about.title_by, rec.about.title.clone()))
            } else {
                rec.about
                    .title_candidates
                    .iter()
                    .find(|c| {
                        matches!(c.by, TitleBy::Event | TitleBy::File) && !c.text.trim().is_empty()
                    })
                    .map(|c| (c.by, c.text.clone()))
            };

        let ctx = topic::assemble_context(&all_topics, &rec.about.topics, "");
        let topic_hint = ctx
            .general
            .iter()
            .filter(|(k, _)| k == "domain")
            .map(|(_, v)| v.as_str())
            .collect::<Vec<_>>()
            .join(", ");

        let input = TitleInput { spoken: rec.about.spoken.clone(), topic_hint, excerpt, max_t_ms };
        let started = std::time::Instant::now();
        let generated = titles::generate(&task.http, &task.openrouter, &*task.keys, &input).await;
        let ms = started.elapsed().as_millis() as u64;

        match generated {
            Ok(meta) => {
                let fe_ref = file_or_event.as_ref().map(|(by, text)| (*by, text.as_str()));
                let candidates =
                    titles::build_candidates(&meta.titles, first_line.as_deref(), fe_ref);
                let (done_tx, done_rx) = oneshot::channel();
                let apply_job = Job::ApplyTitles {
                    id: task.id.clone(),
                    shelf_by: task.shelf.by().to_owned(),
                    titles: meta.titles,
                    tags: meta.tags,
                    candidates,
                    elapsed_ms: ms,
                    done: done_tx,
                };
                if task.desk.send(apply_job).await.is_ok() {
                    let _ = done_rx.await; // dropped: desk ended on shutdown
                }
                info!("job.done", kind = "titles", job = seq, code = "ok", ms = ms);
                task.jobs_done.add(1);
            }
            Err(end) => {
                let c = code(end);
                warn!(
                    "titles.done",
                    rec = Id(&task.id),
                    code = c,
                    applied = false,
                    tags = 0usize,
                    ms = ms
                );
                warn!("job.done", kind = "titles", job = seq, code = c, ms = ms);
                task.jobs_failed.add(1);
                if matches!(
                    end,
                    End::Retry("busy")
                        | End::Fatal(
                            "keys.quota" | "keys.quota.daily" | "keys.none" | "keys.refused"
                        )
                ) {
                    pool.drain_auto();
                }
                if task.manual {
                    task.said.say(c);
                }
            }
        }
    });
}

pub(super) struct WriteCtx {
    pub id: String,
    pub epoch: u64,
    pub shelf: Arc<Shelf>,
    pub keys: Arc<Chain>,
    pub config: Arc<Config>,
    pub results: Tx<Msg>,
    pub progress: Arc<ProgressBook>,
    pub views: Arc<ViewEngine>,
    pub index_sync: IndexSync,
    pub said: Voice,
    pub work_tree: Tree,
    pub root: Tree,
    pub refine_bg: Arc<RefineGate>,
    pub cancel: CancellationToken,
    pub refine_cancels: Arc<Mutex<BTreeMap<String, (u64, CancellationToken)>>>,
    pub http: reqwest::Client,
    pub desk: Desk<Job>,
    pub title_bg: Arc<TitlePool>,
    pub next_seq: Arc<AtomicU64>,
    pub jobs_done: Counter,
    pub jobs_failed: Counter,
    pub manual: bool,
    pub from_state: RefineStatus,
    pub live_active: Arc<AtomicBool>,
}

struct RefineGuard {
    id: String,
    epoch: u64,
    cancels: Arc<Mutex<BTreeMap<String, (u64, CancellationToken)>>>,
    progress: Arc<ProgressBook>,
    views: Arc<ViewEngine>,
}

impl Drop for RefineGuard {
    fn drop(&mut self) {
        {
            let mut guard = self.cancels.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.get(&self.id).is_some_and(|(e, _)| *e == self.epoch) {
                guard.remove(&self.id);
            }
        }
        self.progress.remove(ProgressLane::Refine, &self.id);
        self.views.set_active_refine(self.id.clone(), None);
    }
}

impl WriteCtx {
    fn clear_cancel_slot(&self) {
        let mut guard = self.refine_cancels.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.get(&self.id).is_some_and(|(e, _)| *e == self.epoch) {
            guard.remove(&self.id);
        }
    }

    fn spawn_auto_titles(&self) {
        if self.keys.from(Service::OpenRouter) == From::Nowhere {
            return;
        }
        self.title_bg.enqueue(TitleTask {
            id: self.id.clone(),
            manual: false,
            shelf: self.shelf.clone(),
            keys: self.keys.clone(),
            http: self.http.clone(),
            openrouter: self.config.openrouter.clone(),
            work_tree: self.work_tree.clone(),
            desk: self.desk.clone(),
            progress: self.progress.clone(),
            said: self.said.clone(),
            next_seq: self.next_seq.clone(),
            jobs_done: self.jobs_done.clone(),
            jobs_failed: self.jobs_failed.clone(),
        });
    }

    fn tape(&self) -> PathBuf {
        self.config.tapes().join(&self.id)
    }

    async fn seal_and_decide(
        &mut self,
        recovered: Result<u32, &'static str>,
        on_write_task: bool,
    ) -> Option<write::Owed> {
        let recovered_ok = recovered.is_ok();
        if !on_write_task {
            let used_s = match recovered {
                Ok(0) => 0,
                _ => self.keys.live_sent_seconds(),
            };
            self.keys.settle_live(used_s).await;
            self.refine_bg.notify_settled();
        }
        if recovered == Ok(0) {
            let tape_dir = self.tape();
            let destroyed =
                self.work_tree.blocking("tape.destroy", move || tape::destroy(&tape_dir)).await;
            if matches!(destroyed, Ok(Err(_))) {
                self.said.say("tape.destroy");
            }
        }
        let (audio, mut has_draft_lines, mut has_incomplete_draft) = if matches!(recovered, Ok(ms) if ms > 0)
        {
            let tape_dir = self.tape();
            let audio = self
                .work_tree
                .blocking("tape.kept", move || tape::kept(&tape_dir))
                .await
                .unwrap_or(false);
            let initial_shelf = self.shelf.clone();
            let initial_id = self.id.clone();
            let (draft_lines, incomplete_draft) = self
                .work_tree
                .blocking("takes.draft", move || takes::draft_coverage(&initial_shelf, &initial_id))
                .await
                .unwrap_or((false, false));
            (audio, draft_lines, incomplete_draft)
        } else {
            (false, false, false)
        };
        let initial_by = self.shelf.by().to_owned();
        let outcome =
            self.index_sync.recording_sealed(self.id.clone(), self.shelf.clone(), recovered).await;
        let (take, moved, target) = match outcome {
            RecordingSealOutcome::Ready { take, moved, target } => (take, moved, target),
            RecordingSealOutcome::Failed(c) => {
                if recovered_ok {
                    self.jobs_failed.add(1);
                    self.said.say(c);
                }
                return None;
            }
            RecordingSealOutcome::Empty | RecordingSealOutcome::Gone => return None,
        };
        if let Some(target) = target {
            let switched_shelf = target.shelf.by() != initial_by;
            self.shelf = target.shelf;
            self.keys = target.keys;
            if switched_shelf {
                let adopted_shelf = self.shelf.clone();
                let adopted_id = self.id.clone();
                (has_draft_lines, has_incomplete_draft) = self
                    .work_tree
                    .blocking("takes.draft", move || {
                        takes::draft_coverage(&adopted_shelf, &adopted_id)
                    })
                    .await
                    .unwrap_or((has_draft_lines, has_incomplete_draft));
            }
        }
        if self.cancel.is_cancelled() {
            return None;
        }
        let soniox_from = self.keys.from(Service::Soniox);
        Some(write::owed_for(
            take == 0,
            audio,
            moved,
            soniox_from,
            self.keys.is_zu_svc(),
            has_draft_lines,
            has_incomplete_draft,
        ))
    }

    pub(super) async fn finish_recovered(
        mut self,
        permit: RefinePermit,
        queued_at: tokio::time::Instant,
    ) -> (bool, Option<Filing>) {
        if self.cancel.is_cancelled() {
            self.clear_cancel_slot();
            self.progress.remove(ProgressLane::Refine, &self.id);
            return (false, None);
        }
        let started = std::time::Instant::now();
        let recovered = recording::recover_tape(&self.root, self.tape(), &self.id).await;
        if let Err(c) = recovered {
            let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
            let ms = started.elapsed().as_millis() as u64;
            let waited_ms = queued_at.elapsed().as_millis() as u64;
            info!("job.start", kind = "write", job = seq, waited_ms = waited_ms);
            warn!("job.done", kind = "write", job = seq, code = c, ms = ms);
            self.jobs_failed.add(1);
            self.said.say(c);
        }
        match self.seal_and_decide(recovered, true).await {
            Some(write::Owed::Yes) => self.write_job(permit, queued_at).await,
            Some(write::Owed::Waits(why)) => {
                info!("write.skipped", n = 1usize, why = why);
                self.spawn_auto_titles();
                self.clear_cancel_slot();
                self.progress.remove(ProgressLane::Refine, &self.id);
                (false, None)
            }
            Some(write::Owed::No) => {
                self.spawn_auto_titles();
                self.clear_cancel_slot();
                self.progress.remove(ProgressLane::Refine, &self.id);
                (true, None)
            }
            None => {
                self.clear_cancel_slot();
                self.progress.remove(ProgressLane::Refine, &self.id);
                (false, None)
            }
        }
    }

    pub(super) async fn after_seal(mut self, recovered: Result<u32, &'static str>) {
        if self.cancel.is_cancelled() {
            let used_s = self.keys.live_sent_seconds();
            self.keys.settle_live(used_s).await;
            self.refine_bg.notify_settled();
            self.clear_cancel_slot();
            let sent = self
                .results
                .send(Msg::Wrote {
                    id: self.id.clone(),
                    epoch: self.epoch,
                    ok: false,
                    refile: None,
                })
                .await;
            let _ = sent; // dropped: the hub has ended
            return;
        }
        let ok = match self.seal_and_decide(recovered, false).await {
            Some(write::Owed::Yes) => {
                self.progress.queue(ProgressLane::Refine, &self.id);
                let gate = self.refine_bg.clone();
                gate.enqueue(RefineJob {
                    ctx: self,
                    mode: RefineMode::Write,
                    queued_at: tokio::time::Instant::now(),
                });
                return;
            }
            Some(write::Owed::Waits(why)) => {
                info!("write.skipped", n = 1usize, why = why);
                self.spawn_auto_titles();
                false
            }
            Some(write::Owed::No) => {
                self.spawn_auto_titles();
                true
            }
            None => false,
        };
        self.clear_cancel_slot();
        let sent = self
            .results
            .send(Msg::Wrote { id: self.id.clone(), epoch: self.epoch, ok, refile: None })
            .await;
        let _ = sent; // dropped: the hub has ended
    }

    async fn prepare_refile(&self) -> Option<Filing> {
        let shelf = self.shelf.clone();
        let id = self.id.clone();
        let prior =
            self.work_tree
                .blocking("filing.check", move || {
                    shelf.kept::<Filing>(FILING).ok().and_then(|rows| {
                        rows.into_iter().rev().find(|(k, _)| k == &id).map(|(_, f)| f)
                    })
                })
                .await
                .ok()??;
        if prior.state != "city.filed" {
            return None;
        }
        let updated = Filing {
            state: String::new(),
            audio: prior.audio && tape::kept(&self.tape()),
            ..prior
        };
        let reset = self
            .index_sync
            .filing_updated(self.id.clone(), self.shelf.clone(), updated.clone())
            .await;
        let _ = reset; // dropped: best-effort filing reset before auto-refile
        Some(updated)
    }

    pub(super) async fn write_job(
        &self,
        initial_permit: RefinePermit,
        queued_at: tokio::time::Instant,
    ) -> (bool, Option<Filing>) {
        let _guard = RefineGuard {
            id: self.id.clone(),
            epoch: self.epoch,
            cancels: self.refine_cancels.clone(),
            progress: self.progress.clone(),
            views: self.views.clone(),
        };
        if self.cancel.is_cancelled() {
            return (false, None);
        }
        sync_refine_limit(&self.refine_bg, &self.keys);
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let mut initial_slot = Some((initial_permit, queued_at));
        let state: Mutex<RefineStatus> = Mutex::new(self.from_state.clone());
        let state_ref = &state;
        let entered = AtomicBool::new(false);
        let entered_ref = &entered;
        let last_progress: Mutex<(String, u32, u32)> = Mutex::new(("closing".into(), 0, 0));
        let last_progress_ref = &last_progress;
        self.progress.queue(ProgressLane::Refine, &self.id);
        let mut retry_n: u32 = 0;
        let written = loop {
            let (permit, waited_ms) = match initial_slot.take() {
                Some((permit, at)) => (permit, at.elapsed().as_millis() as u64),
                None => {
                    let wait_at = tokio::time::Instant::now();
                    let Some(permit) = self.refine_bg.acquire_retry(&self.cancel).await else {
                        break Err(End::Done);
                    };
                    (permit, wait_at.elapsed().as_millis() as u64)
                }
            };
            info!("job.start", kind = "write", job = seq, waited_ms = waited_ms);
            let started = std::time::Instant::now();
            let before_mark = write::checkpoint_watermark(&self.tape());
            let outcome = async {
                if self.cancel.is_cancelled() {
                    return Err(End::Done);
                }
                let about = match self.shelf.about(&self.id) {
                    Ok(Some(read))
                        if (self.manual || read.about.take == 0) && tape::kept(&self.tape()) =>
                    {
                        read.about
                    }
                    _ => return Ok(()),
                };
                if !self.manual {
                    let read_shelf = self.shelf.clone();
                    let read_id = self.id.clone();
                    let (has_draft_lines, _) = self
                        .work_tree
                        .blocking("takes.draft", move || {
                            takes::draft_coverage(&read_shelf, &read_id)
                        })
                        .await
                        .unwrap_or((false, false));
                    if has_draft_lines {
                        self.spawn_auto_titles();
                        return Ok(());
                    }
                }
                if self.cancel.is_cancelled() {
                    return Err(End::Done);
                }
                self.keys.flush_pending_settle().await;
                if !self.live_active.load(Ordering::Relaxed) {
                    self.keys.retire_idle_warm().await;
                }
                if !entered_ref.swap(true, Ordering::AcqRel) {
                    let mut cur = state_ref.lock().unwrap_or_else(PoisonError::into_inner);
                    let from = cur.code();
                    let next = refine_step(&cur, RefineEvent::Start, now());
                    info!(
                        "refine.state",
                        rec = Id(&self.id),
                        from = from,
                        to = next.code(),
                        why = "",
                        take = about.take
                    );
                    *cur = next;
                    let init = writing(&self.id, "closing");
                    self.progress.set(ProgressLane::Refine, init);
                    self.views.set_active_refine(self.id.clone(), Some(("closing".into(), 0, 0)));
                } else {
                    let (prev_step, prev_done, prev_of) =
                        last_progress_ref.lock().unwrap_or_else(PoisonError::into_inner).clone();
                    let resumed =
                        Writing { done: prev_done, of: prev_of, ..writing(&self.id, &prev_step) };
                    self.progress.set(ProgressLane::Refine, resumed);
                    self.views
                        .set_active_refine(self.id.clone(), Some((prev_step, prev_done, prev_of)));
                }
                let all_topics = topic::list(&self.shelf).unwrap_or_default();
                let ctx = topic::assemble_context(&all_topics, &about.topics, &about.title);
                info!(
                    "topic.context",
                    rec = Id(&self.id),
                    where = "refine",
                    topics = ctx.topic_count,
                    terms = ctx.terms.len(),
                    pairs = ctx.translation_pairs.len(),
                    text_chars = ctx.text.chars().count(),
                );
                let key = keys::derive("tape", &self.id)?;
                let (soniox, openrouter) =
                    (self.config.soniox.clone(), self.config.openrouter.clone());
                let terms: Vec<_> = ctx.terms.into_iter().map(|t| (t.said, t.written)).collect();
                let translation_pairs: Vec<_> =
                    ctx.translation_pairs.into_iter().map(|p| (p.source, p.target)).collect();
                let plan = write::Plan {
                    id: self.id.clone(),
                    spoken: about.spoken,
                    into: about.shown,
                    terms,
                    topic: about.title,
                    general: ctx.general,
                    background: ctx.text,
                    translation_pairs,
                    model: WHOLE.into(),
                    soniox,
                    openrouter,
                    segment_max_ms: None,
                };
                let progress = |step: &str, done: usize, of: usize| {
                    let (done, of) = (done as u32, of as u32);
                    *last_progress_ref.lock().unwrap_or_else(PoisonError::into_inner) =
                        (step.to_owned(), done, of);
                    let w = Writing { done, of, ..writing(&self.id, step) };
                    self.progress.set(ProgressLane::Refine, w.clone());
                    self.views.set_active_refine(self.id.clone(), Some((w.step, done, of)));
                };
                let commit = |staged: write::CommitTake| {
                    let index_sync = self.index_sync.clone();
                    let id = self.id.clone();
                    let shelf = self.shelf.clone();
                    async move { index_sync.commit_take(id, shelf, staged).await }
                };
                let tape = (self.tape(), key);
                let write_end = write::write_with_commit(
                    &self.http,
                    MAX_TRANSCRIBE_WAIT_MS,
                    &self.work_tree,
                    &self.shelf,
                    (&tape.0, &tape.1),
                    &plan,
                    &*self.keys,
                    Some(&self.live_active),
                    Some(&self.cancel),
                    now,
                    progress,
                    commit,
                )
                .await;
                if self.cancel.is_cancelled() {
                    return Err(End::Done);
                }
                match write_end {
                    End::Done => Ok(()),
                    End::Retry(c) => Err(End::Retry(c)),
                    end => Err(end),
                }
            }
            .await;
            let ms = started.elapsed().as_millis() as u64;
            match &outcome {
                Ok(()) => {
                    info!("job.done", kind = "write", job = seq, code = "ok", ms = ms);
                    self.jobs_done.add(1);
                }
                Err(End::Done) if self.cancel.is_cancelled() => {
                    info!("job.done", kind = "write", job = seq, code = "cancelled", ms = ms);
                }
                Err(end) => {
                    let c = code(*end);
                    warn!("job.done", kind = "write", job = seq, code = c, ms = ms);
                    self.jobs_failed.add(1);
                }
            }
            drop(permit);
            match outcome {
                Err(End::Retry(why)) => {
                    if self.cancel.is_cancelled() {
                        break Err(End::Done);
                    }
                    let after_mark = write::checkpoint_watermark(&self.tape());
                    let made_progress = after_mark > before_mark;
                    if made_progress {
                        retry_n = 0;
                    }
                    retry_n = retry_n.saturating_add(1);
                    let quiet_progress_retry = made_progress && why != "quota.held";
                    let wait_ms = if quiet_progress_retry {
                        self.keys
                            .all_busy_remaining_ms()
                            .saturating_add(PROGRESS_RETRY_MARGIN_MS)
                            .max(PROGRESS_RETRY_MS)
                    } else {
                        again_wait_ms(retry_n)
                    };
                    if !quiet_progress_retry {
                        let (_, prev_done, prev_of) = last_progress_ref
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .clone();
                        let w = Writing { done: prev_done, of: prev_of, ..writing(&self.id, why) };
                        self.progress.set(ProgressLane::Refine, w);
                        self.views.set_active_refine(
                            self.id.clone(),
                            Some((why.into(), prev_done, prev_of)),
                        );
                    }
                    warn!("job.again", kind = "write", why = why, wait_ms = wait_ms, n = retry_n);
                    if why == "quota.held" {
                        tokio::select! {
                            biased;
                            () = self.cancel.cancelled() => break Err(End::Done),
                            () = self.refine_bg.wait_settled() => {}
                            () = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
                        }
                    } else {
                        tokio::select! {
                            biased;
                            () = self.cancel.cancelled() => break Err(End::Done),
                            () = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
                        }
                    }
                }
                done => break done,
            }
        };
        if self.cancel.is_cancelled() {
            write::cleanup_cancelled(&self.http, &self.tape(), &self.config.soniox, &*self.keys)
                .await;
            return (false, None);
        }
        match written {
            Ok(()) if entered.load(Ordering::Acquire) => {
                let new_take =
                    self.shelf.about(&self.id).ok().flatten().map(|r| r.about.take).unwrap_or(0);
                {
                    let mut cur = state.lock().unwrap_or_else(PoisonError::into_inner);
                    let from = cur.code();
                    let next = refine_step(&cur, RefineEvent::Succeeded { take: new_take }, now());
                    info!(
                        "refine.state",
                        rec = Id(&self.id),
                        from = from,
                        to = next.code(),
                        why = "",
                        take = new_take
                    );
                    *cur = next;
                }
                self.spawn_auto_titles();
                let refile = if self.manual { self.prepare_refile().await } else { None };
                (true, refile)
            }
            Ok(()) => (true, None),
            Err(end) => {
                let raw = code(end);
                let failed_at = now();
                let mapped = if matches!(end, End::Fatal(_)) {
                    let mapped = write::refine_error_code(raw, self.keys.from(Service::Soniox));
                    let _ = write::record_failure(&self.tape(), mapped, failed_at); // dropped: best-effort failure persistence beside audio
                    mapped
                } else {
                    raw
                };
                if entered.load(Ordering::Acquire) {
                    let mut cur = state.lock().unwrap_or_else(PoisonError::into_inner);
                    let from = cur.code();
                    let next = refine_step(&cur, RefineEvent::Failed { code: mapped }, failed_at);
                    warn!(
                        "refine.state",
                        rec = Id(&self.id),
                        from = from,
                        to = next.code(),
                        why = mapped,
                        take = 0u32
                    );
                    *cur = next;
                }
                if matches!(end, End::Fatal(_)) {
                    self.index_sync
                        .refine_failed(
                            self.id.clone(),
                            self.shelf.by().to_owned(),
                            RefineFailure { code: mapped.into(), at: failed_at },
                        )
                        .await;
                    self.spawn_auto_titles();
                }
                self.said.say(mapped);
                (false, None)
            }
        }
    }
}
