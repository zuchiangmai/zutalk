//! Off-hub work: the sequential `desk` queue for local data/settings/key-store IO, plus dedicated
//! supervised tasks on the `work` subtree with isolated concurrency gates (`import_bg`, `refine_bg`,
//! `file_bg`, `title_bg`, and `local_bg`) (`P1.md` §3.6–§3.8, `P1-19`, `P1-20`, `PARALLEL.md`).

mod cloud;
mod desk;

/// End the optional local meter after thirty seconds even if the window disappears.
const MIC_CHECK_MS: u64 = 30_000;
mod local;
mod titling;
use self::titling::{TitlePool, TitleTask};

pub use self::cloud::refine_limit_for;
use self::cloud::{
    RefineGate, RefineJob, RefineMode, WriteCtx, spawn_claim_net, spawn_create_net,
    spawn_host_recover, spawn_host_slot, spawn_profile_net, spawn_quota_net, sync_refine_limit,
};
use self::desk::{DeskEnv, DeskOut, ImportOpenItem, Job, run_desk_job};
use self::local::{ProgressBook, ProgressLane, spawn_adopt, spawn_export_write, writing};
use crate::ai::write::{self, CommitTake};
use crate::app::core::{Config, Voice};
use crate::app::hub::Msg;
use crate::app::proto::{
    Change, From, Level as SoundLevel, LocalShelf, NoteOp, Progress, Quality, Quota, Setup, Sound,
    Writing,
};
use crate::app::recording;
use crate::capture::audio;
use crate::capture::clock::wall_ms;
use crate::capture::tape::{self, BLOCK_MS};
use crate::id::identity::{self, PendingSignIn};
use crate::id::keys::{self, Chain, Ours, SIGN_IN_WAIT_MS, Secret, Service, SignIn, Who};
use crate::knowledge::topic::{self, Topic};
use crate::live::frame::Frame;
use crate::out::city::{self, CitySpace, FileControl, FileGate, Filer, Filing};
use crate::out::host::{self, Write};
use crate::out::venue::{VENUE_SPOOL_DIR, VenueCmd, VenueConfigure, VenueHandle, VenuePorts};
use crate::record::migrate;
use crate::record::shelf::{About, Shelf, TitleBy};
use crate::record::takes::{RefineFailure, RefineStatus};
use crate::rt::queue::{self, Full, Tx};
use crate::rt::signal::{Reading, Register};
use crate::rt::stats::Counter;
use crate::rt::supervise::{End, Tree};
use crate::rt::water::Water;
use crate::view::query::{ViewEngine, ViewKind};
use serde::Serialize;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::{Notify, Semaphore, oneshot, watch};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;
use zutalk_log::{Id, info, warn};

/// Jobs buffered for the desk worker: a burst of clicks or edits is dozens of jobs; full means
/// disk is stuck and the person must be told (`P1.md` §3.7).
pub const DESK_QUEUE_JOBS: usize = 64;
/// Concurrent background file-decode workers (`import_bg`) capped below `TREE_MOST_TASKS`.
pub const IMPORT_AT_ONCE_JOBS: usize = 2;
/// Concurrent city archive upload workers (`file_bg`), ordered through single-writer `desk`.
pub const FILE_AT_ONCE_JOBS: usize = 4;
/// Local disk background jobs (0.8 migration, deferred local-shelf adoption) run one at a time
/// independently of cloud/import pools (`K1`).
pub const LOCAL_AT_ONCE_JOBS: usize = 1;
/// Concurrent Soniox async refinements allowed when using the user's own API key (`refine_bg`).
pub const REFINE_OWN_JOBS: usize = 8;
/// Default concurrent Soniox async refinements allowed under city-granted quota when the server
/// does not specify `maxAsyncPerUser`.
pub const REFINE_CITY_DEFAULT_JOBS: usize = 5;
/// Hard upper clamp on dynamic `refine_bg` concurrency regardless of server quota values.
pub const REFINE_MAX_JOBS: usize = 16;
/// Decode progress cadence in 100 ms blocks so long imports update UI without signal floods.
const IMPORT_PROGRESS_BLOCKS: u64 = 10;
/// Diagnose bundles retained under `<data>/diagnose/`: each copies at most 2 log files (16 MB),
/// so 3 bundles stay under 50 MB (`P1-22-diagnose.md`).
pub const DIAGNOSE_KEPT_DIRS: usize = 3;
/// Most recent rotated `*.jsonl` log files copied into one diagnose bundle (`P1.md` §3.13.6).
pub const DIAGNOSE_LOG_FILES: usize = 2;
/// Largest diagnostics ZIP accepted by `/v1/feedback` (matches server `BUNDLE_MAX_BYTES`).
pub const FEEDBACK_BUNDLE_MAX_BYTES: usize = 8 * 1024 * 1024;
/// HTTP timeout for uploading one piece of user feedback and its optional diagnostics ZIP.
const FEEDBACK_TIMEOUT_MS: u64 = 30_000;
/// Length of a feedback receipt returned by the server.
const FEEDBACK_RECEIPT_CHARS: usize = 8;

/// Safe summary written to `about.json` inside a diagnose bundle (`P1.md` §3.13.6).
/// Constructed field by field from numbers, booleans, and static or plain-checked codes — never
/// serialized from `State` or copied from `settings.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Facts {
    pub version: &'static str,
    pub os: &'static str,
    pub arch: &'static str,
    pub level: &'static str,
    pub up_ms: u64,
    pub who: &'static str,
    pub spoken: Vec<String>,
    pub shown: Vec<String>,
    pub sound: &'static str,
    pub captions: bool,
    pub keys: BTreeMap<&'static str, From>,
}

/// One unit of sequential disk work run by a [`Desk`].
pub trait DeskJob: Send + 'static {
    fn kind(&self) -> &'static str;
}

struct Queued<J> {
    seq: u64,
    queued_at: tokio::time::Instant,
    job: J,
}

/// Sequential blocking worker over a bounded `desk` queue (`Full::Reject`), emitting `job.start`
/// and `job.done` with queue wait and run durations and catching panics as `code = "panic"`.
pub struct Desk<J> {
    tx: Tx<Queued<J>>,
    next_seq: Arc<AtomicU64>,
}

impl<J> Clone for Desk<J> {
    fn clone(&self) -> Self {
        Self { tx: self.tx.clone(), next_seq: self.next_seq.clone() }
    }
}

impl<J: DeskJob> Desk<J> {
    /// Starts the `desk` task on `tree`, running each queued job sequentially in
    /// `tree.blocking("desk.job", ...)` and forwarding each outcome to `deliver`.
    pub fn start<R, F, Fut>(
        tree: &Tree,
        next_seq: Arc<AtomicU64>,
        run: impl Fn(J) -> Result<R, &'static str> + Send + Sync + 'static,
        mut deliver: F,
    ) -> Self
    where
        R: Send + 'static,
        F: FnMut(&'static str, Result<R, &'static str>) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send,
    {
        let stats = tree.stats();
        let (tx, mut rx) =
            queue::bounded::<Queued<J>>(stats, "desk", DESK_QUEUE_JOBS, Full::Reject);
        let jobs_done = stats.counter("jobs.done");
        let jobs_failed = stats.counter("jobs.failed");
        let wait_ms_spread = stats.spread("desk.wait_ms");
        let job_ms_spread = stats.spread("desk.job_ms");
        let run = Arc::new(run);
        let worker_tree = tree.clone();
        tree.spawn("desk", async move {
            while let Some(Queued { seq, queued_at, job }) = rx.recv().await {
                let kind = job.kind();
                let waited_ms = queued_at.elapsed().as_millis() as u64;
                wait_ms_spread.note(waited_ms);
                info!("job.start", kind = kind, job = seq, waited_ms = waited_ms);
                let started = std::time::Instant::now();
                let run = run.clone();
                let outcome = worker_tree.blocking("desk.job", move || run(job)).await;
                let ms = started.elapsed().as_millis() as u64;
                job_ms_spread.note(ms);
                let result = match outcome {
                    Ok(Ok(val)) => {
                        info!("job.done", kind = kind, job = seq, code = "ok", ms = ms);
                        jobs_done.add(1);
                        Ok(val)
                    }
                    Ok(Err(code)) => {
                        warn!("job.done", kind = kind, job = seq, code = code, ms = ms);
                        jobs_failed.add(1);
                        Err(code)
                    }
                    Err(_) => {
                        if worker_tree.is_cancelled() {
                            break;
                        }
                        warn!("job.done", kind = kind, job = seq, code = "panic", ms = ms);
                        jobs_failed.add(1);
                        Err("panic")
                    }
                };
                deliver(kind, result).await;
            }
        });
        Self { tx, next_seq }
    }

    /// Offers a job without waiting. Returns `"busy"` when `desk` is full or closed.
    pub fn offer(&self, job: J) -> Result<u64, &'static str> {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let queued = Queued { seq, queued_at: tokio::time::Instant::now(), job };
        self.tx.offer(queued).map(|()| seq).map_err(|_| "busy")
    }

    /// Waits for room on `desk` (used by internal background tasks committing a shelf record).
    pub async fn send(&self, job: J) -> Result<u64, &'static str> {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let queued = Queued { seq, queued_at: tokio::time::Instant::now(), job };
        self.tx.with(Full::Wait).send(queued).await.map(|()| seq).map_err(|_| "busy")
    }
}

/// Lightweight snapshot of bounded small-state fields (`keys`, `left`, `quota`) read on `desk`.
pub(crate) struct Refreshed {
    pub rev: u64,
    pub keys: Vec<(String, From)>,
    pub left: Option<u64>,
    pub quota: Option<Quota>,
}

/// Unsealed recordings and cleanup work found on the local shelf.
pub(crate) struct Survey {
    pub unsealed: Vec<String>,
    pub sweep: bool,
}

/// Complete result of switching the signing identity on `desk` (carries no keys).
pub(crate) struct SignedOut {
    pub epoch: Arc<()>,
    pub me: Option<String>,
    pub shelf_by: Option<String>,
    pub handle: Option<String>,
    pub rotation_unsaved: bool,
    pub local_shelf: LocalShelf,
    pub refreshed: Refreshed,
    pub survey: Survey,
    pub say: Vec<&'static str>,
}

/// Complete result of booting the core on `desk` (carries no keys or device names).
pub(crate) struct BootOut {
    pub first_run: bool,
    pub setup: Setup,
    pub signed: SignedOut,
    pub diagnostics: crate::app::diagnostics::Diagnostics,
}

/// Result of updating an own service key on `desk`.
pub(crate) struct OwnKeyOut {
    pub restart_captions: bool,
    pub keys: Vec<(String, From)>,
    pub left: Option<u64>,
    pub survey: Option<Survey>,
}

pub(super) struct Identity {
    pub who: Who,
    pub shelf: Option<Arc<Shelf>>,
    pub ours: Option<Ours>,
    pub keys: Arc<Chain>,
}

impl Identity {
    fn starting() -> Self {
        Self {
            who: Who::Nobody("starting"),
            shelf: None,
            ours: None,
            keys: Arc::new(Chain::new(None)),
        }
    }

    pub(super) fn shelf(&self) -> Result<Arc<Shelf>, &'static str> {
        match &self.shelf {
            Some(shelf) => Ok(shelf.clone()),
            None => Err(self.who.me().err().unwrap_or("keys.store")),
        }
    }
}

#[derive(Clone)]
pub(super) struct Snapshot {
    pub shelf: Result<Arc<Shelf>, &'static str>,
    pub ours: Option<Ours>,
    pub keys: Arc<Chain>,
}

/// Active shelf and title service after a recording changes ownership.
pub(crate) struct SealTarget {
    pub shelf: Arc<Shelf>,
    pub keys: Arc<Chain>,
}

pub(super) enum ImportSealOutcome {
    Gone,
    Active(Arc<Shelf>),
    Background,
}

pub(super) enum RecordingSealOutcome {
    Empty,
    Gone,
    Failed(&'static str),
    Ready(Option<SealTarget>),
}

pub(super) enum SyncKind {
    RecordingOpened {
        id: String,
    },
    RecordingSealed {
        id: String,
        started_shelf: Arc<Shelf>,
        recovered_ms: Result<u32, &'static str>,
        reply: oneshot::Sender<RecordingSealOutcome>,
    },
    ImportSealed {
        id: String,
        started_shelf: Arc<Shelf>,
        length_ms: u32,
    },
    ImportFailed {
        id: String,
        shelf: Arc<Shelf>,
    },
    RefineFailed {
        id: String,
        shelf_by: String,
        failure: RefineFailure,
    },
    FilingUpdated {
        id: String,
        shelf: Arc<Shelf>,
        filing: Filing,
        reply: oneshot::Sender<Result<(), &'static str>>,
    },
    Migrated {
        by: String,
    },
    Adopted {
        by: String,
    },
}

/// Ordered handle allowing background tasks (recording, import, refine, file, migrate, adopt) to
/// serialize pack metadata and SQLite index updates through `desk`.
#[derive(Clone)]
pub(crate) struct IndexSync {
    tree: Tree,
    desk: Desk<Job>,
    views: Arc<ViewEngine>,
    opening: Arc<Mutex<Option<oneshot::Receiver<()>>>>,
}

impl IndexSync {
    fn new(tree: Tree, desk: Desk<Job>, views: Arc<ViewEngine>) -> Self {
        Self { tree, desk, views, opening: Arc::new(Mutex::new(None)) }
    }

    async fn run(&self, kind: SyncKind) {
        let (tx, rx) = oneshot::channel();
        if self.desk.send(Job::IndexSync { kind, done: tx }).await.is_ok() {
            let _ = rx.await; // dropped: desk ended on shutdown
        }
    }

    pub(crate) fn invalidate_live_draft(&self, id: &str) {
        self.views.invalidate(ViewKind::Transcript, Some(id.to_owned()));
    }

    pub(crate) fn begin_recording_opened(&self, id: String) {
        self.views.set_active_recording(Some(id.clone()));
        let (queued_tx, queued_rx) = oneshot::channel();
        *self.opening.lock().unwrap_or_else(PoisonError::into_inner) = Some(queued_rx);
        let sync = self.clone();
        self.tree.spawn("index.opened", async move {
            let (done_tx, done_rx) = oneshot::channel();
            let sent = sync
                .desk
                .send(Job::IndexSync { kind: SyncKind::RecordingOpened { id }, done: done_tx })
                .await;
            let _ = queued_tx.send(()); // dropped: no seal waiting on enqueue order
            if sent.is_ok() {
                let _ = done_rx.await; // dropped: desk ended on shutdown
            }
        });
    }

