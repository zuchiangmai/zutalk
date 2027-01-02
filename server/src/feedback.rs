//! What a person chose to send: a note in their own words, and maybe the diagnostics ZIP
//! their app made. Each gets a receipt of eight characters they can read out to us. The note
//! is in no log; the ZIP is kept outside anything served, opened by no one here, and both go
//! after 30 days.

use crate::limit::Limiter;
use crate::telemetry::store::{DAY_MS, Feedback};
use crate::telemetry::{Source, is_hex, is_platform, is_version};
use crate::{Refusal, Server, lock, now};
use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use zutalk_log::info;

/// The largest diagnostics ZIP: two log files of 8 MiB each deflate to well under this.
pub const BUNDLE_MAX_BYTES: usize = 8 * 1024 * 1024;
/// The largest request: the ZIP in base64 (four bytes for three), the note, and the rest.
pub const BODY_MAX_BYTES: usize = BUNDLE_MAX_BYTES / 3 * 4 + 64 * 1024;
/// The most a ZIP may say it unpacks to: its two logs at their full size and the snapshots.
pub const BUNDLE_UNPACKED_MAX_BYTES: u64 = 24 * 1024 * 1024;
/// The most characters in a note: a few paragraphs, as the app's own field allows.
pub const NOTE_MAX_CHARS: usize = 2_000;
/// The most bytes in a note: its characters at up to four bytes each.
pub const NOTE_MAX_BYTES: usize = 4 * NOTE_MAX_CHARS;
/// Feedback one source may send a day: a person trying again a few times fits.
pub const SOURCE_DAY_MAX_FILES: u64 = 5;
/// Feedback kept a day from everyone together.
pub const DAY_MAX_FILES: u64 = 500;
/// The most bytes of diagnostics kept at once: past it feedback is refused until some is 30
/// days old, so the disk it takes has a ceiling.
pub const STORE_MAX_BYTES: i64 = 2 * 1024 * 1024 * 1024;
/// Sources whose allowance is held at once.
const LIMIT_MAX_ROWS: usize = 10_000;
/// How often a receipt that is already taken is made again before giving up: with 40 bits
/// of randomness the second try has never been needed.
const RECEIPT_TRIES_TIMES: usize = 4;
/// The characters a receipt is made of: no `0`, `1`, `I` or `O`, which read alike.
pub const RECEIPT_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
/// The length of a receipt.
pub const RECEIPT_CHARS: usize = 8;

/// What the app's diagnostics ZIP holds, and so all a ZIP sent here may.
const BUNDLE_NAMES: [&str; 8] = [
    "about.json",
    "water.json",
    "stats.json",
    "tasks.json",
    "timeline.json",
    "report.json",
    "logs/zutalk.jsonl",
    "logs/zutalk.1.jsonl",
];

const INVALID: Refusal = Refusal(StatusCode::BAD_REQUEST, "feedback.invalid");
const LARGE: Refusal = Refusal(StatusCode::PAYLOAD_TOO_LARGE, "feedback.large");
const BUSY: Refusal = Refusal(StatusCode::TOO_MANY_REQUESTS, "feedback.busy");
const FULL: Refusal = Refusal(StatusCode::SERVICE_UNAVAILABLE, "feedback.full");
const DISK: Refusal = Refusal(StatusCode::INTERNAL_SERVER_ERROR, "disk");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sent {
    v: u8,
    install: Option<String>,
    version: String,
    os: String,
    arch: String,
    note: String,
    bundle: Option<String>,
}

pub(crate) struct Counts(Mutex<Limiter>);

impl Counts {
    pub(crate) fn new() -> Counts {
        Counts(Mutex::new(Limiter::new(LIMIT_MAX_ROWS)))
    }
}

/// Where the diagnostics of the feedback with `receipt` are kept.
pub(crate) fn path(data: &Path, receipt: &str) -> PathBuf {
    data.join("feedback").join(format!("{receipt}.zip"))
}

/// Whether `text` is a receipt as this server makes them.
pub fn is_receipt(text: &str) -> bool {
    text.len() == RECEIPT_CHARS && text.bytes().all(|byte| RECEIPT_ALPHABET.contains(&byte))
}

fn receipt() -> Option<String> {
    let mut random = [0u8; RECEIPT_CHARS];
    getrandom::fill(&mut random).ok()?;
    Some(random.iter().map(|byte| RECEIPT_ALPHABET[usize::from(byte % 32)] as char).collect())
}

/// Whether a note is one a person could have typed into the app's field: within its length,
/// and no control character but a line's end and a tab.
pub fn note_ok(note: &str) -> bool {
    note.len() <= NOTE_MAX_BYTES
        && note.chars().count() <= NOTE_MAX_CHARS
        && note.chars().all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
}

