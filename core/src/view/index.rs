//! Disposable local SQLite + FTS5 projection index (`P2.md` §3.4).
//!
//! Zu packs under `<data>/records/<did>/` remain the sole source of truth (Principle 1). This
//! index is an accelerator that can be deleted or corrupted at any time and will automatically
//! rebuild from `Shelf` one recording at a time (`O(1)` peak memory, I3).

use crate::capture::clock::wall_ms;
use crate::capture::tape;
use crate::knowledge::title_excerpt::{self, TitleExcerpt};
use crate::live::lang::profile;
use crate::live::lines::Line;
use crate::out::city::Filing;
use crate::record::shelf::{ContentTag, FILING, LINE, RECORDING, Said, Shelf, TitleBy};
use crate::record::takes::{self, RefineFailure, TakeInfo};
use crate::rt::stats::Stats;
use crate::view::dates::{self, DateAsk};
use rusqlite::{Connection, InterruptHandle, OpenFlags, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};
use ts_rs::TS;
use zutalk_log::{debug, info, warn};

/// Schema version stored in `PRAGMA user_version`; bump to trigger automatic rebuild.
pub const INDEX_SCHEMA_VERSION: u32 = 2;
/// Dirty-row threshold above which `reconcile` temporarily drops FTS5 triggers and runs one
/// batched `rebuild` instead of firing per-row triggers tens of thousands of times.
const RECONCILE_BULK_FTS_ROWS: usize = 16;

const DROP_TRIGGERS_SQL: &str = r#"
DROP TRIGGER IF EXISTS search_docs_ai;
DROP TRIGGER IF EXISTS search_docs_ad;
DROP TRIGGER IF EXISTS search_docs_au;
"#;
/// Short WAL busy wait for concurrent readers and the single writer (`P2.md` §3.4).
pub const INDEX_BUSY_TIMEOUT_MS: u64 = 200;
/// Default page size for monthly and recent library queries (`P2.md` §3.4).
pub const LIBRARY_PAGE_DEFAULT_ROWS: u32 = 50;
/// Hard ceiling on rows returned by any single library page query (`P2.md` §3.4, I3).
pub const LIBRARY_PAGE_MAX_ROWS: u32 = 200;
/// Default number of hits returned by a full-text search (`P2.md` §3.4).
pub const SEARCH_DEFAULT_HITS: u32 = 100;
/// Hard ceiling on hits returned by a single search query (`P2.md` §3.4, I3).
pub const SEARCH_MAX_HITS: u32 = 200;
/// Maximum UTF-8 byte length kept for each stored search snippet (`P2.md` §3.4).
pub const SEARCH_SNIPPET_MAX_BYTES: usize = 240;
/// Most space-separated terms one search intersects; a person types a handful, and each term
/// is one more subquery, so the terms past this many are not read.
pub const SEARCH_MAX_PARTS: usize = 8;
/// Default number of hits in one page of a find within one recording: more than a screen of
/// transcript rows ever marks at once.
pub const FIND_PAGE_DEFAULT_HITS: u32 = 100;
/// Hard ceiling on hits returned by one page of a find within one recording (I3).
pub const FIND_PAGE_MAX_HITS: u32 = 200;
/// Longest find text compared, in characters; a person looks for a word or a phrase, and the
/// rest of a pasted paragraph is not read.
pub const FIND_TEXT_MAX_CHARS: usize = 200;
/// Shortest term the trigram index can answer; a shorter one is a substring scan.
const SEARCH_TRIGRAM_MIN_CHARS: usize = 3;

/// Evenly distributed seeks include both ends without scanning a long take.
const TITLE_WINDOWS: i64 = 8;
/// Number of consecutive rows examined at each seek.
const TITLE_WINDOW_LINES: i64 = 10;
/// Maximum number of source rows for a title.
const TITLE_SAMPLE_LINES: i64 = TITLE_WINDOWS * TITLE_WINDOW_LINES;
/// Split the source budget among sampled rows so one long line cannot displace the rest.
const TITLE_SAMPLE_CHARS: i64 = 6_000;

const SCHEMA_TABLES_SQL: &str = r#"
CREATE TABLE meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE recordings (
    id TEXT PRIMARY KEY,
    started INTEGER NOT NULL,
    length_ms INTEGER NOT NULL,
    title TEXT NOT NULL,
    preview TEXT NOT NULL,
    spoken TEXT NOT NULL,
    shown TEXT NOT NULL,
    source TEXT NOT NULL,
    take INTEGER NOT NULL,
    moved INTEGER NOT NULL,
    audio INTEGER NOT NULL,
    filed_state TEXT NOT NULL,
    refine_error TEXT,
    refine_error_at INTEGER,
    notes_count INTEGER NOT NULL,
    about_sig TEXT NOT NULL,
    lines_sig TEXT NOT NULL,
    title_by TEXT NOT NULL,
    tags_json TEXT NOT NULL,
    topics_json TEXT NOT NULL
);

CREATE INDEX idx_recordings_started ON recordings(started DESC, id);

CREATE TABLE take_lines (
    recording_id TEXT NOT NULL,
    take INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    line_key TEXT NOT NULL,
    t0 INTEGER NOT NULL,
    t1 INTEGER NOT NULL,
    speaker TEXT NOT NULL,
    language TEXT NOT NULL,
    text TEXT NOT NULL,
    translations_json TEXT NOT NULL,
    via_json TEXT NOT NULL,
    incomplete INTEGER NOT NULL,
    PRIMARY KEY (recording_id, take, seq)
) WITHOUT ROWID;

CREATE INDEX idx_take_lines_time ON take_lines(recording_id, take, t0, t1);

CREATE TABLE search_docs (
    doc_id INTEGER PRIMARY KEY,
    recording_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    item_key TEXT NOT NULL,
    lang TEXT NOT NULL,
    norm_text TEXT NOT NULL,
    snippet TEXT NOT NULL
);

CREATE INDEX idx_search_docs_rec ON search_docs(recording_id);

CREATE VIRTUAL TABLE search_fts USING fts5(
    norm_text,
    content='search_docs',
    content_rowid='doc_id',
    tokenize='trigram'
);
"#;

const SCHEMA_TRIGGERS_SQL: &str = r#"
CREATE TRIGGER search_docs_ai AFTER INSERT ON search_docs BEGIN
    INSERT INTO search_fts(rowid, norm_text) VALUES (new.doc_id, new.norm_text);
END;

CREATE TRIGGER search_docs_ad AFTER DELETE ON search_docs BEGIN
    INSERT INTO search_fts(search_fts, rowid, norm_text) VALUES('delete', old.doc_id, old.norm_text);
END;

CREATE TRIGGER search_docs_au AFTER UPDATE ON search_docs BEGIN
    INSERT INTO search_fts(search_fts, rowid, norm_text) VALUES('delete', old.doc_id, old.norm_text);
    INSERT INTO search_fts(rowid, norm_text) VALUES (new.doc_id, new.norm_text);
END;
"#;

/// Probed health state of an on-disk SQLite index before opening (`P2.md` §3.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexHealth {
    Ready,
    Missing,
    VersionMismatch,
    OwnerMismatch,
    Corrupt,
}

/// Pure decision produced by [`open_plan`] from [`IndexHealth`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenPlan {
    Reuse,
    Rebuild(&'static str),
}

/// Pure transition decision for opening an on-disk SQLite projection index (`P2.md` §3.4).
pub fn open_plan(health: IndexHealth) -> OpenPlan {
    match health {
        IndexHealth::Ready => OpenPlan::Reuse,
        IndexHealth::Missing => OpenPlan::Rebuild("missing"),
        IndexHealth::VersionMismatch => OpenPlan::Rebuild("version"),
        IndexHealth::OwnerMismatch => OpenPlan::Rebuild("owner"),
        IndexHealth::Corrupt => OpenPlan::Rebuild("corrupt"),
    }
}

/// One recording row projected for library lists and detail headers (`P2.md` §3.4, `P6.md` §3.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct LibraryRow {
    pub id: String,
    #[ts(type = "number")]
    pub started: i64,
    pub length_ms: u32,
    pub title: String,
    pub title_by: TitleBy,
    pub tags: Vec<ContentTag>,
    pub topics: Vec<String>,
    pub preview: String,
    pub spoken: Vec<String>,
    pub draft: bool,
    pub audio: bool,
    pub filed: bool,
    pub refine_failed: Option<String>,
}

/// Recording count for one local calendar month (`YYYY-MM`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct MonthCount {
    pub month: String,
    pub count: u32,
}

/// Total recording count plus monthly breakdown, newest month first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct LibrarySummary {
    pub total: u32,
    pub months: Vec<MonthCount>,
}

/// The order a library page is read in. Each is a row here: the `ORDER BY` it stands for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub enum LibrarySort {
    /// Latest started first.
    #[default]
    Newest,
    /// Earliest started first.
    Oldest,
    /// Longest first; equal lengths latest first.
    Longest,
    /// By title, letter case apart; recordings with no title come last, latest first.
    Title,
}

impl LibrarySort {
    /// The SQL ordering this sort stands for; every one ends on `id` so pages never overlap.
    pub const fn order_sql(self) -> &'static str {
        match self {
            LibrarySort::Newest => "started DESC, id ASC",
            LibrarySort::Oldest => "started ASC, id ASC",
            LibrarySort::Longest => "length_ms DESC, started DESC, id ASC",
            LibrarySort::Title => {
                "(title = '') ASC, title COLLATE NOCASE ASC, started DESC, id ASC"
            }
        }
    }
}

