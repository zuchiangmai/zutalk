//! What may leave a device: a table of events and, for each, the fields that go with it. The
//! sink offers every line to the table; what a row admits is put in a bounded queue beside the
//! file, never waited for. A line read back from a file passes the same table.

use crate::line::{Line, Value};
use crate::{Level, REPORTABLE_ERRORS, is_plain};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};

/// Events waiting for whoever reports them: a start and a burst of failures fit; a storm does
/// not, and what has no room is dropped and counted (`Tap::lost`).
pub const TAP_QUEUE_EVENTS: usize = 512;

/// One event that may be reported: its code, the least level an occurrence must have, the
/// fields that go with it and no others, and, if only some occurrences go, the field and the
/// values it must have.
#[derive(Debug)]
pub struct Reportable {
    pub event: &'static str,
    pub least: Level,
    pub fields: &'static [&'static str],
    pub only: Option<(&'static str, &'static [&'static str])>,
}

const fn row(
    event: &'static str,
    least: Level,
    fields: &'static [&'static str],
    only: Option<(&'static str, &'static [&'static str])>,
) -> Reportable {
    Reportable { event, least, fields, only }
}

/// Every event that may leave a device with an install's number, and nothing else does:
/// failures, crashes, stalls, a start and a day's heartbeat. A recording's id, a window's
/// label and a count of what a person keeps are in no row.
pub const TELEMETRY: &[Reportable] = &[
    row("app.start", Level::Info, &["version", "os", "arch"], None),
    row("app.active", Level::Info, &["day"], None),
    row("app.panic", Level::Error, &["thread", "file", "line"], None),
    row("app.unclean_exit", Level::Warn, &["version", "panicked", "events"], None),
    row("task.end", Level::Error, &["tree", "task", "code", "ran_ms"], Some(("code", &["panic"]))),
    row("thread.end", Level::Error, &["thread", "code", "ran_ms"], Some(("code", &["panic"]))),
    row("job.done", Level::Warn, &["kind", "code", "ms"], Some(("code", &["panic"]))),
    row("part.gave_up", Level::Error, &["part", "why", "n"], None),
    row("keep.lost", Level::Warn, &["part", "n", "why"], None),
    row("notice.said", Level::Info, &["code"], Some(("code", REPORTABLE_ERRORS))),
    row("index.open", Level::Warn, &["mode", "why"], None),
    row("capture.source.ended", Level::Error, &["source", "why"], None),
    row("capture.end", Level::Error, &["why"], None),
    row("recording.end", Level::Error, &["code", "ms"], None),
    row("judge.verdict", Level::Error, &["stage", "lane", "from", "to", "why", "action"], None),
    row(
        "stall.snapshot",
        Level::Warn,
        &["snap", "stage", "lane", "health", "why", "idle_ms"],
        None,
    ),
    row("shell.main_thread.stalled", Level::Warn, &["waited_ms"], None),
    row("shell.main_thread.back", Level::Info, &["stalled_ms"], None),
];

/// The row of an event that may be reported; `None` for every other event.
pub fn reportable(event: &str) -> Option<&'static Reportable> {
    TELEMETRY.iter().find(|row| row.event == event)
}

impl Reportable {
    /// The name of a field this event may be reported with, as the table writes it.
    pub fn field(&self, name: &str) -> Option<&'static str> {
        self.fields.iter().copied().find(|field| *field == name)
    }

    /// Whether these fields meet what the row asks of an occurrence (`only`).
    pub fn meets<'a>(&self, mut fields: impl Iterator<Item = (&'a str, &'a Value)>) -> bool {
        let Some((name, values)) = self.only else { return true };
        fields.any(|(field, value)| {
            field == name && matches!(value, Value::Text(text) if values.contains(&text.as_str()))
        })
    }

    /// What of one occurrence may be reported: the row's fields, in the order said, each a
    /// number, a boolean or plain text. `None`: this occurrence stays on the device.
    pub fn admit<'a>(
        &self,
        level: Level,
        fields: impl Iterator<Item = (&'a str, &'a Value)> + Clone,
    ) -> Option<Vec<(&'static str, Value)>> {
        if !self.least.keeps(level) || !self.meets(fields.clone()) {
            return None;
        }
        Some(
            fields
                .filter_map(|(name, value)| Some((self.field(name)?, value)))
                .filter(|(_, value)| match value {
                    Value::Text(text) => is_plain(text) && text != "!",
                    Value::F64(n) => n.is_finite(),
                    Value::U64(_) | Value::I64(_) | Value::Bool(_) => true,
                })
                .map(|(name, value)| (name, value.clone()))
                .collect(),
        )
    }
}

