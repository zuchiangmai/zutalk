//! Client telemetry outbox, random install number, crash backfill, daily active heartbeat,
//! and legacy anonymous error counts for upgraded installs that have not yet confirmed v2.
//!
//! Pure state transitions live in [`Outbox`], [`LegacyCounts`], and [`reporting_mode`] with
//! wall-clock time handed in as a parameter. Disk and HTTP IO run only inside the supervised
//! `telemetry.report` task on the `work` tree, never on the hub or capture path.

use super::proto::{Notices, Setup, State};
use crate::capture::clock::wall_ms;
use crate::rt::{signal::Reading, supervise::Tree};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use zutalk_log::{
    Id, Level, REPORTABLE_ERRORS, Reported, TAP_QUEUE_EVENTS, Tap, Value, info, warn,
};

/// Milliseconds in one UTC day.
pub const DAY_MS: u64 = 86_400_000;
/// Maximum events kept in memory before dropping the oldest and incrementing `dropped`.
pub const OUTBOX_MAX_EVENTS: usize = 512;
/// Maximum estimated serialized payload bytes kept in memory.
pub const OUTBOX_MAX_BYTES: usize = 64 * 1024;
/// Maximum bytes persisted in `<data>/telemetry/outbox.jsonl` while offline or backing off.
pub const SPOOL_MAX_BYTES: usize = 256 * 1024;
/// Drop buffered events older than seven days so stale outages do not flood on reconnect.
pub const SPOOL_MAX_AGE_MS: u64 = 7 * DAY_MS;
/// Maximum events sent in one `/v1/telemetry` batch (matches server `BATCH_MAX_EVENTS`).
pub const BATCH_MAX_EVENTS: usize = 200;
/// Maximum JSON bytes sent in one `/v1/telemetry` batch (matches server `BATCH_MAX_BYTES`).
pub const BATCH_MAX_BYTES: usize = 32 * 1024;
/// Normal batch flush interval when no error or crash event is waiting.
pub const FLUSH_NORMAL_MS: u64 = 60_000;
/// Expedited flush delay when an error, panic, stall, or unclean-exit event is queued.
pub const FLUSH_URGENT_MS: u64 = 5_000;
/// How often the reporting task drains the bounded log tap.
pub const TAP_POLL_MS: u64 = 1_000;
/// First backoff delay after a failed telemetry send (1 minute).
pub const BACKOFF_FIRST_MS: u64 = 60_000;
/// Second backoff delay after consecutive failed sends (5 minutes).
pub const BACKOFF_SECOND_MS: u64 = 300_000;
/// Maximum backoff delay after repeated failed sends (30 minutes).
pub const BACKOFF_MAX_MS: u64 = 1_800_000;
/// HTTP timeout for telemetry, forget, and legacy error requests.
pub const REPORT_TIMEOUT_MS: u64 = 5_000;
/// Maximum tail bytes scanned from `zutalk.jsonl` when backfilling after an unclean exit.
pub const CRASH_SCAN_MAX_BYTES: u64 = 512 * 1024;
/// Maximum events backfilled from one crashed session.
pub const CRASH_BACKFILL_MAX_EVENTS: usize = 64;
/// Random bytes in an install number (128 bits = 32 lowercase hex digits).
const INSTALL_ID_BYTES: usize = 16;
/// Random bytes in a session number (32 bits = 8 lowercase hex digits).
const SESSION_ID_BYTES: usize = 4;
/// Fixed JSON wrapper headroom reserved when sizing one `/v1/telemetry` batch.
const BATCH_ENVELOPE_BYTES: usize = 256;

/// How this install currently reports, derived purely from [`Setup`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportingMode {
    /// Telemetry is off: delete install ID and local buffer, send nothing.
    Off,
    /// Upgraded user who has not yet confirmed v2 consent: legacy `/v1/errors` counts only.
    Legacy,
    /// Confirmed v2 telemetry: random install ID + allowlisted events to `/v1/telemetry`.
    Telemetry,
}

/// Pure consent decision for `setup`: active unless explicitly turned off.
pub fn reporting_mode(setup: &Setup) -> ReportingMode {
    if setup.error_reporting == Some(false) { ReportingMode::Off } else { ReportingMode::Telemetry }
}