/// Optional filters and ordering applied to monthly and recent library queries; no `sort`
/// reads latest first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(default)]
pub struct LibraryFilter {
    pub draft_only: bool,
    pub audio_only: bool,
    pub filed_only: bool,
    pub language: Option<String>,
    pub tag: Option<String>,
    #[ts(optional)]
    pub sort: Option<LibrarySort>,
}

/// One bounded page of library rows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct LibraryPage {
    pub rows: Vec<LibraryRow>,
    pub total: u32,
    pub has_more: bool,
}

/// Where a search hit matched within a recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub enum SearchHitKind {
    Title,
    Tag,
    Line,
    Translation,
    Note,
}

/// One bounded search hit pointing to a recording and matching item key. `title` and `started`
/// are the recording's own, so a hit can say where it came from; a recording found by its date
/// is a `Title` hit whose `snippet` is its title, empty when it has none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SearchHit {
    pub recording_id: String,
    pub kind: SearchHitKind,
    pub key: String,
    pub lang: String,
    pub snippet: String,
    pub title: String,
    #[ts(type = "number")]
    pub started: i64,
}

/// Bounded full-text search reply.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SearchResult {
    pub hits: Vec<SearchHit>,
    pub truncated: bool,
}

/// One place the find text occurs in one recording's transcript: the line's position in its
/// take, its key, and whether the original (`Line`) or the `lang` translation matched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct FindHit {
    pub seq: u32,
    pub kind: SearchHitKind,
    pub key: String,
    pub lang: String,
}

/// One range of a recording's find hits in transcript order, and how many there are in all.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct FindPage {
    pub total: u32,
    pub offset: u32,
    pub hits: Vec<FindHit>,
}

/// Lightweight projection row used by background survey and retention checks (`O(1)` SQLite scan,
/// avoiding `O(N)` filesystem `shelf.list()` pack reads).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurveyRow {
    pub id: String,
    pub length_ms: u32,
    pub started: i64,
    pub take: u32,
    pub moved: bool,
    pub audio: bool,
    pub refine_error: Option<String>,
}

/// Read-only SQLite connection used by concurrent L3 queries (`P2.md` §3.4).
pub struct Reader(Connection);

impl Reader {
    /// Opens an existing projection index read-only for concurrent WAL snapshots.
    pub fn open(path: &Path) -> Result<Self, &'static str> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags).map_err(|_| "index")?;
        conn.busy_timeout(Duration::from_millis(INDEX_BUSY_TIMEOUT_MS)).map_err(|_| "index")?;
        Ok(Self(conn))
    }

    /// Returns a handle that cancels an in-flight SQLite query on another thread.
    pub fn interrupt_handle(&self) -> InterruptHandle {
        self.0.get_interrupt_handle()
    }

    /// Monthly recording counts in the caller's timezone (`tz_offset_min`, positive east of UTC).
    pub fn library_summary(&self, tz_offset_min: i32) -> Result<LibrarySummary, &'static str> {
        query_library_summary(&self.0, tz_offset_min)
    }

    /// One bounded page of recordings started in `month` (`YYYY-MM`, local to `tz_offset_min`).
    pub fn library_month(
        &self,
        month: &str,
        tz_offset_min: i32,
        filter: &LibraryFilter,
        limit: u32,
        offset: u32,
    ) -> Result<LibraryPage, &'static str> {
        query_library_month(&self.0, month, tz_offset_min, filter, limit, offset)
    }

    /// One bounded page of the most recent recordings across all months.
    pub fn library_recent(
        &self,
        filter: &LibraryFilter,
        limit: u32,
        offset: u32,
    ) -> Result<LibraryPage, &'static str> {
        query_library_recent(&self.0, filter, limit, offset)
    }

    /// Full-text search across titles, current-take lines, translations, and notes. Terms are
    /// split at white space and a recording must answer every one of them.
    pub fn search(&self, query: &str, limit: u32) -> Result<SearchResult, &'static str> {
        query_search(&self.0, query, limit, 0)
    }

    /// [`Reader::search`] that also reads each term as a date in the caller's timezone
    /// (`tz_offset_min`, positive east of UTC) and matches recordings started within it.
    pub fn search_in_zone(
        &self,
        query: &str,
        limit: u32,
        tz_offset_min: i32,
    ) -> Result<SearchResult, &'static str> {
        query_search(&self.0, query, limit, tz_offset_min)
    }

    /// One range of the places `text` occurs in the lines and translations of recording `id`,
    /// in transcript order. Only the recording's current take is indexed for text, so any
    /// other `take` has no hits. The whole text is one phrase, compared the way search compares.
    pub fn find(
        &self,
        id: &str,
        take: u32,
        text: &str,
        limit: u32,
        offset: u32,
    ) -> Result<FindPage, &'static str> {
        query_find(&self.0, id, take, text, limit, offset)
    }

    /// Total number of indexed lines for `(id, take)`.
    pub fn take_line_count(&self, id: &str, take: u32) -> Result<u32, &'static str> {
        query_take_line_count(&self.0, id, take)
    }

    /// Reads only bounded windows of the current take in a single snapshot.
    pub fn title_excerpt(&self, id: &str, take: u32) -> Result<TitleExcerpt, &'static str> {
        query_title_excerpt(&self.0, id, take)
    }

    /// Fetches a bounded slice of lines for `(id, take)` ordered by `seq`.
    pub fn take_lines_slice(
        &self,
        id: &str,
        take: u32,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<(String, Said)>, &'static str> {
        query_take_lines_slice(&self.0, id, take, offset, limit)
    }

    /// Looks up one recording's projected summary row.
    pub fn recording_row(&self, id: &str) -> Result<Option<LibraryRow>, &'static str> {
        query_recording_row(&self.0, id)
    }

    /// Stream only timing, navigation and explicit placeholders. Translations never count twice.
    pub(super) fn overview_lines(
        &self,
        id: &str,
        take: u32,
        mut visit: impl FnMut(u32, u32, u32, &str, bool),
    ) -> Result<(), &'static str> {
        let mut stmt = self
            .0
            .prepare(
                "SELECT t0,t1,seq,line_key,text,incomplete FROM take_lines
            WHERE recording_id=?1 AND take=?2 ORDER BY t0,t1,seq",
            )
            .map_err(|_| "index")?;
        let mut rows = stmt.query(params![id, take]).map_err(|_| "index")?;
        while let Some(row) = rows.next().map_err(|_| "index")? {
            let text = row.get::<_, String>(4).map_err(|_| "index")?;
            if text.trim().is_empty() {
                continue;
            }
            let gap = text.trim() == "…" && row.get::<_, bool>(5).map_err(|_| "index")?;
            visit(
                row.get(0).map_err(|_| "index")?,
                row.get(1).map_err(|_| "index")?,
                row.get(2).map_err(|_| "index")?,
                &row.get::<_, String>(3).map_err(|_| "index")?,
                gap,
            );
        }
        Ok(())
    }

    /// Lists indexed takes and line counts for `id` without scanning or verifying `lines.jsonl`.
    pub fn take_infos(&self, id: &str, current_take: u32) -> Result<Vec<TakeInfo>, &'static str> {
        query_take_infos(&self.0, id, current_take)
    }
}

/// Single-writer SQLite projection index held by `desk` (`P2.md` §3.4).
pub struct Index {
    path: PathBuf,
    conn: Connection,
}

impl Index {
    /// Opens or rebuilds the SQLite projection at `path` for `shelf`, reconciling any offline
    /// pack changes when reusing an existing healthy database.
    pub fn open(
        path: &Path,
        shelf: &Shelf,
        tapes: &Path,
        stats: &Stats,
    ) -> Result<Self, &'static str> {
        let started = Instant::now();
        let rebuilds = stats.counter("index.rebuilds");
        let rebuild_ms = stats.spread("index.rebuild_ms");

