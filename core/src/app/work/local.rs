//! Local background helpers (`local_bg` adoption, async export file writes, and progress setters).

use super::{IndexSync, now};
use crate::app::hub::Msg;
use crate::app::proto::{PROGRESS_MAX_ROWS, Progress, Writing};
use crate::record::adopt;
use crate::record::shelf::Shelf;
use crate::rt::queue::Tx;
use crate::rt::signal::Register;
use crate::rt::stats::Counter;
use crate::rt::supervise::Tree;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::Semaphore;
use zutalk_log::{info, warn};

pub(super) struct DeferredAdopt {
    pub local: Arc<Shelf>,
    pub person: Arc<Shelf>,
    pub exclude: Vec<String>,
}

#[derive(Clone, Copy)]
pub(super) enum ProgressLane {
    Import,
    Refine,
    File,
    Title,
}

#[derive(Default)]
struct LaneState {
    active: Vec<Writing>,
    waiting: BTreeSet<String>,
}

impl LaneState {
    fn queue(&mut self, id: &str) {
        if !self.active.iter().any(|w| w.id == id) {
            self.waiting.insert(id.to_owned());
        }
    }

    fn set(&mut self, writing: Writing) {
        self.waiting.remove(&writing.id);
        if let Some(existing) = self.active.iter_mut().find(|w| w.id == writing.id) {
            *existing = writing;
        } else {
            self.active.push(writing);
        }
    }

    fn remove(&mut self, id: &str) {
        self.waiting.remove(id);
        self.active.retain(|w| w.id != id);
    }

    fn project(&self) -> (Vec<Writing>, u32) {
        let visible: Vec<Writing> = self.active.iter().take(PROGRESS_MAX_ROWS).cloned().collect();
        let overflow = self.active.len().saturating_sub(PROGRESS_MAX_ROWS);
        let queued = (self.waiting.len() + overflow).min(u32::MAX as usize) as u32;
        (visible, queued)
    }
}

#[derive(Default)]
struct BookState {
    import: LaneState,
    refine: LaneState,
    file: LaneState,
    title: LaneState,
    move_old: Option<Writing>,
}

impl BookState {
    fn lane_mut(&mut self, lane: ProgressLane) -> &mut LaneState {
        match lane {
            ProgressLane::Import => &mut self.import,
            ProgressLane::Refine => &mut self.refine,
            ProgressLane::File => &mut self.file,
            ProgressLane::Title => &mut self.title,
        }
    }

    fn snapshot(&self) -> Progress {
        let (imports, queued_imports) = self.import.project();
        let (refines, queued_refines) = self.refine.project();
        let (files, queued_files) = self.file.project();
        let refine = refines.first().cloned();
        let file = files.first().cloned();
        let title = self.title.active.first().cloned();
        Progress {
            imports,
            refines,
            files,
            queued_imports,
            queued_refines,
            queued_files,
            move_old: self.move_old.clone(),
            title,
            refine,
            file,
        }
    }
}

/// Synchronized writer over [`Register<Progress>`] tracking concurrent per-lane active rows and
/// bounded queue depths while keeping every published snapshot `O(1)` capped at `PROGRESS_MAX_ROWS`.
pub(super) struct ProgressBook {
    reg: Register<Progress>,
    state: Mutex<BookState>,
}

impl ProgressBook {
    pub(super) fn new(reg: Register<Progress>) -> Arc<Self> {
        Arc::new(Self { reg, state: Mutex::new(BookState::default()) })
    }

    fn publish_locked(&self, state: &BookState) {
        let next = state.snapshot();
        self.reg.change(|cur| (cur != &next).then_some(next));
    }

    pub(super) fn queue(&self, lane: ProgressLane, id: &str) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.lane_mut(lane).queue(id);
        self.publish_locked(&state);
    }

    pub(super) fn set(&self, lane: ProgressLane, writing: Writing) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.lane_mut(lane).set(writing);
        self.publish_locked(&state);
    }

    pub(super) fn remove(&self, lane: ProgressLane, id: &str) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.lane_mut(lane).remove(id);
        self.publish_locked(&state);
    }

    pub(super) fn set_move(&self, value: Option<Writing>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.move_old = value;
        self.publish_locked(&state);
    }
}