    pub(super) async fn recording_sealed(
        &self,
        id: String,
        started_shelf: Arc<Shelf>,
        recovered_ms: Result<u32, &'static str>,
    ) -> RecordingSealOutcome {
        let pending_open = self.opening.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(rx) = pending_open {
            let _ = rx.await; // dropped: index.opened task cancelled on shutdown
        }
        let _ = self.views.clear_active_recording_if(&id); // dropped: returns false if a newer recording already took over
        let (done_tx, done_rx) = oneshot::channel();
        let (reply_tx, reply_rx) = oneshot::channel();
        let kind = SyncKind::RecordingSealed { id, started_shelf, recovered_ms, reply: reply_tx };
        if self.desk.send(Job::IndexSync { kind, done: done_tx }).await.is_ok() {
            let _ = done_rx.await; // dropped: desk ended on shutdown
            reply_rx.await.unwrap_or(RecordingSealOutcome::Gone)
        } else {
            RecordingSealOutcome::Gone
        }
    }

    pub(super) async fn import_sealed(
        &self,
        id: String,
        started_shelf: Arc<Shelf>,
        length_ms: u32,
    ) -> ImportSealOutcome {
        let (tx, rx) = oneshot::channel();
        let kind = SyncKind::ImportSealed { id, started_shelf, length_ms };
        if self.desk.send(Job::IndexSync { kind, done: tx }).await.is_ok() {
            rx.await.unwrap_or(ImportSealOutcome::Gone)
        } else {
            ImportSealOutcome::Gone
        }
    }

    pub(super) async fn import_failed(&self, id: String, shelf: Arc<Shelf>) {
        self.run(SyncKind::ImportFailed { id, shelf }).await;
    }

    pub(crate) async fn refine_failed(&self, id: String, shelf_by: String, failure: RefineFailure) {
        self.views.set_active_refine(id.clone(), None);
        self.run(SyncKind::RefineFailed { id, shelf_by, failure }).await;
    }

    pub(crate) async fn commit_take(
        &self,
        id: String,
        shelf: Arc<Shelf>,
        commit: CommitTake,
    ) -> Result<(), End> {
        let (tx, rx) = oneshot::channel();
        if self.desk.send(Job::CommitTake { id, shelf, commit, done: tx }).await.is_err() {
            return Err(End::Done);
        }
        rx.await.unwrap_or(Err(End::Done))
    }

    pub(crate) async fn filing_updated(
        &self,
        id: String,
        shelf: Arc<Shelf>,
        filing: Filing,
    ) -> Result<(), &'static str> {
        let (done_tx, done_rx) = oneshot::channel();
        let (reply_tx, reply_rx) = oneshot::channel();
        let kind = SyncKind::FilingUpdated { id, shelf, filing, reply: reply_tx };
        if self.desk.send(Job::IndexSync { kind, done: done_tx }).await.is_ok() {
            let _ = done_rx.await; // dropped: desk ended on shutdown
            reply_rx.await.unwrap_or(Err("desk"))
        } else {
            Err("desk")
        }
    }

    pub(crate) async fn migrated(&self, by: String) {
        self.run(SyncKind::Migrated { by }).await;
    }

    pub(crate) async fn adopted(&self, by: String) {
        self.run(SyncKind::Adopted { by }).await;
    }
}

pub(super) type ImportCancelMap =
    Arc<Mutex<BTreeMap<String, (u64, CancellationToken, Arc<AtomicBool>)>>>;

pub(crate) struct ImportSpec {
    pub id: String,
    pub epoch: u64,
    pub path: String,
    pub about: About,
}

struct ImportJob {
    id: String,
    epoch: u64,
    seq: u64,
    queued_at: tokio::time::Instant,
    path: String,
    open_rx: watch::Receiver<Option<Result<Arc<Shelf>, &'static str>>>,
    cancel: CancellationToken,
    stop: Arc<AtomicBool>,
    config: Arc<Config>,
    tree: Tree,
    progress: Arc<ProgressBook>,
    index_sync: IndexSync,
    results: Tx<Msg>,
    import_cancels: ImportCancelMap,
    jobs_done: Counter,
    jobs_failed: Counter,
}

struct ImportPoolState {
    active: usize,
    queue: VecDeque<ImportJob>,
}

struct ImportPool {
    limit: usize,
    state: Mutex<ImportPoolState>,
}

impl ImportPool {
    fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit: limit.max(1),
            state: Mutex::new(ImportPoolState { active: 0, queue: VecDeque::new() }),
        })
    }

    fn enqueue(self: &Arc<Self>, jobs: Vec<ImportJob>) {
        let mut to_spawn = Vec::new();
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.queue.extend(jobs);
            while state.active < self.limit {
                let Some(job) = state.queue.pop_front() else {
                    break;
                };
                if job.tree.is_cancelled() {
                    state.queue.clear();
                    break;
                }
                state.active += 1;
                to_spawn.push(job);
            }
        }
        for job in to_spawn {
            spawn_import_task(self.clone(), job);
        }
    }

    fn cancel(&self, id: &str) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.queue.retain(|job| job.id != id);
    }

    fn release_and_pump(self: &Arc<Self>) {
        let mut to_spawn = Vec::new();
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.active = state.active.saturating_sub(1);
            while state.active < self.limit {
                let Some(job) = state.queue.pop_front() else {
                    break;
                };
                if job.tree.is_cancelled() {
                    state.queue.clear();
                    break;
                }
                state.active += 1;
                to_spawn.push(job);
            }
        }
        for job in to_spawn {
            spawn_import_task(self.clone(), job);
        }
    }
}

struct ImportSlotGuard {
    pool: Arc<ImportPool>,
    id: String,
    epoch: u64,
    cancels: ImportCancelMap,
    progress: Arc<ProgressBook>,
}

impl Drop for ImportSlotGuard {
    fn drop(&mut self) {
        {
            let mut guard = self.cancels.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.get(&self.id).is_some_and(|(e, _, _)| *e == self.epoch) {
                guard.remove(&self.id);
            }
        }
        self.progress.remove(ProgressLane::Import, &self.id);
        self.pool.release_and_pump();
    }
}

/// The filings under way or waiting their turn, by recording id: each with the epoch the hub gave
/// it and what the person may do to it.
pub(crate) type FileControls = Arc<Mutex<BTreeMap<String, (u64, FileControl)>>>;

struct FileJob {
    id: String,
    epoch: u64,
    seq: u64,
    filing: Filing,
    filer: Filer,
    control: FileControl,
    tree: Tree,
    file_bg: Arc<Semaphore>,
    progress: Arc<ProgressBook>,
    file_cancels: FileControls,
    index_sync: IndexSync,
    results: Tx<Msg>,
    jobs_done: Counter,
    jobs_failed: Counter,
}

struct FilePoolState {
    active: usize,
    queue: VecDeque<FileJob>,
}

struct FilePool {
    limit: usize,
    state: Mutex<FilePoolState>,
}

impl FilePool {
    /// Takes the job of `id` out of the queue if it has not started.
    fn take(&self, id: &str) -> Option<FileJob> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let at = state.queue.iter().position(|job| job.id == id)?;
        state.queue.remove(at)
    }

    fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit: limit.max(1),
            state: Mutex::new(FilePoolState { active: 0, queue: VecDeque::new() }),
        })
    }

    fn enqueue(self: &Arc<Self>, job: FileJob) {
        let mut to_spawn = Vec::new();
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.queue.push_back(job);
            while state.active < self.limit {
                let Some(next) = state.queue.pop_front() else {
                    break;
                };
                if next.tree.is_cancelled() {
                    state.queue.clear();
                    break;
                }
                if next.control.cancel.is_cancelled() {
                    let mut guard =
                        next.file_cancels.lock().unwrap_or_else(PoisonError::into_inner);
                    if guard.get(&next.id).is_some_and(|(e, _)| *e == next.epoch) {
                        guard.remove(&next.id);
                    }
                    drop(guard);
                    next.progress.remove(ProgressLane::File, &next.id);
                    continue;
                }
                state.active += 1;
                to_spawn.push(next);
            }
        }
        for next in to_spawn {
            spawn_file_task(self.clone(), next);
        }
    }

    fn cancel(&self, id: &str) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.queue.retain(|job| job.id != id);
    }

    fn release_and_pump(self: &Arc<Self>) {
        let mut to_spawn = Vec::new();
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.active = state.active.saturating_sub(1);
            while state.active < self.limit {
                let Some(next) = state.queue.pop_front() else {
                    break;
                };
                if next.tree.is_cancelled() {
                    state.queue.clear();
                    break;
                }
                if next.control.cancel.is_cancelled() {
                    let mut guard =
                        next.file_cancels.lock().unwrap_or_else(PoisonError::into_inner);
                    if guard.get(&next.id).is_some_and(|(e, _)| *e == next.epoch) {
                        guard.remove(&next.id);
                    }
                    drop(guard);
                    next.progress.remove(ProgressLane::File, &next.id);
                    continue;
                }
                state.active += 1;
                to_spawn.push(next);
            }
        }
        for next in to_spawn {
            spawn_file_task(self.clone(), next);
        }
    }
}

struct FileGuard {
    pool: Arc<FilePool>,
    id: String,
    epoch: u64,
    cancels: FileControls,
    progress: Arc<ProgressBook>,
}

impl Drop for FileGuard {
    fn drop(&mut self) {
        {
            let mut guard = self.cancels.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.get(&self.id).is_some_and(|(e, _)| *e == self.epoch) {
                guard.remove(&self.id);
            }
        }
        self.progress.remove(ProgressLane::File, &self.id);
        self.pool.release_and_pump();
    }
}

fn spawn_file_task(pool: Arc<FilePool>, job: FileJob) {
    let tree = job.tree.clone();
    tree.spawn("job.file", async move {
        let _guard = FileGuard {
            pool,
            id: job.id.clone(),
            epoch: job.epoch,
            cancels: job.file_cancels,
            progress: job.progress.clone(),
        };
        let gate = FileGate {
            bg: &job.file_bg,
            cancel: &job.control.cancel,
            withdrawn: &job.control.withdrawn,
            hurry: &job.control.hurry,
            seq: job.seq,
            jobs_done: &job.jobs_done,
            jobs_failed: &job.jobs_failed,
        };
        let file_id = job.id.clone();
        let progress_cb = job.progress.clone();
        let outcome = if !job.control.cancel.is_cancelled() {
            city::file_job(&job.tree, &job.filer, &job.id, job.filing, gate, |s| {
                let retry_at_ms = (s.wait_ms > 0).then(|| now() + s.wait_ms as i64);
                let w =
                    Writing { done: s.done, of: s.of, retry_at_ms, ..writing(&file_id, &s.step) };
                progress_cb.set(ProgressLane::File, w);
            })
            .await
        } else if job.control.withdrawn.load(Ordering::Relaxed) {
            Some(city::withdrawn(job.filing, false))
        } else {
            None
        };
        let said = match outcome {
            Some((said, updated_filing)) => {
                match job
                    .index_sync
                    .filing_updated(job.id.clone(), job.filer.shelf.clone(), updated_filing)
                    .await
                {
                    Ok(()) => Some(said),
                    Err(c) => Some(c),
                }
            }
            None => None,
        };
        job.progress.remove(ProgressLane::File, &job.id);
        let sent = job.results.send(Msg::Filed { id: job.id, epoch: job.epoch, said }).await;
        let _ = sent; // dropped: the hub has ended
    });
}

async fn wait_open(
    open_rx: &watch::Receiver<Option<Result<Arc<Shelf>, &'static str>>>,
) -> Result<Arc<Shelf>, &'static str> {
    let mut rx = open_rx.clone();
    loop {
        if let Some(res) = rx.borrow_and_update().clone() {
            return res;
        }
        if rx.changed().await.is_err() {
            return Err("desk");
        }
    }
}