        let health = probe(path, shelf.by());
        match open_plan(health) {
            OpenPlan::Reuse => match Self::open_existing(path, shelf, tapes) {
                Ok((index, rows)) => {
                    let ms = started.elapsed().as_millis() as u64;
                    info!("index.open", mode = "existing", why = "ok", rows = rows, ms = ms);
                    Ok(index)
                }
                Err(_) => {
                    // Existing DB broke during reconcile (e.g. corrupt page): fall back to rebuild.
                    let (index, rows) = Self::build_fresh(path, shelf, tapes)?;
                    let ms = started.elapsed().as_millis() as u64;
                    rebuilds.add(1);
                    rebuild_ms.note(ms);
                    warn!("index.open", mode = "rebuilt", why = "corrupt", rows = rows, ms = ms);
                    Ok(index)
                }
            },
            OpenPlan::Rebuild(why) => {
                let (index, rows) = Self::build_fresh(path, shelf, tapes)?;
                let ms = started.elapsed().as_millis() as u64;
                rebuilds.add(1);
                rebuild_ms.note(ms);
                if why == "corrupt" {
                    warn!("index.open", mode = "rebuilt", why = why, rows = rows, ms = ms);
                } else {
                    info!("index.open", mode = "rebuilt", why = why, rows = rows, ms = ms);
                }
                Ok(index)
            }
        }
    }

    /// Path of the underlying SQLite database file (for opening concurrent [`Reader`]s).
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn open_existing(
        path: &Path,
        shelf: &Shelf,
        tapes: &Path,
    ) -> Result<(Self, usize), &'static str> {
        let conn = open_rw(path)?;
        let mut index = Self { path: path.to_path_buf(), conn };
        let rows = index.reconcile(shelf, tapes)?;
        Ok((index, rows))
    }

    fn build_fresh(
        path: &Path,
        shelf: &Shelf,
        tapes: &Path,
    ) -> Result<(Self, usize), &'static str> {
        remove_db_files(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|_| "index")?;
        }
        let conn = open_rw(path)?;
        // Bulk-load into a disposable fresh DB without per-row FTS triggers, then rebuild FTS5 once.
        conn.execute_batch("PRAGMA synchronous = OFF; PRAGMA cache_size = -32000;")
            .map_err(|_| "index")?;
        conn.execute_batch(SCHEMA_TABLES_SQL).map_err(|_| "index")?;
        let mut index = Self { path: path.to_path_buf(), conn };
        let rows = index.rebuild(shelf, tapes)?;
        index
            .conn
            .execute_batch("INSERT INTO search_fts(search_fts) VALUES('rebuild');")
            .map_err(|_| "index")?;
        index.conn.execute_batch(SCHEMA_TRIGGERS_SQL).map_err(|_| "index")?;
        index
            .conn
            .pragma_update(None, "user_version", INDEX_SCHEMA_VERSION)
            .map_err(|_| "index")?;
        index.conn.execute_batch("PRAGMA synchronous = NORMAL;").map_err(|_| "index")?;
        Ok((index, rows))
    }

    /// Rebuilds the entire index from `shelf` one recording at a time (`O(1)` memory, I3).
    pub fn rebuild(&mut self, shelf: &Shelf, tapes: &Path) -> Result<usize, &'static str> {
        let filings = load_filings(shelf);
        let ids = recording_dirs(shelf);
        let tx = self.conn.transaction().map_err(|_| "index")?;
        tx.execute("DELETE FROM search_docs", []).map_err(|_| "index")?;
        tx.execute("DELETE FROM take_lines", []).map_err(|_| "index")?;
        tx.execute("DELETE FROM recordings", []).map_err(|_| "index")?;
        tx.execute("DELETE FROM meta", []).map_err(|_| "index")?;
        tx.execute(
            "INSERT INTO meta(key, value) VALUES ('by', ?1), ('rebuilt_at', ?2)",
            params![shelf.by(), wall_ms().to_string()],
        )
        .map_err(|_| "index")?;

        let mut rows = 0usize;
        for id in ids {
            let filed_state = filings.get(&id).map(String::as_str).unwrap_or("");
            if upsert_recording_tx(&tx, shelf, tapes, &id, filed_state)? {
                rows += 1;
            }
        }
        tx.commit().map_err(|_| "index")?;
        Ok(rows)
    }

    /// Reconciles an existing index with disk packs, re-reading only added, removed, or modified
    /// recording directories.
    pub fn reconcile(&mut self, shelf: &Shelf, tapes: &Path) -> Result<usize, &'static str> {
        let filings = load_filings(shelf);
        let disk_ids = recording_dirs(shelf);
        let tx = self.conn.transaction().map_err(|_| "index")?;

        let mut existing: HashMap<String, StoredSig> = HashMap::new();
        {
            let mut stmt = tx
                .prepare(
                    "SELECT id, about_sig, lines_sig, audio, filed_state, refine_error, refine_error_at \
                     FROM recordings",
                )
                .map_err(|_| "index")?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        StoredSig {
                            about_sig: r.get(1)?,
                            lines_sig: r.get(2)?,
                            audio: r.get::<_, i64>(3)? != 0,
                            filed_state: r.get(4)?,
                            refine_error: r.get(5)?,
                            refine_error_at: r.get(6)?,
                        },
                    ))
                })
                .map_err(|_| "index")?;
            for row in rows {
                let (id, sig) = row.map_err(|_| "index")?;
                existing.insert(id, sig);
            }
        }

        let mut dirty_ids: Vec<&str> = Vec::new();
        for id in &disk_ids {
            let about_sig = file_sig(&shelf.pack_path(id, RECORDING));
            let lines_sig = file_sig(&shelf.pack_path(id, LINE));
            let audio = tape::kept(&tapes.join(id));
            let filed_state = filings.get(id).map(String::as_str).unwrap_or("");
            let failure = takes::read_failure(&tapes.join(id));
            let err_code = failure.as_ref().map(|f| f.code.as_str());
            let err_at = failure.as_ref().map(|f| f.at);

            match existing.remove(id) {
                Some(prev) if prev.about_sig == about_sig && prev.lines_sig == lines_sig => {
                    if prev.audio != audio
                        || prev.filed_state != filed_state
                        || prev.refine_error.as_deref() != err_code
                        || prev.refine_error_at != err_at
                    {
                        tx.execute(
                            "UPDATE recordings SET audio = ?1, filed_state = ?2, \
                             refine_error = ?3, refine_error_at = ?4 WHERE id = ?5",
                            params![i64::from(audio), filed_state, err_code, err_at, id],
                        )
                        .map_err(|_| "index")?;
                    }
                }
                _ => {
                    dirty_ids.push(id.as_str());
                }
            }
        }

        let bulk_fts = dirty_ids.len() + existing.len() >= RECONCILE_BULK_FTS_ROWS;
        if bulk_fts {
            tx.execute_batch(DROP_TRIGGERS_SQL).map_err(|_| "index")?;
        }
        for id in dirty_ids {
            let filed_state = filings.get(id).map(String::as_str).unwrap_or("");
            let _ = upsert_recording_tx(&tx, shelf, tapes, id, filed_state)?; // dropped: boolean only counts active recordings during rebuild
        }
        for gone in existing.keys() {
            remove_recording_tx(&tx, gone)?;
        }
        if bulk_fts {
            tx.execute_batch("INSERT INTO search_fts(search_fts) VALUES('rebuild');")
                .map_err(|_| "index")?;
            tx.execute_batch(SCHEMA_TRIGGERS_SQL).map_err(|_| "index")?;
        }

        let count: i64 = tx
            .query_row("SELECT COUNT(*) FROM recordings", [], |r| r.get(0))
            .map_err(|_| "index")?;
        tx.commit().map_err(|_| "index")?;
        Ok(count.max(0) as usize)
    }

    /// Incrementally re-indexes one recording from `shelf` + `tapes` in a single transaction, or
    /// removes it if it has been tombstoned on `shelf`.
    pub fn upsert_recording(
        &mut self,
        shelf: &Shelf,
        tapes: &Path,
        id: &str,
    ) -> Result<(), &'static str> {
        let started = Instant::now();
        let res = (|| -> Result<(), &'static str> {
            let filings = load_filings(shelf);
            let filed_state = filings.get(id).map(String::as_str).unwrap_or("");
            let tx = self.conn.transaction().map_err(|_| "index")?;
            let _ = upsert_recording_tx(&tx, shelf, tapes, id, filed_state)?; // dropped: upsert handles removal when recording is gone
            tx.commit().map_err(|_| "index")?;
            Ok(())
        })();
        log_sync("upsert", res, started);
        res
    }

    /// Removes one recording from all projection tables in a single transaction.
    pub fn remove_recording(&mut self, id: &str) -> Result<(), &'static str> {
        let started = Instant::now();
        let res = (|| -> Result<(), &'static str> {
            let tx = self.conn.transaction().map_err(|_| "index")?;
            remove_recording_tx(&tx, id)?;
            tx.commit().map_err(|_| "index")?;
            Ok(())
        })();
        log_sync("remove", res, started);
        res
    }

    /// Updates only the `audio` flag of one recording.
    pub fn update_audio(&mut self, id: &str, audio: bool) -> Result<(), &'static str> {
        let started = Instant::now();
        let res = self
            .conn
            .execute(
                "UPDATE recordings SET audio = ?1 WHERE id = ?2",
                params![i64::from(audio), id],
            )
            .map(|_| ())
            .map_err(|_| "index");
        log_sync("audio", res, started);
        res
    }

    /// Updates only the `filed_state` of one recording.
    pub fn update_filing(&mut self, id: &str, state: &str) -> Result<(), &'static str> {
        let started = Instant::now();
        let res = self
            .conn
            .execute("UPDATE recordings SET filed_state = ?1 WHERE id = ?2", params![state, id])
            .map(|_| ())
            .map_err(|_| "index");
        log_sync("filing", res, started);
        res
    }

    /// Updates or clears the persisted refinement failure metadata of one recording.
    pub fn update_refine_error(
        &mut self,
        id: &str,
        failure: Option<&RefineFailure>,
    ) -> Result<(), &'static str> {
        let started = Instant::now();
        let code = failure.map(|f| f.code.as_str());
        let at = failure.map(|f| f.at);
        let res = self
            .conn
            .execute(
                "UPDATE recordings SET refine_error = ?1, refine_error_at = ?2 WHERE id = ?3",
                params![code, at, id],
            )
            .map(|_| ())
            .map_err(|_| "index");
        log_sync("refine", res, started);
        res
    }

    /// Surgically updates `recordings` metadata plus `title` and `tag` search docs from
    /// `<id>/about.jsonl` without reading `lines.jsonl` or rebuilding transcript FTS rows.
    /// Falls back to [`Self::upsert_recording`] only if `take` changed or the row is not yet indexed.
    pub fn update_meta(&mut self, shelf: &Shelf, id: &str) -> Result<(), &'static str> {
        let started = Instant::now();
        let res = (|| -> Result<(), &'static str> {
            let Some(rec) = shelf.about(id).map_err(|_| "index")? else {
                let tx = self.conn.transaction().map_err(|_| "index")?;
                remove_recording_tx(&tx, id)?;
                tx.commit().map_err(|_| "index")?;
                return Ok(());
            };
            let existing_take: Option<i64> = self
                .conn
                .query_row("SELECT take FROM recordings WHERE id = ?1", params![id], |r| r.get(0))
                .optional()
                .map_err(|_| "index")?;

            let about_sig = file_sig(&shelf.pack_path(id, RECORDING));
            let spoken_json = serde_json::to_string(&rec.about.spoken).map_err(|_| "index")?;
            let shown_json = serde_json::to_string(&rec.about.shown).map_err(|_| "index")?;
            let title_by_json = serde_json::to_string(&rec.about.title_by).map_err(|_| "index")?;
            let tags_json = serde_json::to_string(&rec.about.tags).map_err(|_| "index")?;
            let topics_json = serde_json::to_string(&rec.about.topics).map_err(|_| "index")?;

            let tx = self.conn.transaction().map_err(|_| "index")?;
            match existing_take {
                Some(prev_take) if prev_take == i64::from(rec.about.take) => {
                    tx.execute(
                        "UPDATE recordings SET \
                            started = ?1, length_ms = ?2, title = ?3, preview = ?4, \
                            spoken = ?5, shown = ?6, source = ?7, moved = ?8, \
                            notes_count = ?9, about_sig = ?10, title_by = ?11, \
                            tags_json = ?12, topics_json = ?13 \
                         WHERE id = ?14",
                        params![
                            rec.about.started,
                            i64::from(rec.about.length_ms),
                            &rec.about.title,
                            &rec.about.preview,
                            spoken_json,
                            shown_json,
                            &rec.about.source,
                            i64::from(rec.about.moved),
                            rec.notes.len() as i64,
                            about_sig,
                            title_by_json,
                            tags_json,
                            topics_json,
                            id,
                        ],
                    )
                    .map_err(|_| "index")?;

                    tx.execute(
                        "DELETE FROM search_docs WHERE recording_id = ?1 AND kind IN ('title', 'tag')",
                        params![id],
                    )
                    .map_err(|_| "index")?;
                    index_title_and_tags_tx(&tx, id, &rec.about.title, &rec.about.tags)?;
                }
                Some(_) => {
                    // Active take switched: re-point line/translation search_docs from `take_lines`
                    // without touching `lines.jsonl` on disk.
                    tx.execute(
                        "UPDATE recordings SET \
                            started = ?1, length_ms = ?2, title = ?3, preview = ?4, \
                            spoken = ?5, shown = ?6, source = ?7, take = ?8, moved = ?9, \
                            notes_count = ?10, about_sig = ?11, title_by = ?12, \
                            tags_json = ?13, topics_json = ?14 \
                         WHERE id = ?15",
                        params![
                            rec.about.started,
                            i64::from(rec.about.length_ms),
                            &rec.about.title,
                            &rec.about.preview,
                            spoken_json,
                            shown_json,
                            &rec.about.source,
                            i64::from(rec.about.take),
                            i64::from(rec.about.moved),
                            rec.notes.len() as i64,
                            about_sig,
                            title_by_json,
                            tags_json,
                            topics_json,
                            id,
                        ],
                    )
                    .map_err(|_| "index")?;
                    tx.execute(
                        "DELETE FROM search_docs WHERE recording_id = ?1 \
                         AND kind IN ('title', 'tag', 'line', 'translation')",
                        params![id],
                    )
                    .map_err(|_| "index")?;
                    index_title_and_tags_tx(&tx, id, &rec.about.title, &rec.about.tags)?;
                    reindex_take_search_from_sqlite_tx(&tx, id, rec.about.take)?;
                }
                None => {
                    tx.execute(
                        "INSERT INTO recordings (\
                            id, started, length_ms, title, preview, spoken, shown, source, take, \
                            moved, audio, filed_state, refine_error, refine_error_at, notes_count, \
                            about_sig, lines_sig, title_by, tags_json, topics_json\
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, '', NULL, NULL, ?11, ?12, '0:0', ?13, ?14, ?15)",
                        params![
                            id,
                            rec.about.started,
                            i64::from(rec.about.length_ms),
                            &rec.about.title,
                            &rec.about.preview,
                            spoken_json,
                            shown_json,
                            &rec.about.source,
                            i64::from(rec.about.take),
                            i64::from(rec.about.moved),
                            rec.notes.len() as i64,
                            about_sig,
                            title_by_json,
                            tags_json,
                            topics_json,
                        ],
                    )
                    .map_err(|_| "index")?;
                    index_title_and_tags_tx(&tx, id, &rec.about.title, &rec.about.tags)?;
                    index_notes_tx(&tx, id, &rec.notes)?;
                }
            }
            tx.commit().map_err(|_| "index")?;
            Ok(())
        })();
        log_sync("meta", res, started);
        res
    }

    /// Surgically updates `notes_count` and `kind = 'note'` search rows for `id` in `< 1 ms`
    /// without reading `lines.jsonl` or touching `take_lines`.
    pub fn update_notes(&mut self, shelf: &Shelf, id: &str) -> Result<(), &'static str> {
        let started = Instant::now();
        let res = (|| -> Result<(), &'static str> {
            let Some(rec) = shelf.about(id).map_err(|_| "index")? else {
                let tx = self.conn.transaction().map_err(|_| "index")?;
                remove_recording_tx(&tx, id)?;
                tx.commit().map_err(|_| "index")?;
                return Ok(());
            };
            let about_sig = file_sig(&shelf.pack_path(id, RECORDING));
            let tx = self.conn.transaction().map_err(|_| "index")?;
            let updated = tx
                .execute(
                    "UPDATE recordings SET notes_count = ?1, about_sig = ?2 WHERE id = ?3",
                    params![rec.notes.len() as i64, about_sig, id],
                )
                .map_err(|_| "index")?;
            if updated > 0 {
                tx.execute(
                    "DELETE FROM search_docs WHERE recording_id = ?1 AND kind = 'note'",
                    params![id],
                )
                .map_err(|_| "index")?;
                index_notes_tx(&tx, id, &rec.notes)?;
            }
            tx.commit().map_err(|_| "index")?;
            Ok(())
        })();
        log_sync("notes", res, started);
        res
    }

    /// Surgically updates one line row in `take_lines` and its `search_docs` entries without
    /// re-parsing `lines.jsonl` or rebuilding other lines.
    pub fn update_line(
        &mut self,
        shelf: &Shelf,
        id: &str,
        line_key: &str,
        said: &Said,
    ) -> Result<(), &'static str> {
        let started = Instant::now();
        let res = (|| -> Result<(), &'static str> {
            let Some((line_take, seq)) = takes::parse_key(id, line_key) else {
                return Err("index");
            };
            let current_take: Option<i64> = self
                .conn
                .query_row("SELECT take FROM recordings WHERE id = ?1", params![id], |r| r.get(0))
                .optional()
                .map_err(|_| "index")?;
            let Some(current_take) = current_take else {
                return Ok(());
            };
            let lines_sig = file_sig(&shelf.pack_path(id, LINE));
            let tr_json = serde_json::to_string(&said.line.translations).map_err(|_| "index")?;
            let via_json = serde_json::to_string(&said.via).map_err(|_| "index")?;

            let tx = self.conn.transaction().map_err(|_| "index")?;
            tx.execute(
                "INSERT OR REPLACE INTO take_lines (\
                    recording_id, take, seq, line_key, t0, t1, speaker, language, text, \
                    translations_json, via_json, incomplete\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    id,
                    i64::from(line_take),
                    i64::from(seq),
                    line_key,
                    i64::from(said.line.t0),
                    i64::from(said.line.t1),
                    &said.line.speaker,
                    &said.line.language,
                    &said.line.text,
                    tr_json,
                    via_json,
                    i64::from(said.line.incomplete),
                ],
            )
            .map_err(|_| "index")?;
            tx.execute(
                "UPDATE recordings SET lines_sig = ?1 WHERE id = ?2",
                params![lines_sig, id],
            )
            .map_err(|_| "index")?;

            if i64::from(line_take) == current_take {
                tx.execute(
                    "DELETE FROM search_docs WHERE recording_id = ?1 AND item_key = ?2 \
                     AND kind IN ('line', 'translation')",
                    params![id, line_key],
                )
                .map_err(|_| "index")?;
                let mut doc_stmt = tx
                    .prepare_cached(
                        "INSERT INTO search_docs (recording_id, kind, item_key, lang, norm_text, snippet) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    )
                    .map_err(|_| "index")?;
                insert_line_search_docs(&mut doc_stmt, id, line_key, said)?;
            }
            tx.commit().map_err(|_| "index")?;
            Ok(())
        })();
        log_sync("line", res, started);
        res
    }

    /// Reads lightweight recording status rows directly from SQLite (`O(N)` in-memory table scan,
    /// `< 0.5 ms`, zero filesystem pack reads) for retention and interrupted recording recovery.
    pub fn survey_rows(&self) -> Result<Vec<SurveyRow>, &'static str> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT id, started, take, moved, audio, refine_error, length_ms \
                 FROM recordings ORDER BY started DESC",
            )
            .map_err(|_| "index")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(SurveyRow {
                    id: r.get(0)?,
                    started: r.get(1)?,
                    take: r.get::<_, i64>(2)?.max(0) as u32,
                    moved: r.get::<_, i64>(3)? != 0,
                    audio: r.get::<_, i64>(4)? != 0,
                    refine_error: r.get(5)?,
                    length_ms: r.get::<_, i64>(6)?.max(0) as u32,
                })
            })
            .map_err(|_| "index")?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|_| "index")?);
        }
        Ok(out)
    }

    /// Runs `PRAGMA quick_check` on demand (e.g. during manual diagnostics).
    pub fn quick_check(&self) -> bool {
        let check: Result<String, _> = self.conn.query_row("PRAGMA quick_check", [], |r| r.get(0));
        check.as_deref() == Ok("ok")
    }

    pub fn library_summary(&self, tz_offset_min: i32) -> Result<LibrarySummary, &'static str> {
        query_library_summary(&self.conn, tz_offset_min)
    }

    pub fn library_month(
        &self,
        month: &str,
        tz_offset_min: i32,
        filter: &LibraryFilter,
        limit: u32,
        offset: u32,
    ) -> Result<LibraryPage, &'static str> {
        query_library_month(&self.conn, month, tz_offset_min, filter, limit, offset)
    }

    pub fn library_recent(
        &self,
        filter: &LibraryFilter,
        limit: u32,
        offset: u32,
    ) -> Result<LibraryPage, &'static str> {
        query_library_recent(&self.conn, filter, limit, offset)
    }

    pub fn search(&self, query: &str, limit: u32) -> Result<SearchResult, &'static str> {
        query_search(&self.conn, query, limit, 0)
    }

    /// [`Index::search`] that also reads each term as a date in the caller's timezone
    /// (`tz_offset_min`, positive east of UTC) and matches recordings started within it.
    pub fn search_in_zone(
        &self,
        query: &str,
        limit: u32,
        tz_offset_min: i32,
    ) -> Result<SearchResult, &'static str> {
        query_search(&self.conn, query, limit, tz_offset_min)
    }

    pub fn take_line_count(&self, id: &str, take: u32) -> Result<u32, &'static str> {
        query_take_line_count(&self.conn, id, take)
    }

    /// Reads only bounded windows of the current take in a single snapshot.
    pub fn title_excerpt(&self, id: &str, take: u32) -> Result<TitleExcerpt, &'static str> {
        query_title_excerpt(&self.conn, id, take)
    }

    pub fn take_lines_slice(
        &self,
        id: &str,
        take: u32,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<(String, Said)>, &'static str> {
        query_take_lines_slice(&self.conn, id, take, offset, limit)
    }

    pub fn recording_row(&self, id: &str) -> Result<Option<LibraryRow>, &'static str> {
        query_recording_row(&self.conn, id)
    }

    pub fn take_infos(&self, id: &str, current_take: u32) -> Result<Vec<TakeInfo>, &'static str> {
        query_take_infos(&self.conn, id, current_take)
    }

    /// Point-looks up a single indexed line by `(recording_id, take, seq)` primary key (`O(1)`).
    pub fn line_by_key(&self, id: &str, line_key: &str) -> Option<Said> {
        let (take, seq) = takes::parse_key(id, line_key)?;
        self.conn
            .query_row(
                "SELECT line_key, t0, t1, speaker, language, text, translations_json, via_json, incomplete \
                 FROM take_lines WHERE recording_id = ?1 AND take = ?2 AND seq = ?3",
                params![id, i64::from(take), i64::from(seq)],
                said_from_sqlite,
            )
            .optional()
            .ok()
            .flatten()
            .and_then(|(k, s)| (k == line_key).then_some(s))
    }
}