/// Reporting transport and cadence port configured on [`crate::app::core::Config`].
pub struct TelemetryConfig {
    /// Target origin (e.g. `https://zutalk.exe.xyz`), or `None` to disable the reporting task.
    pub origin: Option<String>,
    /// Optional log tap feeding allowlisted events from `zutalk_log`.
    pub tap: Option<Tap>,
    pub poll_ms: u64,
    pub flush_normal_ms: u64,
    pub flush_urgent_ms: u64,
    pub backoff_ms: [u64; 3],
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            origin: None,
            tap: None,
            poll_ms: TAP_POLL_MS,
            flush_normal_ms: FLUSH_NORMAL_MS,
            flush_urgent_ms: FLUSH_URGENT_MS,
            backoff_ms: [BACKOFF_FIRST_MS, BACKOFF_SECOND_MS, BACKOFF_MAX_MS],
        }
    }
}

impl TelemetryConfig {
    /// Production configuration: active only in release builds with an `https://` origin.
    pub fn production(origin: &str, tap: Option<Tap>) -> Self {
        let active = !cfg!(debug_assertions) && origin.starts_with("https://");
        Self { origin: active.then(|| origin.to_owned()), tap, ..Self::default() }
    }

    /// Test configuration pointing at a local mock server with explicit fast cadences.
    pub fn for_test(
        origin: impl Into<String>,
        tap: Option<Tap>,
        poll_ms: u64,
        flush_normal_ms: u64,
        flush_urgent_ms: u64,
        backoff_ms: [u64; 3],
    ) -> Self {
        Self {
            origin: Some(origin.into()),
            tap,
            poll_ms,
            flush_normal_ms,
            flush_urgent_ms,
            backoff_ms,
        }
    }
}

/// Whether `text` is lowercase hexadecimal of exactly `len` characters.
pub fn is_hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn random_hex(bytes_len: usize) -> Option<String> {
    let mut bytes = vec![0u8; bytes_len];
    getrandom::fill(&mut bytes).ok()?;
    let mut out = String::with_capacity(bytes_len * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}"); // dropped: formatting into String is infallible
    }
    Some(out)
}

/// Directory holding telemetry-only state, separate from `settings.json`, logs, and diagnostics.
pub fn telemetry_dir(data: &Path) -> PathBuf {
    data.join("telemetry")
}

/// Path to the random 128-bit install number file (`<data>/telemetry/install`).
pub fn install_path(data: &Path) -> PathBuf {
    telemetry_dir(data).join("install")
}

/// Path to the bounded offline event buffer (`<data>/telemetry/outbox.jsonl`).
pub fn outbox_path(data: &Path) -> PathBuf {
    telemetry_dir(data).join("outbox.jsonl")
}

/// Path to the active-session marker used to detect crashes and unclean exits on next boot.
pub fn running_path(data: &Path) -> PathBuf {
    telemetry_dir(data).join("running")
}

/// Path to the last UTC day number for which `app.active` was emitted.
pub fn active_day_path(data: &Path) -> PathBuf {
    telemetry_dir(data).join("active_day")
}

/// Reads the current install number if present and valid 32-digit lowercase hex.
pub fn read_install_id(data: &Path) -> Option<String> {
    let raw = fs::read_to_string(install_path(data)).ok()?;
    let trimmed = raw.trim();
    is_hex(trimmed, INSTALL_ID_BYTES * 2).then(|| trimmed.to_owned())
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&tmp, path)
}

/// Reads the existing install number or generates and persists a fresh random 128-bit number.
pub fn ensure_install_id(data: &Path) -> Option<String> {
    if let Some(existing) = read_install_id(data) {
        return Some(existing);
    }
    let fresh = random_hex(INSTALL_ID_BYTES)?;
    write_private(&install_path(data), fresh.as_bytes()).ok()?;
    Some(fresh)
}

/// Deletes the install number, offline outbox, session marker, and daily heartbeat state.
/// Returns the previous install number, if any, so the caller can request server deletion.
pub fn purge_local_state(data: &Path) -> Option<String> {
    let previous = read_install_id(data);
    for path in [install_path(data), outbox_path(data), running_path(data), active_day_path(data)] {
        let _ = fs::remove_file(path); // dropped: absent files are already purged
    }
    previous
}

/// Removes the unclean-exit marker during clean application shutdown.
pub fn mark_clean_exit(data: &Path) {
    let _ = fs::remove_file(running_path(data)); // dropped: absent when telemetry was off
}

/// Persisted marker of an active telemetry session; its presence on next boot indicates crash
/// or abrupt termination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningMarker {
    pub session: String,
    pub version: String,
    pub started_ms: u64,
    pub last_seq: u64,
}

fn read_running_marker(data: &Path) -> Option<RunningMarker> {
    let raw = fs::read(running_path(data)).ok()?;
    let marker: RunningMarker = serde_json::from_slice(&raw).ok()?;
    is_hex(&marker.session, SESSION_ID_BYTES * 2).then_some(marker)
}

