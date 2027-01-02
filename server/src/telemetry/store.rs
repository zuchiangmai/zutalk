//! Where what installs report is kept: one SQLite file beside the ledger. Raw events by
//! install, what a day came to, the places a crash was seen, what was alerted, and the
//! feedback people sent. Every read the pages make is bounded by a `LIMIT`.

use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

/// Milliseconds in one UTC day.
pub const DAY_MS: i64 = 86_400_000;
/// Raw events are kept 30 days (the product's decision of 2027-01-02).
pub const EVENTS_KEPT_MS: i64 = 30 * DAY_MS;
/// What a day came to is kept 13 months, so that a month can be set against the same month a
/// year before.
pub const DAILY_KEPT_MS: i64 = 396 * DAY_MS;
/// Feedback, and the diagnostics sent with it, are kept 30 days.
pub const FEEDBACK_KEPT_MS: i64 = 30 * DAY_MS;
/// The most places a crash is remembered at. A client can invent places; past this none is
/// new, so none alerts.
pub const SIGNATURES_MAX_ROWS: i64 = 10_000;

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
CREATE TABLE IF NOT EXISTS installs(
  install TEXT PRIMARY KEY, first_ms INTEGER NOT NULL, last_ms INTEGER NOT NULL,
  version TEXT NOT NULL, os TEXT NOT NULL, arch TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS events(
  install TEXT NOT NULL, session TEXT NOT NULL, seq INTEGER NOT NULL, t_ms INTEGER NOT NULL,
  got_ms INTEGER NOT NULL, version TEXT NOT NULL, os TEXT NOT NULL, arch TEXT NOT NULL,
  event TEXT NOT NULL, code TEXT NOT NULL, fields TEXT NOT NULL,
  PRIMARY KEY(install, session, seq)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS events_got ON events(got_ms);
CREATE INDEX IF NOT EXISTS events_event ON events(event, code, got_ms);
CREATE TABLE IF NOT EXISTS daily(
  day INTEGER NOT NULL, version TEXT NOT NULL, os TEXT NOT NULL, event TEXT NOT NULL,
  code TEXT NOT NULL, count INTEGER NOT NULL, installs INTEGER NOT NULL,
  PRIMARY KEY(day, version, os, event, code)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS active(
  day INTEGER PRIMARY KEY, installs INTEGER NOT NULL, fresh INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS signatures(
  version TEXT NOT NULL, file TEXT NOT NULL, line INTEGER NOT NULL, first_ms INTEGER NOT NULL,
  PRIMARY KEY(version, file, line)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS alerts(
  rule TEXT NOT NULL, key TEXT NOT NULL, at_ms INTEGER NOT NULL,
  PRIMARY KEY(rule, key)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS feedback(
  receipt TEXT PRIMARY KEY, at_ms INTEGER NOT NULL, install TEXT, version TEXT NOT NULL,
  os TEXT NOT NULL, arch TEXT NOT NULL, note TEXT NOT NULL, bundle_bytes INTEGER NOT NULL)
  WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS feedback_at ON feedback(at_ms);
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value INTEGER NOT NULL) WITHOUT ROWID;
";

/// Events that are no failure: a start, a day's heartbeat, a stall that ended.
pub const NEUTRAL: [&str; 3] = ["app.start", "app.active", "shell.main_thread.back"];

/// Who a batch is from, as it says.
pub struct From<'a> {
    pub install: &'a str,
    pub session: &'a str,
    pub version: &'a str,
    pub os: &'a str,
    pub arch: &'a str,
}

/// One event of a batch, checked, as it is kept.
pub struct Row {
    pub t_ms: i64,
    pub seq: i64,
    pub event: &'static str,
    /// What tells one kind of this event from another: its code, its reason, its place.
    pub code: String,
    /// The version the event is about: the batch's, or the one an unclean exit names.
    pub version: String,
    pub fields: String,
    /// The place of a panic, if it is one.
    pub place: Option<(String, i64)>,
}

/// A crash at a place not seen before in its version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crash {
    pub version: String,
    pub file: String,
    pub line: i64,
    pub install: String,
}

/// What keeping a batch came to.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Kept {
    pub added: usize,
    pub crashes: Vec<Crash>,
}

/// What a sweep removed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Swept {
    pub events: usize,
    pub installs: usize,
    pub daily: usize,
    /// The receipts of the feedback removed: their files go too.
    pub feedback: Vec<String>,
}

/// One kind of failure over a window: how many installs it reached, how often it happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failing {
    pub event: String,
    pub code: String,
    pub installs: i64,
    pub count: i64,
    pub last_ms: i64,
}