struct StoredSig {
    about_sig: String,
    lines_sig: String,
    audio: bool,
    filed_state: String,
    refine_error: Option<String>,
    refine_error_at: Option<i64>,
}

fn log_sync(op: &'static str, res: Result<(), &'static str>, started: Instant) {
    let ms = started.elapsed().as_millis() as u64;
    match res {
        Ok(()) => debug!("index.sync", op = op, code = "ok", ms = ms),
        Err(code) => warn!("index.sync", op = op, code = code, ms = ms),
    }
}

fn open_rw(path: &Path) -> Result<Connection, &'static str> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags).map_err(|_| "index")?;
    conn.busy_timeout(Duration::from_millis(INDEX_BUSY_TIMEOUT_MS)).map_err(|_| "index")?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA temp_store = MEMORY;",
    )
    .map_err(|_| "index")?;
    Ok(conn)
}

fn probe(path: &Path, expected_by: &str) -> IndexHealth {
    if !path.exists() {
        return IndexHealth::Missing;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = Connection::open_with_flags(path, flags) else {
        return IndexHealth::Corrupt;
    };
    if conn.busy_timeout(Duration::from_millis(INDEX_BUSY_TIMEOUT_MS)).is_err() {
        return IndexHealth::Corrupt;
    }
    let version: Result<u32, _> = conn.query_row("PRAGMA user_version", [], |r| r.get(0));
    match version {
        Ok(v) if v != INDEX_SCHEMA_VERSION => return IndexHealth::VersionMismatch,
        Ok(_) => {}
        Err(_) => return IndexHealth::Corrupt,
    }
    let by: Result<Option<String>, _> =
        conn.query_row("SELECT value FROM meta WHERE key = 'by'", [], |r| r.get(0)).optional();
    match by {
        Ok(Some(owner)) if owner == expected_by => {}
        Ok(Some(_)) => return IndexHealth::OwnerMismatch,
        Ok(None) | Err(_) => return IndexHealth::Corrupt,
    }
    let tables: Result<i64, _> = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN \
         ('meta', 'recordings', 'take_lines', 'search_docs', 'search_fts')",
        [],
        |r| r.get(0),
    );
    if tables != Ok(5) {
        return IndexHealth::Corrupt;
    }
    IndexHealth::Ready
}