pub(super) fn writing(id: &str, step: &str) -> Writing {
    Writing { id: id.into(), step: step.into(), done: 0, of: 0 }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_adopt(
    tree: &Tree,
    local_bg: Arc<Semaphore>,
    local_lock: Arc<Mutex<()>>,
    next_seq: &Arc<AtomicU64>,
    jobs_done: &Counter,
    jobs_failed: &Counter,
    data: PathBuf,
    task: DeferredAdopt,
    progress: Arc<ProgressBook>,
    index_sync: IndexSync,
    results: Tx<Msg>,
) {
    let seq = next_seq.fetch_add(1, Ordering::Relaxed);
    let tree_run = tree.clone();
    let jobs_done = jobs_done.clone();
    let jobs_failed = jobs_failed.clone();
    tree.spawn("job.adopt", async move {
        let wait_at = tokio::time::Instant::now();
        let Ok(_permit) = local_bg.acquire().await else {
            return;
        };
        let waited_ms = wait_at.elapsed().as_millis() as u64;
        info!("job.start", kind = "adopt", job = seq, waited_ms = waited_ms);
        let started = std::time::Instant::now();
        let progress_cb = progress.clone();
        let data_run = data.clone();
        let local_run = task.local.clone();
        let person_run = task.person.clone();
        let exclude = task.exclude;
        let outcome = tree_run
            .blocking("job.adopt", move || {
                // Serialize against `Job::DiscardLocal` and post-seal `run_one` on the local shelf.
                let _guard = local_lock.lock().unwrap_or_else(PoisonError::into_inner);
                let res = adopt::run_with_progress(
                    &data_run,
                    &local_run,
                    &person_run,
                    &exclude,
                    now(),
                    |done, of, id| {
                        let writing =
                            Writing { id: id.to_owned(), step: "moving".into(), done, of };
                        progress_cb.set_move(Some(writing));
                    },
                );
                let status = adopt::status(&data_run, Some(&local_run), Some(person_run.by()));
                (res, status)
            })
            .await;
        progress.set_move(None);
        let ms = started.elapsed().as_millis() as u64;
        match outcome {
            Ok((Ok(sum), status)) => {
                info!("job.done", kind = "adopt", job = seq, code = "ok", ms = ms);
                jobs_done.add(1);
                let changed = sum.plan == adopt::AdoptPlan::Adopt
                    && (sum.recordings > 0 || sum.terms > 0 || sum.topics > 0);
                if changed {
                    info!(
                        "identity.adopt",
                        recordings = sum.recordings,
                        terms = sum.terms,
                        code = "ok"
                    );
                    index_sync.adopted(task.person.by().to_owned()).await;
                }
                if sum.plan == adopt::AdoptPlan::Adopt {
                    let _ = results.send(Msg::LocalShelf(status)).await; // dropped: the hub has ended
                }
            }
            Ok((Err(c), _)) => {
                warn!("job.done", kind = "adopt", job = seq, code = c, ms = ms);
                warn!("identity.adopt", recordings = 0u32, terms = 0u32, code = c);
                jobs_failed.add(1);
            }
            Err(_) => {
                if tree_run.is_cancelled() {
                    return;
                }
                warn!("job.done", kind = "adopt", job = seq, code = "panic", ms = ms);
                jobs_failed.add(1);
            }
        }
    });
}

/// Writes an export off the hub as the supervised task `kind`: `write` does the IO and answers
/// with a stable code when it fails.
pub(super) fn spawn_export_write(
    tree: &Tree,
    next_seq: &Arc<AtomicU64>,
    jobs_done: &Counter,
    jobs_failed: &Counter,
    results: Tx<Msg>,
    kind: &'static str,
    write: impl FnOnce() -> Result<(), &'static str> + Send + 'static,
) {
    let seq = next_seq.fetch_add(1, Ordering::Relaxed);
    let run_tree = tree.clone();
    let jobs_done = jobs_done.clone();
    let jobs_failed = jobs_failed.clone();
    tree.spawn(kind, async move {
        info!("job.start", kind = kind, job = seq, waited_ms = 0u64);
        let started = std::time::Instant::now();
        let outcome = run_tree.blocking(kind, write).await;
        let ms = started.elapsed().as_millis() as u64;
        match outcome {
            Ok(Ok(())) => {
                info!("job.done", kind = kind, job = seq, code = "ok", ms = ms);
                jobs_done.add(1);
            }
            Ok(Err(c)) => {
                warn!("job.done", kind = kind, job = seq, code = c, ms = ms);
                jobs_failed.add(1);
                let _ = results.send(Msg::DeskFailed(c)).await; // dropped: the hub has ended
            }
            Err(_) => {
                if run_tree.is_cancelled() {
                    return;
                }
                warn!("job.done", kind = kind, job = seq, code = "panic", ms = ms);
                jobs_failed.add(1);
                let _ = results.send(Msg::DeskFailed("panic")).await; // dropped: the hub has ended
            }
        }
    });
}