/// Whether these bytes are a ZIP of the app's diagnostics: only the names the app writes, each
/// once, with both declared and actual streamed decompressed bytes bounded by
/// `BUNDLE_UNPACKED_MAX_BYTES` to reject forged-header zip bombs.
pub fn bundle_ok(bytes: &[u8]) -> bool {
    use std::io::Read as _;

    if bytes.len() > BUNDLE_MAX_BYTES || !bytes.starts_with(b"PK\x03\x04") {
        return false;
    }
    let Ok(mut zip) = zip::ZipArchive::new(std::io::Cursor::new(bytes)) else { return false };
    if zip.is_empty() || zip.len() > BUNDLE_NAMES.len() {
        return false;
    }
    let (mut seen, mut declared, mut unpacked) = (Vec::with_capacity(zip.len()), 0u64, 0u64);
    for at in 0..zip.len() {
        let Ok(file) = zip.by_index(at) else { return false };
        let name = file.name().to_owned();
        if !BUNDLE_NAMES.contains(&name.as_str()) || seen.contains(&name) {
            return false;
        }
        declared = declared.saturating_add(file.size());
        if declared > BUNDLE_UNPACKED_MAX_BYTES {
            return false;
        }
        let budget = BUNDLE_UNPACKED_MAX_BYTES.saturating_sub(unpacked);
        let Ok(copied) =
            std::io::copy(&mut file.take(budget.saturating_add(1)), &mut std::io::sink())
        else {
            return false;
        };
        unpacked = unpacked.saturating_add(copied);
        if unpacked > BUNDLE_UNPACKED_MAX_BYTES {
            return false;
        }
        seen.push(name);
    }
    true
}

fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

impl Server {
    /// Takes one piece of feedback from `source` at `now`, and gives its receipt.
    pub fn feedback(&self, bytes: &[u8], source: &str, now: i64) -> Result<String, Refusal> {
        let sent: Sent = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
        let head = sent.v == 1
            && sent.install.as_deref().is_none_or(|install| is_hex(install, 32))
            && is_version(&sent.version)
            && is_platform(&sent.os, &sent.arch)
            && note_ok(&sent.note);
        if !head || (sent.note.trim().is_empty() && sent.bundle.is_none()) {
            return Err(INVALID);
        }
        let bundle = match &sent.bundle {
            Some(text) if text.len() > BUNDLE_MAX_BYTES / 3 * 4 + 4 => return Err(LARGE),
            Some(text) => Some(STANDARD.decode(text).map_err(|_| INVALID)?),
            None => None,
        };
        if bundle.as_deref().is_some_and(|bytes| !bundle_ok(bytes)) {
            return Err(INVALID);
        }
        let store = lock(&self.telemetry.store);
        let size = bundle.as_ref().map_or(0, Vec::len) as i64;
        if store.feedback_held(0)?.1 + size > STORE_MAX_BYTES {
            return Err(FULL);
        }
        {
            let mut counts = lock(&self.feedback.0);
            let day = DAY_MS - now.rem_euclid(DAY_MS);
            if !counts.take(source, 1, SOURCE_DAY_MAX_FILES, day, now) {
                return Err(BUSY);
            }
            if !counts.take("", 1, DAY_MAX_FILES, day, now) {
                counts.give(source, 1);
                return Err(FULL);
            }
        }
        for _ in 0..RECEIPT_TRIES_TIMES {
            let receipt = receipt().ok_or(DISK)?;
            let kept = store.keep_feedback(&Feedback {
                receipt: receipt.clone(),
                at_ms: now,
                install: sent.install.clone(),
                version: sent.version.clone(),
                os: sent.os.clone(),
                arch: sent.arch.clone(),
                note: sent.note.clone(),
                bundle_bytes: size,
            })?;
            if !kept {
                continue;
            }
            if let Some(bytes) = &bundle
                && write(&path(&self.config.data, &receipt), bytes).is_err()
            {
                store.drop_feedback(&receipt)?;
                return Err(DISK);
            }
            info!(
                "feedback.kept",
                note_bytes = sent.note.len(),
                bundle_bytes = size,
                numbered = sent.install.is_some()
            );
            return Ok(receipt);
        }
        Err(DISK)
    }
}

pub(super) async fn receive(
    State(server): State<Arc<Server>>,
    Source(source): Source,
    body: Bytes,
) -> Result<Json<serde_json::Value>, Refusal> {
    let receipt = server.feedback(&body, &source, now())?;
    Ok(Json(serde_json::json!({ "receipt": receipt })))
}