fn remove_db_files(path: &Path) {
    let base = path.as_os_str();
    let mut wal = base.to_os_string();
    wal.push("-wal");
    let mut shm = base.to_os_string();
    shm.push("-shm");
    for file in [path.to_path_buf(), PathBuf::from(wal), PathBuf::from(shm)] {
        let _ = fs::remove_file(file); // dropped: absent WAL/SHM or missing DB is expected before fresh creation
    }
}

fn file_sig(path: &Path) -> String {
    let Ok(meta) = fs::metadata(path) else {
        return "0:0".to_owned();
    };
    let size = meta.len();
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{size}:{mtime_ns}")
}

fn recording_dirs(shelf: &Shelf) -> Vec<String> {
    let entries = match fs::read_dir(shelf.root()) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(_) => return Vec::new(),
    };
    let mut ids = Vec::new();
    for entry in entries.flatten() {
        if let (Ok(ft), Some(name)) = (entry.file_type(), entry.file_name().to_str())
            && ft.is_dir()
        {
            ids.push(name.to_owned());
        }
    }
    ids.sort();
    ids
}

fn load_filings(shelf: &Shelf) -> HashMap<String, String> {
    shelf
        .kept::<Filing>(FILING)
        .unwrap_or_default()
        .into_iter()
        .map(|(id, f)| (id, f.state))
        .collect()
}

fn remove_recording_tx(tx: &Transaction<'_>, id: &str) -> Result<(), &'static str> {
    tx.execute("DELETE FROM search_docs WHERE recording_id = ?1", params![id])
        .map_err(|_| "index")?;
    tx.execute("DELETE FROM take_lines WHERE recording_id = ?1", params![id])
        .map_err(|_| "index")?;
    tx.execute("DELETE FROM recordings WHERE id = ?1", params![id]).map_err(|_| "index")?;
    Ok(())
}

fn insert_line_search_docs(
    doc_stmt: &mut rusqlite::Statement<'_>,
    id: &str,
    line_key: &str,
    said: &Said,
) -> Result<(), &'static str> {
    if !said.line.text.trim().is_empty() {
        let norm = profile(&said.line.language).key(&said.line.text);
        let snippet = truncate_utf8(&said.line.text, SEARCH_SNIPPET_MAX_BYTES);
        doc_stmt
            .execute(params![id, "line", line_key, &said.line.language, norm, snippet])
            .map_err(|_| "index")?;
    }
    for (tr_lang, tr_text) in &said.line.translations {
        if !tr_text.trim().is_empty() {
            let norm = profile(tr_lang).key(tr_text);
            let snippet = truncate_utf8(tr_text, SEARCH_SNIPPET_MAX_BYTES);
            doc_stmt
                .execute(params![id, "translation", line_key, tr_lang, norm, snippet])
                .map_err(|_| "index")?;
        }
    }
    Ok(())
}

fn index_title_and_tags_tx(
    tx: &Transaction<'_>,
    id: &str,
    title: &str,
    tags: &[ContentTag],
) -> Result<(), &'static str> {
    let mut doc_stmt = tx
        .prepare_cached(
            "INSERT INTO search_docs (recording_id, kind, item_key, lang, norm_text, snippet) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .map_err(|_| "index")?;
    if !title.trim().is_empty() {
        let norm = profile("").key(title);
        let snippet = truncate_utf8(title, SEARCH_SNIPPET_MAX_BYTES);
        doc_stmt.execute(params![id, "title", id, "", norm, snippet]).map_err(|_| "index")?;
    }
    for tag in tags {
        if !tag.label.trim().is_empty() {
            let norm = profile("").key(&tag.label);
            let snippet = truncate_utf8(&tag.label, SEARCH_SNIPPET_MAX_BYTES);
            let item_key = tag.at_ms.to_string();
            doc_stmt
                .execute(params![id, "tag", item_key, "", norm, snippet])
                .map_err(|_| "index")?;
        }
    }
    Ok(())
}

