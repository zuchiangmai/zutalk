//! Local sound and timed original text on one recording clock.

use super::index::Reader;
use super::query::{ViewEngine, ViewKind};
use crate::capture::tape::{self, BLOCK_MS};
use crate::record::levels::{self, Level};
use crate::record::shelf::About;
use crate::rt::supervise::Tree;
use serde::Serialize;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use ts_rs::TS;
use zutalk_log::warn;

/// A narrow reader still has room for about two pixels per column.
const MAX_BINS: u32 = 180;
/// Match the live monitor's sustained-sound window, ignoring isolated transients.
const REVIEW_MS: u32 = 20_000;
/// A pause between phrases ends the run instead of accumulating separate noises.
const PAUSE_MS: u32 = 1_500;
/// At most eight times 48,000 level cells (under 4.4 MiB), never decoded samples.
const RECENT_RECORDINGS: usize = 8;

/// Zero-based transcript position and stable line identity in the selected take.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct OverviewAnchor {
    pub seq: u32,
    pub key: String,
}

/// Presence of sound, original text, and explicit gaps are independent observations.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct OverviewBin {
    pub rms: u16,
    pub seen: bool,
    pub words: bool,
    pub lost: bool,
    pub review: bool,
    pub anchor: Option<OverviewAnchor>,
}

/// Bounded projection. Missing samples remain unknown even where there is text.
/// The last text time excludes gap markers and is independent of audio availability.
/// A gap or sustained sound after it can fall within the very same display bin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct RecordingOverview {
    pub id: String,
    pub take: u32,
    pub duration: u32,
    pub width: u32,
    pub pending: bool,
    pub last_text_ms: Option<u32>,
    pub tail_needs_review: bool,
    pub bins: Vec<OverviewBin>,
}

struct Job {
    id: String,
    duration: u32,
    revision: u64,
    tree: Tree,
    result: Option<Option<Arc<Vec<Level>>>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.tree.cancel();
    }
}

/// Recent completed envelopes, with at most one pending decode at the back.
#[derive(Clone, Default)]
pub(super) struct Envelope(Arc<Mutex<VecDeque<Job>>>);

impl Envelope {
    pub(super) fn clear(&self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }

    pub(super) fn forget(&self, id: &str) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).retain(|job| job.id != id);
    }

    fn request(
        &self,
        engine: ViewEngine,
        tree: &Tree,
        dir: PathBuf,
        id: &str,
        duration: u32,
    ) -> Option<Option<Arc<Vec<Level>>>> {
        let revision = tape::revision(&dir).unwrap_or_else(|_| {
            warn!("overview.failed", code = "audio.file.open");
            None
        });
        let mut jobs = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        jobs.retain(|job| {
            if job.id == id {
                job.duration == duration && Some(job.revision) == revision
            } else {
                matches!(job.result, Some(Some(_)))
            }
        });
        let Some(revision) = revision else {
            return Some(None);
        };
        if let Some(index) = jobs.iter().position(|job| job.id == id)
            && let Some(job) = jobs.remove(index)
        {
            let result = job.result.clone();
            jobs.push_back(job);
            return result;
        }
        if jobs.len() == RECENT_RECORDINGS {
            jobs.pop_front();
        }
        let worker = tree.child("overview");
        jobs.push_back(Job {
            id: id.to_owned(),
            duration,
            revision,
            tree: worker.clone(),
            result: None,
        });
        let target = self.clone();
        let id = id.to_owned();
        let runner = worker.clone();
        worker.spawn("overview", async move {
            let read_id = id.clone();
            let guard = runner.clone();
            let result = runner
                .blocking("overview.audio", move || levels::read(&dir, &read_id, duration, guard))
                .await;
            let mut jobs = target.0.lock().unwrap_or_else(PoisonError::into_inner);
            if runner.is_cancelled() {
                return;
            }
            let Some(job) = jobs.back_mut().filter(|j| j.id == id) else { return };
            job.result = Some(match result {
                Ok(Ok(data)) => Some(Arc::new(data)),
                Ok(Err(code)) => {
                    warn!("overview.failed", code = code);
                    None
                }
                Err(_) => {
                    warn!("overview.failed", code = "panic");
                    None
                }
            });
            drop(jobs);
            engine.invalidate(ViewKind::Recording, Some(id));
        });
        None
    }
}

/// Requests audio off the view path. Always rebuild text coverage from the selected take.
pub(super) fn project(
    engine: ViewEngine,
    tree: &Tree,
    envelope: &Envelope,
    reader: &Reader,
    dir: PathBuf,
    request: (String, u32, &About),
) -> Result<RecordingOverview, &'static str> {
    let (id, take, about) = request;
    let duration = about.length_ms;
    let step = levels::step(duration);
    let cells = duration.div_ceil(step);
    let stride = cells.div_ceil(MAX_BINS);
    let width = step * stride;
    let mut bins = vec![OverviewBin::default(); duration.div_ceil(width) as usize];
    let mut cover = vec![0i32; cells as usize + 1];
    let mut last_text_ms = None;
    let mut last_issue_ms = 0;
    reader.overview_lines(&id, take, |t0, t1, seq, key, gap| {
        if t0 >= duration || t1 <= t0 {
            return;
        }
        let end = t1.min(duration);
        if gap {
            last_issue_ms = last_issue_ms.max(end);
        } else {
            last_text_ms = last_text_ms.max(Some(end));
        }
        cover[(t0 / step) as usize] += 1;
        cover[end.div_ceil(step) as usize] -= 1;
        for bin in &mut bins[(t0 / width) as usize..end.div_ceil(width) as usize] {
            if bin.anchor.is_none() || (gap && !bin.lost) {
                bin.anchor = Some(OverviewAnchor { seq, key: key.to_owned() });
            }
            bin.lost |= gap;
            bin.words |= !gap;
        }
    })?;
    let sample = envelope.request(engine, tree, dir, &id, duration);
    let pending = sample.is_none();
    if let Some(Some(levels)) = sample {
        let live_draft = take == 0
            && !about.record_only
            && !about.moved
            && matches!(about.source.as_str(), "mic" | "system" | "both")
            && !about.shown.is_empty();
        let review_sound = last_text_ms.is_some() || live_draft;
        let mut depth = 0;
        let mut start = None;
        let mut active = 0u32;
        let mut pause = 0u32;
        for (i, level) in levels.iter().enumerate() {
            depth += cover[i];
            let col = i / stride as usize;
            let bin = &mut bins[col];
            bin.seen |= level.blocks > 0;
            bin.rms = bin.rms.max(level.peak);
            pause = if level.active == 0 { pause + step } else { 0 };
            if !review_sound || depth > 0 || level.blocks == 0 || pause >= PAUSE_MS {
                start = None;
                active = 0;
                continue;
            }
            if level.active == 0 {
                continue;
            }
            let from = *start.get_or_insert(col);
            active += level.active * BLOCK_MS;
            if active >= REVIEW_MS {
                last_issue_ms = last_issue_ms.max(((i as u32 + 1) * step).min(duration));
                for b in &mut bins[from..=col] {
                    b.review = true;
                }
                start = Some(col);
            }
        }
    }
    let tail_needs_review = last_text_ms.is_some_and(|last| last_issue_ms > last);
    Ok(RecordingOverview {
        id,
        take,
        duration,
        width,
        pending,
        last_text_ms,
        tail_needs_review,
        bins,
    })
}
