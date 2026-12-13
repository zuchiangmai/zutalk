//! A chronological index of observed transitions. Correlation happens only after sorting.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use time::OffsetDateTime;
use ts_rs::TS;

/// At most a few hundred KiB even when every row of both rotating logs is a retry.
const MAX_TIMELINE_EVENTS: usize = 512;
/// Six short rows fit in the expanded file card without putting a history in State.
const PREVIEW_EVENTS: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub enum DiagnosticKind {
    Reconnecting,
    OpenFailed,
    Delayed,
    Disconnected,
    Gap,
    Restored,
    RefineFailed,
    Refined,
    LogLost,
}

/// Only presentation fields cross into the webview. Recording IDs stay in the ZIP.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct DiagnosticMoment {
    #[ts(type = "number")]
    pub t_ms: u64,
    pub kind: DiagnosticKind,
    pub lane: Option<u32>,
    pub why: Option<String>,
    pub gap_ms: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct DiagnosticPreview {
    pub included: u32,
    pub omitted: u32,
    pub recent: Vec<DiagnosticMoment>,
}

impl DiagnosticPreview {
    pub(super) fn valid(&self) -> bool {
        self.included as usize <= MAX_TIMELINE_EVENTS
            && self.recent.len() <= PREVIEW_EVENTS.min(self.included as usize)
            && self.recent.iter().all(|item| {
                super::timestamp(item.t_ms).is_ok() && item.why.as_deref().is_none_or(is_token)
            })
    }
}

fn is_token(s: &str) -> bool {
    !s.is_empty() && zutalk_log::is_plain(s) && !s.contains(['/', ':'])
}

#[derive(Serialize)]
struct Entry {
    utc: String,
    t_ms: u64,
    seq: u64,
    event: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    rec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lane: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    t0_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    t1_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    n: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<DiagnosticKind>,
    #[serde(skip)]
    segment: u32,
}

#[derive(Default)]
pub(super) struct Timeline {
    rows: BTreeMap<(u64, u64, u32), Entry>,
    omitted: u32,
    segment: u32,
}

#[derive(Serialize)]
pub(super) struct Index {
    incomplete: bool,
    omitted: u32,
    entries: Vec<Entry>,
}

impl Timeline {
    pub(super) fn discontinuity(&mut self) {
        self.segment += 1;
    }

    pub(super) fn observe(
        &mut self,
        event: &str,
        ms: u64,
        at: OffsetDateTime,
        fields: &Map<String, Value>,
    ) {
        if !matches!(
            event,
            "app.start"
                | "recording.start"
                | "recording.end"
                | "log.lost"
                | "lane.link"
                | "lane.open"
                | "lane.kick"
                | "lane.reconnect"
                | "lane.gap"
                | "refine.state"
        ) {
            return;
        }
        let token =
            |key: &str| fields.get(key)?.as_str().filter(|s| is_token(s)).map(str::to_owned);
        let number = |key: &str| {
            u32::try_from(fields.get(key)?.as_u64()?).ok() // dropped: out-of-range offsets and lane numbers stay only in the source log
        };
        let Some(seq) = fields.get("seq").and_then(Value::as_u64) else { return };
        let order = self.rows.len() as u32 + self.omitted;
        let key = (ms, seq, order);
        if self.rows.len() == MAX_TIMELINE_EVENTS {
            self.omitted += 1;
            if self.rows.first_key_value().is_some_and(|(first, _)| key < *first) {
                return;
            }
            self.rows.pop_first();
        }
        let utc = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            at.year(),
            u8::from(at.month()),
            at.day(),
            at.hour(),
            at.minute(),
            at.second(),
            at.millisecond()
        );
        let why = match event {
            "lane.open" | "recording.end" => token("code"),
            _ => token("why"),
        };
        self.rows.insert(
            key,
            Entry {
                utc,
                t_ms: ms,
                seq,
                event: event.to_owned(),
                rec: token("rec"),
                lane: number("lane"),
                from: token("from"),
                to: token("to"),
                why,
                t0_ms: number("t0_ms"),
                t1_ms: number("t1_ms"),
                n: fields.get("n").and_then(Value::as_u64),
                kind: None,
                segment: self.segment,
            },
        );
    }

    pub(super) fn finish(self, incomplete: bool) -> (Index, DiagnosticPreview) {
        let mut entries: Vec<_> = self.rows.into_values().collect();
        let mut context = Context::default();
        for row in &mut entries {
            row.kind = context.classify(row);
        }
        let mut recent: Vec<_> = entries
            .iter()
            .rev()
            .filter_map(|row| {
                let kind = row.kind?;
                let gap_ms = if kind == DiagnosticKind::Gap {
                    row.t1_ms.zip(row.t0_ms).and_then(|(end, start)| end.checked_sub(start))
                } else {
                    None
                };
                Some(DiagnosticMoment {
                    t_ms: row.t_ms,
                    kind,
                    lane: row.lane,
                    why: row.why.clone(),
                    gap_ms,
                })
            })
            .take(PREVIEW_EVENTS)
            .collect();
        recent.reverse();
        let preview =
            DiagnosticPreview { included: entries.len() as u32, omitted: self.omitted, recent };
        (Index { incomplete, omitted: self.omitted, entries }, preview)
    }
}

#[derive(Default)]
struct Context {
    segment: u32,
    recording: Option<String>,
    affected: BTreeSet<u32>,
    failed: BTreeSet<String>,
}

impl Context {
    fn classify(&mut self, row: &mut Entry) -> Option<DiagnosticKind> {
        use DiagnosticKind::*;
        if self.segment != row.segment || matches!(row.event.as_str(), "app.start" | "log.lost") {
            *self = Self { segment: row.segment, ..Self::default() };
        }
        match row.event.as_str() {
            "log.lost" => Some(LogLost),
            "recording.start" | "recording.end" => {
                self.affected.clear();
                self.recording =
                    if row.event == "recording.start" { row.rec.clone() } else { None };
                None
            }
            "refine.state" => match row.to.as_deref() {
                Some("Failed") => {
                    if let Some(id) = &row.rec {
                        self.failed.insert(id.clone());
                    }
                    Some(RefineFailed)
                }
                Some("Refined") if self.failed.remove(row.rec.as_ref()?) => Some(Refined),
                _ => None,
            },
            event if event.starts_with("lane.") => {
                row.rec = self.recording.clone();
                let kind = match (event, row.to.as_deref()) {
                    ("lane.open", _) if row.why.as_deref().is_some_and(|s| s != "ok") => OpenFailed,
                    ("lane.kick" | "lane.reconnect", _) => Reconnecting,
                    ("lane.link", Some("Connecting"))
                        if matches!(row.from.as_deref(), Some("Live" | "Behind")) =>
                    {
                        Reconnecting
                    }
                    ("lane.link", Some("Behind")) => Delayed,
                    ("lane.link", Some("Stopped")) => {
                        if row.why.as_deref() == Some("done") {
                            self.affected.remove(&row.lane?);
                            return None;
                        }
                        Disconnected
                    }
                    ("lane.gap", _) => Gap,
                    ("lane.link", Some("Live")) => {
                        return self.affected.remove(&row.lane?).then_some(Restored);
                    }
                    _ => return None,
                };
                if let Some(lane) = row.lane {
                    self.affected.insert(lane);
                }
                Some(kind)
            }
            _ => None,
        }
    }
}