fn index_notes_tx(
    tx: &Transaction<'_>,
    id: &str,
    notes: &[crate::record::notes::Note],
) -> Result<(), &'static str> {
    let mut doc_stmt = tx
        .prepare_cached(
            "INSERT INTO search_docs (recording_id, kind, item_key, lang, norm_text, snippet) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .map_err(|_| "index")?;
    for note in notes {
        if !note.text.trim().is_empty() {
            let norm = profile("").key(&note.text);
            let snippet = truncate_utf8(&note.text, SEARCH_SNIPPET_MAX_BYTES);
            doc_stmt
                .execute(params![id, "note", &note.key, "", norm, snippet])
                .map_err(|_| "index")?;
        }
    }
    Ok(())
}

fn reindex_take_search_from_sqlite_tx(
    tx: &Transaction<'_>,
    id: &str,
    take: u32,
) -> Result<(), &'static str> {
    let mut select_stmt = tx
        .prepare_cached(
            "SELECT line_key, t0, t1, speaker, language, text, translations_json, via_json, incomplete \
             FROM take_lines WHERE recording_id = ?1 AND take = ?2 ORDER BY seq ASC",
        )
        .map_err(|_| "index")?;
    let rows = select_stmt
        .query_map(params![id, i64::from(take)], said_from_sqlite)
        .map_err(|_| "index")?;
    let mut lines = Vec::new();
    for r in rows {
        lines.push(r.map_err(|_| "index")?);
    }
    let mut doc_stmt = tx
        .prepare_cached(
            "INSERT INTO search_docs (recording_id, kind, item_key, lang, norm_text, snippet) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .map_err(|_| "index")?;
    for (line_key, said) in &lines {
        insert_line_search_docs(&mut doc_stmt, id, line_key, said)?;
    }
    Ok(())
}

fn upsert_recording_tx(
    tx: &Transaction<'_>,
    shelf: &Shelf,
    tapes: &Path,
    id: &str,
    filed_state: &str,
) -> Result<bool, &'static str> {
    let about = shelf.about(id).map_err(|_| "index")?;
    let Some(rec) = about else {
        remove_recording_tx(tx, id)?;
        return Ok(false);
    };

    remove_recording_tx(tx, id)?;

    let about_sig = file_sig(&shelf.pack_path(id, RECORDING));
    let lines_sig = file_sig(&shelf.pack_path(id, LINE));
    let audio = tape::kept(&tapes.join(id));
    let failure = takes::read_failure(&tapes.join(id));
    let spoken_json = serde_json::to_string(&rec.about.spoken).map_err(|_| "index")?;
    let shown_json = serde_json::to_string(&rec.about.shown).map_err(|_| "index")?;
    let title_by_json = serde_json::to_string(&rec.about.title_by).map_err(|_| "index")?;
    let tags_json = serde_json::to_string(&rec.about.tags).map_err(|_| "index")?;
    let topics_json = serde_json::to_string(&rec.about.topics).map_err(|_| "index")?;

    tx.execute(
        "INSERT INTO recordings (\
            id, started, length_ms, title, preview, spoken, shown, source, take, moved, audio, \
            filed_state, refine_error, refine_error_at, notes_count, about_sig, lines_sig, \
            title_by, tags_json, topics_json\
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
        params![
            id,
            rec.about.started,
            i64::from(rec.about.length_ms),
            &rec.about.title,
            &rec.about.preview,
            spoken_json,
            shown_json,
            &rec.about.source,
            i64::from(rec.about.take),
            i64::from(rec.about.moved),
            i64::from(audio),
            filed_state,
            failure.as_ref().map(|f| f.code.as_str()),
            failure.as_ref().map(|f| f.at),
            rec.notes.len() as i64,
            about_sig,
            lines_sig,
            title_by_json,
            tags_json,
            topics_json,
        ],
    )
    .map_err(|_| "index")?;

    index_title_and_tags_tx(tx, id, &rec.about.title, &rec.about.tags)?;

    // Single-pass parse of `<id>/lines.jsonl` across all takes (`O(lines)` instead of `O(takes²×lines)`).
    let snap = takes::read_all(shelf, id, rec.about.take).map_err(|_| "index")?;
    {
        let mut line_stmt = tx
            .prepare_cached(
                "INSERT INTO take_lines (\
                    recording_id, take, seq, line_key, t0, t1, speaker, language, text, \
                    translations_json, via_json, incomplete\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            )
            .map_err(|_| "index")?;
        let mut doc_stmt = tx
            .prepare_cached(
                "INSERT INTO search_docs (recording_id, kind, item_key, lang, norm_text, snippet) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .map_err(|_| "index")?;

        for (take_num, lines) in snap.by_take {
            for (seq, (line_key, said)) in lines.into_iter().enumerate() {
                let tr_json =
                    serde_json::to_string(&said.line.translations).map_err(|_| "index")?;
                let via_json = serde_json::to_string(&said.via).map_err(|_| "index")?;
                line_stmt
                    .execute(params![
                        id,
                        i64::from(take_num),
                        seq as i64,
                        &line_key,
                        i64::from(said.line.t0),
                        i64::from(said.line.t1),
                        &said.line.speaker,
                        &said.line.language,
                        &said.line.text,
                        tr_json,
                        via_json,
                        i64::from(said.line.incomplete),
                    ])
                    .map_err(|_| "index")?;

                if take_num == rec.about.take {
                    insert_line_search_docs(&mut doc_stmt, id, &line_key, &said)?;
                }
            }
        }
    }

    index_notes_tx(tx, id, &rec.notes)?;
    Ok(true)
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn month_bounds_utc_ms(month: &str, tz_offset_min: i32) -> Option<(i64, i64)> {
    let (y_str, m_str) = month.split_once('-')?;
    let year: i64 = y_str.parse().ok()?;
    let month: u32 = m_str.parse().ok()?;
    if !(1..=12).contains(&month) {
        return None;
    }
    dates::spans(DateAsk::Month { year, month }, tz_offset_min, year..=year).first().copied()
}

// ---- Read query implementations shared by `Index` and `Reader` ----

fn row_from_sqlite(r: &rusqlite::Row<'_>) -> rusqlite::Result<LibraryRow> {
    let spoken_json: String = r.get(5)?;
    let spoken: Vec<String> = serde_json::from_str(&spoken_json).unwrap_or_default();
    let take: i64 = r.get(6)?;
    let audio: i64 = r.get(7)?;
    let filed_state: String = r.get(8)?;
    let refine_failed: Option<String> = r.get(9)?;
    let title_by_json: String = r.get(10)?;
    let title_by: TitleBy = serde_json::from_str(&title_by_json).unwrap_or_default();
    let tags_json: String = r.get(11)?;
    let tags: Vec<ContentTag> = serde_json::from_str(&tags_json).unwrap_or_default();
    let topics_json: String = r.get(12)?;
    let topics: Vec<String> = serde_json::from_str(&topics_json).unwrap_or_default();
    Ok(LibraryRow {
        id: r.get(0)?,
        started: r.get(1)?,
        length_ms: r.get::<_, i64>(2)?.max(0) as u32,
        title: r.get(3)?,
        title_by,
        tags,
        topics,
        preview: r.get(4)?,
        spoken,
        draft: take == 0,
        audio: audio != 0,
        filed: filed_state == "city.filed",
        refine_failed,
    })
}

fn query_recording_row(conn: &Connection, id: &str) -> Result<Option<LibraryRow>, &'static str> {
    conn.query_row(
        "SELECT id, started, length_ms, title, preview, spoken, take, audio, filed_state, \
                refine_error, title_by, tags_json, topics_json \
         FROM recordings WHERE id = ?1",
        params![id],
        row_from_sqlite,
    )
    .optional()
    .map_err(|_| "index")
}

fn query_library_summary(
    conn: &Connection,
    tz_offset_min: i32,
) -> Result<LibrarySummary, &'static str> {
    let mut stmt = conn
        .prepare_cached("SELECT started FROM recordings ORDER BY started DESC")
        .map_err(|_| "index")?;
    let mut rows = stmt.query([]).map_err(|_| "index")?;
    let mut counts: BTreeMap<(i64, u32), u32> = BTreeMap::new();
    let mut total = 0u32;
    while let Some(row) = rows.next().map_err(|_| "index")? {
        let started: i64 = row.get(0).map_err(|_| "index")?;
        let ym = dates::local_year_month(started, tz_offset_min);
        *counts.entry(ym).or_insert(0) += 1;
        total = total.saturating_add(1);
    }
    let months = counts
        .into_iter()
        .rev()
        .map(|((y, m), count)| MonthCount { month: format!("{y:04}-{m:02}"), count })
        .collect();
    Ok(LibrarySummary { total, months })
}