fn write_running_marker(data: &Path, marker: &RunningMarker) {
    if let Ok(bytes) = serde_json::to_vec(marker) {
        let _ = write_private(&running_path(data), &bytes); // dropped: best-effort crash marker
    }
}

fn read_active_day(data: &Path) -> Option<u64> {
    fs::read_to_string(active_day_path(data)).ok()?.trim().parse::<u64>().ok()
}

fn write_active_day(data: &Path, day: u64) {
    let _ = write_private(&active_day_path(data), day.to_string().as_bytes()); // dropped: best-effort heartbeat stamp
}

/// Result of scanning the previous run's log tail after an unclean exit.
#[derive(Debug, Default, PartialEq)]
pub struct UncleanScan {
    pub panicked: bool,
    pub events: Vec<Reported>,
}

fn is_backfill_event(reported: &Reported) -> bool {
    matches!(reported.level, Level::Error | Level::Warn)
        && reported.event != "app.unclean_exit"
        && reported.event != "app.active"
        && reported.event != "app.start"
}

/// Scans the bounded tail of `<logs>/zutalk.jsonl` for allowlisted error/crash/stall events
/// written after `prev.started_ms` (and before the next `app.start`).
pub fn scan_unclean_exit(logs_dir: &Path, prev: &RunningMarker) -> UncleanScan {
    let path = logs_dir.join("zutalk.jsonl");
    let Ok(mut file) = fs::File::open(path) else {
        return UncleanScan::default();
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return UncleanScan::default();
    };
    let offset = len.saturating_sub(CRASH_SCAN_MAX_BYTES);
    if offset > 0 && file.seek(SeekFrom::Start(offset)).is_err() {
        return UncleanScan::default();
    }
    let mut raw = String::new();
    let _ = file.read_to_string(&mut raw); // dropped: partial tail read still yields valid lines
    let mut lines = raw.lines();
    if offset > 0 {
        let _ = lines.next(); // dropped: discard partial leading line after byte seek
    }
    let mut out = UncleanScan::default();
    let mut saw_prev_start = false;
    for line in lines {
        let Some(reported) = Reported::read(line) else {
            continue;
        };
        if reported.event == "app.start" {
            if reported.t_ms > prev.started_ms.saturating_add(1_000) && saw_prev_start {
                break;
            }
            if reported.t_ms + 5_000 >= prev.started_ms {
                saw_prev_start = true;
            }
            continue;
        }
        if reported.t_ms < prev.started_ms {
            continue;
        }
        if reported.seq <= prev.last_seq && reported.event != "app.panic" {
            continue;
        }
        if reported.event == "app.panic" {
            out.panicked = true;
        }
        if is_backfill_event(&reported) {
            if out.events.len() >= CRASH_BACKFILL_MAX_EVENTS {
                out.events.remove(0);
            }
            out.events.push(reported);
        }
    }
    out
}

/// Wire JSON representation of one allowlisted event inside `/v1/telemetry`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireEvent {
    pub t_ms: u64,
    pub seq: u64,
    pub event: String,
    pub f: BTreeMap<String, serde_json::Value>,
}