/// One version over a window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub version: String,
    pub installs: i64,
    pub starts: i64,
    pub unclean: i64,
    pub panics: i64,
}

/// One day: the installs heard from, and those heard from for the first time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Day {
    pub day: i64,
    pub installs: i64,
    pub fresh: i64,
}

/// One kept event, for the page of its install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub t_ms: i64,
    pub got_ms: i64,
    pub session: String,
    pub seq: i64,
    pub version: String,
    pub event: String,
    pub fields: String,
}

/// An install as first and last heard from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Install {
    pub install: String,
    pub first_ms: i64,
    pub last_ms: i64,
    pub version: String,
    pub os: String,
    pub arch: String,
}

/// One piece of feedback. `note` is what a person wrote: shown escaped, logged never.
#[derive(Clone, PartialEq, Eq)]
pub struct Feedback {
    pub receipt: String,
    pub at_ms: i64,
    pub install: Option<String>,
    pub version: String,
    pub os: String,
    pub arch: String,
    pub note: String,
    pub bundle_bytes: i64,
}

/// What a day came to, for the digest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Digest {
    pub day: i64,
    pub installs: i64,
    pub fresh: i64,
    pub starts: i64,
    pub unclean: i64,
    pub panics: i64,
    pub feedback: i64,
    pub failing: Vec<Failing>,
    pub versions: Vec<(String, i64)>,
}

pub struct Store {
    db: Connection,
}

type Rows<T> = rusqlite::Result<Vec<T>>;

fn neutral() -> String {
    NEUTRAL.map(|event| format!("'{event}'")).join(",")
}

impl Store {
    pub fn open(path: &Path) -> rusqlite::Result<Store> {
        let db = Connection::open(path)?;
        db.execute_batch(SCHEMA)?;
        Ok(Store { db })
    }

    /// Whether this install was heard from before.
    pub fn knows(&self, install: &str) -> rusqlite::Result<bool> {
        let found = self
            .db
            .query_row("SELECT 1 FROM installs WHERE install = ?1", [install], |_| Ok(()))
            .optional()?;
        Ok(found.is_some())
    }