fn build_filter_where(
    range: Option<(i64, i64)>,
    filter: &LibraryFilter,
) -> (String, Vec<rusqlite::types::Value>) {
    let mut clauses = Vec::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();
    if let Some((start, end)) = range {
        clauses.push("started >= ?".to_owned());
        vals.push(rusqlite::types::Value::Integer(start));
        clauses.push("started < ?".to_owned());
        vals.push(rusqlite::types::Value::Integer(end));
    }
    if filter.draft_only {
        clauses.push("take = 0".to_owned());
    }
    if filter.audio_only {
        clauses.push("audio = 1".to_owned());
    }
    if filter.filed_only {
        clauses.push("filed_state = 'city.filed'".to_owned());
    }
    if let Some(ref lang) = filter.language {
        clauses.push(
            "EXISTS (SELECT 1 FROM json_each(recordings.spoken) WHERE json_each.value = ?)"
                .to_owned(),
        );
        vals.push(rusqlite::types::Value::Text(lang.clone()));
    }
    if let Some(ref tag) = filter.tag
        && !tag.trim().is_empty()
    {
        clauses.push(
            "EXISTS (SELECT 1 FROM json_each(recordings.tags_json) \
             WHERE json_extract(json_each.value, '$.label') = ?)"
                .to_owned(),
        );
        vals.push(rusqlite::types::Value::Text(tag.trim().to_owned()));
    }
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    (where_sql, vals)
}

fn query_library_page(
    conn: &Connection,
    range: Option<(i64, i64)>,
    filter: &LibraryFilter,
    limit: u32,
    offset: u32,
) -> Result<LibraryPage, &'static str> {
    let limit =
        if limit == 0 { LIBRARY_PAGE_DEFAULT_ROWS } else { limit.min(LIBRARY_PAGE_MAX_ROWS) };
    let (where_sql, base_params) = build_filter_where(range, filter);

    let count_sql = format!("SELECT COUNT(*) FROM recordings{where_sql}");
    let total: u32 = conn
        .query_row(&count_sql, rusqlite::params_from_iter(base_params.iter()), |r| {
            Ok(r.get::<_, i64>(0)?.max(0) as u32)
        })
        .map_err(|_| "index")?;

    let select_sql = format!(
        "SELECT id, started, length_ms, title, preview, spoken, take, audio, filed_state, \
                refine_error, title_by, tags_json, topics_json \
         FROM recordings{where_sql} ORDER BY {} LIMIT ? OFFSET ?",
        filter.sort.unwrap_or_default().order_sql()
    );
    let mut select_params = base_params;
    select_params.push(rusqlite::types::Value::Integer(i64::from(limit)));
    select_params.push(rusqlite::types::Value::Integer(i64::from(offset)));

    let mut stmt = conn.prepare(&select_sql).map_err(|_| "index")?;
    let rows_iter = stmt
        .query_map(rusqlite::params_from_iter(select_params.iter()), row_from_sqlite)
        .map_err(|_| "index")?;
    let mut rows = Vec::new();
    for r in rows_iter {
        rows.push(r.map_err(|_| "index")?);
    }
    let has_more = offset.saturating_add(rows.len() as u32) < total;
    Ok(LibraryPage { rows, total, has_more })
}

fn query_library_month(
    conn: &Connection,
    month: &str,
    tz_offset_min: i32,
    filter: &LibraryFilter,
    limit: u32,
    offset: u32,
) -> Result<LibraryPage, &'static str> {
    let Some(bounds) = month_bounds_utc_ms(month, tz_offset_min) else {
        return Ok(LibraryPage::default());
    };
    query_library_page(conn, Some(bounds), filter, limit, offset)
}

fn query_library_recent(
    conn: &Connection,
    filter: &LibraryFilter,
    limit: u32,
    offset: u32,
) -> Result<LibraryPage, &'static str> {
    query_library_page(conn, None, filter, limit, offset)
}

fn hit_kind_from_str(s: &str) -> SearchHitKind {
    match s {
        "title" => SearchHitKind::Title,
        "tag" => SearchHitKind::Tag,
        "translation" => SearchHitKind::Translation,
        "note" => SearchHitKind::Note,
        _ => SearchHitKind::Line,
    }
}

struct TermAsk {
    text: String,
    trigram: bool,
    spans: Vec<(i64, i64)>,
}

fn recorded_years(
    conn: &Connection,
    tz_offset_min: i32,
) -> Result<std::ops::RangeInclusive<i64>, &'static str> {
    let ends: (Option<i64>, Option<i64>) = conn
        .query_row("SELECT MIN(started), MAX(started) FROM recordings", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .map_err(|_| "index")?;
    Ok(match ends {
        (Some(first), Some(last)) => {
            dates::local_year(first, tz_offset_min)..=dates::local_year(last, tz_offset_min)
        }
        #[allow(clippy::reversed_empty_ranges)]
        _ => 1..=0,
    })
}

fn search_terms(
    conn: &Connection,
    norm: &str,
    tz_offset_min: i32,
) -> Result<Vec<TermAsk>, &'static str> {
    let words: Vec<(&str, Option<DateAsk>)> = norm
        .split_whitespace()
        .take(SEARCH_MAX_PARTS)
        .map(|word| (word, dates::parse(word)))
        .collect();
    let years = if words.iter().any(|(_, ask)| ask.is_some()) {
        Some(recorded_years(conn, tz_offset_min)?)
    } else {
        None
    };
    Ok(words
        .into_iter()
        .map(|(word, ask)| {
            let trigram = word.chars().count() >= SEARCH_TRIGRAM_MIN_CHARS;
            TermAsk {
                text: if trigram {
                    format!("\"{}\"", word.replace('"', "\"\""))
                } else {
                    word.to_owned()
                },
                trigram,
                spans: match (ask, &years) {
                    (Some(ask), Some(years)) => dates::spans(ask, tz_offset_min, years.clone()),
                    _ => Vec::new(),
                },
            }
        })
        .collect())
}

struct SearchSql {
    by_text: String,
    by_date: Option<String>,
    values: Vec<rusqlite::types::Value>,
}

/// Every term is one numbered text parameter, then two per date span, then the row limit. A
/// document is a hit when it matches any term; its recording must answer every term, by text
/// or by the date it started.
fn search_sql(terms: &[TermAsk], fetch: i64) -> SearchSql {
    use rusqlite::types::Value;
    let mut values: Vec<Value> = terms.iter().map(|t| Value::Text(t.text.clone())).collect();
    let mut matched = Vec::new();
    let mut every = Vec::new();
    let mut dated = Vec::new();
    for (n, term) in terms.iter().enumerate() {
        let at = n + 1;
        let (source, within) = if term.trigram {
            (
                format!("SELECT rowid FROM search_fts WHERE search_fts MATCH ?{at}"),
                format!(
                    "SELECT x.recording_id FROM search_docs x WHERE x.doc_id IN \
                     (SELECT rowid FROM search_fts WHERE search_fts MATCH ?{at})"
                ),
            )
        } else {
            (
                format!("SELECT doc_id FROM search_docs WHERE instr(norm_text, ?{at}) > 0"),
                format!(
                    "SELECT x.recording_id FROM search_docs x WHERE instr(x.norm_text, ?{at}) > 0"
                ),
            )
        };
        matched.push(source);
        let mut any = vec![format!("r.id IN ({within})")];
        for (start, end) in &term.spans {
            values.push(Value::Integer(*start));
            values.push(Value::Integer(*end));
            let span =
                format!("(r.started >= ?{} AND r.started < ?{})", values.len() - 1, values.len());
            dated.push(span.clone());
            any.push(span);
        }
        every.push(format!("({})", any.join(" OR ")));
    }
    values.push(Value::Integer(fetch));
    let limit = values.len();
    let every = if terms.len() > 1 { every.join(" AND ") } else { String::new() };
    let by_text = format!(
        "WITH m(doc_id) AS ({}) \
         SELECT d.recording_id, d.kind, d.item_key, d.lang, d.snippet, r.title, r.started \
         FROM m \
         JOIN search_docs d ON d.doc_id = m.doc_id \
         JOIN recordings r ON r.id = d.recording_id \
         {}{every} \
         ORDER BY r.started DESC, d.doc_id ASC \
         LIMIT ?{limit}",
        matched.join(" UNION "),
        if every.is_empty() { "" } else { "WHERE " },
    );
    let by_date = (!dated.is_empty()).then(|| {
        format!(
            "SELECT r.id, r.title, r.started FROM recordings r \
             WHERE ({}){}{every} \
             ORDER BY r.started DESC, r.id ASC \
             LIMIT ?{limit}",
            dated.join(" OR "),
            if every.is_empty() { "" } else { " AND " },
        )
    });
    SearchSql { by_text, by_date, values }
}

/// One list, newest recording first: a recording found by its date leads its own text hits,
/// and is left out when its title already matched as text.
fn merge_hits(by_date: Vec<SearchHit>, by_text: Vec<SearchHit>) -> Vec<SearchHit> {
    let titled: HashSet<String> = by_text
        .iter()
        .filter(|hit| hit.kind == SearchHitKind::Title)
        .map(|hit| hit.recording_id.clone())
        .collect();
    let mut text = by_text.into_iter().peekable();
    let mut out = Vec::new();
    for hit in by_date.into_iter().filter(|hit| !titled.contains(&hit.recording_id)) {
        while let Some(newer) = text.next_if(|t| t.started > hit.started) {
            out.push(newer);
        }
        out.push(hit);
    }
    out.extend(text);
    out
}