impl WireEvent {
    fn from_reported(reported: &Reported) -> Self {
        let mut f = BTreeMap::new();
        for (name, val) in &reported.fields {
            let json = match val {
                Value::U64(n) => serde_json::Value::from(*n),
                Value::I64(n) => serde_json::Value::from(*n),
                Value::F64(n) => serde_json::Number::from_f64(*n)
                    .map_or(serde_json::Value::Null, serde_json::Value::Number),
                Value::Bool(b) => serde_json::Value::from(*b),
                Value::Text(s) => serde_json::Value::from(s.as_str()),
            };
            if !json.is_null() {
                f.insert((*name).to_owned(), json);
            }
        }
        Self { t_ms: reported.t_ms, seq: reported.seq, event: reported.event.to_owned(), f }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SpooledLine {
    session: String,
    urgent: bool,
    event: WireEvent,
}

#[derive(Debug, Clone)]
struct QueuedEvent {
    session: String,
    urgent: bool,
    bytes: usize,
    event: WireEvent,
}

fn is_urgent(reported: &Reported) -> bool {
    reported.level == Level::Error
        || matches!(
            reported.event,
            "app.panic" | "app.unclean_exit" | "stall.snapshot" | "shell.main_thread.stalled"
        )
}

/// Pure, bounded telemetry outbox with oldest-first eviction, urgent flush scheduling,
/// failure backoff, and JSONL offline spool encoding.
#[derive(Debug, Default)]
pub struct Outbox {
    queue: VecDeque<QueuedEvent>,
    bytes: usize,
    dropped: u32,
    urgent: bool,
    first_queued_ms: Option<u64>,
    last_flush_ms: u64,
    failures: u32,
    backoff_until_ms: u64,
}

impl Outbox {
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn dropped(&self) -> u32 {
        self.dropped
    }

    pub fn failures(&self) -> u32 {
        self.failures
    }

    pub fn backoff_until_ms(&self) -> u64 {
        self.backoff_until_ms
    }

    /// Adds losses reported by `zutalk_log::Tap` to the outgoing `dropped` counter.
    pub fn note_dropped(&mut self, count: u64) {
        self.dropped = self.dropped.saturating_add(u32::try_from(count).unwrap_or(u32::MAX));
    }

    /// Appends one allowlisted event under `session`, evicting oldest events to uphold both
    /// `OUTBOX_MAX_EVENTS` and `OUTBOX_MAX_BYTES`.
    pub fn push(&mut self, session: &str, reported: Reported, now_ms: u64) {
        if now_ms.saturating_sub(reported.t_ms) > SPOOL_MAX_AGE_MS {
            return;
        }
        let urgent = is_urgent(&reported);
        let wire = WireEvent::from_reported(&reported);
        self.push_wire(session, wire, urgent, now_ms);
    }

    fn push_wire(&mut self, session: &str, event: WireEvent, urgent: bool, now_ms: u64) {
        let Ok(encoded) = serde_json::to_vec(&event) else { return };
        let item_bytes = encoded.len().saturating_add(1);
        if item_bytes > OUTBOX_MAX_BYTES {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        while self.queue.len() >= OUTBOX_MAX_EVENTS
            || self.bytes.saturating_add(item_bytes) > OUTBOX_MAX_BYTES
        {
            let Some(oldest) = self.queue.pop_front() else { break };
            self.bytes = self.bytes.saturating_sub(oldest.bytes);
            self.dropped = self.dropped.saturating_add(1);
        }
        if self.queue.is_empty() {
            self.first_queued_ms = Some(now_ms);
        }
        self.bytes = self.bytes.saturating_add(item_bytes);
        self.urgent |= urgent;
        self.queue.push_back(QueuedEvent {
            session: session.to_owned(),
            urgent,
            bytes: item_bytes,
            event,
        });
    }

    /// Whether a batch should be attempted at `now_ms`.
    pub fn is_due(&self, now_ms: u64, normal_ms: u64, urgent_ms: u64) -> bool {
        if self.queue.is_empty() || now_ms < self.backoff_until_ms {
            return false;
        }
        let delay = if self.urgent { urgent_ms } else { normal_ms };
        let anchor = self.first_queued_ms.unwrap_or(now_ms).max(self.last_flush_ms);
        now_ms.saturating_sub(anchor) >= delay
    }

    /// Builds the next `/v1/telemetry` JSON batch from the front of the outbox, keeping events
    /// of one `session` together and staying within `BATCH_MAX_EVENTS` and `BATCH_MAX_BYTES`.
    pub fn take_batch(
        &self,
        install: &str,
        version: &str,
        os: &str,
        arch: &str,
    ) -> Option<(usize, Vec<u8>)> {
        let first = self.queue.front()?;
        let session = first.session.as_str();
        let mut events = Vec::new();
        let mut used = BATCH_ENVELOPE_BYTES;
        for item in &self.queue {
            if item.session != session || events.len() >= BATCH_MAX_EVENTS {
                break;
            }
            if !events.is_empty() && used.saturating_add(item.bytes) > BATCH_MAX_BYTES {
                break;
            }
            used = used.saturating_add(item.bytes);
            events.push(&item.event);
        }
        if events.is_empty() {
            return None;
        }
        let payload = serde_json::json!({
            "v": 1,
            "install": install,
            "session": session,
            "version": version,
            "os": os,
            "arch": arch,
            "dropped": self.dropped,
            "events": events,
        });
        let bytes = serde_json::to_vec(&payload).ok()?;
        if bytes.len() > BATCH_MAX_BYTES {
            return None;
        }
        Some((events.len(), bytes))
    }

    /// Removes `count` delivered events and resets failure backoff.
    pub fn on_sent(&mut self, count: usize, now_ms: u64) {
        self.drain_front(count);
        self.dropped = 0;
        self.failures = 0;
        self.backoff_until_ms = 0;
        self.last_flush_ms = now_ms;
        self.recompute(now_ms);
    }

    /// Drops `count` events permanently rejected with `400 Bad Request` so they do not stall
    /// later valid batches.
    pub fn on_rejected(&mut self, count: usize, now_ms: u64) {
        self.drain_front(count);
        self.dropped = self.dropped.saturating_add(u32::try_from(count).unwrap_or(u32::MAX));
        self.last_flush_ms = now_ms;
        self.recompute(now_ms);
    }

    /// Records a transient send failure and advances exponential backoff (`backoff_ms`).
    pub fn on_failed(&mut self, now_ms: u64, backoff_ms: [u64; 3]) {
        self.failures = self.failures.saturating_add(1);
        let idx =
            usize::try_from(self.failures.saturating_sub(1)).unwrap_or(2).min(backoff_ms.len() - 1);
        self.backoff_until_ms = now_ms.saturating_add(backoff_ms[idx]);
    }

    /// Clears all buffered events, dropped counts, and backoff state.
    pub fn clear(&mut self) {
        self.queue.clear();
        self.bytes = 0;
        self.dropped = 0;
        self.urgent = false;
        self.first_queued_ms = None;
        self.failures = 0;
        self.backoff_until_ms = 0;
    }

    fn drain_front(&mut self, count: usize) {
        let take = count.min(self.queue.len());
        for _ in 0..take {
            if let Some(removed) = self.queue.pop_front() {
                self.bytes = self.bytes.saturating_sub(removed.bytes);
            }
        }
    }

    fn recompute(&mut self, now_ms: u64) {
        self.urgent = self.queue.iter().any(|item| item.urgent);
        self.first_queued_ms = (!self.queue.is_empty()).then_some(now_ms);
    }

    /// Encodes buffered events not older than `SPOOL_MAX_AGE_MS` as JSONL capped at
    /// `SPOOL_MAX_BYTES`, preferring the newest events when trimming.
    pub fn encode_spool(&self, now_ms: u64) -> Vec<u8> {
        let mut lines: Vec<Vec<u8>> = Vec::new();
        let mut total = 0usize;
        for item in self.queue.iter().rev() {
            if now_ms.saturating_sub(item.event.t_ms) > SPOOL_MAX_AGE_MS {
                continue;
            }
            let row = SpooledLine {
                session: item.session.clone(),
                urgent: item.urgent,
                event: item.event.clone(),
            };
            let Ok(mut encoded) = serde_json::to_vec(&row) else { continue };
            encoded.push(b'\n');
            if total.saturating_add(encoded.len()) > SPOOL_MAX_BYTES {
                break;
            }
            total = total.saturating_add(encoded.len());
            lines.push(encoded);
        }
        lines.reverse();
        let mut out = Vec::with_capacity(total);
        for line in lines {
            out.extend_from_slice(&line);
        }
        out
    }

    /// Reloads spooled JSONL bytes, re-validating every event against `zutalk_log::TELEMETRY`
    /// and discarding entries older than `SPOOL_MAX_AGE_MS`.
    pub fn load_spool(&mut self, bytes: &[u8], now_ms: u64) {
        let capped = &bytes[..bytes.len().min(SPOOL_MAX_BYTES)];
        let Ok(text) = std::str::from_utf8(capped) else { return };
        for line in text.lines() {
            let Ok(row) = serde_json::from_str::<SpooledLine>(line) else { continue };
            if !is_hex(&row.session, SESSION_ID_BYTES * 2)
                || now_ms.saturating_sub(row.event.t_ms) > SPOOL_MAX_AGE_MS
            {
                continue;
            }
            if !wire_event_admitted(&row.event) {
                continue;
            }
            self.push_wire(&row.session, row.event, row.urgent, now_ms);
        }
    }
}

fn wire_event_admitted(event: &WireEvent) -> bool {
    let Some(row) = zutalk_log::reportable(&event.event) else { return false };
    let mut pairs = Vec::with_capacity(event.f.len());
    for (name, val) in &event.f {
        if row.field(name).is_none() {
            return false;
        }
        let converted = match val {
            serde_json::Value::Bool(b) => Value::Bool(*b),
            serde_json::Value::String(s) if zutalk_log::is_plain(s) && s != "!" => {
                Value::Text(s.clone())
            }
            serde_json::Value::Number(n) => match (n.as_u64(), n.as_i64(), n.as_f64()) {
                (Some(u), _, _) => Value::U64(u),
                (_, Some(i), _) => Value::I64(i),
                (_, _, Some(f)) if f.is_finite() => Value::F64(f),
                _ => return false,
            },
            _ => return false,
        };
        pairs.push((name.as_str(), converted));
    }
    row.meets(pairs.iter().map(|(k, v)| (*k, v)))
}

/// Legacy anonymous error counts sent to `/v1/errors` only for upgraded installs that have not
/// yet confirmed v2 telemetry consent.
#[derive(Debug, Default)]
pub struct LegacyCounts {
    through: u64,
    errors: BTreeMap<&'static str, u16>,
}

impl LegacyCounts {
    pub fn observe(&mut self, notices: &Notices, enabled: bool) {
        let unseen = notices.next.saturating_sub(self.through).min(Notices::KEEP_CODES as u64);
        self.through = notices.next;
        if !enabled {
            self.errors.clear();
            return;
        }
        for code in notices.codes.iter().rev().take(unseen as usize) {
            if let Some(&known) = REPORTABLE_ERRORS.iter().find(|&&known| known == code) {
                let count = self.errors.entry(known).or_default();
                *count = count.saturating_add(1);
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.errors.is_empty()
    }

    pub fn drain(&mut self) -> serde_json::Value {
        serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "errors": std::mem::take(&mut self.errors),
        })
    }
}

fn persist_spool(data: &Path, outbox: &Outbox, now_ms: u64) {
    let path = outbox_path(data);
    if outbox.is_empty() {
        let _ = fs::remove_file(path); // dropped: nothing left to keep on disk
        return;
    }
    let bytes = outbox.encode_spool(now_ms);
    let _ = write_private(&path, &bytes); // dropped: best-effort offline persistence
}

async fn send_forget(client: &reqwest::Client, forget_url: &str, install: &str) {
    let body = serde_json::json!({ "install": install });
    let answer = client.post(forget_url).json(&body).send().await;
    if !answer.is_ok_and(|r| r.status().is_success()) {
        warn!("report.unavailable");
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn start(
    tree: &Tree,
    data: PathBuf,
    logs: PathBuf,
    cfg: TelemetryConfig,
    mut state: Reading<State>,
    mut notices: Reading<Notices>,
    mut reset_sig: Reading<u64>,
) {
    let Some(origin) = cfg.origin else {
        return;
    };
    let base = origin.trim_end_matches('/').to_owned();
    let legacy_url = format!("{base}/v1/errors");
    let telemetry_url = format!("{base}/v1/telemetry");
    let forget_url = format!("{base}/v1/telemetry/forget");
    let io_tree = tree.clone();
    tree.spawn("telemetry.report", async move {
        let Ok(client) = crate::rt::http::reporting_client(REPORT_TIMEOUT_MS) else {
            warn!("report.unavailable");
            return;
        };
        let tap = cfg.tap;
        let mut mode = ReportingMode::Off;
        let mut legacy = LegacyCounts::default();
        let mut outbox = Outbox::default();
        let mut install_id: Option<String> = None;
        let mut session = random_hex(SESSION_ID_BYTES).unwrap_or_else(|| "00000001".into());
        let mut started_ms = wall_ms();
        let mut last_seq = 0u64;
        let mut last_tap_lost = tap.as_ref().map_or(0, Tap::lost);
        let mut boot_checked = false;
        let mut last_legacy_flush_ms = wall_ms();
        let mut last_active_day: Option<u64> = None;
        let mut last_reset = *reset_sig.now().1;

        let poll_ms = cfg.poll_ms.max(10);
        let mut ticker = tokio::time::interval(Duration::from_millis(poll_ms));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;

        let mut initialized = false;
        let initial_state = state.now().1;
        if !initial_state.version.is_empty() {
            initialized = true;
            let next_mode = reporting_mode(&initial_state.setup);
            mode = transition_mode(
                &io_tree,
                &client,
                &forget_url,
                &data,
                &logs,
                mode,
                next_mode,
                &mut install_id,
                &session,
                started_ms,
                &mut last_seq,
                &mut boot_checked,
                &mut last_active_day,
                &mut outbox,
                &mut legacy,
                &notices.now().1,
            )
            .await;
        }

        loop {
            tokio::select! {
                biased;
                next = state.next() => {
                    let Some((_, current)) = next else { break };
                    if current.version.is_empty() {
                        continue;
                    }
                    let next_mode = reporting_mode(&current.setup);
                    if !initialized || next_mode != mode {
                        initialized = true;
                        mode = transition_mode(
                            &io_tree,
                            &client,
                            &forget_url,
                            &data,
                            &logs,
                            mode,
                            next_mode,
                            &mut install_id,
                            &session,
                            started_ms,
                            &mut last_seq,
                            &mut boot_checked,
                            &mut last_active_day,
                            &mut outbox,
                            &mut legacy,
                            &notices.now().1,
                        )
                        .await;
                    }
                }
                next = reset_sig.next() => {
                    let Some((_, rev)) = next else { break };
                    if *rev == last_reset {
                        continue;
                    }
                    last_reset = *rev;
                    outbox.clear();
                    let data_clone = data.clone();
                    let old_id = io_tree
                        .blocking("telemetry.io", move || purge_local_state(&data_clone))
                        .await
                        .ok()
                        .flatten();
                    install_id = None;
                    last_active_day = None;
                    if let Some(old) = old_id {
                        send_forget(&client, &forget_url, &old).await;
                    }
                    if mode == ReportingMode::Telemetry {
                        session = random_hex(SESSION_ID_BYTES).unwrap_or_else(|| "00000002".into());
                        started_ms = wall_ms();
                        last_seq = 0;
                        let data_clone = data.clone();
                        let marker = RunningMarker {
                            session: session.clone(),
                            version: env!("CARGO_PKG_VERSION").into(),
                            started_ms,
                            last_seq,
                        };
                        install_id = io_tree
                            .blocking("telemetry.io", move || {
                                let id = ensure_install_id(&data_clone);
                                write_running_marker(&data_clone, &marker);
                                id
                            })
                            .await
                            .ok()
                            .flatten();
                        info!("telemetry.reset");
                    }
                }
                next = notices.next() => {
                    let Some((_, latest)) = next else { break };
                    legacy.observe(&latest, mode == ReportingMode::Legacy);
                }
                _ = ticker.tick() => {
                    let now_ms = wall_ms();
                    if let Some(tap) = tap.as_ref() {
                        let events = tap.take(TAP_QUEUE_EVENTS);
                        let lost_now = tap.lost();
                        let delta_lost = lost_now.saturating_sub(last_tap_lost);
                        last_tap_lost = lost_now;
                        if mode == ReportingMode::Telemetry {
                            if delta_lost > 0 {
                                outbox.note_dropped(delta_lost);
                            }
                            for ev in events {
                                last_seq = last_seq.max(ev.seq);
                                outbox.push(&session, ev, now_ms);
                            }
                        }
                    }

                    match mode {
                        ReportingMode::Off => {}
                        ReportingMode::Legacy => {
                            if !legacy.is_empty()
                                && now_ms.saturating_sub(last_legacy_flush_ms) >= cfg.flush_normal_ms
                            {
                                last_legacy_flush_ms = now_ms;
                                let answer = client.post(&legacy_url).json(&legacy.drain()).send().await;
                                if !answer.is_ok_and(|r| r.status().is_success()) {
                                    warn!("report.unavailable");
                                }
                            }
                        }
                        ReportingMode::Telemetry => {
                            let today = now_ms / DAY_MS;
                            if last_active_day != Some(today) {
                                last_active_day = Some(today);
                                info!("app.active", day = today);
                                let data_clone = data.clone();
                                let _ = io_tree // dropped: best-effort daily stamp
                                    .blocking("telemetry.io", move || write_active_day(&data_clone, today))
                                    .await;
                            }
                            let Some(id) = install_id.as_deref() else { continue };
                            if outbox.is_due(now_ms, cfg.flush_normal_ms, cfg.flush_urgent_ms)
                                && let Some((count, body)) = outbox.take_batch(
                                    id,
                                    env!("CARGO_PKG_VERSION"),
                                    std::env::consts::OS,
                                    std::env::consts::ARCH,
                                )
                            {
                                let answer = client
                                    .post(&telemetry_url)
                                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                                    .body(body)
                                    .send()
                                    .await;
                                match answer {
                                    Ok(resp) if resp.status().is_success() => {
                                        outbox.on_sent(count, now_ms);
                                        let marker = RunningMarker {
                                            session: session.clone(),
                                            version: env!("CARGO_PKG_VERSION").into(),
                                            started_ms,
                                            last_seq,
                                        };
                                        let spool = outbox.encode_spool(now_ms);
                                        let data_clone = data.clone();
                                        let _ = io_tree // dropped: shutting down
                                            .blocking("telemetry.io", move || {
                                                write_running_marker(&data_clone, &marker);
                                                if spool.is_empty() {
                                                    let _ = fs::remove_file(outbox_path(&data_clone)); // dropped: empty spool
                                                } else {
                                                    let _ = write_private(&outbox_path(&data_clone), &spool); // dropped: best-effort spool
                                                }
                                            })
                                            .await;
                                    }
                                    Ok(resp) if resp.status() == reqwest::StatusCode::BAD_REQUEST => {
                                        outbox.on_rejected(count, now_ms);
                                        warn!("report.unavailable");
                                        let data_clone = data.clone();
                                        let spool = outbox.encode_spool(now_ms);
                                        let _ = io_tree // dropped: shutting down
                                            .blocking("telemetry.io", move || {
                                                if spool.is_empty() {
                                                    let _ = fs::remove_file(outbox_path(&data_clone)); // dropped: empty spool
                                                } else {
                                                    let _ = write_private(&outbox_path(&data_clone), &spool); // dropped: best-effort spool
                                                }
                                            })
                                            .await;
                                    }
                                    _ => {
                                        outbox.on_failed(now_ms, cfg.backoff_ms);
                                        warn!("report.unavailable");
                                        let data_clone = data.clone();
                                        let spool = outbox.encode_spool(now_ms);
                                        let _ = io_tree // dropped: shutting down
                                            .blocking("telemetry.io", move || {
                                                if !spool.is_empty() {
                                                    let _ = write_private(&outbox_path(&data_clone), &spool); // dropped: best-effort spool
                                                }
                                            })
                                            .await;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if mode == ReportingMode::Telemetry && !outbox.is_empty() {
            persist_spool(&data, &outbox, wall_ms());
        }
    });
}

#[allow(clippy::too_many_arguments)]
async fn transition_mode(
    io_tree: &Tree,
    client: &reqwest::Client,
    forget_url: &str,
    data: &Path,
    logs: &Path,
    prev: ReportingMode,
    next: ReportingMode,
    install_id: &mut Option<String>,
    session: &str,
    started_ms: u64,
    last_seq: &mut u64,
    boot_checked: &mut bool,
    last_active_day: &mut Option<u64>,
    outbox: &mut Outbox,
    legacy: &mut LegacyCounts,
    current_notices: &Notices,
) -> ReportingMode {
    legacy.observe(current_notices, false);
    match next {
        ReportingMode::Off => {
            outbox.clear();
            *install_id = None;
            *last_active_day = None;
            let data_clone = data.to_path_buf();
            let old_id = io_tree
                .blocking("telemetry.io", move || purge_local_state(&data_clone))
                .await
                .ok()
                .flatten();
            if let Some(old) = old_id {
                send_forget(client, forget_url, &old).await;
            }
        }
        ReportingMode::Legacy => {
            outbox.clear();
            *install_id = None;
            *last_active_day = None;
            let _ = prev; // dropped: legacy transition only clears telemetry outbox
        }
        ReportingMode::Telemetry => {
            let now_ms = wall_ms();
            let data_clone = data.to_path_buf();
            let logs_clone = logs.to_path_buf();
            let check_boot = !*boot_checked;
            let session_owned = session.to_owned();
            let seq_now = *last_seq;
            let loaded = io_tree
                .blocking("telemetry.io", move || {
                    let id = ensure_install_id(&data_clone);
                    let day = read_active_day(&data_clone);
                    let spool = fs::read(outbox_path(&data_clone)).ok(); // dropped: absent or unreadable outbox starts empty
                    let unclean = if check_boot {
                        read_running_marker(&data_clone)
                            .filter(|prev| prev.session != session_owned)
                            .map(|prev| {
                                let scan = scan_unclean_exit(&logs_clone, &prev);
                                (prev, scan)
                            })
                    } else {
                        None
                    };
                    let marker = RunningMarker {
                        session: session_owned,
                        version: env!("CARGO_PKG_VERSION").into(),
                        started_ms,
                        last_seq: seq_now,
                    };
                    write_running_marker(&data_clone, &marker);
                    (id, day, spool, unclean)
                })
                .await;
            if let Ok((id, day, spool, unclean)) = loaded {
                *install_id = id;
                *last_active_day = day;
                *boot_checked = true;
                if let Some(bytes) = spool {
                    outbox.load_spool(&bytes, now_ms);
                }
                if let Some((prev_marker, scan)) = unclean {
                    let count = scan.events.len() as u64;
                    for ev in scan.events {
                        outbox.push(&prev_marker.session, ev, now_ms);
                    }
                    warn!(
                        "app.unclean_exit",
                        version = Id(&prev_marker.version),
                        panicked = scan.panicked,
                        events = count
                    );
                }
            }
        }
    }
    next
}