fn spawn_import_task(pool: Arc<ImportPool>, job: ImportJob) {
    let tree = job.tree.clone();
    tree.spawn("job.import", async move {
        let _slot = ImportSlotGuard {
            pool,
            id: job.id.clone(),
            epoch: job.epoch,
            cancels: job.import_cancels.clone(),
            progress: job.progress.clone(),
        };
        let waited_ms = job.queued_at.elapsed().as_millis() as u64;
        if job.cancel.is_cancelled() {
            let tape_dir = job.config.tapes().join(&job.id);
            let _ = job.tree.blocking("tape.destroy", move || tape::destroy(&tape_dir)).await; // dropped: best-effort cleanup of cancelled import tape
            if let Ok(shelf) = wait_open(&job.open_rx).await {
                job.index_sync.import_failed(job.id.clone(), shelf).await;
            }
            job.progress.remove(ProgressLane::Import, &job.id);
            let sent = job
                .results
                .send(Msg::ImportCancelled { id: job.id.clone(), epoch: job.epoch })
                .await;
            let _ = sent; // dropped: the hub has ended
            return;
        }
        info!("job.start", kind = "import", job = job.seq, waited_ms = waited_ms);
        info!("import.start", rec = Id(&job.id));
        let started = std::time::Instant::now();
        job.progress.set(ProgressLane::Import, writing(&job.id, "decoding"));
        let key = match keys::derive("tape", &job.id) {
            Ok(key) => key,
            Err(end) => {
                let c = code(end);
                if let Ok(shelf) = wait_open(&job.open_rx).await {
                    job.index_sync.import_failed(job.id.clone(), shelf).await;
                }
                let ms = started.elapsed().as_millis() as u64;
                warn!("job.done", kind = "import", job = job.seq, code = c, ms = ms);
                warn!("import.done", rec = Id(&job.id), code = c, blocks = 0u64, ms = ms);
                job.jobs_failed.add(1);
                job.progress.remove(ProgressLane::Import, &job.id);
                let sent = job
                    .results
                    .send(Msg::ImportFailed { id: job.id.clone(), epoch: job.epoch, code: c })
                    .await;
                let _ = sent; // dropped: the hub has ended
                return;
            }
        };
        let tape_dir = job.config.tapes().join(&job.id);
        let decode_dir = tape_dir.clone();
        let decode_path = job.path.clone();
        let decode_reels = job.config.reels.clone();
        let decode_stop = job.stop.clone();
        let decode_progress = job.progress.clone();
        let decode_id = job.id.clone();
        let decode_outcome = job
            .tree
            .blocking("import.decode", move || {
                let mut reel = (decode_reels)(&decode_dir, &key, Quality::default().format())
                    .map_err(|_| "tape")?;
                let mut blocks: u64 = 0;
                let mut tape_failed = false;
                let res = audio::decode_file(Path::new(&decode_path), &decode_stop, |block| {
                    if tape_failed {
                        return;
                    }
                    if reel.append(&block).is_err() {
                        tape_failed = true;
                        decode_stop.store(true, Ordering::Release);
                        return;
                    }
                    blocks += 1;
                    if blocks == 1 || blocks.is_multiple_of(IMPORT_PROGRESS_BLOCKS) {
                        let done = (blocks * u64::from(BLOCK_MS)).min(u64::from(u32::MAX)) as u32;
                        decode_progress.set(
                            ProgressLane::Import,
                            Writing { done, ..writing(&decode_id, "decoding") },
                        );
                    }
                });
                if tape_failed {
                    return Err("tape");
                }
                res?;
                if blocks == 0 {
                    return Err("audio.file.format");
                }
                reel.sync().map_err(|_| "tape")?;
                drop(reel);
                let length_ms = tape::recover(&decode_dir, &key).map_err(|_| "tape")?;
                if length_ms == 0 {
                    return Err("audio.file.format");
                }
                Ok::<_, &'static str>((blocks, length_ms))
            })
            .await;

        let open_res = wait_open(&job.open_rx).await;
        let ms = started.elapsed().as_millis() as u64;
        if job.cancel.is_cancelled() {
            let rm_dir = tape_dir.clone();
            let _ = job.tree.blocking("tape.destroy", move || tape::destroy(&rm_dir)).await; // dropped: best-effort cleanup of cancelled import tape
            if let Ok(shelf) = open_res {
                job.index_sync.import_failed(job.id.clone(), shelf).await;
            }
            info!("job.done", kind = "import", job = job.seq, code = "cancelled", ms = ms);
            info!("import.done", rec = Id(&job.id), code = "cancelled", blocks = 0u64, ms = ms);
            job.progress.remove(ProgressLane::Import, &job.id);
            let sent = job
                .results
                .send(Msg::ImportCancelled { id: job.id.clone(), epoch: job.epoch })
                .await;
            let _ = sent; // dropped: the hub has ended
            return;
        }

        let (blocks, length_ms) = match (decode_outcome, open_res) {
            (Ok(Ok(ok)), Ok(opened_shelf)) => {
                job.progress.set(ProgressLane::Import, writing(&job.id, "sealing"));
                let seal_out =
                    job.index_sync.import_sealed(job.id.clone(), opened_shelf.clone(), ok.1).await;
                let target_shelf = match seal_out {
                    ImportSealOutcome::Active(shelf) => shelf,
                    ImportSealOutcome::Background => opened_shelf,
                    ImportSealOutcome::Gone => {
                        let rm_dir = tape_dir.clone();
                        let destroyed =
                            job.tree.blocking("tape.destroy", move || tape::destroy(&rm_dir)).await;
                        let _ = destroyed; // dropped: best-effort cleanup of deleted import tape
                        let ms = started.elapsed().as_millis() as u64;
                        info!(
                            "job.done",
                            kind = "import",
                            job = job.seq,
                            code = "cancelled",
                            ms = ms
                        );
                        info!(
                            "import.done",
                            rec = Id(&job.id),
                            code = "cancelled",
                            blocks = 0u64,
                            ms = ms
                        );
                        job.progress.remove(ProgressLane::Import, &job.id);
                        let sent = job
                            .results
                            .send(Msg::ImportCancelled { id: job.id.clone(), epoch: job.epoch })
                            .await;
                        let _ = sent; // dropped: the hub has ended
                        return;
                    }
                };
                if job.cancel.is_cancelled() {
                    let rm_dir = tape_dir.clone();
                    let destroyed =
                        job.tree.blocking("tape.destroy", move || tape::destroy(&rm_dir)).await;
                    let _ = destroyed; // dropped: best-effort cleanup of cancelled import tape
                    job.index_sync.import_failed(job.id.clone(), target_shelf).await;
                    let ms = started.elapsed().as_millis() as u64;
                    info!("job.done", kind = "import", job = job.seq, code = "cancelled", ms = ms);
                    info!(
                        "import.done",
                        rec = Id(&job.id),
                        code = "cancelled",
                        blocks = 0u64,
                        ms = ms
                    );
                    job.progress.remove(ProgressLane::Import, &job.id);
                    let sent = job
                        .results
                        .send(Msg::ImportCancelled { id: job.id.clone(), epoch: job.epoch })
                        .await;
                    let _ = sent; // dropped: the hub has ended
                    return;
                }
                let ms = started.elapsed().as_millis() as u64;
                info!("job.done", kind = "import", job = job.seq, code = "ok", ms = ms);
                info!("import.done", rec = Id(&job.id), code = "done", blocks = ok.0, ms = ms);
                job.jobs_done.add(1);
                let sent = job
                    .results
                    .send(Msg::ImportSealed { id: job.id.clone(), epoch: job.epoch })
                    .await;
                job.progress.remove(ProgressLane::Import, &job.id);
                let _ = sent; // dropped: the hub has ended
                return;
            }
            (Ok(Err(c)), open_res) => (c, open_res),
            (Err(_), _) if job.tree.is_cancelled() => return,
            (Err(_), open_res) => ("panic", open_res),
            (Ok(Ok(_)), Err(c)) => (c, Err(c)),
        };

        let _ = job.tree.blocking("tape.destroy", move || tape::destroy(&tape_dir)).await; // dropped: best-effort cleanup of failed import tape
        if let Ok(shelf) = length_ms {
            job.index_sync.import_failed(job.id.clone(), shelf).await;
        }
        let ms = started.elapsed().as_millis() as u64;
        warn!("job.done", kind = "import", job = job.seq, code = blocks, ms = ms);
        warn!("import.done", rec = Id(&job.id), code = blocks, blocks = 0u64, ms = ms);
        job.jobs_failed.add(1);
        job.progress.remove(ProgressLane::Import, &job.id);
        let sent = job
            .results
            .send(Msg::ImportFailed { id: job.id.clone(), epoch: job.epoch, code: blocks })
            .await;
        let _ = sent; // dropped: the hub has ended
    });
}

/// In-memory active hosted room session: the 32-byte key lives only here (`Zeroizing`) and is
/// never written to disk (`PLAN.md` §5.5, `P5.md` §3.3).
pub(super) struct RecordingBusyGuard {
    ops: Arc<AtomicUsize>,
    live_active: Arc<AtomicBool>,
    busy: Register<bool>,
}

impl Drop for RecordingBusyGuard {
    fn drop(&mut self) {
        if self.ops.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.live_active.store(false, Ordering::Release);
            self.busy.set(false);
        }
    }
}

/// Active hosted room tracked by `Work`.
pub(super) struct ActiveHost {
    pub host_gen: u64,
    pub room_id: String,
    pub ours: Ours,
    pub live_flag: Arc<AtomicBool>,
    pub live_notify: Arc<Notify>,
    pub cancel: CancellationToken,
}

/// Everything the hub hands off: sequential `desk` jobs and separate supervised tasks on the
/// `work` subtree.
pub(crate) struct Work {
    config: Arc<Config>,
    http: reqwest::Client,
    results: Tx<Msg>,
    progress: Arc<ProgressBook>,
    views: Arc<ViewEngine>,
    topics: Arc<Mutex<Vec<Topic>>>,
    said: Voice,
    root: Tree,
    tree: Tree,
    frame: Reading<Frame>,
    frame_reg: Register<Frame>,
    level_reg: Register<SoundLevel>,
    mic_check: Option<(Arc<()>, CancellationToken)>,
    identity: Arc<Mutex<Identity>>,
    signing: Arc<Mutex<Option<CancellationToken>>>,
    pending_signin: Arc<Mutex<Option<PendingSignIn>>>,
    keep_hint: Arc<Mutex<Option<u32>>>,
    desk: Desk<Job>,
    import_bg: Arc<ImportPool>,
    refine_bg: Arc<RefineGate>,
    file_bg: Arc<Semaphore>,
    file_pool: Arc<FilePool>,
    local_bg: Arc<Semaphore>,
    title_bg: Arc<TitlePool>,
    import_cancels: ImportCancelMap,
    refine_cancels: Arc<Mutex<BTreeMap<String, (u64, CancellationToken)>>>,
    file_cancels: FileControls,
    next_seq: Arc<AtomicU64>,
    host_live: Arc<Mutex<Option<ActiveHost>>>,
    host_busy: Register<bool>,
    host_ops: Arc<AtomicUsize>,
    recording_busy: Register<bool>,
    recording_ops: Arc<AtomicUsize>,
    live_active: Arc<AtomicBool>,
    devices_busy: Arc<AtomicBool>,
    warm_target: Arc<AtomicUsize>,
    warm_busy: Arc<AtomicBool>,
    venue: Arc<Mutex<Option<VenueHandle>>>,
    telemetry_reset: Register<u64>,
    feedback_origin: String,
    jobs_done: Counter,
    jobs_failed: Counter,
}

impl Work {
    pub(crate) fn live_balance(&self, epoch: &Arc<()>) -> Option<(u64, crate::id::quota::Quota)> {
        let keys = self.identity.try_lock().ok()?.keys.clone();
        if !Arc::ptr_eq(epoch, &keys.epoch) {
            return None;
        }
        let quota = keys.quota().filter(|q| q.live_intent)?;
        Some((keys.left()?, quota))
    }