/// One event as it may be reported: when it was said and the number of its line in the log,
/// its level, its code, and the fields its row admits.
#[derive(Clone, Debug, PartialEq)]
pub struct Reported {
    pub t_ms: u64,
    pub seq: u64,
    pub level: Level,
    pub event: &'static str,
    pub fields: Vec<(&'static str, Value)>,
}

impl Reported {
    pub(crate) fn of(line: &Line, t_ms: u64, seq: u64) -> Option<Reported> {
        let row = reportable(line.code)?;
        let fields = row.admit(line.level, line.fields.iter().map(|(name, value)| (*name, value)));
        Some(Reported { t_ms, seq, level: line.level, event: row.event, fields: fields? })
    }

    /// The event in one line of a log file, if its row admits it. A line that is not one of
    /// ours, or that no row admits, is `None`.
    pub fn read(line: &str) -> Option<Reported> {
        let serde_json::Value::Object(said) = serde_json::from_str(line).ok()? else { return None };
        let row = reportable(said.get("event")?.as_str()?)?;
        let level = Level::from_code(said.get("level")?.as_str()?)?;
        let (t_ms, seq) = (said.get("t_ms")?.as_u64()?, said.get("seq")?.as_u64()?);
        let fields: Vec<(&str, Value)> = said
            .iter()
            .filter_map(|(name, value)| {
                let value = match value {
                    serde_json::Value::Bool(b) => Value::Bool(*b),
                    serde_json::Value::String(text) => Value::Text(text.clone()),
                    serde_json::Value::Number(n) => match (n.as_u64(), n.as_i64(), n.as_f64()) {
                        (Some(n), _, _) => Value::U64(n),
                        (_, Some(n), _) => Value::I64(n),
                        (_, _, Some(n)) => Value::F64(n),
                        _ => return None,
                    },
                    _ => return None,
                };
                Some((name.as_str(), value))
            })
            .collect();
        let fields = row.admit(level, fields.iter().map(|(name, value)| (*name, value)))?;
        Some(Reported { t_ms, seq, level, event: row.event, fields })
    }
}

/// Where the sink puts what may be reported.
pub(crate) struct Feed {
    tx: SyncSender<Reported>,
    lost: Arc<AtomicU64>,
}

impl Feed {
    pub(crate) fn offer(&self, line: &Line, t_ms: u64, seq: u64) {
        let Some(reported) = Reported::of(line, t_ms, seq) else { return };
        if self.tx.try_send(reported).is_err() {
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The reading end of a log's reportable events: taken by whoever reports them, whenever it
/// likes. Nothing said ever waits for it.
pub struct Tap {
    rx: Mutex<Receiver<Reported>>,
    lost: Arc<AtomicU64>,
}

impl Tap {
    pub(crate) fn open() -> (Feed, Tap) {
        let (tx, rx) = sync_channel(TAP_QUEUE_EVENTS);
        let lost = Arc::new(AtomicU64::new(0));
        (Feed { tx, lost: lost.clone() }, Tap { rx: Mutex::new(rx), lost })
    }

    /// The events waiting, oldest first, at most `most` of them.
    pub fn take(&self, most: usize) -> Vec<Reported> {
        let rx = self.rx.lock().unwrap_or_else(PoisonError::into_inner);
        rx.try_iter().take(most).collect()
    }

    /// Events there was no room for, since the log started.
    pub fn lost(&self) -> u64 {
        self.lost.load(Ordering::Relaxed)
    }
}
