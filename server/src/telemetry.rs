//! What installs report: failures, crashes, stalls, a start and a day's heartbeat, each an
//! event of `zutalk_log::TELEMETRY` with the fields its row allows, under a random number the
//! install made for itself. Nothing else is accepted, and an install can ask to be forgotten.

pub mod store;

use crate::limit::Limiter;
use crate::{Refusal, Server, alert, lock, now};
use axum::body::Bytes;
use axum::extract::{ConnectInfo, FromRequestParts, State};
use axum::http::{StatusCode, request::Parts};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use store::{DAY_MS, From, Row, Store};
use zutalk_log::{info, is_plain, reportable, warn};

/// The largest batch: 200 short events fit several times over, and a client holds back at
/// 32 KiB itself.
pub const BATCH_MAX_BYTES: usize = 32 * 1024;
/// The most events in one batch: what a client's whole queue splits into a few of.
pub const BATCH_MAX_EVENTS: usize = 200;
/// The window the per-minute allowances are counted in.
pub const MINUTE_MS: i64 = 60_000;
/// Batches one install may send a minute: a client sends one a minute, or one every five
/// seconds while failures keep coming.
pub const INSTALL_MINUTE_MAX_MSGS: u64 = 20;
/// Events one install may send a day: a bad day of failures is some hundreds.
pub const INSTALL_DAY_MAX_EVENTS: u64 = 2_000;
/// Batches one source may send a minute: an office of installs behind one address fits.
pub const SOURCE_MINUTE_MAX_MSGS: u64 = 240;
/// Installs one source may introduce a day: past an office's worth it is someone inventing them.
pub const SOURCE_DAY_MAX_ROWS: u64 = 50;
/// Events kept a day from everyone together: the bound on what a day can add to the disk
/// (about 400 bytes an event with its indexes, so some 80 MB).
pub const DAY_MAX_EVENTS: u64 = 200_000;
/// Requests to be forgotten one source may make a minute.
pub const FORGET_MINUTE_MAX_MSGS: u64 = 10;
/// Sources and installs whose allowances are held at once; past it an unknown one is refused.
pub const LIMIT_MAX_ROWS: usize = 50_000;
/// The longest name of a source kept as a key: an IPv6 address with its zone fits.
const SOURCE_MAX_BYTES: usize = 64;
/// The largest number a field or a time may be: what JSON holds exactly.
const NUMBER_MAX: u64 = 1 << 53;

const INVALID: Refusal = Refusal(StatusCode::BAD_REQUEST, "telemetry.invalid");
const BUSY: Refusal = Refusal(StatusCode::TOO_MANY_REQUESTS, "telemetry.busy");
const FULL: Refusal = Refusal(StatusCode::SERVICE_UNAVAILABLE, "telemetry.full");
const DISK: Refusal = Refusal(StatusCode::INTERNAL_SERVER_ERROR, "disk");

impl std::convert::From<rusqlite::Error> for Refusal {
    fn from(_: rusqlite::Error) -> Refusal {
        DISK
    }
}

/// Where a request came from, as far as the server can tell: the header the operator named
/// (the edge's word for the client's address), or else the connection's own address. Only a
/// key for counting; never kept, never logged.
pub struct Source(pub String);

impl FromRequestParts<Arc<Server>> for Source {
    type Rejection = Refusal;

    async fn from_request_parts(parts: &mut Parts, server: &Arc<Server>) -> Result<Self, Refusal> {
        let named = server.config.watch.source_header.as_deref().and_then(|name| {
            let value = parts.headers.get(name)?.to_str().ok()?;
            let picked = if name.eq_ignore_ascii_case("x-forwarded-for") {
                value.rsplit(',').next()
            } else {
                value.split(',').next()
            };
            picked.map(|item| item.trim().to_owned())
        });
        let peer = || {
            let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>()?;
            Some(peer.0.ip().to_string())
        };
        let source = named.filter(|name| !name.is_empty()).or_else(peer);
        let mut source = source.unwrap_or_else(|| "local".to_owned());
        source.truncate(SOURCE_MAX_BYTES);
        Ok(Source(source))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    t_ms: u64,
    seq: u64,
    event: String,
    f: BTreeMap<String, serde_json::Value>,
}

/// One batch as a client sends it. No field it does not name is accepted.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    v: u8,
    install: String,
    session: String,
    version: String,
    os: String,
    arch: String,
    dropped: u32,
    events: Vec<Event>,
}