    pub(crate) fn sync_current_limit(&self, epoch: &Arc<()>) {
        let snap = snapshot(&self.identity);
        if Arc::ptr_eq(epoch, &snap.keys.epoch) {
            sync_refine_limit(&self.refine_bg, &snap.keys);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        config: Arc<Config>,
        http: reqwest::Client,
        results: Tx<Msg>,
        said: Voice,
        root: Tree,
        tree: Tree,
        views: Arc<ViewEngine>,
        progress_reg: Register<Progress>,
        frame_reg: Register<Frame>,
        level_reg: Register<SoundLevel>,
        water: Reading<Water>,
        host_busy: Register<bool>,
        recording_busy: Register<bool>,
        telemetry_reset: Register<u64>,
        feedback_origin: String,
    ) -> Self {
        let frame = frame_reg.read();
        let stats = tree.stats();
        let jobs_done = stats.counter("jobs.done");
        let jobs_failed = stats.counter("jobs.failed");
        let next_seq = Arc::new(AtomicU64::new(1));
        let progress = ProgressBook::new(progress_reg);
        let import_bg = ImportPool::new(IMPORT_AT_ONCE_JOBS);
        let refine_bg = RefineGate::new(REFINE_CITY_DEFAULT_JOBS);
        let file_bg = Arc::new(Semaphore::new(FILE_AT_ONCE_JOBS));
        let file_pool = FilePool::new(FILE_AT_ONCE_JOBS);
        let local_bg = Arc::new(Semaphore::new(LOCAL_AT_ONCE_JOBS));
        let local_shelf_lock = Arc::new(Mutex::new(()));
        let title_bg = TitlePool::new(&config, tree.clone(), results.clone());
        let import_cancels = Arc::new(Mutex::new(BTreeMap::new()));
        let refine_cancels = Arc::new(Mutex::new(BTreeMap::new()));
        let file_cancels = Arc::new(Mutex::new(BTreeMap::new()));
        let identity = Arc::new(Mutex::new(Identity::starting()));
        let topics: Arc<Mutex<Vec<Topic>>> = Arc::new(Mutex::new(Vec::new()));
        let invite: Arc<Mutex<Option<Secret>>> = Arc::new(Mutex::new(None));
        let signing: Arc<Mutex<Option<CancellationToken>>> = Arc::new(Mutex::new(None));
        let pending_signin: Arc<Mutex<Option<PendingSignIn>>> = Arc::new(Mutex::new(None));
        let confirm_gen = Arc::new(AtomicU64::new(0));
        let keep_hint: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
        let host_live: Arc<Mutex<Option<ActiveHost>>> = Arc::new(Mutex::new(None));
        let host_ops = Arc::new(AtomicUsize::new(0));
        let recording_ops = Arc::new(AtomicUsize::new(0));
        let live_active = Arc::new(AtomicBool::new(false));
        let venue: Arc<Mutex<Option<VenueHandle>>> = Arc::new(Mutex::new(None));

        let run_env = Arc::new(DeskEnv {
            config: config.clone(),
            http: http.clone(),
            identity: identity.clone(),
            index: Mutex::new(None),
            views: views.clone(),
            topics: topics.clone(),
            invite: invite.clone(),
            signing: signing.clone(),
            pending_signin: pending_signin.clone(),
            confirm_gen: confirm_gen.clone(),
            keep_hint: keep_hint.clone(),
            local_shelf_lock: local_shelf_lock.clone(),
            import_cancels: import_cancels.clone(),
            refine_cancels: refine_cancels.clone(),
            file_cancels: file_cancels.clone(),
            root: root.clone(),
            water,
            started_at: std::time::Instant::now(),
            last_diagnose_ms: AtomicU64::new(0),
            settings_writable: AtomicBool::new(true),
        });

        let deliver_cfg = config.clone();
        let deliver_http = http.clone();
        let deliver_results = results.clone();
        let deliver_tree = tree.clone();
        let deliver_seq = next_seq.clone();
        let deliver_done = jobs_done.clone();
        let deliver_failed = jobs_failed.clone();
        let deliver_host_live = host_live.clone();
        let deliver_id = identity.clone();
        let deliver_invite = invite.clone();
        let deliver_signing = signing.clone();
        let deliver_confirm_gen = confirm_gen;
        let deliver_keep = keep_hint.clone();
        let deliver_local_bg = local_bg.clone();
        let deliver_refine_bg = refine_bg.clone();
        let deliver_local_lock = local_shelf_lock.clone();
        let deliver_progress = progress.clone();
        let deliver_views = views.clone();
        let deliver_venue = venue.clone();

        let desk_tx_holder: Arc<Mutex<Option<Desk<Job>>>> = Arc::new(Mutex::new(None));
        let deliver_desk = desk_tx_holder.clone();

        let desk = Desk::start(
            &tree,
            next_seq.clone(),
            move |job| run_desk_job(job, &run_env),
            move |kind, outcome| {
                let config = deliver_cfg.clone();
                let http = deliver_http.clone();
                let results = deliver_results.clone();
                let tree = deliver_tree.clone();
                let next_seq = deliver_seq.clone();
                let jobs_done = deliver_done.clone();
                let jobs_failed = deliver_failed.clone();
                let host_live = deliver_host_live.clone();
                let identity = deliver_id.clone();
                let invite = deliver_invite.clone();
                let signing = deliver_signing.clone();
                let confirm_gen = deliver_confirm_gen.clone();
                let keep_hint = deliver_keep.clone();
                let local_bg = deliver_local_bg.clone();
                let refine_bg = deliver_refine_bg.clone();
                let local_lock = deliver_local_lock.clone();
                let progress = deliver_progress.clone();
                let views = deliver_views.clone();
                let venue = deliver_venue.clone();
                let desk_holder = deliver_desk.clone();
                async move {
                    match outcome {
                        Ok(DeskOut::Silent) => {}
                        Ok(DeskOut::Copied) => {
                            let _ = results.send(Msg::Copied).await; // dropped: the hub has ended
                        }
                        Ok(DeskOut::Diagnosed(file)) => {
                            let _ = results.send(Msg::Diagnosed(Ok(file))).await; // dropped: the hub has ended
                        }
                        Ok(DeskOut::RotationSaved) => {
                            let _ = results.send(Msg::RotationSaved).await; // dropped: the hub has ended
                        }
                        Ok(DeskOut::TopicsChanged) => {
                            let _ = results.send(Msg::TopicsChanged).await; // dropped: the hub has ended
                        }
                        Ok(DeskOut::TopicRemembered) => {
                            let _ = results.send(Msg::TopicRemembered).await; // dropped: the hub has ended
                        }
                        Ok(DeskOut::TopicRemoved(id)) => {
                            let _ = results.send(Msg::TopicRemoved(id)).await; // dropped: the hub has ended
                        }
                        Ok(DeskOut::Booted {
                            out,
                            start_create,
                            start_claim,
                            recover_host,
                            deferred_adopt,
                        }) => {
                            let snap = snapshot(&identity);
                            sync_refine_limit(&refine_bg, &snap.keys);
                            if let Some(ref v) =
                                *venue.lock().unwrap_or_else(PoisonError::into_inner)
                            {
                                let sent_id = v.offer(VenueCmd::SetIdentity {
                                    me: snap.ours.as_ref().map(|o| o.me.clone()),
                                    keys: snap.keys.clone(),
                                });
                                let _ = sent_id; // dropped: venue command queue shutting down
                            }
                            let _ = results.send(Msg::Booted(out)).await; // dropped: the hub has ended
                            if let Some(adopt_task) = deferred_adopt {
                                let desk = desk_holder
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .clone();
                                if let Some(desk) = desk {
                                    spawn_adopt(
                                        &tree,
                                        local_bg.clone(),
                                        local_lock.clone(),
                                        &next_seq,
                                        &jobs_done,
                                        &jobs_failed,
                                        config.data.clone(),
                                        adopt_task,
                                        progress.clone(),
                                        IndexSync::new(tree.clone(), desk, views),
                                        results.clone(),
                                    );
                                }
                            }
                            if let (Some(ours), Some(stale_id)) = (snap.ours.clone(), recover_host)
                                && host_live
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .is_none()
                            {
                                spawn_host_recover(
                                    &tree,
                                    &next_seq,
                                    &jobs_done,
                                    &jobs_failed,
                                    config.data.clone(),
                                    ours.with_server(config.rooms.clone()),
                                    stale_id,
                                );
                            }
                            if start_create {
                                let desk = desk_holder
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .clone();
                                if let Some(desk) = desk {
                                    spawn_create_net(
                                        &tree,
                                        &signing,
                                        &next_seq,
                                        &jobs_done,
                                        &jobs_failed,
                                        http.clone(),
                                        config.directory.clone(),
                                        desk,
                                        keep_hint,
                                        results.clone(),
                                    );
                                }
                            } else if let Some(token) = start_claim {
                                spawn_claim_net(
                                    &tree,
                                    &signing,
                                    &invite,
                                    &next_seq,
                                    &jobs_done,
                                    &jobs_failed,
                                    snap.keys.clone(),
                                    token,
                                    results.clone(),
                                );
                            } else if let Some(ours) = snap.ours.clone() {
                                spawn_quota_net(
                                    &tree,
                                    &next_seq,
                                    &jobs_done,
                                    &jobs_failed,
                                    ours,
                                    snap.keys.clone(),
                                    results.clone(),
                                    false,
                                );
                            }
                            if let (Some(ours), Ok(shelf)) = (snap.ours, snap.shelf) {
                                spawn_profile_net(
                                    &tree,
                                    &next_seq,
                                    &jobs_done,
                                    &jobs_failed,
                                    http,
                                    config.directory.clone(),
                                    ours.me.did,
                                    snap.keys.epoch.clone(),
                                    shelf.root().to_path_buf(),
                                    results.clone(),
                                );
                            }
                        }
                        Ok(DeskOut::Signed { out, start_claim, recover_host, deferred_adopt }) => {
                            let snap = snapshot(&identity);
                            sync_refine_limit(&refine_bg, &snap.keys);
                            if let Some(ref v) =
                                *venue.lock().unwrap_or_else(PoisonError::into_inner)
                            {
                                let sent_id = v.offer(VenueCmd::SetIdentity {
                                    me: snap.ours.as_ref().map(|o| o.me.clone()),
                                    keys: snap.keys.clone(),
                                });
                                let _ = sent_id; // dropped: venue command queue shutting down
                            }
                            let _ = results.send(Msg::Signed(Ok(*out))).await; // dropped: the hub has ended
                            if let Some(adopt_task) = deferred_adopt {
                                let desk = desk_holder
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .clone();
                                if let Some(desk) = desk {
                                    spawn_adopt(
                                        &tree,
                                        local_bg.clone(),
                                        local_lock.clone(),
                                        &next_seq,
                                        &jobs_done,
                                        &jobs_failed,
                                        config.data.clone(),
                                        adopt_task,
                                        progress.clone(),
                                        IndexSync::new(tree.clone(), desk, views),
                                        results.clone(),
                                    );
                                }
                            }
                            if let (Some(ours), Some(stale_id)) = (snap.ours.clone(), recover_host)
                                && host_live
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .is_none()
                            {
                                spawn_host_recover(
                                    &tree,
                                    &next_seq,
                                    &jobs_done,
                                    &jobs_failed,
                                    config.data.clone(),
                                    ours.with_server(config.rooms.clone()),
                                    stale_id,
                                );
                            }
                            if let Some(token) = start_claim {
                                spawn_claim_net(
                                    &tree,
                                    &signing,
                                    &invite,
                                    &next_seq,
                                    &jobs_done,
                                    &jobs_failed,
                                    snap.keys.clone(),
                                    token,
                                    results.clone(),
                                );
                            } else if let Some(ours) = snap.ours.clone() {
                                spawn_quota_net(
                                    &tree,
                                    &next_seq,
                                    &jobs_done,
                                    &jobs_failed,
                                    ours,
                                    snap.keys.clone(),
                                    results.clone(),
                                    false,
                                );
                            }
                            if let (Some(ours), Ok(shelf)) = (snap.ours, snap.shelf) {
                                spawn_profile_net(
                                    &tree,
                                    &next_seq,
                                    &jobs_done,
                                    &jobs_failed,
                                    http,
                                    config.directory.clone(),
                                    ours.me.did,
                                    snap.keys.epoch.clone(),
                                    shelf.root().to_path_buf(),
                                    results.clone(),
                                );
                            }
                        }
                        Ok(DeskOut::Refreshed(refreshed)) => {
                            let _ = results.send(Msg::Refreshed(Ok(refreshed))).await; // dropped: the hub has ended
                        }
                        Ok(DeskOut::ExportWrite { to, text }) => {
                            spawn_export_write(
                                &tree,
                                &next_seq,
                                &jobs_done,
                                &jobs_failed,
                                results,
                                "export.write",
                                move || std::fs::write(to, text).map_err(|_| "export.write"),
                            );
                        }
                        Ok(DeskOut::FileReady { id, filing }) => {
                            let _ = results.send(Msg::FilingReady(id, filing)).await; // dropped: the hub has ended
                        }
                        Ok(DeskOut::RefineStart { id, from }) => {
                            let _ = results.send(Msg::RefineReady { id, from }).await; // dropped: the hub has ended
                        }
                        Ok(DeskOut::OwnKey(out)) => {
                            let snap = snapshot(&identity);
                            sync_refine_limit(&refine_bg, &snap.keys);
                            if out.restart_captions
                                && let Some(ref v) =
                                    *venue.lock().unwrap_or_else(PoisonError::into_inner)
                                && let Err(code) = v.offer(VenueCmd::RestartCaptions)
                            {
                                warn!("venue.captions", code = code);
                            }
                            let _ = results.send(Msg::OwnKeyDone(Ok(out))).await; // dropped: the hub has ended
                        }
                        Ok(DeskOut::LocalShelf(local_shelf)) => {
                            let _ = results.send(Msg::LocalShelf(local_shelf)).await; // dropped: the hub has ended
                        }
                        Ok(DeskOut::LocalDiscarded(local_shelf)) => {
                            let _ = results.send(Msg::LocalDiscarded(Ok(local_shelf))).await; // dropped: the hub has ended
                        }
                        Err(code) => {
                            let msg = match kind {
                                "diagnose" => Msg::Diagnosed(Err(code)),
                                "refresh" => Msg::Refreshed(Err(code)),
                                "sign" | "signout" => Msg::Signed(Err(code)),
                                "confirm_signin" => Msg::SignInFailed {
                                    auth_gen: confirm_gen.load(Ordering::Acquire),
                                    code,
                                },
                                "discard_local" => Msg::LocalDiscarded(Err(code)),
                                "own_key" => Msg::OwnKeyDone(Err(code)),
                                _ => Msg::DeskFailed(code),
                            };
                            let _ = results.send(msg).await; // dropped: the hub has ended
                        }
                    }
                }
            },
        );
        *desk_tx_holder.lock().unwrap_or_else(PoisonError::into_inner) = Some(desk.clone());

        Self {
            config,
            http,
            results,
            progress,
            views,
            topics,
            said,
            root,
            tree,
            frame,
            frame_reg,
            level_reg,
            mic_check: None,
            identity,
            signing,
            pending_signin,
            keep_hint,
            desk,
            import_bg,
            refine_bg,
            file_bg,
            file_pool,
            local_bg,
            title_bg,
            import_cancels,
            refine_cancels,
            file_cancels,
            next_seq,
            host_live,
            host_busy,
            host_ops,
            recording_busy,
            recording_ops,
            live_active,
            devices_busy: Arc::new(AtomicBool::new(false)),
            warm_target: Arc::new(AtomicUsize::new(0)),
            warm_busy: Arc::new(AtomicBool::new(false)),
            venue,
            telemetry_reset,
            feedback_origin,
            jobs_done,
            jobs_failed,
        }
    }

    fn current_topics(&self) -> Vec<Topic> {
        self.topics.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn index_sync(&self) -> IndexSync {
        IndexSync::new(self.tree.clone(), self.desk.clone(), self.views.clone())
    }

    fn alloc_seq(&self) -> u64 {
        self.next_seq.fetch_add(1, Ordering::Relaxed)
    }

    /// Kicks off boot on `desk` (settings, identity, invites) and device enumeration on a
    /// separate `devices` task so slow OS audio queries never delay boot (`P1-20`).
    pub(crate) fn boot(&self) {
        let _ = self.desk.offer(Job::Boot); // dropped: desk was just created with capacity 64
        let devices = self.config.devices.clone();
        let tree = self.tree.clone();
        let results = self.results.clone();
        self.tree.spawn("devices", async move {
            let started = std::time::Instant::now();
            let outcome = tree.blocking("devices", move || (devices)()).await;
            let ms = started.elapsed().as_millis() as u64;
            match outcome {
                Ok(list) => {
                    info!("boot.step", step = "devices", code = "ok", ms = ms, n = list.len());
                    let _ = results.send(Msg::Devices(list)).await; // dropped: the hub has ended
                }
                Err(_) => {
                    if !tree.is_cancelled() {
                        warn!("boot.step", step = "devices", code = "panic", ms = ms, n = 0usize);
                    }
                }
            }
        });
    }

    /// Re-enumerates audio input devices off-hub so newly connected USB or Bluetooth microphones
    /// appear without restarting the app; concurrent requests coalesce behind `devices_busy`.
    pub(crate) fn refresh_devices(&self) {
        if self.devices_busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let devices = self.config.devices.clone();
        let tree = self.tree.clone();
        let results = self.results.clone();
        let busy = self.devices_busy.clone();
        let seq = self.alloc_seq();
        let jobs_done = self.jobs_done.clone();
        let jobs_failed = self.jobs_failed.clone();
        self.tree.spawn("devices.refresh", async move {
            info!("job.start", kind = "devices", job = seq, waited_ms = 0u64);
            let started = std::time::Instant::now();
            let outcome = tree.blocking("devices", move || (devices)()).await;
            let ms = started.elapsed().as_millis() as u64;
            busy.store(false, Ordering::Release);
            match outcome {
                Ok(list) => {
                    info!("job.done", kind = "devices", job = seq, code = "ok", ms = ms);
                    jobs_done.add(1);
                    let _ = results.send(Msg::Devices(list)).await; // dropped: the hub has ended
                }
                Err(_) => {
                    if !tree.is_cancelled() {
                        warn!("job.done", kind = "devices", job = seq, code = "panic", ms = ms);
                        jobs_failed.add(1);
                    }
                }
            }
        });
    }

    /// Whether this system can capture what the computer plays, as the core was started.
    pub(crate) fn system_audio(&self) -> bool {
        self.config.system_audio
    }

    pub(crate) fn save_setup(&self, setup: Setup) -> Result<(), &'static str> {
        self.desk.offer(Job::Settings { setup }).map(|_| ())
    }

    pub(crate) fn warm_live_keys(&self, lanes: usize) {
        self.warm_target.store(lanes, Ordering::Release);
        if self.warm_busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let identity = self.identity.clone();
        let target_ref = self.warm_target.clone();
        let busy = self.warm_busy.clone();
        self.tree.spawn("net.warm_live", async move {
            loop {
                let target = target_ref.swap(0, Ordering::AcqRel);
                if target == 0 {
                    busy.store(false, Ordering::Release);
                    let raced = target_ref.load(Ordering::Acquire);
                    if raced == 0 || busy.swap(true, Ordering::AcqRel) {
                        break;
                    }
                    continue;
                }
                let keys = snapshot(&identity).keys;
                let _ = keys.warm_live(target).await; // dropped: best-effort idle warm; Start retries on demand
            }
        });
    }

    /// Starts a sign-in relay wait on `net.signin` and returns `(url, expires_at)`.
    /// Keys stay inside `Work::pending_signin` until `confirm_sign_in` commits them.
    pub(crate) fn sign_in(&self, auth_gen: u64) -> Result<(String, i64), &'static str> {
        let sign_in = SignIn::begin(&self.config.server).map_err(code)?;
        let url = sign_in.code().to_owned();
        let expires_at = now() + SIGN_IN_WAIT_MS as i64;
        let cancel = replace_signing(&self.signing);
        clear_pending(&self.pending_signin);
        let http = self.http.clone();
        let directory = self.config.directory.clone();
        let pending_signin = self.pending_signin.clone();
        let results = self.results.clone();
        let seq = self.alloc_seq();
        let jobs_done = self.jobs_done.clone();
        let jobs_failed = self.jobs_failed.clone();
        self.tree.spawn("net.signin", async move {
            info!("job.start", kind = "signin", job = seq, waited_ms = 0u64);
            let started = std::time::Instant::now();
            let outcome = tokio::select! {
                () = cancel.cancelled() => None,
                res = identity::receive_sign_in(&sign_in, &http, &directory) => Some(res),
            };
            let ms = started.elapsed().as_millis() as u64;
            match outcome {
                None => {
                    info!("job.done", kind = "signin", job = seq, code = "cancelled", ms = ms);
                }
                Some(Ok(pending)) => {
                    let did = pending.did().to_owned();
                    let handle = pending.handle().map(str::to_owned);
                    let code_str = pending.code().map(str::to_owned);
                    let stored = {
                        let mut guard =
                            pending_signin.lock().unwrap_or_else(PoisonError::into_inner);
                        if cancel.is_cancelled() {
                            false
                        } else {
                            *guard = Some(pending);
                            true
                        }
                    };
                    if !stored {
                        info!("job.done", kind = "signin", job = seq, code = "cancelled", ms = ms);
                        return;
                    }
                    info!("job.done", kind = "signin", job = seq, code = "ok", ms = ms);
                    jobs_done.add(1);
                    let msg = Msg::SignInPending { auth_gen, did, handle, code: code_str };
                    let _ = results.send(msg).await; // dropped: the hub has ended
                }
                Some(Err(end)) => {
                    let c = code(end);
                    warn!("job.done", kind = "signin", job = seq, code = c, ms = ms);
                    jobs_failed.add(1);
                    let _ = results.send(Msg::SignInFailed { auth_gen, code: c }).await; // dropped: the hub has ended
                }
            }
        });
        Ok((url, expires_at))
    }