fn query_search(
    conn: &Connection,
    query: &str,
    limit: u32,
    tz_offset_min: i32,
) -> Result<SearchResult, &'static str> {
    let norm = profile("").key(query);
    let terms = search_terms(conn, &norm, tz_offset_min)?;
    if terms.is_empty() {
        return Ok(SearchResult::default());
    }
    let cap = if limit == 0 { SEARCH_DEFAULT_HITS } else { limit.min(SEARCH_MAX_HITS) };
    let sql = search_sql(&terms, i64::from(cap) + 1);

    let mut by_text = Vec::new();
    {
        let mut stmt = conn.prepare_cached(&sql.by_text).map_err(|_| "index")?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(sql.values.iter()), |r| {
                let kind: String = r.get(1)?;
                Ok(SearchHit {
                    recording_id: r.get(0)?,
                    kind: hit_kind_from_str(&kind),
                    key: r.get(2)?,
                    lang: r.get(3)?,
                    snippet: r.get(4)?,
                    title: r.get(5)?,
                    started: r.get(6)?,
                })
            })
            .map_err(|_| "index")?;
        for row in rows {
            by_text.push(row.map_err(|_| "index")?);
        }
    }

    let mut by_date = Vec::new();
    if let Some(by_date_sql) = &sql.by_date {
        let mut stmt = conn.prepare_cached(by_date_sql).map_err(|_| "index")?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(sql.values.iter()), |r| {
                let id: String = r.get(0)?;
                let title: String = r.get(1)?;
                Ok(SearchHit {
                    recording_id: id.clone(),
                    kind: SearchHitKind::Title,
                    key: id,
                    lang: String::new(),
                    snippet: truncate_utf8(&title, SEARCH_SNIPPET_MAX_BYTES).to_owned(),
                    title,
                    started: r.get(2)?,
                })
            })
            .map_err(|_| "index")?;
        for row in rows {
            by_date.push(row.map_err(|_| "index")?);
        }
    }

    let mut hits = merge_hits(by_date, by_text);
    let truncated = hits.len() > cap as usize;
    hits.truncate(cap as usize);
    Ok(SearchResult { hits, truncated })
}

fn query_find(
    conn: &Connection,
    id: &str,
    take: u32,
    text: &str,
    limit: u32,
    offset: u32,
) -> Result<FindPage, &'static str> {
    let asked: String = text.trim().chars().take(FIND_TEXT_MAX_CHARS).collect();
    let norm = profile("").key(&asked);
    let norm = norm.trim();
    if norm.is_empty() {
        return Ok(FindPage::default());
    }
    let tx = conn.unchecked_transaction().map_err(|_| "index")?;
    let current: Option<i64> = tx
        .query_row("SELECT take FROM recordings WHERE id = ?1", params![id], |r| r.get(0))
        .optional()
        .map_err(|_| "index")?;
    if current != Some(i64::from(take)) {
        return Ok(FindPage::default());
    }

    let mut found: Vec<(u32, bool, String, String)> = Vec::new();
    {
        let mut stmt = tx
            .prepare_cached(
                "SELECT item_key, kind, lang FROM search_docs \
                 WHERE recording_id = ?1 AND kind IN ('line', 'translation') \
                   AND instr(norm_text, ?2) > 0",
            )
            .map_err(|_| "index")?;
        let rows = stmt
            .query_map(params![id, norm], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })
            .map_err(|_| "index")?;
        for row in rows {
            let (key, kind, lang) = row.map_err(|_| "index")?;
            if let Some((line_take, seq)) = takes::parse_key(id, &key)
                && line_take == take
            {
                found.push((seq, kind == "translation", lang, key));
            }
        }
    }
    found.sort();
    let total = found.len().min(u32::MAX as usize) as u32;
    let cap = if limit == 0 { FIND_PAGE_DEFAULT_HITS } else { limit.min(FIND_PAGE_MAX_HITS) };

    let mut hits = Vec::new();
    {
        let mut at_seq = tx
            .prepare_cached(
                "SELECT line_key FROM take_lines WHERE recording_id = ?1 AND take = ?2 AND seq = ?3",
            )
            .map_err(|_| "index")?;
        let mut by_key = tx
            .prepare_cached(
                "SELECT seq FROM take_lines \
                 WHERE recording_id = ?1 AND take = ?2 AND line_key = ?3 LIMIT 1",
            )
            .map_err(|_| "index")?;
        for (key_seq, translated, lang, key) in
            found.into_iter().skip(offset as usize).take(cap as usize)
        {
            let there: Option<String> = at_seq
                .query_row(params![id, i64::from(take), i64::from(key_seq)], |r| r.get(0))
                .optional()
                .map_err(|_| "index")?;
            let seq = if there.as_deref() == Some(key.as_str()) {
                Some(key_seq)
            } else {
                by_key
                    .query_row(params![id, i64::from(take), &key], |r| r.get::<_, i64>(0))
                    .optional()
                    .map_err(|_| "index")?
                    .map(|seq| seq.max(0) as u32)
            };
            if let Some(seq) = seq {
                let kind =
                    if translated { SearchHitKind::Translation } else { SearchHitKind::Line };
                hits.push(FindHit { seq, kind, key, lang });
            }
        }
    }
    tx.commit().map_err(|_| "index")?;
    Ok(FindPage { total, offset, hits })
}

fn said_from_sqlite(r: &rusqlite::Row<'_>) -> rusqlite::Result<(String, Said)> {
    let key: String = r.get(0)?;
    let t0: i64 = r.get(1)?;
    let t1: i64 = r.get(2)?;
    let speaker: String = r.get(3)?;
    let language: String = r.get(4)?;
    let text: String = r.get(5)?;
    let tr_json: String = r.get(6)?;
    let via_json: String = r.get(7)?;
    let incomplete: i64 = r.get(8)?;
    let translations: BTreeMap<String, String> = serde_json::from_str(&tr_json).unwrap_or_default();
    let via: BTreeMap<String, String> = serde_json::from_str(&via_json).unwrap_or_default();
    let line = Line {
        t0: t0.max(0) as u32,
        t1: t1.max(0) as u32,
        speaker,
        language,
        text,
        translations,
        incomplete: incomplete != 0,
    };
    Ok((key, Said { line, via }))
}

fn query_title_excerpt(
    conn: &Connection,
    id: &str,
    take: u32,
) -> Result<TitleExcerpt, &'static str> {
    let tx = conn.unchecked_transaction().map_err(|_| "index")?;
    let last: Option<u32> = tx
        .query_row(
            "SELECT (SELECT seq FROM take_lines WHERE recording_id=?1 AND take=?2
                 ORDER BY seq DESC LIMIT 1)
         FROM recordings WHERE id=?1 AND take=?2",
            params![id, take],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| "index")?
        .flatten();
    let Some(last) = last else {
        return Ok(TitleExcerpt::default());
    };
    let mut lines = Vec::new();
    {
        let mut stmt = tx
            .prepare_cached(
                "SELECT seq, t0, substr(language, 1, 8), substr(text, 1, ?5)
             FROM take_lines WHERE recording_id=?1 AND take=?2 AND seq>=?3
             ORDER BY seq LIMIT ?4",
            )
            .map_err(|_| "index")?;
        let end = i64::from(last) + 1;
        let budget = TITLE_SAMPLE_CHARS / end.min(TITLE_SAMPLE_LINES);
        let mut next = 0;
        for window in 0..TITLE_WINDOWS {
            let start = (window * (end - TITLE_WINDOW_LINES) / (TITLE_WINDOWS - 1)).max(next);
            if start >= end {
                break;
            }
            let rows = stmt
                .query_map(params![id, take, start, TITLE_WINDOW_LINES, budget], |row| {
                    Ok((row.get::<_, i64>(0)?, (row.get(1)?, row.get(2)?, row.get(3)?)))
                })
                .map_err(|_| "index")?;
            for row in rows {
                let (seq, line) = row.map_err(|_| "index")?;
                next = seq + 1;
                lines.push(line);
            }
        }
    }
    tx.commit().map_err(|_| "index")?;
    Ok(title_excerpt::extract(lines))
}

fn query_take_line_count(conn: &Connection, id: &str, take: u32) -> Result<u32, &'static str> {
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM take_lines WHERE recording_id = ?1 AND take = ?2",
            params![id, i64::from(take)],
            |r| r.get(0),
        )
        .map_err(|_| "index")?;
    Ok(count.max(0) as u32)
}

fn query_take_lines_slice(
    conn: &Connection,
    id: &str,
    take: u32,
    offset: u32,
    limit: u32,
) -> Result<Vec<(String, Said)>, &'static str> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT line_key, t0, t1, speaker, language, text, translations_json, via_json, incomplete \
             FROM take_lines \
             WHERE recording_id = ?1 AND take = ?2 \
             ORDER BY seq ASC \
             LIMIT ?3 OFFSET ?4",
        )
        .map_err(|_| "index")?;
    let rows = stmt
        .query_map(
            params![id, i64::from(take), i64::from(limit), i64::from(offset)],
            said_from_sqlite,
        )
        .map_err(|_| "index")?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|_| "index")?);
    }
    Ok(out)
}

fn query_take_infos(
    conn: &Connection,
    id: &str,
    current_take: u32,
) -> Result<Vec<TakeInfo>, &'static str> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT take, COUNT(*) FROM take_lines \
             WHERE recording_id = ?1 GROUP BY take ORDER BY take ASC",
        )
        .map_err(|_| "index")?;
    let rows = stmt
        .query_map(params![id], |r| {
            let take = r.get::<_, i64>(0)?.max(0) as u32;
            let lines = r.get::<_, i64>(1)?.max(0) as u32;
            Ok(TakeInfo {
                take,
                lines,
                is_live: take == 0,
                is_current: take == current_take,
                written_at: None,
            })
        })
        .map_err(|_| "index")?;
    let mut out = Vec::new();
    for r in rows {
        let info = r.map_err(|_| "index")?;
        if info.lines > 0 {
            out.push(info);
        }
    }
    Ok(out)
}
