//! Single-flight, cancellable local inference after recording, isolated from cloud work.

use super::desk::Job;
use super::local::{ProgressBook, ProgressLane};
use super::{Desk, index_path};
use crate::ai::titles::{LocalTitles, ModelAction, TitleModelStatus};
use crate::app::core::{Config, Voice};
use crate::app::hub::Msg;
use crate::app::proto::Writing;
use crate::record::shelf::{Shelf, TitleBy, TitleCandidate};
use crate::rt::queue::Tx;
use crate::rt::stats::Counter;
use crate::rt::supervise::Tree;
use crate::view::index::Reader;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use zutalk_log::{Id, info, warn};

/// Includes cold Metal startup on the first run on a supported device.
const TITLE_TIMEOUT_MS: u64 = 12_000;
/// Sample at most twice a second so network chunks never drive interface updates.
const DOWNLOAD_PROGRESS_MS: u64 = 500;

pub(super) struct TitleTask {
    pub id: String,
    pub manual: bool,
    pub shelf: Arc<Shelf>,
    pub work_tree: Tree,
    pub desk: Desk<Job>,
    pub progress: Arc<ProgressBook>,
    pub said: Voice,
    pub next_seq: Arc<AtomicU64>,
    pub jobs_done: Counter,
    pub jobs_failed: Counter,
}

#[derive(Default)]
struct Jobs {
    status: TitleModelStatus,
    managing: Option<(ModelAction, CancellationToken)>,
    recording: usize,
    active: Option<(String, CancellationToken)>,
    waiting: Option<(TitleTask, tokio::time::Instant)>,
}

impl Jobs {
    fn cancel(&mut self, id: Option<&str>) {
        if let Some((key, token)) = &self.active
            && id.is_none_or(|id| key == id)
        {
            token.cancel();
        }
        if self.waiting.as_ref().is_some_and(|(task, _)| id.is_none_or(|id| id == task.id))
            && let Some((task, _)) = self.waiting.take()
        {
            task.progress.remove(ProgressLane::Title, &task.id);
            if task.manual {
                task.said.say("titles.cancelled");
            }
        }
    }
}

pub(super) struct TitlePool {
    data: PathBuf,
    provider: Option<Arc<dyn LocalTitles>>,
    jobs: Mutex<Jobs>,
    tree: Tree,
    results: Tx<Msg>,
}

pub(super) struct RecordingGuard(Arc<TitlePool>);

impl Drop for RecordingGuard {
    fn drop(&mut self) {
        self.0.jobs.lock().unwrap_or_else(PoisonError::into_inner).recording -= 1;
    }
}

impl TitlePool {
    pub(super) fn new(config: &Config, tree: Tree, results: Tx<Msg>) -> Arc<Self> {
        let pool = Arc::new(Self {
            data: config.data.clone(),
            provider: config.title_model.clone(),
            jobs: Mutex::default(),
            tree,
            results,
        });
        if pool.provider.is_some() && pool.manage(ModelAction::Inspect).is_err() {
            warn!("titles.model", code = "titles.failed");
        }
        pool
    }

    pub(super) fn recording(self: &Arc<Self>) -> RecordingGuard {
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        jobs.recording += 1;
        jobs.cancel(None);
        RecordingGuard(self.clone())
    }