    pub(crate) fn confirm_sign_in(
        &self,
        auth_gen: u64,
        keep: Option<u32>,
        busy: Vec<String>,
    ) -> Result<(), &'static str> {
        self.desk.offer(Job::ConfirmSignIn { auth_gen, keep, busy }).map(|_| ())
    }

    pub(crate) fn cancel_sign_in(&self) {
        cancel_signing(&self.signing, &self.pending_signin);
    }

    /// Creates a new `did:zu` (with optional normalized handle) on `net.create_manual`.
    pub(crate) fn create_identity(&self, handle: Option<String>, auth_gen: u64) {
        let cancel = replace_signing(&self.signing);
        clear_pending(&self.pending_signin);
        let http = self.http.clone();
        let directory = self.config.directory.clone();
        let desk = self.desk.clone();
        let keep_hint = self.keep_hint.clone();
        let results = self.results.clone();
        let seq = self.alloc_seq();
        let jobs_done = self.jobs_done.clone();
        let jobs_failed = self.jobs_failed.clone();
        self.tree.spawn("net.create_manual", async move {
            info!("job.start", kind = "create", job = seq, waited_ms = 0u64);
            let started = std::time::Instant::now();
            let outcome = tokio::select! {
                () = cancel.cancelled() => None,
                res = identity::create_identity(&http, &directory, handle) => Some(res),
            };
            let ms = started.elapsed().as_millis() as u64;
            match outcome {
                None => {
                    info!("job.done", kind = "create", job = seq, code = "cancelled", ms = ms);
                }
                Some(Ok((me, resolved_handle))) => {
                    info!("job.done", kind = "create", job = seq, code = "ok", ms = ms);
                    jobs_done.add(1);
                    let keep = *keep_hint.lock().unwrap_or_else(PoisonError::into_inner);
                    let job = Job::Sign {
                        who: Who::Person(me),
                        why: "sign_in",
                        made: false,
                        keep,
                        busy: Vec::new(),
                        initial_handle: Some(resolved_handle),
                    };
                    let _ = desk.send(job).await; // dropped: desk ended on shutdown
                }
                Some(Err(end)) => {
                    let c = code(end);
                    warn!("job.done", kind = "create", job = seq, code = c, ms = ms);
                    jobs_failed.add(1);
                    let _ = results.send(Msg::SignInFailed { auth_gen, code: c }).await; // dropped: the hub has ended
                }
            }
        });
    }

    /// Recovers an existing `did:zu` using its P-256 rotation key on `net.recover`.
    /// Immediately wraps the key string in `Zeroizing` so it is wiped on drop.
    pub(crate) fn recover_identity(&self, did: String, key: String, auth_gen: u64) {
        let key = Zeroizing::new(key);
        let cancel = replace_signing(&self.signing);
        clear_pending(&self.pending_signin);
        let http = self.http.clone();
        let directory = self.config.directory.clone();
        let server = self.config.server.clone();
        let desk = self.desk.clone();
        let keep_hint = self.keep_hint.clone();
        let results = self.results.clone();
        let seq = self.alloc_seq();
        let jobs_done = self.jobs_done.clone();
        let jobs_failed = self.jobs_failed.clone();
        self.tree.spawn("net.recover", async move {
            info!("job.start", kind = "recover", job = seq, waited_ms = 0u64);
            let started = std::time::Instant::now();
            let outcome = tokio::select! {
                () = cancel.cancelled() => None,
                res = identity::recover_identity(&http, &directory, &server, &did, key) => Some(res),
            };
            let ms = started.elapsed().as_millis() as u64;
            match outcome {
                None => {
                    info!("job.done", kind = "recover", job = seq, code = "cancelled", ms = ms);
                }
                Some(Ok((me, resolved_handle))) => {
                    info!("job.done", kind = "recover", job = seq, code = "ok", ms = ms);
                    jobs_done.add(1);
                    let keep = *keep_hint.lock().unwrap_or_else(PoisonError::into_inner);
                    let job = Job::Sign {
                        who: Who::Person(me),
                        why: "sign_in",
                        made: false,
                        keep,
                        busy: Vec::new(),
                        initial_handle: Some(resolved_handle),
                    };
                    let _ = desk.send(job).await; // dropped: desk ended on shutdown
                }
                Some(Err(end)) => {
                    let c = code(end);
                    warn!("job.done", kind = "recover", job = seq, code = c, ms = ms);
                    jobs_failed.add(1);
                    let _ = results.send(Msg::SignInFailed { auth_gen, code: c }).await; // dropped: the hub has ended
                }
            }
        });
    }

    /// Manually refreshes the signed-in person's daily quota from `POST /quota`.
    pub(crate) fn refresh_quota(&self) -> Result<(), &'static str> {
        let snap = snapshot(&self.identity);
        let ours = snap.ours.ok_or("sign_in.first")?;
        spawn_quota_net(
            &self.tree,
            &self.next_seq,
            &self.jobs_done,
            &self.jobs_failed,
            ours,
            snap.keys,
            self.results.clone(),
            true,
        );
        Ok(())
    }

    pub(crate) fn sign_out(
        &self,
        keep: Option<u32>,
        busy: Vec<String>,
    ) -> Result<(), &'static str> {
        let keys = snapshot(&self.identity).keys;
        self.desk.offer(Job::SignOut { keep, busy })?;
        self.warm_target.store(0, Ordering::Release);
        self.root.spawn("signout.warm", async move {
            keys.retire_idle_warm().await;
        });
        Ok(())
    }

    pub(crate) fn discard_local(&self) -> Result<(), &'static str> {
        self.desk.offer(Job::DiscardLocal).map(|_| ())
    }

    pub(crate) fn copy_rotation(&self) -> Result<(), &'static str> {
        self.desk.offer(Job::Clip).map(|_| ())
    }

    pub(crate) fn copy_transcript(
        &self,
        id: String,
        take: Option<u32>,
        languages: Vec<String>,
    ) -> Result<(), &'static str> {
        self.desk.offer(Job::CopyTranscript { id, take, languages }).map(|_| ())
    }

    pub(crate) fn rotation_saved(&self) -> Result<(), &'static str> {
        self.desk.offer(Job::RotationSaved).map(|_| ())
    }

    pub(crate) fn city(&self, address: String) -> u64 {
        let http = self.http.clone();
        let results = self.results.clone();
        let seq = self.alloc_seq();
        let jobs_done = self.jobs_done.clone();
        let jobs_failed = self.jobs_failed.clone();
        self.tree.spawn("net.calendar", async move {
            info!("job.start", kind = "calendar", job = seq, waited_ms = 0u64);
            let started = std::time::Instant::now();
            let res = city::calendar(&http, &address).await;
            let ms = started.elapsed().as_millis() as u64;
            match &res {
                Ok(_) => {
                    info!("job.done", kind = "calendar", job = seq, code = "ok", ms = ms);
                    jobs_done.add(1);
                }
                Err(end) => {
                    warn!("job.done", kind = "calendar", job = seq, code = code(*end), ms = ms);
                    jobs_failed.add(1);
                }
            }
            let _ = results.send(Msg::City { job: seq, result: res }).await; // dropped: the hub has ended
        });
        seq
    }

    pub(crate) fn publish_calendar(&self, calendar: city::Calendar) {
        self.views.set_calendar(Some(calendar));
        self.views.invalidate(ViewKind::Calendar, None);
    }

    pub(crate) fn end_mic_check(&mut self, expected: Option<&Arc<()>>) -> bool {
        let Some((id, cancel)) = &self.mic_check else { return false };
        if expected.is_some_and(|e| !Arc::ptr_eq(e, id)) {
            return false;
        }
        cancel.cancel();
        self.mic_check = None;
        self.level_reg.set(SoundLevel::default());
        true
    }

    pub(crate) fn check_mic(&mut self, device: Option<String>) {
        let cancel = CancellationToken::new();
        let id = Arc::new(());
        self.mic_check = Some((id.clone(), cancel.clone()));
        let hear = self.config.hear.clone();
        let tree = self.tree.clone();
        let level = self.level_reg.clone();
        let results = self.results.clone();
        self.tree.spawn("capture.check", async move {
            if cancel.is_cancelled() { return; }
            let (end, done) = oneshot::channel();
            let mut end = Some(end);
            let active = cancel.clone();
            let capture = hear(audio::Source::Mic { device }, crate::app::proto::Quality::Meeting.format(),
                Box::new(move |block| {
                    let reading = SoundLevel::of(&block.pcm);
                    if !active.is_cancelled() { level.set(reading); }
                }),
                Box::new(move |notice| {
                    if let Some(end) = end.take() {
                        let error = match notice {
                            audio::Notice::Restarted(c) | audio::Notice::Fatal(c) => Some(c),
                            audio::Notice::Ended => None,
                        };
                        let _ = end.send(error); // dropped: the preview was already closed
                    }
                }), tree.stats());
            let error = match capture {
                Ok(hearing) => {
                    let result = tokio::select! {
                        () = cancel.cancelled() => return,
                        () = tree.cancelled() => return,
                        () = tokio::time::sleep(std::time::Duration::from_millis(MIC_CHECK_MS)) => None,
                        notice = done => notice.ok().flatten(),
                    };
                    drop(hearing);
                    result
                }
                Err(e) => Some(code(e)),
            };
            let _ = results.send(Msg::MicEnded(id,error)).await; // dropped: the hub shut down
        });
    }

    fn ensure_venue(&self) -> VenueHandle {
        let mut guard = self.venue.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(ref existing) = *guard {
            return existing.clone();
        }
        let venue_results = self.results.clone();
        let venue_level = self.level_reg.clone();
        let venue_said = self.said.clone();
        let handle = VenueHandle::start(
            &self.tree,
            VenuePorts {
                data: self.config.data.clone(),
                realtime: self.config.realtime.clone(),
                http: self.http.clone(),
                hear: self.config.hear.clone(),
                dial: self.config.dial.clone(),
                frame: self.frame_reg.clone(),
                on_status: Arc::new(move |status| {
                    let _ = venue_results.offer(Msg::VenueStatus(Box::new(status))); // dropped: coalesced on next status tick if hub mail is full
                }),
                on_level: Arc::new(move |peak, rms| {
                    venue_level.set(SoundLevel { peak, rms, at_ms: None, sub_rms: None });
                }),
                on_notice: Arc::new(move |c| {
                    venue_said.say(c);
                }),
            },
        );
        let snap = snapshot(&self.identity);
        let sent_id = handle.offer(VenueCmd::SetIdentity {
            me: snap.ours.as_ref().map(|o| o.me.clone()),
            keys: snap.keys,
        });
        let _ = sent_id; // dropped: venue command queue was just created with capacity 64
        *guard = Some(handle.clone());
        handle
    }

    pub(crate) fn configure_venue(&self, setup: &Setup, active: bool) -> Result<(), &'static str> {
        let already_started = self.venue.lock().unwrap_or_else(PoisonError::into_inner).is_some();
        if !setup.venue.enabled
            && !active
            && !already_started
            && !self.config.data.join(VENUE_SPOOL_DIR).is_dir()
        {
            return Ok(());
        }
        let handle = self.ensure_venue();
        let device = setup.device.clone();
        let source = match setup.sound {
            Sound::Mic => audio::Source::Mic { device },
            Sound::System => audio::Source::System,
            Sound::Both => audio::Source::Both { device },
        };
        let snap = snapshot(&self.identity);
        let topics = self.current_topics();
        let context = topic::assemble_context(&topics, &setup.topics, &setup.venue.space_name);
        let terms: Vec<String> =
            topic::context_terms(&context).into_iter().take(city::REEL_TERMS_MAX).collect();
        let translation_terms = context
            .translation_pairs
            .iter()
            .map(|p| (p.source.clone(), p.target.clone()))
            .collect();
        let lane_setup = crate::live::lane::Setup {
            endpoint: self.config.realtime.clone(),
            model: "stt-rt-v6".into(),
            spoken: setup.spoken.clone(),
            general: context.general,
            text: context.text,
            terms: terms.clone(),
            translation_terms,
        };
        handle.offer(VenueCmd::Configure(Box::new(VenueConfigure {
            active,
            setup: setup.venue.clone(),
            spoken: setup.spoken.clone(),
            shown: setup.shown.clone(),
            terms,
            source,
            keys: snap.keys,
            lane_setup,
        })))
    }

    pub(crate) fn venue_spaces(&self, address: String) {
        let http = self.http.clone();
        let results = self.results.clone();
        let seq = self.alloc_seq();
        let jobs_done = self.jobs_done.clone();
        let jobs_failed = self.jobs_failed.clone();
        self.tree.spawn("venue.spaces", async move {
            info!("job.start", kind = "venue.spaces", job = seq, waited_ms = 0u64);
            let started = std::time::Instant::now();
            let res = city::spaces(&http, &address).await;
            let ms = started.elapsed().as_millis() as u64;
            match &res {
                Ok(_) => {
                    info!("job.done", kind = "venue.spaces", job = seq, code = "ok", ms = ms);
                    jobs_done.add(1);
                }
                Err(end) => {
                    warn!("job.done", kind = "venue.spaces", job = seq, code = code(*end), ms = ms);
                    jobs_failed.add(1);
                }
            }
            let _ = results.send(Msg::VenueSpaces(res)).await; // dropped: the hub has ended
        });
    }

    pub(crate) fn venue_set_spaces(
        &self,
        city_did: String,
        clock_offset_ms: i64,
        spaces: Vec<CitySpace>,
    ) -> Result<(), &'static str> {
        self.ensure_venue().offer(VenueCmd::SetSpaces { city_did, clock_offset_ms, spaces })
    }

    pub(crate) fn venue_switch_space(
        &self,
        space: String,
        space_name: String,
    ) -> Result<(), &'static str> {
        self.ensure_venue().offer(VenueCmd::SwitchSpace { space, space_name })
    }

    pub(crate) fn venue_pause(&self, minutes: u32) -> Result<(), &'static str> {
        self.ensure_venue().offer(VenueCmd::Pause { minutes })
    }

    pub(crate) fn venue_resume(&self) -> Result<(), &'static str> {
        self.ensure_venue().offer(VenueCmd::Resume)
    }

    pub(crate) fn venue_seal(&self) -> Result<(), &'static str> {
        self.ensure_venue().offer(VenueCmd::Seal)
    }

    /// Signals the shell's non-blocking `check_update` port to look for a newer version.
    pub(crate) fn request_update_check(&self) {
        (self.config.check_update)();
    }

    /// Runs `config.install` in a blocking call on `work`; if it returns, reports failure to hub.
    pub(crate) fn install(&self) {
        let install = self.config.install.clone();
        let tree = self.tree.clone();
        let results = self.results.clone();
        let seq = self.alloc_seq();
        let jobs_failed = self.jobs_failed.clone();
        self.tree.spawn("update.install", async move {
            info!("job.start", kind = "install", job = seq, waited_ms = 0u64);
            let started = std::time::Instant::now();
            let outcome = tree.blocking("update.install", move || (install)()).await;
            let ms = started.elapsed().as_millis() as u64;
            if outcome.is_err() && tree.is_cancelled() {
                return;
            }
            let c = if outcome.is_err() { "panic" } else { "update.install" };
            warn!("job.done", kind = "install", job = seq, code = c, ms = ms);
            jobs_failed.add(1);
            let _ = results.send(Msg::InstallFailed(c)).await; // dropped: the hub has ended
        });
    }

    pub(crate) fn refresh(
        &self,
        rev: u64,
        retain: Option<Option<u32>>,
        protected: Vec<String>,
    ) -> Result<(), &'static str> {
        self.desk.offer(Job::Refresh { rev, retain, protected }).map(|_| ())
    }

    pub(crate) fn change(&self, id: String, change: Change) -> Result<(), &'static str> {
        if matches!(change, Change::Line { .. }) {
            self.title_bg.cancel(&id);
        }
        self.desk.offer(Job::Change { id, change }).map(|_| ())
    }

    pub(crate) fn note(&self, id: String, op: NoteOp) -> Result<(), &'static str> {
        self.desk.offer(Job::Note { id, op }).map(|_| ())
    }

    pub(crate) fn refine(&self, id: String) -> Result<(), &'static str> {
        self.desk.offer(Job::RefinePrepare { id }).map(|_| ())
    }

    pub(crate) fn remove(&self, id: String) -> Result<(), &'static str> {
        self.desk.offer(Job::Remove { id }).map(|_| ())
    }

    pub(crate) fn restore(&self, id: String) -> Result<(), &'static str> {
        self.desk.offer(Job::Restore { id }).map(|_| ())
    }

    pub(crate) fn term(
        &self,
        said: String,
        written: Option<BTreeMap<String, String>>,
    ) -> Result<(), &'static str> {
        self.desk.offer(Job::Term { said, written }).map(|_| ())
    }

    pub(crate) fn save_topic(&self, topic: Topic) -> Result<(), &'static str> {
        self.desk.offer(Job::SaveTopic { topic }).map(|_| ())
    }

    pub(crate) fn remove_topic(&self, id: String) -> Result<(), &'static str> {
        self.desk.offer(Job::RemoveTopic { id }).map(|_| ())
    }

    pub(crate) fn import_topic_file(&self, id: String, path: String) -> Result<(), &'static str> {
        self.desk.offer(Job::ImportTopicFile { id, path }).map(|_| ())
    }

    pub(crate) fn remember_term(
        &self,
        topic_id: String,
        said: String,
        written: BTreeMap<String, String>,
    ) -> Result<(), &'static str> {
        self.desk.offer(Job::RememberTerm { topic_id, said, written }).map(|_| ())
    }

    pub(crate) fn pick_title(
        &self,
        id: String,
        title: String,
        by: TitleBy,
    ) -> Result<(), &'static str> {
        self.desk.offer(Job::PickTitle { id, title, by }).map(|_| ())
    }

    pub(crate) fn manage_titles(
        &self,
        action: crate::ai::titles::ModelAction,
    ) -> Result<(), &'static str> {
        self.title_bg.manage(action)
    }

    pub(crate) fn cancel_title_download(&self) {
        self.title_bg.cancel_download();
    }

    pub(crate) fn generate_title(&self, id: String) -> Result<(), &'static str> {
        let snap = snapshot(&self.identity);
        let shelf = snap.shelf?;
        self.title_bg.enqueue(TitleTask {
            id,
            manual: true,
            shelf,
            work_tree: self.tree.clone(),
            desk: self.desk.clone(),
            progress: self.progress.clone(),
            said: self.said.clone(),
            next_seq: self.next_seq.clone(),
            jobs_done: self.jobs_done.clone(),
            jobs_failed: self.jobs_failed.clone(),
        })
    }

    pub(crate) fn destroy_audio(
        &self,
        id: String,
        under_way: Option<String>,
    ) -> Result<(), &'static str> {
        self.desk.offer(Job::DestroyAudio { id, under_way }).map(|_| ())
    }

    pub(crate) fn export(
        &self,
        id: String,
        exporter: &'static str,
        languages: Vec<String>,
        to: String,
    ) -> Result<(), &'static str> {
        self.desk.offer(Job::Export { id, exporter, languages, to }).map(|_| ())
    }

    /// Writes a recording's audio to `to` as the tape keeps it, off the desk: an hour of the
    /// master tier is a gigabyte, and the desk's other jobs do not wait on it.
    pub(crate) fn export_audio(&self, id: String, to: PathBuf) {
        let dir = self.config.tapes().join(&id);
        spawn_export_write(
            &self.tree,
            &self.next_seq,
            &self.jobs_done,
            &self.jobs_failed,
            self.results.clone(),
            "export.audio",
            move || {
                if !crate::capture::tape::kept(&dir) {
                    return Err("export.no_audio");
                }
                let key = Zeroizing::new(keys::derive("tape", &id).map_err(code)?);
                crate::out::audio::export(&dir, &key, &to).map(drop).map_err(|_| "export.write")
            },
        );
    }

    /// Creates an ephemeral live room with a fresh random 32-byte key held only in RAM, writes
    /// only the room id to `<data>/host.lock`, calls `make`, and starts `host.slot` on success.
    pub(crate) fn host_make(&self, host_gen: u64) -> Result<(), &'static str> {
        let base_ours = snapshot(&self.identity).ours.ok_or("sign_in.first")?;
        let ours = base_ours.with_server(self.config.rooms.clone());
        let room_id = keys::fresh().map_err(code)?;
        let key = Zeroizing::new(keys::random::<32>().map_err(code)?);
        let cancel = CancellationToken::new();
        let live_flag = Arc::new(AtomicBool::new(false));
        let live_notify = Arc::new(Notify::new());
        let active = ActiveHost {
            host_gen,
            room_id: room_id.clone(),
            ours: ours.clone(),
            live_flag: live_flag.clone(),
            live_notify: live_notify.clone(),
            cancel: cancel.clone(),
        };
        {
            let mut guard = self.host_live.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(prev) = guard.replace(active) {
                prev.cancel.cancel();
            }
        }
        self.host_ops.fetch_add(1, Ordering::AcqRel);
        self.host_busy.set(true);

        let tree = self.tree.clone();
        let data = self.config.data.clone();
        let frame = self.frame.clone();
        let voice = self.said.clone();
        let results = self.results.clone();
        let host_live = self.host_live.clone();
        let host_busy = self.host_busy.clone();
        let host_ops = self.host_ops.clone();
        let next_seq = self.next_seq.clone();
        let jobs_done = self.jobs_done.clone();
        let jobs_failed = self.jobs_failed.clone();
        let seq = self.alloc_seq();

        self.tree.spawn("net.host_make", async move {
            info!("job.start", kind = "host.make", job = seq, waited_ms = 0u64);
            let started = std::time::Instant::now();
            let lock_data = data.clone();
            let lock_id = room_id.clone();
            let lock_res =
                tree.blocking("host.lock", move || host::write_lock(&lock_data, &lock_id)).await;
            let locked = match lock_res {
                Ok(Ok(())) => Ok(()),
                Ok(Err(c)) => Err(c),
                Err(_) => Err("disk"),
            };
            if let Err(c) = locked {
                let ms = started.elapsed().as_millis() as u64;
                warn!("job.done", kind = "host.make", job = seq, code = c, ms = ms);
                jobs_failed.add(1);
                clear_active_if_gen(&host_live, host_gen);
                finish_host_op(&host_ops, &host_live, &host_busy);
                let _ = results.send(Msg::HostFailed { host_gen, code: c }).await; // dropped: the hub has ended
                return;
            }

            let made = host::write(&ours, &room_id, None, Write::Make).await;
            let ms = started.elapsed().as_millis() as u64;

            if cancel.is_cancelled() {
                if made.is_ok() {
                    let gone = host::write(&ours, &room_id, None, Write::Gone).await;
                    if gone.is_ok() || matches!(gone, Err(End::Fatal("room.gone"))) {
                        let clear_data = data.clone();
                        let clear_id = room_id.clone();
                        let res = tree
                            .blocking("host.lock", move || {
                                host::clear_lock_if(&clear_data, &clear_id)
                            })
                            .await;
                        let _ = res; // dropped: best-effort lock cleanup after cancel
                    }
                } else {
                    let clear_data = data.clone();
                    let clear_id = room_id.clone();
                    let res = tree
                        .blocking("host.lock", move || host::clear_lock_if(&clear_data, &clear_id))
                        .await;
                    let _ = res; // dropped: best-effort lock cleanup after failed make
                }
                info!("job.done", kind = "host.make", job = seq, code = "cancelled", ms = ms);
                clear_active_if_gen(&host_live, host_gen);
                finish_host_op(&host_ops, &host_live, &host_busy);
                return;
            }

            match made {
                Ok(_) => {
                    let link = host::link(&ours.server, &room_id, &key);
                    spawn_host_slot(
                        &tree,
                        &next_seq,
                        &jobs_done,
                        host_gen,
                        data.clone(),
                        ours,
                        room_id,
                        key,
                        live_flag,
                        live_notify,
                        cancel,
                        frame,
                        voice,
                        host_live.clone(),
                        host_ops.clone(),
                        host_busy.clone(),
                        results.clone(),
                    );
                    info!("job.done", kind = "host.make", job = seq, code = "ok", ms = ms);
                    jobs_done.add(1);
                    finish_host_op(&host_ops, &host_live, &host_busy);
                    let _ = results.send(Msg::HostReady { host_gen, link }).await; // dropped: the hub has ended
                }
                Err(end) => {
                    let c = code(end);
                    let clear_data = data.clone();
                    let clear_id = room_id.clone();
                    let res = tree
                        .blocking("host.lock", move || host::clear_lock_if(&clear_data, &clear_id))
                        .await;
                    let _ = res; // dropped: best-effort lock cleanup after failed make
                    warn!("job.done", kind = "host.make", job = seq, code = c, ms = ms);
                    jobs_failed.add(1);
                    clear_active_if_gen(&host_live, host_gen);
                    finish_host_op(&host_ops, &host_live, &host_busy);
                    let _ = results.send(Msg::HostFailed { host_gen, code: c }).await; // dropped: the hub has ended
                }
            }
        });
        Ok(())
    }

    /// Switches the active hosted room between armed polling and live caption publishing.
    pub(crate) fn host_live(&self, live: bool) {
        let guard = self.host_live.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(active) = guard.as_ref() {
            active.live_flag.store(live, Ordering::Release);
            if live {
                active.live_notify.notify_one();
            }
        }
    }

    /// Cancels `host.slot`, sends `gone` using the room's original `Ours` snapshot, and clears
    /// `host.lock` if it still names this room once confirmed. Returns `true` if a room teardown
    /// task was started.
    pub(crate) fn host_stop_room(&self, stop_gen: u64) -> bool {
        let active = self.host_live.lock().unwrap_or_else(PoisonError::into_inner).take();
        let Some(active) = active else {
            return false;
        };
        active.cancel.cancel();
        self.host_ops.fetch_add(1, Ordering::AcqRel);
        self.host_busy.set(true);

        let tree = self.tree.clone();
        let data = self.config.data.clone();
        let results = self.results.clone();
        let host_live = self.host_live.clone();
        let host_busy = self.host_busy.clone();
        let host_ops = self.host_ops.clone();
        let jobs_done = self.jobs_done.clone();
        let jobs_failed = self.jobs_failed.clone();
        let seq = self.alloc_seq();

        self.tree.spawn("net.host_gone", async move {
            info!("job.start", kind = "host.gone", job = seq, waited_ms = 0u64);
            let started = std::time::Instant::now();
            let gone = host::write(&active.ours, &active.room_id, None, Write::Gone).await;
            let ms = started.elapsed().as_millis() as u64;
            match gone {
                Ok(_) | Err(End::Fatal("room.gone")) => {
                    let clear_data = data.clone();
                    let clear_id = active.room_id.clone();
                    let res = tree
                        .blocking("host.lock", move || host::clear_lock_if(&clear_data, &clear_id))
                        .await;
                    let _ = res; // dropped: lock cleanup after confirmed gone
                    info!("job.done", kind = "host.gone", job = seq, code = "ok", ms = ms);
                    jobs_done.add(1);
                }
                Err(end) => {
                    let c = code(end);
                    warn!("job.done", kind = "host.gone", job = seq, code = c, ms = ms);
                    jobs_failed.add(1);
                }
            }
            finish_host_op(&host_ops, &host_live, &host_busy);
            let _ = results.send(Msg::HostStopped { host_gen: stop_gen }).await; // dropped: the hub has ended
        });
        true
    }

    pub(crate) fn begin_file(
        &self,
        id: String,
        event: String,
        audio: bool,
    ) -> Result<(), &'static str> {
        self.desk.offer(Job::BeginFile { id, event, audio }).map(|_| ())
    }

    pub(crate) fn own_key(
        &self,
        service: Service,
        key: Option<String>,
        busy: Vec<String>,
    ) -> Result<(), &'static str> {
        self.desk.offer(Job::OwnKey { service, key, busy }).map(|_| ())
    }

    pub(crate) fn diagnose(
        &self,
        spoken: Vec<String>,
        shown: Vec<String>,
        sound: Sound,
        captions: bool,
    ) -> Result<(), &'static str> {
        self.desk.offer(Job::Diagnose { spoken, shown, sound, captions }).map(|_| ())
    }

    pub(crate) fn copy_text(&self, text: String) -> Result<(), &'static str> {
        self.desk.offer(Job::CopyText { text }).map(|_| ())
    }

    pub(crate) fn reset_telemetry_id(&self) {
        self.telemetry_reset.change(|n| Some(n.wrapping_add(1)));
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn send_feedback(
        &self,
        note: String,
        include_diagnostics: bool,
        attach_install: bool,
        spoken: Vec<String>,
        shown: Vec<String>,
        sound: Sound,
        captions: bool,
    ) -> Result<(), &'static str> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.desk.offer(Job::PrepareFeedback {
            spoken,
            shown,
            sound,
            captions,
            include_diagnostics,
            attach_install,
            reply: reply_tx,
        })?;
        let url = format!("{}/v1/feedback", self.feedback_origin.trim_end_matches('/'));
        let results = self.results.clone();
        self.tree.spawn("net.feedback", async move {
            let outcome = async move {
                let prepared = reply_rx.await.map_err(|_| "feedback.failed")??;
                let encoded_bundle = match prepared.bundle {
                    Some(bytes) if bytes.len() > FEEDBACK_BUNDLE_MAX_BYTES => {
                        return Err("feedback.large");
                    }
                    Some(bytes) => {
                        use base64::Engine;
                        Some(base64::engine::general_purpose::STANDARD.encode(bytes))
                    }
                    None => None,
                };
                let mut payload = serde_json::json!({
                    "v": 1,
                    "version": env!("CARGO_PKG_VERSION"),
                    "os": std::env::consts::OS,
                    "arch": std::env::consts::ARCH,
                    "note": note,
                });
                if let Some(install) = prepared.install {
                    payload["install"] = serde_json::json!(install);
                }
                if let Some(bundle) = encoded_bundle {
                    payload["bundle"] = serde_json::json!(bundle);
                }
                let client = crate::rt::http::reporting_client(FEEDBACK_TIMEOUT_MS)
                    .map_err(|_| "feedback.failed")?;
                let answer = client
                    .post(&url)
                    .json(&payload)
                    .send()
                    .await
                    .map_err(|_| "feedback.network")?;
                let status = answer.status();
                let body: serde_json::Value =
                    answer.json().await.unwrap_or(serde_json::Value::Null);
                if status.is_success() {
                    let receipt = body
                        .get("receipt")
                        .and_then(serde_json::Value::as_str)
                        .filter(|r| r.len() == FEEDBACK_RECEIPT_CHARS)
                        .ok_or("feedback.failed")?;
                    return Ok(receipt.to_owned());
                }
                let code = match body.get("error").and_then(serde_json::Value::as_str) {
                    Some("feedback.invalid") => "feedback.invalid",
                    Some("feedback.large") => "feedback.large",
                    Some("feedback.busy") => "feedback.busy",
                    Some("feedback.full") => "feedback.full",
                    _ if status == reqwest::StatusCode::TOO_MANY_REQUESTS => "feedback.busy",
                    _ if status == reqwest::StatusCode::PAYLOAD_TOO_LARGE => "feedback.large",
                    _ if status == reqwest::StatusCode::SERVICE_UNAVAILABLE => "feedback.full",
                    _ => "feedback.failed",
                };
                Err(code)
            }
            .await;
            match &outcome {
                Ok(_) => info!("feedback.sent", code = "ok", bundle = include_diagnostics),
                Err(code) => warn!("feedback.sent", code = *code, bundle = include_diagnostics),
            }
            let _ = results.send(Msg::FeedbackDone(outcome)).await; // dropped: the hub has ended
        });
        Ok(())
    }

    fn register_refine_cancel(&self, id: &str, epoch: u64) -> CancellationToken {
        let cancel = CancellationToken::new();
        let mut guard = self.refine_cancels.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, old)) = guard.insert(id.to_owned(), (epoch, cancel.clone())) {
            old.cancel();
        }
        cancel
    }

    pub(crate) fn cancel_recording_jobs(&self, id: &str) {
        self.import_bg.cancel(id);
        if let Some((_, cancel, stop)) =
            self.import_cancels.lock().unwrap_or_else(PoisonError::into_inner).remove(id)
        {
            stop.store(true, Ordering::Release);
            cancel.cancel();
        }
        self.progress.remove(ProgressLane::Import, id);
        self.refine_bg.cancel(id);
        if let Some((_, cancel)) =
            self.refine_cancels.lock().unwrap_or_else(PoisonError::into_inner).remove(id)
        {
            cancel.cancel();
        }
        self.progress.remove(ProgressLane::Refine, id);
        self.views.set_active_refine(id.to_owned(), None);
        self.file_pool.cancel(id);
        if let Some((_, control)) =
            self.file_cancels.lock().unwrap_or_else(PoisonError::into_inner).remove(id)
        {
            control.cancel.cancel();
        }
        self.progress.remove(ProgressLane::File, id);
        self.title_bg.cancel(id);
    }

    /// Opens a batch of imported recording placeholders on `desk` and enqueues background file
    /// decoding on the bounded `import_bg` pool.
    pub(crate) fn start_imports(&self, specs: Vec<ImportSpec>) -> Result<(), &'static str> {
        if specs.is_empty() {
            return Ok(());
        }
        let snap = snapshot(&self.identity);
        snap.shelf?;
        let (open_tx, open_rx) = watch::channel(None);
        let mut open_items = Vec::with_capacity(specs.len());
        let mut cancel_entries = Vec::with_capacity(specs.len());
        let mut jobs = Vec::with_capacity(specs.len());
        let queued_at = tokio::time::Instant::now();
        for spec in specs {
            let cancel = CancellationToken::new();
            let stop = Arc::new(AtomicBool::new(false));
            open_items.push(ImportOpenItem {
                id: spec.id.clone(),
                about: spec.about,
                cancel: cancel.clone(),
            });
            cancel_entries.push((spec.id.clone(), spec.epoch, cancel.clone(), stop.clone()));
            jobs.push(ImportJob {
                id: spec.id,
                epoch: spec.epoch,
                seq: self.alloc_seq(),
                queued_at,
                path: spec.path,
                open_rx: open_rx.clone(),
                cancel,
                stop,
                config: self.config.clone(),
                tree: self.tree.clone(),
                progress: self.progress.clone(),
                index_sync: self.index_sync(),
                results: self.results.clone(),
                import_cancels: self.import_cancels.clone(),
                jobs_done: self.jobs_done.clone(),
                jobs_failed: self.jobs_failed.clone(),
            });
        }
        self.desk.offer(Job::ImportOpenBatch { items: open_items, ready: open_tx }).map(|_| ())?;
        {
            let mut guard = self.import_cancels.lock().unwrap_or_else(PoisonError::into_inner);
            for (id, epoch, cancel, stop) in cancel_entries {
                if let Some((_, old_cancel, old_stop)) =
                    guard.insert(id.clone(), (epoch, cancel, stop))
                {
                    old_stop.store(true, Ordering::Release);
                    old_cancel.cancel();
                }
                self.progress.queue(ProgressLane::Import, &id);
            }
        }
        self.import_bg.enqueue(jobs);
        Ok(())
    }

    /// Starts a recording task on the root tree with `Work`'s current shelf and key chain,
    /// then seals the local recording and settles the live session.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_recording(
        &self,
        id: String,
        refine_epoch: u64,
        about: About,
        source: crate::capture::audio::Source,
        format: &'static crate::capture::codec::Format,
        captions: Result<Vec<crate::live::lane::Stream>, &'static str>,
        mode: tokio::sync::watch::Receiver<crate::live::lane::Mode>,
        reconnect: tokio::sync::watch::Receiver<u64>,
        mic: tokio::sync::watch::Receiver<Option<String>>,
        caption_tree: Tree,
        frame: crate::rt::signal::Register<Frame>,
        session: crate::rt::signal::Register<Option<crate::app::proto::Session>>,
        level: crate::rt::signal::Register<crate::app::proto::Level>,
        water: crate::rt::signal::Register<crate::rt::water::Water>,
        shell: Arc<crate::rt::water::Gauge>,
        screen: Arc<crate::rt::water::Gauge>,
        next_snap: Arc<AtomicU64>,
    ) -> Result<(), &'static str> {
        let snap = snapshot(&self.identity);
        let shelf = snap.shelf?;
        let keys = snap.keys;
        let topics = self.current_topics();
        let context = topic::assemble_context(&topics, &about.topics, context_title(&about));
        let index_sync = self.index_sync();
        let cancel = self.register_refine_cancel(&id, refine_epoch);
        let rec_start = recording::Start {
            id: id.clone(),
            about,
            source,
            format,
            captions,
            mode,
            reconnect,
            mic,
            caption_tree,
            shelf: shelf.clone(),
            keys: keys.clone(),
            config: self.config.clone(),
            context,
            frame,
            session,
            level,
            water,
            said: self.said.clone(),
            shell,
            screen,
            next_snap,
            root: self.root.clone(),
            results: self.results.clone(),
            index_sync: index_sync.clone(),
        };
        let post = WriteCtx {
            id,
            epoch: refine_epoch,
            shelf,
            keys,
            config: self.config.clone(),
            results: self.results.clone(),
            progress: self.progress.clone(),
            views: self.views.clone(),
            index_sync,
            said: self.said.clone(),
            work_tree: self.tree.clone(),
            root: self.root.clone(),
            refine_bg: self.refine_bg.clone(),
            cancel,
            refine_cancels: self.refine_cancels.clone(),
            http: self.http.clone(),
            desk: self.desk.clone(),
            title_bg: self.title_bg.clone(),
            next_seq: self.next_seq.clone(),
            jobs_done: self.jobs_done.clone(),
            jobs_failed: self.jobs_failed.clone(),
            from_state: RefineStatus::Draft { why: None },
            live_active: self.live_active.clone(),
        };
        if self.recording_ops.fetch_add(1, Ordering::AcqRel) == 0 {
            self.live_active.store(true, Ordering::Release);
        }
        self.recording_busy.set(true);
        let recording_guard = RecordingBusyGuard {
            ops: self.recording_ops.clone(),
            live_active: self.live_active.clone(),
            busy: self.recording_busy.clone(),
        };
        let title_pause = self.title_bg.recording();
        self.root.spawn("recording", async move {
            let _guard = recording_guard;
            let done = recording::run(rec_start).await;
            drop(title_pause);
            post.after_seal(done.sealed).await;
        });
        Ok(())
    }

    /// Finishes interrupted local recordings and cleans up past uploads.
    pub(crate) fn recover(&self, ids: Vec<(String, u64)>, sweep: bool) {
        let snap = snapshot(&self.identity);
        let Ok(shelf) = snap.shelf else { return };
        let keys = snap.keys;
        sync_refine_limit(&self.refine_bg, &keys);
        let tapes = self.config.tapes();
        let soniox = self.config.soniox.clone();
        let said = self.said.clone();
        let work_tree = self.tree.clone();
        let root = self.root.clone();
        let refine_bg = self.refine_bg.clone();
        let refine_cancels = self.refine_cancels.clone();
        let http = self.http.clone();
        let desk = self.desk.clone();
        let title_bg = self.title_bg.clone();
        let config = self.config.clone();
        let results = self.results.clone();
        let progress = self.progress.clone();
        let views = self.views.clone();
        let index_sync = self.index_sync();
        let next_seq = self.next_seq.clone();
        let jobs_done = self.jobs_done.clone();
        let jobs_failed = self.jobs_failed.clone();
        let live_active = self.live_active.clone();
        let sweep_seq = self.alloc_seq();
        let entries: Vec<_> = ids
            .into_iter()
            .map(|(id, epoch)| {
                let cancel = self.register_refine_cancel(&id, epoch);
                (id, epoch, cancel)
            })
            .collect();
        self.tree.spawn("job.sweep", async move {
            info!("job.start", kind = "sweep", job = sweep_seq, waited_ms = 0u64);
            let started = std::time::Instant::now();
            let res = if sweep {
                write::sweep_with(&http, &tapes, &soniox, &*keys).await
            } else {
                End::Done
            };
            let ms = started.elapsed().as_millis() as u64;
            match res {
                End::Done => {
                    info!("job.done", kind = "sweep", job = sweep_seq, code = "ok", ms = ms);
                    jobs_done.add(1);
                }
                End::Retry(c) | End::Fatal(c) => {
                    warn!("job.done", kind = "sweep", job = sweep_seq, code = c, ms = ms);
                    jobs_failed.add(1);
                    said.say(c);
                }
            }
            let queued_at = tokio::time::Instant::now();
            for (id, epoch, cancel) in entries {
                if cancel.is_cancelled() {
                    {
                        let mut guard =
                            refine_cancels.lock().unwrap_or_else(PoisonError::into_inner);
                        if guard.get(&id).is_some_and(|(e, _)| *e == epoch) {
                            guard.remove(&id);
                        }
                    }
                    let sent = results.send(Msg::Wrote { id, epoch, ok: false }).await;
                    let _ = sent; // dropped: the hub has ended
                    continue;
                }
                let ctx = WriteCtx {
                    id,
                    epoch,
                    shelf: shelf.clone(),
                    keys: keys.clone(),
                    config: config.clone(),
                    results: results.clone(),
                    progress: progress.clone(),
                    views: views.clone(),
                    index_sync: index_sync.clone(),
                    said: said.clone(),
                    work_tree: work_tree.clone(),
                    root: root.clone(),
                    refine_bg: refine_bg.clone(),
                    cancel,
                    refine_cancels: refine_cancels.clone(),
                    http: http.clone(),
                    desk: desk.clone(),
                    title_bg: title_bg.clone(),
                    next_seq: next_seq.clone(),
                    jobs_done: jobs_done.clone(),
                    jobs_failed: jobs_failed.clone(),
                    from_state: RefineStatus::Draft { why: None },
                    live_active: live_active.clone(),
                };
                refine_bg.enqueue(RefineJob { ctx, mode: RefineMode::Recovered, queued_at });
            }
        });
    }

    /// Enqueues a manual whole-recording refinement on `refine_bg` (`Command::Refine`).
    pub(crate) fn write_manual(&self, id: String, epoch: u64, from: RefineStatus) {
        let snap = snapshot(&self.identity);
        let Ok(shelf) = snap.shelf else {
            let results = self.results.clone();
            self.tree.spawn("job.write", async move {
                let _ = results.send(Msg::Wrote { id, epoch, ok: false }).await; // dropped: the hub has ended
            });
            return;
        };
        let cancel = self.register_refine_cancel(&id, epoch);
        self.progress.queue(ProgressLane::Refine, &id);
        let ctx = WriteCtx {
            id,
            epoch,
            shelf,
            keys: snap.keys,
            config: self.config.clone(),
            results: self.results.clone(),
            progress: self.progress.clone(),
            views: self.views.clone(),
            index_sync: self.index_sync(),
            said: self.said.clone(),
            work_tree: self.tree.clone(),
            root: self.root.clone(),
            refine_bg: self.refine_bg.clone(),
            cancel,
            refine_cancels: self.refine_cancels.clone(),
            http: self.http.clone(),
            desk: self.desk.clone(),
            title_bg: self.title_bg.clone(),
            next_seq: self.next_seq.clone(),
            jobs_done: self.jobs_done.clone(),
            jobs_failed: self.jobs_failed.clone(),
            from_state: from,
            live_active: self.live_active.clone(),
        };
        self.refine_bg.enqueue(RefineJob {
            ctx,
            mode: RefineMode::Write,
            queued_at: tokio::time::Instant::now(),
        });
    }

    /// Enqueues one recording to be filed to a city on the bounded `file_pool` (`FILE_AT_ONCE_JOBS`).
    pub(crate) fn file(&self, id: String, epoch: u64, filing: Filing) -> Result<(), &'static str> {
        let snap = snapshot(&self.identity);
        let me = snap.ours.ok_or("sign_in.first")?.me;
        let shelf = snap.shelf?;
        let filer = Filer { http: self.http.clone(), me, shelf, tapes: self.config.tapes() };
        let control = FileControl::default();
        {
            let mut guard = self.file_cancels.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((_, old)) = guard.insert(id.clone(), (epoch, control.clone())) {
                old.cancel.cancel();
            }
        }
        self.progress.queue(ProgressLane::File, &id);
        self.file_pool.enqueue(FileJob {
            id,
            epoch,
            seq: self.alloc_seq(),
            filing,
            filer,
            control,
            tree: self.tree.clone(),
            file_bg: self.file_bg.clone(),
            progress: self.progress.clone(),
            file_cancels: self.file_cancels.clone(),
            index_sync: self.index_sync(),
            results: self.results.clone(),
            jobs_done: self.jobs_done.clone(),
            jobs_failed: self.jobs_failed.clone(),
        });
        Ok(())
    }

    /// Takes back the filing of `id` at the person's word. One under way ends itself and keeps how
    /// far it got (`city.cancelled`, or `city.cancelled.sent` once its records were sent);
    /// one still waiting its turn is taken out of the queue and kept as `city.cancelled`. Either
    /// way the hub hears `Msg::Filed` with that code.
    pub(crate) fn cancel_file(&self, id: &str) -> Result<(), &'static str> {
        let queued = self.file_pool.take(id);
        let control = {
            let guard = self.file_cancels.lock().unwrap_or_else(PoisonError::into_inner);
            guard.get(id).map(|(_, control)| control.clone())
        };
        let control = control.ok_or("city.file.none")?;
        control.withdrawn.store(true, Ordering::Relaxed);
        control.cancel.cancel();
        info!("file.cancel", rec = Id(id), queued = queued.is_some());
        let Some(job) = queued else {
            return Ok(());
        };
        {
            let mut guard = self.file_cancels.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.get(id).is_some_and(|(epoch, _)| *epoch == job.epoch) {
                guard.remove(id);
            }
        }
        self.progress.remove(ProgressLane::File, id);
        self.tree.spawn("job.file", async move {
            let (said, kept) = city::withdrawn(job.filing, false);
            let synced = job.index_sync.filing_updated(job.id.clone(), job.filer.shelf, kept).await;
            let said = Some(synced.err().unwrap_or(said));
            let sent = job.results.send(Msg::Filed { id: job.id, epoch: job.epoch, said }).await;
            let _ = sent; // dropped: the hub has ended
        });
        Ok(())
    }

    /// Ends the wait of the filing of `id` for its next try, at the person's word. A filing that
    /// is trying right now is left to it.
    pub(crate) fn hurry_file(&self, id: &str) -> Result<(), &'static str> {
        let guard = self.file_cancels.lock().unwrap_or_else(PoisonError::into_inner);
        let (_, control) = guard.get(id).ok_or("city.file.none")?;
        control.hurry.notify_waiters();
        info!("file.hurry", rec = Id(id));
        Ok(())
    }

    /// Marks a queued pending filing as failed when its preceding refine/import did not complete.
    pub(crate) fn fail_filing(&self, id: String, mut filing: Filing, code: &'static str) {
        let Ok(shelf) = snapshot(&self.identity).shelf else {
            return;
        };
        filing.state = code.to_owned();
        let index_sync = self.index_sync();
        self.tree.spawn("job.file", async move {
            let _ = index_sync.filing_updated(id, shelf, filing).await; // dropped: best-effort filing failure persistence
        });
    }

    /// Moves the 0.8 library into the active shelf on the `work` subtree (`job.move`), gated on
    /// `local_bg` so cloud uploads never block local migration (`K1`).
    pub(crate) fn migrate(&self, me: String) -> bool {
        let Some(old) = self.config.old.clone() else { return false };
        let Ok(shelf) = snapshot(&self.identity).shelf else { return false };
        if shelf.by() != me {
            return false;
        }
        let data = self.config.data.clone();
        let helper = self.config.handover_helper.clone();
        let results = self.results.clone();
        let progress = self.progress.clone();
        let index_sync = self.index_sync();
        let tree = self.tree.clone();
        let local_bg = self.local_bg.clone();
        let seq = self.alloc_seq();
        let jobs_done = self.jobs_done.clone();
        let jobs_failed = self.jobs_failed.clone();
        self.tree.spawn("job.move", async move {
            let wait_at = tokio::time::Instant::now();
            let Ok(_permit) = local_bg.acquire().await else {
                return;
            };
            let waited_ms = wait_at.elapsed().as_millis() as u64;
            info!("job.start", kind = "move", job = seq, waited_ms = waited_ms);
            let started = std::time::Instant::now();
            let progress_cb = progress.clone();
            let me_run = me.clone();
            let outcome = tree
                .blocking("job.move", move || {
                    let progress_step = |p: migrate::Progress| {
                        let writing = Writing { done: p.done, of: p.of, ..writing(&p.id, p.step) };
                        progress_cb.set_move(Some(writing));
                    };
                    migrate::run_report_with_helper(
                        (&old, &data),
                        helper.as_deref(),
                        &shelf,
                        &me_run,
                        now,
                        progress_step,
                    )
                })
                .await;
            let ms = started.elapsed().as_millis() as u64;
            let moved = match outcome {
                Ok(Ok(report)) => {
                    let skipped_n = report.skipped.len() as u32;
                    info!("job.done", kind = "move", job = seq, code = "ok", ms = ms);
                    if skipped_n == 0 {
                        info!(
                            "migrate.done",
                            moved = report.moved,
                            already = report.already,
                            skipped = skipped_n,
                            code = "ok",
                            ms = ms,
                        );
                    } else {
                        warn!(
                            "migrate.done",
                            moved = report.moved,
                            already = report.already,
                            skipped = skipped_n,
                            code = "ok",
                            ms = ms,
                        );
                    }
                    jobs_done.add(1);
                    Ok(report.skipped)
                }
                Ok(Err(c)) => {
                    warn!("job.done", kind = "move", job = seq, code = c, ms = ms);
                    warn!(
                        "migrate.done",
                        moved = 0u32,
                        already = 0u32,
                        skipped = 0u32,
                        code = c,
                        ms = ms,
                    );
                    jobs_failed.add(1);
                    Err(c)
                }
                Err(_) => {
                    if tree.is_cancelled() {
                        progress.set_move(None);
                        return;
                    }
                    warn!("job.done", kind = "move", job = seq, code = "panic", ms = ms);
                    warn!(
                        "migrate.done",
                        moved = 0u32,
                        already = 0u32,
                        skipped = 0u32,
                        code = "panic",
                        ms = ms,
                    );
                    jobs_failed.add(1);
                    Err("panic")
                }
            };
            if moved.is_ok() {
                index_sync.migrated(me.clone()).await;
            }
            progress.set_move(None);
            let _ = results.send(Msg::Moved(me, moved)).await; // dropped: the hub has ended
        });
        true
    }
}