    /// Keeps a batch, whole or not at all. An event kept before (the same install, session
    /// and line number) is not kept twice: a client may send again what it is not sure arrived.
    pub fn keep(&mut self, from: &From<'_>, rows: &[Row], now: i64) -> rusqlite::Result<Kept> {
        let tx = self.db.transaction()?;
        let mut kept = Kept::default();
        tx.execute(
            "INSERT INTO installs(install, first_ms, last_ms, version, os, arch)
             VALUES (?1, ?2, ?2, ?3, ?4, ?5)
             ON CONFLICT(install) DO UPDATE SET last_ms = ?2, version = ?3, os = ?4, arch = ?5",
            params![from.install, now, from.version, from.os, from.arch],
        )?;
        let places: i64 = tx.query_row("SELECT COUNT(*) FROM signatures", [], |row| row.get(0))?;
        let mut room = (SIGNATURES_MAX_ROWS - places).max(0);
        for row in rows {
            let added = tx.execute(
                "INSERT OR IGNORE INTO events
                 (install, session, seq, t_ms, got_ms, version, os, arch, event, code, fields)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    from.install,
                    from.session,
                    row.seq,
                    row.t_ms,
                    now,
                    row.version,
                    from.os,
                    from.arch,
                    row.event,
                    row.code,
                    row.fields
                ],
            )?;
            kept.added += added;
            let Some((file, line)) = row.place.as_ref().filter(|_| added == 1 && room > 0) else {
                continue;
            };
            let fresh = tx.execute(
                "INSERT OR IGNORE INTO signatures(version, file, line, first_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![row.version, file, line, now],
            )?;
            if fresh == 1 {
                room -= 1;
                kept.crashes.push(Crash {
                    version: row.version.clone(),
                    file: file.clone(),
                    line: *line,
                    install: from.install.to_owned(),
                });
            }
        }
        tx.execute(
            "INSERT INTO meta(key, value) VALUES ('got_ms', ?1)
             ON CONFLICT(key) DO UPDATE SET value = ?1",
            [now],
        )?;
        tx.commit()?;
        Ok(kept)
    }

    /// Removes all that is kept of an install: it, its events, and its number on any
    /// feedback it sent. The feedback itself stays until its 30 days are over.
    pub fn forget(&mut self, install: &str) -> rusqlite::Result<usize> {
        let tx = self.db.transaction()?;
        let events = tx.execute("DELETE FROM events WHERE install = ?1", [install])?;
        tx.execute("DELETE FROM installs WHERE install = ?1", [install])?;
        tx.execute("UPDATE feedback SET install = NULL WHERE install = ?1", [install])?;
        tx.commit()?;
        Ok(events)
    }

    /// What time does by itself: events and installs not heard from for 30 days, days older
    /// than 13 months and feedback older than 30 days are removed.
    pub fn sweep(&mut self, now: i64) -> rusqlite::Result<Swept> {
        let tx = self.db.transaction()?;
        let feedback = {
            let mut old = tx.prepare("SELECT receipt FROM feedback WHERE at_ms < ?1")?;
            let receipts = old.query_map([now - FEEDBACK_KEPT_MS], |row| row.get(0))?;
            receipts.collect::<Rows<String>>()?
        };
        let swept = Swept {
            events: tx.execute("DELETE FROM events WHERE got_ms < ?1", [now - EVENTS_KEPT_MS])?,
            installs: tx
                .execute("DELETE FROM installs WHERE last_ms < ?1", [now - EVENTS_KEPT_MS])?,
            daily: tx.execute(
                "DELETE FROM daily WHERE day < ?1",
                [(now - DAILY_KEPT_MS).div_euclid(DAY_MS)],
            )? + tx.execute(
                "DELETE FROM active WHERE day < ?1",
                [(now - DAILY_KEPT_MS).div_euclid(DAY_MS)],
            )?,
            feedback,
        };
        tx.execute("DELETE FROM feedback WHERE at_ms < ?1", [now - FEEDBACK_KEPT_MS])?;
        tx.execute("DELETE FROM alerts WHERE at_ms < ?1", [now - EVENTS_KEPT_MS])?;
        tx.commit()?;
        Ok(swept)
    }

    /// Writes again what each day not yet final came to, from its raw events: today and
    /// yesterday, and after the server was away every day since it last did this, as far back
    /// as events are kept.
    pub fn roll(&mut self, now: i64) -> rusqlite::Result<()> {
        let today = now.div_euclid(DAY_MS);
        let oldest = today - EVENTS_KEPT_MS / DAY_MS - 1;
        let first = self.meta("rolled_day")?.map_or(oldest, |day| day.min(today - 1)).max(oldest);
        let tx = self.db.transaction()?;
        for day in first..=today {
            let (from, to) = (day * DAY_MS, (day + 1) * DAY_MS);
            tx.execute("DELETE FROM daily WHERE day = ?1", [day])?;
            tx.execute(
                "INSERT INTO daily(day, version, os, event, code, count, installs)
                 SELECT ?1, version, os, event, code, COUNT(*), COUNT(DISTINCT install)
                 FROM events WHERE got_ms >= ?2 AND got_ms < ?3
                 GROUP BY version, os, event, code",
                params![day, from, to],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO active(day, installs, fresh)
                 SELECT ?1, COUNT(DISTINCT install),
                   (SELECT COUNT(*) FROM installs WHERE first_ms >= ?2 AND first_ms < ?3)
                 FROM events WHERE got_ms >= ?2 AND got_ms < ?3",
                params![day, from, to],
            )?;
        }
        tx.execute(
            "INSERT INTO meta(key, value) VALUES ('rolled_day', ?1)
             ON CONFLICT(key) DO UPDATE SET value = ?1",
            [today],
        )?;
        tx.commit()
    }

    /// A number the server keeps for itself: when a batch last came, when it last swept.
    pub fn meta(&self, key: &str) -> rusqlite::Result<Option<i64>> {
        self.db
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| row.get(0))
            .optional()
    }

    pub fn set_meta(&self, key: &str, value: i64) -> rusqlite::Result<()> {
        self.db.execute(
            "INSERT INTO meta(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![key, value],
        )?;
        Ok(())
    }

    /// When `rule` last alerted about `key`.
    pub fn alerted(&self, rule: &str, key: &str) -> rusqlite::Result<Option<i64>> {
        self.db
            .query_row(
                "SELECT at_ms FROM alerts WHERE rule = ?1 AND key = ?2",
                [rule, key],
                |row| row.get(0),
            )
            .optional()
    }

    pub fn note_alert(&self, rule: &str, key: &str, now: i64) -> rusqlite::Result<()> {
        self.db.execute(
            "INSERT INTO alerts(rule, key, at_ms) VALUES (?1, ?2, ?3)
             ON CONFLICT(rule, key) DO UPDATE SET at_ms = ?3",
            params![rule, key, now],
        )?;
        Ok(())
    }

    /// Installs heard from since `since`.
    pub fn active(&self, since: i64) -> rusqlite::Result<i64> {
        self.db.query_row(
            "SELECT COUNT(DISTINCT install) FROM events WHERE got_ms >= ?1",
            [since],
            |row| row.get(0),
        )
    }

    /// The failures since `since`, those that reached the most installs first.
    pub fn failing(&self, since: i64, until: i64, most: usize) -> Rows<Failing> {
        let sql = format!(
            "SELECT event, code, COUNT(DISTINCT install), COUNT(*), MAX(got_ms) FROM events
             WHERE got_ms >= ?1 AND got_ms < ?2 AND event NOT IN ({})
             GROUP BY event, code ORDER BY 3 DESC, 4 DESC, 1, 2 LIMIT ?3",
            neutral()
        );
        let mut read = self.db.prepare(&sql)?;
        let rows = read.query_map(params![since, until, most as i64], |row| {
            Ok(Failing {
                event: row.get(0)?,
                code: row.get(1)?,
                installs: row.get(2)?,
                count: row.get(3)?,
                last_ms: row.get(4)?,
            })
        })?;
        rows.collect()
    }

    /// Each version since `since`: its installs, starts, unclean exits and panics.
    pub fn versions(&self, since: i64, until: i64, most: usize) -> Rows<Version> {
        let mut read = self.db.prepare(
            "SELECT version, COUNT(DISTINCT install), SUM(event = 'app.start'),
               SUM(event = 'app.unclean_exit'), SUM(event = 'app.panic') FROM events
             WHERE got_ms >= ?1 AND got_ms < ?2 GROUP BY version ORDER BY 2 DESC, 1 DESC LIMIT ?3",
        )?;
        let rows = read.query_map(params![since, until, most as i64], |row| {
            Ok(Version {
                version: row.get(0)?,
                installs: row.get(1)?,
                starts: row.get(2)?,
                unclean: row.get(3)?,
                panics: row.get(4)?,
            })
        })?;
        rows.collect()
    }

    /// The last `most` days that came to something, oldest first.
    pub fn days(&self, most: usize) -> Rows<Day> {
        let mut read = self
            .db
            .prepare("SELECT day, installs, fresh FROM active ORDER BY day DESC LIMIT ?1")?;
        let rows = read.query_map([most as i64], |row| {
            Ok(Day { day: row.get(0)?, installs: row.get(1)?, fresh: row.get(2)? })
        })?;
        let mut days = rows.collect::<Rows<Day>>()?;
        days.reverse();
        Ok(days)
    }

    /// The places crashes were last first seen at.
    pub fn places(&self, most: usize) -> Rows<(String, String, i64, i64)> {
        let mut read = self.db.prepare(
            "SELECT version, file, line, first_ms FROM signatures
             ORDER BY first_ms DESC LIMIT ?1",
        )?;
        let rows = read.query_map([most as i64], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        rows.collect()
    }

    /// Installs whose number starts with `prefix`, the last heard from first.
    pub fn installs(&self, prefix: &str, most: usize) -> Rows<Install> {
        let mut read = self.db.prepare(
            "SELECT install, first_ms, last_ms, version, os, arch FROM installs
             WHERE install >= ?1 AND install < ?1 || 'g' ORDER BY last_ms DESC LIMIT ?2",
        )?;
        let rows = read.query_map(params![prefix, most as i64], |row| {
            Ok(Install {
                install: row.get(0)?,
                first_ms: row.get(1)?,
                last_ms: row.get(2)?,
                version: row.get(3)?,
                os: row.get(4)?,
                arch: row.get(5)?,
            })
        })?;
        rows.collect()
    }

    /// One page of an install's events, the newest first.
    pub fn events(&self, install: &str, most: usize, skip: usize) -> Rows<Seen> {
        let mut read = self.db.prepare(
            "SELECT t_ms, got_ms, session, seq, version, event, fields FROM events
             WHERE install = ?1 ORDER BY t_ms DESC, seq DESC LIMIT ?2 OFFSET ?3",
        )?;
        let rows = read.query_map(params![install, most as i64, skip as i64], |row| {
            Ok(Seen {
                t_ms: row.get(0)?,
                got_ms: row.get(1)?,
                session: row.get(2)?,
                seq: row.get(3)?,
                version: row.get(4)?,
                event: row.get(5)?,
                fields: row.get(6)?,
            })
        })?;
        rows.collect()
    }

    pub fn keep_feedback(&self, feedback: &Feedback) -> rusqlite::Result<bool> {
        let added = self.db.execute(
            "INSERT OR IGNORE INTO feedback
             (receipt, at_ms, install, version, os, arch, note, bundle_bytes)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                feedback.receipt,
                feedback.at_ms,
                feedback.install,
                feedback.version,
                feedback.os,
                feedback.arch,
                feedback.note,
                feedback.bundle_bytes
            ],
        )?;
        Ok(added == 1)
    }

    pub fn drop_feedback(&self, receipt: &str) -> rusqlite::Result<()> {
        self.db.execute("DELETE FROM feedback WHERE receipt = ?1", [receipt])?;
        Ok(())
    }

    /// One page of feedback, the newest first; only the one with `receipt`, if given.
    pub fn feedback(&self, receipt: Option<&str>, most: usize, skip: usize) -> Rows<Feedback> {
        let mut read = self.db.prepare(
            "SELECT receipt, at_ms, install, version, os, arch, note, bundle_bytes FROM feedback
             WHERE ?1 IS NULL OR receipt = ?1 ORDER BY at_ms DESC, receipt LIMIT ?2 OFFSET ?3",
        )?;
        let rows = read.query_map(params![receipt, most as i64, skip as i64], |row| {
            Ok(Feedback {
                receipt: row.get(0)?,
                at_ms: row.get(1)?,
                install: row.get(2)?,
                version: row.get(3)?,
                os: row.get(4)?,
                arch: row.get(5)?,
                note: row.get(6)?,
                bundle_bytes: row.get(7)?,
            })
        })?;
        rows.collect()
    }

    /// How much feedback is kept: how many, and the bytes of their diagnostics.
    pub fn feedback_held(&self, since: i64) -> rusqlite::Result<(i64, i64)> {
        self.db.query_row(
            "SELECT COUNT(*), COALESCE(SUM(bundle_bytes), 0) FROM feedback WHERE at_ms >= ?1",
            [since],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }

    /// What the UTC day `day` came to.
    pub fn digest(&self, day: i64) -> rusqlite::Result<Digest> {
        let (from, to) = (day * DAY_MS, (day + 1) * DAY_MS);
        let versions = self.versions(from, to, 5)?;
        let count = |event: &str| -> rusqlite::Result<i64> {
            self.db.query_row(
                "SELECT COUNT(*) FROM events WHERE got_ms >= ?1 AND got_ms < ?2 AND event = ?3",
                params![from, to, event],
                |row| row.get(0),
            )
        };
        Ok(Digest {
            day,
            installs: self.db.query_row(
                "SELECT COUNT(DISTINCT install) FROM events WHERE got_ms >= ?1 AND got_ms < ?2",
                [from, to],
                |row| row.get(0),
            )?,
            fresh: self.db.query_row(
                "SELECT COUNT(*) FROM installs WHERE first_ms >= ?1 AND first_ms < ?2",
                [from, to],
                |row| row.get(0),
            )?,
            starts: count("app.start")?,
            unclean: count("app.unclean_exit")?,
            panics: count("app.panic")?,
            feedback: self.db.query_row(
                "SELECT COUNT(*) FROM feedback WHERE at_ms >= ?1 AND at_ms < ?2",
                [from, to],
                |row| row.get(0),
            )?,
            failing: self.failing(from, to, 5)?,
            versions: versions.into_iter().map(|row| (row.version, row.installs)).collect(),
        })
    }
}