/// The fields that tell one kind of an event from another, joined with `:`. An event with no
/// row here is told apart by its `code`, or else its `why`.
const KEYS: [(&str, &[&str]); 9] = [
    ("app.panic", &["file", "line"]),
    ("task.end", &["tree", "task"]),
    ("thread.end", &["thread"]),
    ("job.done", &["kind"]),
    ("part.gave_up", &["part", "why"]),
    ("keep.lost", &["part", "why"]),
    ("judge.verdict", &["stage", "why"]),
    ("stall.snapshot", &["stage", "why"]),
    ("index.open", &["why"]),
];

fn text(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn key(event: &str, fields: &BTreeMap<String, serde_json::Value>) -> String {
    let by = KEYS.iter().find(|(known, _)| *known == event).map(|(_, by)| *by);
    let parts: Vec<String> = match by {
        Some(by) => by.iter().filter_map(|name| text(fields.get(*name)?)).collect(),
        None => {
            ["code", "why"].iter().find_map(|name| text(fields.get(*name)?)).into_iter().collect()
        }
    };
    parts.join(":")
}

/// `1.2.3`, or `1.2.3-beta.4`: what a build calls itself.
pub fn is_version(version: &str) -> bool {
    let (core, tail) = version.split_once('-').map_or((version, None), |(c, t)| (c, Some(t)));
    let mut parts = core.split('.');
    let numbers = (0..3).all(|_| {
        parts.next().is_some_and(|part| part.parse::<u16>().is_ok_and(|n| n.to_string() == part))
    });
    let tail = tail.is_none_or(|tail| {
        (1..=16).contains(&tail.len())
            && tail.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.')
    });
    numbers && parts.next().is_none() && tail
}

/// Lower-case hexadecimal of exactly `len` digits: an install's number, a session's.
pub fn is_hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn is_platform(os: &str, arch: &str) -> bool {
    matches!(os, "macos" | "windows" | "linux")
        && matches!(arch, "x86_64" | "aarch64" | "x86" | "arm")
}

impl Batch {
    /// The batch from the bytes of a request; `None` for anything but exactly one.
    pub fn parse(bytes: &[u8]) -> Option<Batch> {
        serde_json::from_slice(bytes).ok()
    }

    pub fn install(&self) -> &str {
        &self.install
    }

    /// The rows to keep, if every part of the batch is what a client of ours sends: known
    /// events only, each with fields of its own row only, each value a number, a boolean or
    /// plain text.
    pub fn rows(&self) -> Option<Vec<Row>> {
        let head = self.v == 1
            && is_hex(&self.install, 32)
            && is_hex(&self.session, 8)
            && is_version(&self.version)
            && is_platform(&self.os, &self.arch)
            && (1..=BATCH_MAX_EVENTS).contains(&self.events.len());
        if !head {
            return None;
        }
        self.events.iter().map(|event| self.row(event)).collect()
    }

    fn row(&self, event: &Event) -> Option<Row> {
        let row = reportable(&event.event)?;
        if event.t_ms > NUMBER_MAX || event.seq > NUMBER_MAX {
            return None;
        }
        let mut said = Vec::with_capacity(event.f.len());
        for (name, value) in &event.f {
            row.field(name)?;
            let value = match value {
                serde_json::Value::Bool(b) => zutalk_log::Value::Bool(*b),
                serde_json::Value::String(text) if is_plain(text) => {
                    zutalk_log::Value::Text(text.clone())
                }
                serde_json::Value::Number(n) => {
                    let within = n.as_f64().is_some_and(|n| n.abs() <= NUMBER_MAX as f64);
                    match (within, n.as_u64(), n.as_i64(), n.as_f64()) {
                        (true, Some(n), _, _) => zutalk_log::Value::U64(n),
                        (true, _, Some(n), _) => zutalk_log::Value::I64(n),
                        (true, _, _, Some(n)) => zutalk_log::Value::F64(n),
                        _ => return None,
                    }
                }
                _ => return None,
            };
            said.push((name.as_str(), value));
        }
        if !row.meets(said.iter().map(|(name, value)| (*name, value))) {
            return None;
        }
        let about = event.f.get("version").and_then(serde_json::Value::as_str);
        let version = match about.filter(|_| row.event == "app.unclean_exit") {
            Some(about) if is_version(about) => about.to_owned(),
            Some(_) => return None,
            None => self.version.clone(),
        };
        let place = (row.event == "app.panic")
            .then(|| {
                let file = event.f.get("file")?.as_str()?.to_owned();
                Some((file, event.f.get("line")?.as_i64()?))
            })
            .flatten();
        Some(Row {
            t_ms: event.t_ms as i64,
            seq: event.seq as i64,
            event: row.event,
            code: key(row.event, &event.f),
            version,
            fields: serde_json::to_string(&event.f).ok()?,
            place,
        })
    }
}

/// The allowances, each counted in its own table.
struct Limits {
    sources: Limiter,
    installs: Limiter,
    days: Limiter,
    fresh: Limiter,
    forgets: Limiter,
}

/// What the server keeps of what installs report, and how often it lets them.
pub struct Telemetry {
    pub(crate) store: Mutex<Store>,
    limits: Mutex<Limits>,
}

impl Telemetry {
    pub(crate) fn open(path: &std::path::Path) -> rusqlite::Result<Telemetry> {
        let limiter = || Limiter::new(LIMIT_MAX_ROWS);
        Ok(Telemetry {
            store: Mutex::new(Store::open(path)?),
            limits: Mutex::new(Limits {
                sources: limiter(),
                installs: limiter(),
                days: limiter(),
                fresh: limiter(),
                forgets: limiter(),
            }),
        })
    }
}

impl Server {
    /// What is kept of what installs report, as the pages read it.
    pub fn telemetry_store(&self) -> std::sync::MutexGuard<'_, Store> {
        lock(&self.telemetry.store)
    }

    /// Takes one batch from `source` at `now`: checked, counted against what its source and
    /// its install may send, then kept. The crashes at places not seen before are returned,
    /// to be alerted.
    pub fn report(
        &self,
        bytes: &[u8],
        source: &str,
        now: i64,
    ) -> Result<Vec<store::Crash>, Refusal> {
        let batch = Batch::parse(bytes).ok_or(INVALID)?;
        let rows = batch.rows().ok_or(INVALID)?;
        let events = rows.len() as u64;
        let mut store = lock(&self.telemetry.store);
        let fresh = !store.knows(&batch.install)?;
        {
            let mut limits = lock(&self.telemetry.limits);
            let day = DAY_MS - now.rem_euclid(DAY_MS);
            if !limits.sources.take(source, 1, SOURCE_MINUTE_MAX_MSGS, MINUTE_MS, now)
                || !limits.installs.take(&batch.install, 1, INSTALL_MINUTE_MAX_MSGS, MINUTE_MS, now)
                || !limits.days.take(&batch.install, events, INSTALL_DAY_MAX_EVENTS, day, now)
                || (fresh && !limits.fresh.take(source, 1, SOURCE_DAY_MAX_ROWS, day, now))
            {
                return Err(BUSY);
            }
            if !limits.days.take("", events, DAY_MAX_EVENTS, day, now) {
                warn!("telemetry.full", events = events);
                return Err(FULL);
            }
        }
        let from = From {
            install: &batch.install,
            session: &batch.session,
            version: &batch.version,
            os: &batch.os,
            arch: &batch.arch,
        };
        let kept = store.keep(&from, &rows, now)?;
        info!(
            "telemetry.batch",
            events = events,
            added = kept.added,
            dropped = u64::from(batch.dropped),
            fresh = fresh
        );
        Ok(kept.crashes)
    }

    /// Forgets an install: all that is kept under its number goes. How many events went.
    pub fn forget(&self, bytes: &[u8], source: &str, now: i64) -> Result<usize, Refusal> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Forget {
            install: String,
        }
        let asked: Forget = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
        if !is_hex(&asked.install, 32) {
            return Err(INVALID);
        }
        if !lock(&self.telemetry.limits).forgets.take(
            source,
            1,
            FORGET_MINUTE_MAX_MSGS,
            MINUTE_MS,
            now,
        ) {
            return Err(BUSY);
        }
        let events = lock(&self.telemetry.store).forget(&asked.install)?;
        info!("telemetry.forget", events = events);
        Ok(events)
    }
}

pub(super) async fn receive(
    State(server): State<Arc<Server>>,
    Source(source): Source,
    body: Bytes,
) -> Result<StatusCode, Refusal> {
    for crash in server.report(&body, &source, now())? {
        alert::raise(&server, alert::Alert::Crash(crash), now());
    }
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn forget(
    State(server): State<Arc<Server>>,
    Source(source): Source,
    body: Bytes,
) -> Result<StatusCode, Refusal> {
    server.forget(&body, &source, now())?;
    Ok(StatusCode::NO_CONTENT)
}