pub(super) fn replace_signing(cell: &Mutex<Option<CancellationToken>>) -> CancellationToken {
    let next = CancellationToken::new();
    let mut guard = cell.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(old) = guard.replace(next.clone()) {
        old.cancel();
    }
    next
}

pub(super) fn clear_pending(cell: &Mutex<Option<PendingSignIn>>) {
    let _ = cell.lock().unwrap_or_else(PoisonError::into_inner).take(); // dropped: zeroize abandoned pending sign-in
}

pub(super) fn cancel_signing(
    cell: &Mutex<Option<CancellationToken>>,
    pending: &Mutex<Option<PendingSignIn>>,
) {
    {
        let mut guard = cell.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(old) = guard.take() {
            old.cancel();
        }
    }
    clear_pending(pending);
}

pub(super) fn snapshot(identity: &Mutex<Identity>) -> Snapshot {
    let id = identity.lock().unwrap_or_else(PoisonError::into_inner);
    Snapshot { shelf: id.shelf(), ours: id.ours.clone(), keys: id.keys.clone() }
}

/// Keep transcript-derived titles out of transcription and translation requests.
fn context_title(about: &About) -> &str {
    match about.title_by {
        TitleBy::Ai | TitleBy::Opening => "",
        TitleBy::None | TitleBy::Hand | TitleBy::Event | TitleBy::File => &about.title,
    }
}