    pub(super) fn cancel(&self, id: &str) {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner).cancel(Some(id));
    }

    pub(super) fn cancel_download(&self) {
        let jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((ModelAction::Download, token)) = &jobs.managing {
            token.cancel();
        }
    }

    pub(super) fn manage(self: &Arc<Self>, action: ModelAction) -> Result<(), &'static str> {
        use TitleModelStatus::{Failed, Manual, Missing, Ready};
        let provider = self.provider.clone().ok_or("titles.unavailable")?;
        let cancel = CancellationToken::new();
        {
            let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
            if jobs.managing.is_some() {
                return Err("titles.busy");
            }
            let allowed = match action {
                ModelAction::Inspect => true,
                ModelAction::Automatic(_) => matches!(jobs.status, Ready | Manual),
                ModelAction::Download => matches!(jobs.status, Missing | Failed),
                ModelAction::Remove => matches!(jobs.status, Ready | Manual | Failed),
            };
            if !allowed {
                return Err("titles.unavailable");
            }
            jobs.cancel(None);
            jobs.managing = Some((action, cancel.clone()));
        }
        let pool = self.clone();
        self.tree.spawn("titles.model", async move {
            let mut operation = provider.manage(action, cancel);
            let mut sent = 0;
            let result = loop {
                tokio::select! {
                    biased;
                    result = &mut operation => break result,
                    () = tokio::time::sleep(Duration::from_millis(DOWNLOAD_PROGRESS_MS)),
                        if action == ModelAction::Download => {
                        let bytes = provider.downloaded_bytes();
                        if bytes > sent && pool.results.offer(Msg::TitleDownloadProgress(bytes)).is_ok() {
                            sent = bytes;
                        }
                    }
                }
            };
            let status = match result {
                Ok(status) => status,
                Err("titles.cancelled") => Missing,
                Err(code) => {
                    warn!("titles.model", code = code);
                    Failed
                }
            };
            {
                let mut jobs = pool.jobs.lock().unwrap_or_else(PoisonError::into_inner);
                jobs.status = status;
                jobs.managing = None;
            }
            let _ = pool.results.send(Msg::TitleModelChanged(status)).await; // dropped: hub ended
        });
        Ok(())
    }

    pub(super) fn enqueue(self: &Arc<Self>, task: TitleTask) -> Result<(), &'static str> {
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        if jobs.status != TitleModelStatus::Ready
            && !(task.manual && jobs.status == TitleModelStatus::Manual)
        {
            return Err("titles.unavailable");
        }
        if jobs.recording != 0 || jobs.managing.is_some() {
            return Err("titles.busy");
        }
        let queued = tokio::time::Instant::now();
        if let Some((id, token)) = &jobs.active {
            if (id == &task.id && task.manual)
                || jobs
                    .waiting
                    .as_ref()
                    .is_some_and(|(pending, _)| pending.id != task.id || pending.manual)
            {
                return Err("titles.busy");
            }
            if id == &task.id {
                token.cancel();
            }
            task.progress.queue(ProgressLane::Title, &task.id);
            jobs.waiting = Some((task, queued));
        } else {
            self.launch(&mut jobs, task, queued);
        }
        Ok(())
    }

    fn launch(self: &Arc<Self>, jobs: &mut Jobs, task: TitleTask, queued: tokio::time::Instant) {
        let token = CancellationToken::new();
        jobs.active = Some((task.id.clone(), token.clone()));
        let pool = self.clone();
        task.progress.set(
            ProgressLane::Title,
            Writing { id: task.id.clone(), step: "titling".into(), done: 0, of: 1 },
        );
        self.tree.spawn("job.titles", async move {
            let guard = Finish(pool.clone(), task.id.clone(), task.progress.clone());
            let seq = task.next_seq.fetch_add(1, Ordering::Relaxed);
            let start = tokio::time::Instant::now();
            info!(
                "job.start",
                kind = "titles",
                job = seq,
                waited_ms = queued.elapsed().as_millis() as u64
            );
            let result = tokio::select! {
                biased;
                ()=token.cancelled()=>Err("titles.cancelled"),
                result=pool.run(&task,token.clone(),start)=>result,
            };
            let ms = start.elapsed().as_millis() as u64;
            match result {
                Ok(()) => {
                    task.jobs_done.add(1);
                    info!("job.done", kind = "titles", job = seq, code = "ok", ms = ms);
                }
                Err(code) => {
                    info!(
                        "titles.done",
                        rec = Id(&task.id),
                        code = code,
                        applied = false,
                        tags = 0usize,
                        ms = ms
                    );
                    info!("job.done", kind = "titles", job = seq, code = code, ms = ms);
                    if task.manual {
                        task.said.say(code);
                    }
                    if !matches!(
                        code,
                        "titles.cancelled"
                            | "titles.empty"
                            | "titles.stale"
                            | "titles.manual"
                            | "recording.gone"
                    ) {
                        task.jobs_failed.add(1);
                    }
                }
            }
            drop(guard);
        });
    }

    async fn run(
        &self,
        task: &TitleTask,
        cancel: CancellationToken,
        start: tokio::time::Instant,
    ) -> Result<(), &'static str> {
        let shelf = task.shelf.clone();
        let id = task.id.clone();
        let manual = task.manual;
        let path = index_path(&self.data, shelf.by());
        let (before, sample) = task
            .work_tree
            .blocking("titles.read", move || {
                let about =
                    shelf.about(&id).map_err(|_| "titles.failed")?.ok_or("recording.gone")?.about;
                if !manual && !about.title.trim().is_empty() && about.title_by != TitleBy::Opening {
                    return Err("titles.manual");
                }
                let sample = Reader::open(&path)
                    .and_then(|reader| reader.title_excerpt(&id, about.take))
                    .map_err(|_| "titles.failed")?;
                if sample.text.is_empty() {
                    return Err("titles.empty");
                }
                Ok((about, sample))
            })
            .await
            .map_err(|_| "titles.cancelled")??;
        let provider = self.provider.as_ref().ok_or("titles.unavailable")?;
        let meta = tokio::time::timeout(
            Duration::from_millis(TITLE_TIMEOUT_MS),
            provider.generate(sample),
        )
        .await
        .map_err(|_| "titles.failed")??;
        let mut candidates: Vec<_> = meta
            .titles
            .iter()
            .map(|text| TitleCandidate { by: TitleBy::Ai, text: text.clone() })
            .collect();
        let original = if matches!(before.title_by, TitleBy::File | TitleBy::Event) {
            Some(TitleCandidate { by: before.title_by, text: before.title.clone() })
        } else {
            before
                .title_candidates
                .iter()
                .find(|c| matches!(c.by, TitleBy::File | TitleBy::Event))
                .cloned()
        };
        if let Some(c) = original
            && !c.text.is_empty()
            && !candidates.iter().any(|x| x.text == c.text)
        {
            candidates.push(c);
        }
        let (done, rx) = oneshot::channel();
        task.desk
            .send(Job::ApplyTitles {
                id: task.id.clone(),
                shelf_by: task.shelf.by().to_owned(),
                before: Box::new(before),
                cancel,
                titles: meta.titles,
                tags: meta.tags,
                candidates,
                elapsed_ms: start.elapsed().as_millis() as u64,
                done,
            })
            .await
            .map_err(|_| "titles.cancelled")?;
        rx.await.map_err(|_| "titles.cancelled")?
    }
}

struct Finish(Arc<TitlePool>, String, Arc<ProgressBook>);

impl Drop for Finish {
    fn drop(&mut self) {
        let mut jobs = self.0.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        self.2.remove(ProgressLane::Title, &self.1);
        jobs.active = None;
        if let Some((next, queued)) = jobs.waiting.take()
            && !self.0.tree.is_cancelled()
        {
            self.0.launch(&mut jobs, next, queued);
        }
    }
}