pub(super) fn index_path(data: &Path, shelf_by: &str) -> PathBuf {
    data.join("index").join(format!("{}.sqlite3", shelf_by.replace(':', "-")))
}

pub(super) fn clear_active_if_gen(host_live: &Mutex<Option<ActiveHost>>, host_gen: u64) {
    let mut guard = host_live.lock().unwrap_or_else(PoisonError::into_inner);
    if guard.as_ref().is_some_and(|a| a.host_gen == host_gen) {
        *guard = None;
    }
}

pub(super) fn clear_host_busy_if_idle(
    host_ops: &AtomicUsize,
    host_live: &Mutex<Option<ActiveHost>>,
    host_busy: &Register<bool>,
) {
    if host_ops.load(Ordering::Acquire) == 0
        && host_live.lock().unwrap_or_else(PoisonError::into_inner).is_none()
    {
        host_busy.set(false);
    }
}

fn finish_host_op(
    host_ops: &AtomicUsize,
    host_live: &Mutex<Option<ActiveHost>>,
    host_busy: &Register<bool>,
) {
    if host_ops.fetch_sub(1, Ordering::AcqRel) == 1
        && host_live.lock().unwrap_or_else(PoisonError::into_inner).is_none()
    {
        host_busy.set(false);
    }
}

pub(super) fn code(end: End) -> &'static str {
    if let End::Retry(code) | End::Fatal(code) = end { code } else { "done" }
}

pub(super) fn fail(_: zu::Error) -> &'static str {
    "shelf"
}

pub(super) fn now() -> i64 {
    wall_ms() as i64
}
