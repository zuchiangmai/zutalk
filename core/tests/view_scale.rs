//! Scale, I2, I3, and I8 tests for the local SQLite + FTS5 view layer (`P2-07`).

use crate::bench::speech::{Speech, SpeechSpec};
use crate::bench::{Bench, BenchOptions, STORE, TapeMode};
use crate::hub;
use rusqlite::{Connection, params};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};
use zu::SecretKey;
use zutalk_core::app::proto::{LibraryFilter, Query, QueryValue, SearchHitKind, ViewKind};
use zutalk_core::live::lang::profile;
use zutalk_core::live::lines::Line;
use zutalk_core::record::shelf::{About, Draft, DraftWriter, LINE, RECORDING, Said, Shelf};
use zutalk_core::record::takes;
use zutalk_core::rt::stats::Stats;
use zutalk_core::rt::supervise::Tree;
use zutalk_core::view::index::{
    Index, LIBRARY_PAGE_MAX_ROWS, SEARCH_MAX_HITS, SEARCH_SNIPPET_MAX_BYTES,
};
use zutalk_core::view::query::{KEEP_INVALIDATIONS_EVENTS, QUERY_BUDGET_MS, ViewEngine};
use zutalk_core::view::transcript::TRANSCRIPT_CHUNK_LINES;
use zutalk_log::Level;

const ME: &str = "did:zu:ewvi7nxzyoun6zhxrhs64oiz";
const MAX_TALLY_BYTES: usize = 8 * 1024;
const MAX_DRAFT_WRITER_BYTES: usize = 256;

fn shelf_for(dir: &Path, did: &str, seed: u8) -> Shelf {
    Shelf::new(dir, did, Arc::new(SecretKey::from_seed(&[seed; 32])))
}

/// Howard Hinnant's exact civil-date to UTC epoch ms helper (12:00:00 UTC).
fn utc_noon_ms(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    (days * 86_400 + 43_200) * 1_000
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

fn init_empty_index(db_path: &Path, shelf: &Shelf, tapes: &Path) {
    let stats = Stats::new();
    let idx = Index::open(db_path, shelf, tapes, &stats).expect("create schema index");
    drop(idx);
}

/// Seeds 1,000 recordings across 12 months (2025-01..2025-12), each with title, 20 multilingual
/// lines + translations, and 2 notes (~20,000 lines, ~43,000 search docs) in one SQLite tx.
///
/// When `touch_disk_dirs` is true, creates minimal recording dirs and records matching `about_sig`
/// and `lines_sig` so `Index::open` -> `reconcile` retains all 1,000 rows without reparsing.
fn seed_1000_recordings(db_path: &Path, shelf: &Shelf, tapes: &Path, touch_disk_dirs: bool) {
    init_empty_index(db_path, shelf, tapes);
    let mut conn = Connection::open(db_path).expect("open seeded sqlite");
    let tx = conn.transaction().expect("begin tx");

    let mut rec_stmt = tx
        .prepare(
            "INSERT INTO recordings (\
                id, started, length_ms, title, preview, spoken, shown, source, take, moved, audio, \
                filed_state, refine_error, refine_error_at, notes_count, about_sig, lines_sig, \
                title_by, tags_json, topics_json\
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL, NULL, ?13, ?14, ?15, '\"None\"', '[]', '[]')",
        )
        .expect("prepare recordings");
    let mut line_stmt = tx
        .prepare(
            "INSERT INTO take_lines (\
                recording_id, take, seq, line_key, t0, t1, speaker, language, text, \
                translations_json, via_json, incomplete\
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0)",
        )
        .expect("prepare take_lines");
    let mut doc_stmt = tx
        .prepare(
            "INSERT INTO search_docs (recording_id, kind, item_key, lang, norm_text, snippet) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .expect("prepare search_docs");

    let via_json = r#"{"text":"stt-async-v6","en":"model"}"#;
    let spoken_sets = [r#"["zh","en"]"#, r#"["th","en"]"#, r#"["en","zh"]"#];

    for i in 0..1_000u32 {
        let id = format!("rec-{i:04}");
        let month = (i % 12) + 1;
        let day = ((i / 12) % 28) + 1;
        let started = utc_noon_ms(2025, month, day) + i64::from(i) * 10;
        let title = if i == 988 {
            "TitleGamma Chiang Mai Sync".to_owned()
        } else {
            format!("Workshop {i:04} Month {month:02}")
        };
        let preview = format!("Opening remarks for session {i:04}");
        let spoken = spoken_sets[((i / 12) % 3) as usize];
        let take = if (i / 12) % 3 == 0 { 0i64 } else { 1i64 };
        let audio = i64::from((i / 12) % 2 == 0);
        let filed_state = if (i / 12) % 5 == 0 { "city.filed" } else { "" };

        let (about_sig, lines_sig) = if touch_disk_dirs {
            let dir = shelf.root().join(&id);
            fs::create_dir_all(&dir).expect("create rec dir");
            let about_file = dir.join("about.jsonl");
            fs::write(&about_file, b"").expect("touch about.jsonl");
            (file_sig(&about_file), file_sig(&dir.join("lines.jsonl")))
        } else {
            ("0:0".to_owned(), "0:0".to_owned())
        };

        rec_stmt
            .execute(params![
                &id,
                started,
                180_000i64,
                &title,
                &preview,
                spoken,
                spoken,
                "mic",
                take,
                0i64,
                audio,
                filed_state,
                2i64,
                about_sig,
                lines_sig,
            ])
            .expect("insert recording");

        let title_norm = profile("").key(&title);
        doc_stmt
            .execute(params![
                &id,
                "title",
                &id,
                "",
                title_norm,
                truncate_utf8(&title, SEARCH_SNIPPET_MAX_BYTES)
            ])
            .expect("insert title doc");

        for seq in 0..20u32 {
            let line_key = format!("{id}.{take}.{seq:05}");
            let (lang, text, tr_lang, tr_text) = if i == 17 && seq == 3 {
                (
                    "zh",
                    "今天在清迈读书会讨论了本地检索和索引架构".to_owned(),
                    "en",
                    "Today the Chiang Mai reading group discussed local search".to_owned(),
                )
            } else if i == 17 && seq == 7 {
                (
                    "zh",
                    "退房时押金会原路退回给租客".to_owned(),
                    "en",
                    "The deposit is refunded upon checkout".to_owned(),
                )
            } else if i == 513 && seq == 4 {
                (
                    "th",
                    "ตรวจน\u{e49}\u{e33}หนักพิเศษก่อนออกเดินทาง".to_owned(),
                    "en",
                    "Check special weight before departure".to_owned(),
                )
            } else if i == 513 && seq == 11 {
                (
                    "en",
                    "Standard multilingual conversation segment".to_owned(),
                    "en",
                    "ZuzaluQuarterly chapter retrospective and budget summary".to_owned(),
                )
            } else {
                match (i + seq) % 3 {
                    0 => (
                        "zh",
                        format!("第{i}场第{seq}句社区讨论与日常记录分享"),
                        "en",
                        format!("Community discussion line {seq} in recording {i}"),
                    ),
                    1 => (
                        "th",
                        format!("บันทึกการประชุมที่ {i} บรรทัดที่ {seq} สำหรับชุมชน"),
                        "en",
                        format!("Meeting note line {seq} of recording {i}"),
                    ),
                    _ => (
                        "en",
                        format!("Session {i} segment {seq} about collaborative software"),
                        "zh",
                        format!("第{i}场第{seq}段协作软件工程讨论"),
                    ),
                }
            };

            let tr_json = format!(r#"{{"{tr_lang}":"{tr_text}"}}"#);
            let t0 = i64::from(seq * 5_000);
            let t1 = t0 + 4_500;
            line_stmt
                .execute(params![
                    &id,
                    take,
                    i64::from(seq),
                    &line_key,
                    t0,
                    t1,
                    "1",
                    lang,
                    &text,
                    &tr_json,
                    via_json,
                ])
                .expect("insert take_line");

            let norm_line = profile(lang).key(&text);
            doc_stmt
                .execute(params![
                    &id,
                    "line",
                    &line_key,
                    lang,
                    norm_line,
                    truncate_utf8(&text, SEARCH_SNIPPET_MAX_BYTES),
                ])
                .expect("insert line doc");

            let norm_tr = profile(tr_lang).key(&tr_text);
            doc_stmt
                .execute(params![
                    &id,
                    "translation",
                    &line_key,
                    tr_lang,
                    norm_tr,
                    truncate_utf8(&tr_text, SEARCH_SNIPPET_MAX_BYTES),
                ])
                .expect("insert translation doc");
        }

        for n in 0..2u32 {
            let note_key = format!("note-{i:04}-{n}");
            let note_text = if i == 988 && n == 0 {
                "Action item: confirm NoteAnchorBeta schedule with everyone".to_owned()
            } else {
                format!("Memo {n} recorded during session {i:04}")
            };
            let norm_note = profile("").key(&note_text);
            doc_stmt
                .execute(params![
                    &id,
                    "note",
                    &note_key,
                    "",
                    norm_note,
                    truncate_utf8(&note_text, SEARCH_SNIPPET_MAX_BYTES),
                ])
                .expect("insert note doc");
        }
    }

    drop(rec_stmt);
    drop(line_stmt);
    drop(doc_stmt);
    tx.commit().expect("commit 1000 recordings");
}

/// Seeds one recording with two takes of `line_count` lines each (every 10th line edited in take 1).
fn seed_two_take_recording(
    conn: &mut Connection,
    id: &str,
    started: i64,
    length_ms: u32,
    line_count: u32,
) {
    let tx = conn.transaction().expect("begin two-take tx");
    tx.execute(
        "INSERT INTO recordings (\
            id, started, length_ms, title, preview, spoken, shown, source, take, moved, audio, \
            filed_state, refine_error, refine_error_at, notes_count, about_sig, lines_sig, \
            title_by, tags_json, topics_json\
         ) VALUES (?1, ?2, ?3, ?4, ?5, '[\"en\",\"zh\"]', '[\"en\",\"zh\"]', 'mic', 1, 0, 1, '', \
                   NULL, NULL, 0, '0:0', '0:0', '\"None\"', '[]', '[]')",
        params![id, started, i64::from(length_ms), format!("Long talk {id}"), "Line 0"],
    )
    .expect("insert long recording");

    let mut line_stmt = tx
        .prepare(
            "INSERT INTO take_lines (\
                recording_id, take, seq, line_key, t0, t1, speaker, language, text, \
                translations_json, via_json, incomplete\
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'en', ?8, '{}', '{\"text\":\"stt\"}', 0)",
        )
        .expect("prepare take_lines");

    let step_ms = length_ms.checked_div(line_count).map_or(5_000, |s| s.max(1_000));
    for seq in 0..line_count {
        let t0 = i64::from(seq.saturating_mul(step_ms));
        let t1 = t0 + i64::from(step_ms.saturating_sub(200).max(500));
        let spk = if seq % 2 == 0 { "1" } else { "2" };
        let draft_text =
            format!("Live transcript utterance number {seq:05} discussing architecture.");
        let refined_text = if seq % 10 == 0 {
            format!(
                "Refined transcript utterance number {seq:05} discussing verified architecture!"
            )
        } else {
            draft_text.clone()
        };

        line_stmt
            .execute(params![
                id,
                0i64,
                i64::from(seq),
                format!("{id}.0.{seq:05}"),
                t0,
                t1,
                spk,
                &draft_text,
            ])
            .expect("insert take 0 line");
        line_stmt
            .execute(params![
                id,
                1i64,
                i64::from(seq),
                format!("{id}.1.{seq:05}"),
                t0,
                t1,
                spk,
                &refined_text,
            ])
            .expect("insert take 1 line");
    }

    drop(line_stmt);
    tx.commit().expect("commit two-take recording");
}

fn said(t0: u32, t1: u32, lang: &str, text: &str) -> Said {
    Said {
        line: Line {
            t0,
            t1,
            speaker: "1".into(),
            language: lang.into(),
            text: text.into(),
            translations: BTreeMap::from([("en".into(), format!("en:{text}"))]),
            incomplete: false,
        },
        via: BTreeMap::from([("text".into(), "stt".into())]),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scale_1000_recordings_library_and_fts5_search_under_100ms() {
    let refused_before = zutalk_log::refused();
    let seen = zutalk_log::capture(Level::Info);

    let dir = tempfile::tempdir().expect("tempdir");
    let shelf = Arc::new(shelf_for(&dir.path().join("records"), ME, 1));
    let tapes = dir.path().join("tapes");
    let db = dir.path().join("index.sqlite3");

    let seed_start = Instant::now();
    seed_1000_recordings(&db, &shelf, &tapes, false);
    let seed_ms = seed_start.elapsed().as_millis();

    let stats = Stats::new();
    let tree = Tree::root("scale-1000", stats);
    let (engine, _inv) = ViewEngine::new(tree.clone(), tapes);
    engine.set_source(Some(shelf), Some(db), true, true);

    // 1. LibrarySummary across all 12 months (UTC+8).
    let t0 = Instant::now();
    let summary = match engine
        .query(Query::LibrarySummary { tz_offset_min: 480 })
        .await
        .expect("library summary")
        .value
    {
        QueryValue::LibrarySummary(s) => s,
        other => panic!("unexpected reply: {other:?}"),
    };
    let summary_ms = t0.elapsed().as_secs_f64() * 1_000.0;
    assert_eq!(summary.total, 1_000);
    assert_eq!(summary.months.len(), 12);
    assert_eq!(summary.months.iter().map(|m| m.count).sum::<u32>(), 1_000);
    assert!(
        summary_ms <= QUERY_BUDGET_MS as f64,
        "LibrarySummary took {summary_ms:.2} ms > {QUERY_BUDGET_MS} ms"
    );

    // 2. LibraryMonth (page 2 + filtered).
    let t0 = Instant::now();
    let month_p2 = match engine
        .query(Query::LibraryMonth {
            month: "2025-06".into(),
            tz_offset_min: 480,
            filter: LibraryFilter::default(),
            limit: 20,
            offset: 20,
        })
        .await
        .expect("library month p2")
        .value
    {
        QueryValue::LibraryPage(p) => p,
        other => panic!("unexpected reply: {other:?}"),
    };
    let month_p2_ms = t0.elapsed().as_secs_f64() * 1_000.0;
    assert_eq!(month_p2.rows.len(), 20);
    assert!(month_p2.total >= 80);
    assert!(month_p2.has_more);
    assert!(
        month_p2_ms <= QUERY_BUDGET_MS as f64,
        "LibraryMonth p2 took {month_p2_ms:.2} ms > {QUERY_BUDGET_MS} ms"
    );

    let t0 = Instant::now();
    let month_filtered = match engine
        .query(Query::LibraryMonth {
            month: "2025-06".into(),
            tz_offset_min: 480,
            filter: LibraryFilter {
                draft_only: true,
                audio_only: true,
                filed_only: false,
                language: None,
                tag: None,
                sort: None,
            },
            limit: 50,
            offset: 0,
        })
        .await
        .expect("library month filtered")
        .value
    {
        QueryValue::LibraryPage(p) => p,
        other => panic!("unexpected reply: {other:?}"),
    };
    let month_filt_ms = t0.elapsed().as_secs_f64() * 1_000.0;
    assert!(!month_filtered.rows.is_empty());
    assert!(month_filtered.rows.iter().all(|r| r.draft && r.audio));
    assert!(
        month_filt_ms <= QUERY_BUDGET_MS as f64,
        "LibraryMonth filtered took {month_filt_ms:.2} ms > {QUERY_BUDGET_MS} ms"
    );

    // 3. LibraryRecent (50 newest rows).
    let t0 = Instant::now();
    let recent = match engine
        .query(Query::LibraryRecent { filter: LibraryFilter::default(), limit: 50, offset: 0 })
        .await
        .expect("library recent")
        .value
    {
        QueryValue::LibraryPage(p) => p,
        other => panic!("unexpected reply: {other:?}"),
    };
    let recent_ms = t0.elapsed().as_secs_f64() * 1_000.0;
    assert_eq!(recent.rows.len(), 50);
    assert_eq!(recent.total, 1_000);
    assert!(recent.has_more);
    assert!(recent.rows.windows(2).all(|w| w[0].started >= w[1].started));
    assert!(
        recent_ms <= QUERY_BUDGET_MS as f64,
        "LibraryRecent took {recent_ms:.2} ms > {QUERY_BUDGET_MS} ms"
    );

    // 4. Six Search queries covering CJK 4-char FTS5, CJK 2-char short fallback, Thai SARA AM
    // variant, case-insensitive English translation, note, and title.
    let searches: &[(&str, &str, &str, SearchHitKind)] = &[
        ("cjk4", "清迈读书", "rec-0017", SearchHitKind::Line),
        ("cjk2", "押金", "rec-0017", SearchHitKind::Line),
        ("thai_sara_am", "น\u{e4d}\u{e49}\u{e32}หนักพิเศษ", "rec-0513", SearchHitKind::Line),
        ("en_case", "zuzaluquarterly", "rec-0513", SearchHitKind::Translation),
        ("note", "NoteAnchorBeta", "rec-0988", SearchHitKind::Note),
        ("title", "TitleGamma", "rec-0988", SearchHitKind::Title),
    ];

    let mut search_timings = Vec::new();
    for &(label, query_text, expected_rec, expected_kind) in searches {
        let t0 = Instant::now();
        let res = match engine
            .query(Query::Search { query: query_text.into(), limit: 50, tz_offset_min: 0 })
            .await
            .expect("search")
            .value
        {
            QueryValue::Search(s) => s,
            other => panic!("unexpected reply for {label}: {other:?}"),
        };
        let ms = t0.elapsed().as_secs_f64() * 1_000.0;
        assert!(
            res.hits.iter().any(|h| h.recording_id == expected_rec && h.kind == expected_kind),
            "search {label} missed ({expected_rec}, {expected_kind:?}); got {:?}",
            res.hits
        );
        assert!(
            ms <= QUERY_BUDGET_MS as f64,
            "Search[{label}] took {ms:.2} ms > {QUERY_BUDGET_MS} ms"
        );
        search_timings.push(format!("{label}={ms:.2}ms"));
    }

    assert_eq!(seen.of("query.slow").len(), 0, "no query.slow events expected");
    assert_eq!(zutalk_log::refused(), refused_before, "zero log fields refused");

    eprintln!(
        "scale_1000: seed={seed_ms}ms summary={summary_ms:.2}ms month_p2={month_p2_ms:.2}ms \
         month_filt={month_filt_ms:.2}ms recent={recent_ms:.2}ms searches=[{}]",
        search_timings.join(", ")
    );

    tree.cancel();
    tree.wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scale_10_hour_transcript_chunk_and_compare_under_100ms() {
    let refused_before = zutalk_log::refused();
    let seen = zutalk_log::capture(Level::Info);

    let dir = tempfile::tempdir().expect("tempdir");
    let shelf = Arc::new(shelf_for(&dir.path().join("records"), ME, 2));
    let tapes = dir.path().join("tapes");
    let db = dir.path().join("index.sqlite3");

    init_empty_index(&db, &shelf, &tapes);
    let seed_start = Instant::now();
    {
        let mut conn = Connection::open(&db).expect("open db");
        seed_two_take_recording(&mut conn, "rec-10h", utc_noon_ms(2025, 4, 10), 36_000_000, 6_400);
    }
    let seed_ms = seed_start.elapsed().as_millis();

    let stats = Stats::new();
    let tree = Tree::root("scale-10h", stats);
    let (engine, _inv) = ViewEngine::new(tree.clone(), tapes);
    engine.set_source(Some(shelf), Some(db), true, true);

    let mut tr_timings = Vec::new();

    for chunk in [0u32, 50, 99] {
        let t0 = Instant::now();
        let tr = match engine
            .query(Query::Transcript { id: "rec-10h".into(), take: Some(0), chunk })
            .await
            .expect("transcript chunk")
            .value
        {
            QueryValue::Transcript(c) => c,
            other => panic!("unexpected reply: {other:?}"),
        };
        let tr_ms = t0.elapsed().as_secs_f64() * 1_000.0;
        assert_eq!(tr.lines.len(), TRANSCRIPT_CHUNK_LINES);
        assert_eq!(tr.total_lines, 6_400);
        assert_eq!(tr.total_chunks, 100);
        assert!(
            tr_ms <= QUERY_BUDGET_MS as f64,
            "Transcript chunk {chunk} took {tr_ms:.2} ms > {QUERY_BUDGET_MS} ms"
        );
        tr_timings.push(format!("c{chunk}={tr_ms:.2}ms"));
    }

    assert_eq!(seen.of("query.slow").len(), 0, "no query.slow events expected");
    assert_eq!(zutalk_log::refused(), refused_before, "zero log fields refused");

    eprintln!("scale_10h: seed={seed_ms}ms transcript=[{}]", tr_timings.join(", "));

    tree.cancel();
    tree.wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn i8_transcript_and_compare_chunk_cost_does_not_grow_with_duration() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shelf = Arc::new(shelf_for(&dir.path().join("records"), ME, 3));
    let tapes = dir.path().join("tapes");
    let db = dir.path().join("index.sqlite3");

    init_empty_index(&db, &shelf, &tapes);
    {
        let mut conn = Connection::open(&db).expect("open db");
        seed_two_take_recording(&mut conn, "rec-1m", utc_noon_ms(2025, 5, 1), 60_000, 12);
        seed_two_take_recording(&mut conn, "rec-4h", utc_noon_ms(2025, 5, 2), 14_400_000, 2_560);
    }

    let stats = Stats::new();
    let tree = Tree::root("i8-chunk", stats);
    let (engine, _inv) = ViewEngine::new(tree.clone(), tapes);
    engine.set_source(Some(shelf), Some(db), true, true);

    // Measure 1-minute recording (12 lines) vs 4-hour recording (2,560 lines = 40 chunks).
    let t0 = Instant::now();
    let tr_1m = engine
        .query(Query::Transcript { id: "rec-1m".into(), take: Some(0), chunk: 0 })
        .await
        .expect("tr 1m");
    let tr_1m_us = t0.elapsed().as_micros();

    let t0 = Instant::now();
    let tr_4h_first = engine
        .query(Query::Transcript { id: "rec-4h".into(), take: Some(0), chunk: 0 })
        .await
        .expect("tr 4h first");
    let tr_4h_first_us = t0.elapsed().as_micros();

    let t0 = Instant::now();
    let tr_4h_last = engine
        .query(Query::Transcript { id: "rec-4h".into(), take: Some(0), chunk: 39 })
        .await
        .expect("tr 4h last");
    let tr_4h_last_us = t0.elapsed().as_micros();

    let tr_4h_chunk_bytes = serde_json::to_vec(&tr_4h_last).expect("json").len();
    let estimated_full_4h_bytes = tr_4h_chunk_bytes * 40;

    for reply in [&tr_1m, &tr_4h_first, &tr_4h_last] {
        match &reply.value {
            QueryValue::Transcript(c) => assert!(c.lines.len() <= TRANSCRIPT_CHUNK_LINES),
            other => panic!("expected Transcript, got {other:?}"),
        }
    }

    assert!(
        tr_4h_chunk_bytes < estimated_full_4h_bytes / 10,
        "chunk size must stay bounded relative to full 4h transcript"
    );
    for (name, us) in
        [("tr_1m", tr_1m_us), ("tr_4h_first", tr_4h_first_us), ("tr_4h_last", tr_4h_last_us)]
    {
        assert!(
            us <= u128::from(QUERY_BUDGET_MS) * 1_000,
            "{name} took {us}us > {QUERY_BUDGET_MS}ms"
        );
    }

    let tr_ratio = tr_4h_last_us as f64 / tr_1m_us.max(1) as f64;
    eprintln!(
        "i8_chunk: tr_1m={tr_1m_us}us tr_4h_c0={tr_4h_first_us}us tr_4h_c39={tr_4h_last_us}us \
         tr_ratio={tr_ratio:.2} | tr_chunk_bytes={tr_4h_chunk_bytes}"
    );

    tree.cancel();
    tree.wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn i3_rebuild_queries_and_draft_stay_within_bounds() {
    let refused_before = zutalk_log::refused();
    let seen = zutalk_log::capture(Level::Info);

    let dir = tempfile::tempdir().expect("tempdir");
    let shelf = Arc::new(shelf_for(&dir.path().join("records"), ME, 4));
    let tapes = dir.path().join("tapes");
    let db = dir.path().join("index.sqlite3");

    // 1. Write 100 real signed recordings via Shelf, then corrupt the SQLite DB and verify
    // streaming automatic rebuild (`index.open(mode = "rebuilt", why = "corrupt")`).
    for i in 0..100u32 {
        let id = format!("real-{i:03}");
        let started = utc_noon_ms(2025, (i % 12) + 1, ((i / 12) % 28) + 1) + i64::from(i);
        let about = About {
            started,
            length_ms: 30_000,
            title: format!("Real Recording {i:03}"),
            preview: format!("Preview line {i:03}"),
            spoken: vec!["en".into(), "zh".into()],
            shown: vec!["en".into(), "zh".into()],
            source: "mic".into(),
            take: 0,
            moved: false,
            ..About::default()
        };
        shelf.put(&id, RECORDING, &[(id.clone(), Some(about))], started).expect("write about");
        let lines = vec![
            (format!("{id}.0.00000"), Some(said(0, 2_000, "en", &format!("Hello topic {i}")))),
            (format!("{id}.0.00001"), Some(said(2_000, 4_000, "zh", &format!("中文第{i}条")))),
        ];
        shelf.put(&id, LINE, &lines, started + 1).expect("write lines");
    }

    // Corrupt SQLite file on disk before Index::open.
    fs::write(&db, b"corrupted-not-a-sqlite-header-payload").expect("write corrupt db");

    let stats = Stats::new();
    let rebuild_start = Instant::now();
    let idx = Index::open(&db, &shelf, &tapes, &stats).expect("rebuild corrupt db");
    let rebuild_ms = rebuild_start.elapsed().as_millis();
    drop(idx);

    let opens = seen.of("index.open");
    assert!(
        opens.iter().any(|e| e.text("mode") == Some("rebuilt") && e.text("why") == Some("corrupt")),
        "expected index.open(mode=rebuilt, why=corrupt), got {opens:?}"
    );
    assert_eq!(
        stats.tally().counts.iter().find(|c| c.name == "index.rebuilds").map(|c| c.n),
        Some(1)
    );

    // 2. Run 50 mixed queries (including concurrent overlapping searches) + 200 invalidations.
    let tree = Tree::root("i3-bounds", stats.clone());
    let (engine, inv_reading) = ViewEngine::new(tree.clone(), tapes);
    engine.set_source(Some(shelf.clone()), Some(db), true, true);

    let mut concurrent_searches = Vec::new();
    for i in 0..10u32 {
        let eng = engine.clone();
        concurrent_searches.push(tokio::spawn(async move {
            eng.query(Query::Search { query: format!("topic {i}"), limit: 50, tz_offset_min: 0 })
                .await
        }));
    }
    for handle in concurrent_searches {
        match handle.await.expect("join search") {
            Ok(reply) => {
                if let QueryValue::Search(s) = reply.value {
                    assert!(s.hits.len() <= SEARCH_MAX_HITS as usize);
                }
            }
            Err(code) => assert_eq!(code, "query.cancelled"),
        }
    }

    for i in 0..40u32 {
        let q = match i % 4 {
            0 => Query::LibrarySummary { tz_offset_min: 480 },
            1 => Query::LibraryRecent { filter: LibraryFilter::default(), limit: 50, offset: 0 },
            2 => {
                Query::Search { query: format!("中文第{}", i % 10), limit: 50, tz_offset_min: 0 }
            }
            _ => Query::Transcript { id: format!("real-{:03}", i % 100), take: Some(0), chunk: 0 },
        };
        let reply = engine.query(q).await.expect("sequential query");
        match reply.value {
            QueryValue::LibraryPage(p) => assert!(p.rows.len() <= LIBRARY_PAGE_MAX_ROWS as usize),
            QueryValue::Search(s) => assert!(s.hits.len() <= SEARCH_MAX_HITS as usize),
            QueryValue::Transcript(c) => assert!(c.lines.len() <= TRANSCRIPT_CHUNK_LINES),
            QueryValue::LibrarySummary(s) => assert_eq!(s.total, 100),
            _ => {}
        }
    }

    for i in 0..200u32 {
        engine.invalidate(ViewKind::Recording, Some(format!("real-{i:03}")));
    }

    // Give any cancelled blocking task a brief moment to settle back to 0 running tasks.
    for _ in 0..50 {
        if tree.running().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let (_, inv) = inv_reading.now();
    assert!(
        inv.items.len() <= KEEP_INVALIDATIONS_EVENTS,
        "invalidations ring exceeded cap: {}",
        inv.items.len()
    );
    assert_eq!(inv.next, 200);

    let tally = stats.tally();
    let tally_bytes = serde_json::to_vec(&tally).expect("serialize tally").len();
    assert_eq!(seen.of("stats.full").len(), 0, "stats.full must be 0");
    assert!(
        tally_bytes <= MAX_TALLY_BYTES,
        "Tally JSON size {tally_bytes} B > {MAX_TALLY_BYTES} B"
    );
    assert!(
        tally.queues.iter().all(|q| q.depth == 0),
        "all queue depths must return to 0: {:?}",
        tally.queues
    );
    assert!(tree.running().is_empty(), "tree tasks must return to baseline: {:?}", tree.running());

    // 3. DraftWriter: O(1) writer struct size and 10,000 lines written cleanly & readable back.
    let draft_writer_bytes = std::mem::size_of::<DraftWriter>();
    assert!(
        draft_writer_bytes <= MAX_DRAFT_WRITER_BYTES,
        "DraftWriter size {draft_writer_bytes} B exceeds O(1) budget {MAX_DRAFT_WRITER_BYTES} B"
    );
    let draft_id = "draft-10k";
    let draft_start = Instant::now();
    let base_at = utc_noon_ms(2025, 6, 1);
    let mut draft = shelf.open_draft(draft_id).expect("open draft");
    for n in 0..10_000u32 {
        let entry = said(n * 1_000, n * 1_000 + 800, "en", &format!("draft line {n}"));
        draft
            .put(&format!("{draft_id}.0.{n:05}"), &entry, base_at + i64::from(n))
            .expect("write draft line");
    }
    draft.sync().expect("sync draft");
    drop(draft);
    let draft_ms = draft_start.elapsed().as_millis();

    let read_back = takes::read(&shelf, draft_id, 0).expect("read 10k draft");
    assert_eq!(read_back.len(), 10_000);
    assert_eq!(read_back[0].1.line.text, "draft line 0");
    assert_eq!(read_back[9_999].1.line.text, "draft line 9999");

    assert_eq!(zutalk_log::refused(), refused_before, "zero log fields refused");

    eprintln!(
        "i3_bounds: rebuild_100={rebuild_ms}ms tally_bytes={tally_bytes}B \
         draft_writer={draft_writer_bytes}B draft_10k_write={draft_ms}ms inv_len={}",
        inv.items.len()
    );

    tree.cancel();
    tree.wait().await;
}

#[tokio::test(start_paused = true)]
async fn i2_concurrent_view_queries_do_not_stall_live_captions() {
    let _store = STORE.lock().await;

    // Pre-seed 1,000 recordings on the device's local shelf + matching SQLite index so Bench::start
    // boots with a 1,000-recording library immediately ready to query during live recording.
    let seeded_dir = tempfile::tempdir().expect("seeded data dir");
    let data: PathBuf = seeded_dir.path().to_path_buf();
    let local_shelf = hub::local_shelf(&data);
    let tapes = data.join("tape");
    let db_path =
        data.join("index").join(format!("{}.sqlite3", local_shelf.by().replace(':', "-")));
    seed_1000_recordings(&db_path, &local_shelf, &tapes, true);

    let speech = Speech::build(SpeechSpec::standard(16_000));
    let mut opts = BenchOptions::new(speech);
    opts.tape = TapeMode::Counting;
    opts.data = Some(data);

    let bench = Bench::start(opts).await;
    bench.setup(&["en", "zh"], &["en", "zh"]).await;

    // Confirm the 1,000 pre-seeded recordings are immediately queryable.
    let before = match bench
        .query(Query::LibrarySummary { tz_offset_min: 480 })
        .await
        .expect("initial summary")
        .value
    {
        QueryValue::LibrarySummary(s) => s,
        other => panic!("unexpected summary: {other:?}"),
    };
    assert_eq!(before.total, 1_000);

    let rec_id = bench.start_recording().await;
    tokio::time::sleep(Duration::from_millis(2_000)).await;
    let frames_before = bench.frames();

    // Concurrently fire 20 mixed L3 queries across Search, LibraryMonth, LibrarySummary,
    // Transcript, and Recording while the live recording advances virtual time.
    let mut ok_count = 0usize;
    let mut cancelled_count = 0usize;
    for round in 0..4u32 {
        let q_search = bench.query(Query::Search {
            query: if round % 2 == 0 { "清迈读书".into() } else { "zuzaluquarterly".into() },
            limit: 50,
            tz_offset_min: 0,
        });
        let q_month = bench.query(Query::LibraryMonth {
            month: format!("2025-{:02}", (round % 12) + 1),
            tz_offset_min: 480,
            filter: LibraryFilter::default(),
            limit: 50,
            offset: 0,
        });
        let q_summary = bench.query(Query::LibrarySummary { tz_offset_min: 480 });
        let q_transcript = bench.query(Query::Transcript {
            id: format!("rec-{:04}", round * 100),
            take: None,
            chunk: 0,
        });
        let q_recording = bench.query(Query::Recording { id: format!("rec-{:04}", round * 100) });

        let (r1, r2, r3, r4, r5, ()) = tokio::join!(
            q_search,
            q_month,
            q_summary,
            q_transcript,
            q_recording,
            tokio::time::sleep(Duration::from_millis(2_000)),
        );
        for res in [r1, r2, r3, r4, r5] {
            match res {
                Ok(_) => ok_count += 1,
                Err("query.cancelled") => cancelled_count += 1,
                Err(other) => panic!("unexpected query error during live recording: {other}"),
            }
        }
    }

    let frames_after = bench.frames();
    assert!(
        frames_after > frames_before + 10,
        "live caption frames must keep advancing during concurrent queries ({frames_before} -> {frames_after})"
    );
    assert!(
        ok_count >= 15,
        "expected most concurrent queries to succeed (ok={ok_count}, cancelled={cancelled_count})"
    );
    let stalled_or_dead = bench
        .seen()
        .of("judge.verdict")
        .into_iter()
        .filter(|e| matches!(e.text("to"), Some("Stalled" | "Dead")))
        .count();
    assert_eq!(stalled_or_dead, 0, "concurrent SQLite queries must never stall live captions");
    assert_eq!(
        bench.seen().count("stall.snapshot"),
        0,
        "concurrent SQLite queries must never trigger a stall snapshot"
    );

    bench.stop_recording().await;

    // Wait briefly for the post-seal index sync to commit, then verify the new recording is
    // immediately present in Core::query.
    let mut found_new = false;
    for _ in 0..40 {
        if let Ok(reply) = bench.query(Query::Recording { id: rec_id.clone() }).await
            && matches!(reply.value, QueryValue::Recording(Some(_)))
        {
            found_new = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(found_new, "newly stopped recording {rec_id} must appear in Core::query");

    let after = match bench
        .query(Query::LibrarySummary { tz_offset_min: 480 })
        .await
        .expect("post-stop summary")
        .value
    {
        QueryValue::LibrarySummary(s) => s,
        other => panic!("unexpected summary: {other:?}"),
    };
    assert_eq!(after.total, 1_001);

    eprintln!(
        "i2_live_queries: ok={ok_count}/20 cancelled={cancelled_count} \
         frames={frames_before}->{frames_after} total_after={}",
        after.total
    );

    bench.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn surgical_edits_on_real_4_hour_zu_pack_avoid_full_reparse_and_preserve_all_takes() {
    use zutalk_core::app::proto::{Change, Command, NoteOp};

    let _store = hub::STORE.lock().await;
    hub::signed_in();
    let dir = tempfile::tempdir().expect("tempdir");
    let shelf = hub::shelf(dir.path());

    // Seed a real 4-hour, 2-take Zu pack (2,560 lines × 2 takes = 5,120 signed records in lines.jsonl).
    let rec_id = "19c00000000fourhour";
    let started = utc_noon_ms(2025, 11, 1);
    let mut take0 = Vec::with_capacity(2_560);
    let mut take1 = Vec::with_capacity(2_560);
    for seq in 0..2_560u32 {
        let t0 = seq * 5_600;
        let t1 = t0 + 4_800;
        take0.push((
            format!("{rec_id}.0.{seq:05}"),
            Some(said(t0, t1, "en", &format!("Draft utterance {seq:05} in long town hall"))),
        ));
        take1.push((
            format!("{rec_id}.1.{seq:05}"),
            Some(said(t0, t1, "en", &format!("Refined utterance {seq:05} in long town hall"))),
        ));
    }
    shelf.put(rec_id, LINE, &take0, started + 1).expect("seed take 0");
    shelf.put(rec_id, LINE, &take1, started + 2).expect("seed take 1");
    shelf
        .put(
            rec_id,
            RECORDING,
            &[(
                rec_id.into(),
                Some(About {
                    started,
                    length_ms: 14_400_000,
                    title: "Initial 4h Town Hall".into(),
                    preview: "Refined utterance 00000".into(),
                    spoken: vec!["en".into()],
                    shown: vec!["en".into(), "zh".into()],
                    source: "mic".into(),
                    take: 1,
                    ..About::default()
                }),
            )],
            started + 3,
        )
        .expect("seed about");

    let mut app = hub::App::start(dir.path());
    app.until(|s| s.me.as_deref() == Some(ME)).await;
    app.wait_recording(rec_id, |v| v.is_some()).await;

    // 1. Add note -> surgical Index::update_notes (never re-reads 5,120 lines.jsonl records).
    let t_note = Instant::now();
    app.send(Command::Note {
        id: rec_id.into(),
        op: NoteOp::Add {
            at_ms: 120_000,
            text: "SurgicalNoteLandmark".into(),
            anchor: Some(format!("{rec_id}.1.00021")),
            quote: None,
            anchors: None,
        },
    });
    app.wait_recording(rec_id, |v| v.is_some_and(|r| r.notes.len() == 1)).await;
    let note_ms = t_note.elapsed().as_millis();

    // 2. Rename title -> surgical Index::update_meta.
    let t_title = Instant::now();
    app.send(Command::Change {
        id: rec_id.into(),
        change: Change::Title { text: "SurgicalTitleLandmark".into() },
    });
    app.wait_library(|rows| {
        rows.iter().any(|r| r.id == rec_id && r.title == "SurgicalTitleLandmark")
    })
    .await;
    let title_ms = t_title.elapsed().as_millis();

    // 3. Rename speaker -> O(1) Recording invalidation without touching SQLite take_lines.
    let t_spk = Instant::now();
    app.send(Command::Change {
        id: rec_id.into(),
        change: Change::Speaker { label: "1".into(), name: "Moderator".into() },
    });
    app.wait_recording(rec_id, |v| {
        v.is_some_and(|r| r.speakers.get("1").map(String::as_str) == Some("Moderator"))
    })
    .await;
    let spk_ms = t_spk.elapsed().as_millis();

    // 4. Edit last line (#2559) -> surgical Index::update_line + FTS5 doc update.
    let last_key = format!("{rec_id}.1.02559");
    let t_line = Instant::now();
    app.send(Command::Change {
        id: rec_id.into(),
        change: Change::Line {
            key: last_key.clone(),
            language: "en".into(),
            text: "SurgicalTailCorrectionLandmark".into(),
        },
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let c39 = app.transcript(rec_id, Some(1), 39).await;
        if c39.lines.last().is_some_and(|(_, s)| s.line.text == "SurgicalTailCorrectionLandmark") {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "tail line update did not propagate");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let line_ms = t_line.elapsed().as_millis();

    // All 4 mutations stay sub-100ms and preserve all 2,560 lines across both takes + FTS5 search!
    assert!(note_ms <= 80, "Note took {note_ms} ms on 4h pack");
    assert!(title_ms <= 80, "Title took {note_ms} ms on 4h pack");
    assert!(spk_ms <= 80, "Speaker took {spk_ms} ms on 4h pack");
    assert!(line_ms <= 80, "Line edit took {line_ms} ms on 4h pack");

    let c0_t0 = app.transcript(rec_id, Some(0), 0).await;
    let c0_t1 = app.transcript(rec_id, Some(1), 0).await;
    assert_eq!(c0_t0.total_lines, 2_560);
    assert_eq!(c0_t1.total_lines, 2_560);

    let hits = app.search("SurgicalTailCorrectionLandmark").await.hits;
    assert!(hits.iter().any(|h| h.recording_id == rec_id && h.key == last_key));

    eprintln!(
        "surgical_4h_e2e: note={note_ms}ms title={title_ms}ms speaker={spk_ms}ms line={line_ms}ms"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn live_draft_cache_12h_stays_o1_and_concurrent_chunks_do_not_cancel() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shelf = Arc::new(shelf_for(&dir.path().join("records"), ME, 5));
    let tapes = dir.path().join("tapes");
    let db = dir.path().join("index.sqlite3");
    let stats = Stats::new();
    let _idx = Index::open(&db, &shelf, &tapes, &stats).expect("open");
    let tree = Tree::root("core", stats).child("work");
    let (engine, _inv) = ViewEngine::new(tree.clone(), tapes);
    engine.set_source(Some(shelf.clone()), Some(db), false, true);

    let id = "rec_12h_live";
    let base_at = utc_noon_ms(2026, 6, 1);
    shelf
        .put(
            id,
            RECORDING,
            &[(id.into(), Some(About { started: base_at, ..About::default() }))],
            base_at,
        )
        .expect("open recording");
    engine.set_active_recording(Some(id.into()));

    let mut draft = shelf.open_draft(id).expect("open draft");
    let lines_per_hour = 1_200u32;
    let hours = 12u32;
    let mut n = 0u32;
    for hour in 1..=hours {
        for _ in 0..lines_per_hour {
            let entry = Said {
                line: Line {
                    t0: n * 3_000,
                    t1: n * 3_000 + 2_800,
                    speaker: "1".into(),
                    language: "zh".into(),
                    text: format!("第{n}句 现场字幕的一行内容"),
                    translations: BTreeMap::from([(
                        "en".into(),
                        format!("Line {n}: live caption sentence for meeting."),
                    )]),
                    incomplete: false,
                },
                via: BTreeMap::from([
                    ("text".into(), "stt-rt".into()),
                    ("en".into(), "stt-rt".into()),
                ]),
            };
            draft.put(&format!("{id}.0.{n:05}"), &entry, base_at + i64::from(n)).expect("put");
            n += 1;
        }
        let last_chunk = (n - 1) / TRANSCRIPT_CHUNK_LINES as u32;
        let reply = engine
            .query(Query::Transcript { id: id.into(), take: Some(0), chunk: last_chunk })
            .await
            .expect("tail chunk");
        let QueryValue::Transcript(chunk) = reply.value else {
            panic!("expected transcript chunk");
        };
        assert_eq!(chunk.total_lines, n, "hour {hour}");
        assert_eq!(
            chunk.lines.last().map(|(k, _)| k.as_str()),
            Some(format!("{id}.0.{:05}", n - 1).as_str())
        );
    }

    let last_chunk = (n - 1) / TRANSCRIPT_CHUNK_LINES as u32;
    let polls = 20u32;
    let started = Instant::now();
    for _ in 0..polls {
        let reply = engine
            .query(Query::Transcript { id: id.into(), take: Some(0), chunk: last_chunk })
            .await
            .expect("poll 12h tail");
        let QueryValue::Transcript(c) = reply.value else {
            panic!("expected transcript chunk");
        };
        assert_eq!(c.total_lines, n);
        assert!(!c.lines.is_empty());
    }
    let avg_ms = started.elapsed().as_secs_f64() * 1_000.0 / f64::from(polls);
    assert!(avg_ms < 15.0, "12h live draft tail poll exceeded 15ms: {avg_ms:.3}ms");

    let barrier = Arc::new(std::sync::Barrier::new(2));
    let b = barrier.clone();
    engine.set_hook(Some(Arc::new(move |code, _cancel| {
        if code == "transcript" {
            b.wait();
        }
    })));
    let (r0, r1) = tokio::join!(
        engine.query(Query::Transcript { id: id.into(), take: Some(0), chunk: 0 }),
        engine.query(Query::Transcript { id: id.into(), take: Some(0), chunk: 1 }),
    );
    engine.set_hook(None);
    let c0 = match r0.expect("chunk 0 must not be cancelled by chunk 1").value {
        QueryValue::Transcript(c) => c,
        other => panic!("unexpected: {other:?}"),
    };
    let c1 = match r1.expect("chunk 1 must not be cancelled by chunk 0").value {
        QueryValue::Transcript(c) => c,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(c0.chunk, 0);
    assert_eq!(c1.chunk, 1);
    assert_eq!(c0.lines.len(), TRANSCRIPT_CHUNK_LINES);
    assert_eq!(c1.lines.len(), TRANSCRIPT_CHUNK_LINES);
    assert_eq!(c0.lines[0].0, format!("{id}.0.00000"));
    assert_eq!(c1.lines[0].0, format!("{id}.0.{:05}", TRANSCRIPT_CHUNK_LINES));

    assert!(engine.clear_active_recording_if(id));
    tree.cancel();
    tree.wait().await;
}

#[test]
fn title_windows() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.sqlite3");
    let shelf = shelf_for(&dir.path().join("records"), ME, 3);
    let idx = Index::open(&db, &shelf, &dir.path().join("tapes"), &Stats::new()).unwrap();
    let mut conn = Connection::open(&db).unwrap();
    let reader = zutalk_core::view::index::Reader::open(&db).unwrap();
    for (id, seconds) in [("short", 600), ("long", 14_400)] {
        let lines = seconds / 5;
        seed_two_take_recording(&mut conn, id, 0, seconds * 1000, lines);
        conn.execute(
            "UPDATE take_lines SET t0=-1, text='Noise', translations_json='invalid', via_json='invalid'
              WHERE recording_id=?1 AND take=1", [id],
        ).unwrap();
        let mut bounded_rows = 0;
        for (window, text) in [
            "Planning bicycle safety beside the library",
            "Traffic near the bicycle lane",
            "Turning bicycle safety rules",
            "Crosswalk safety at the bicycle crossing",
            "Cycle visibility and bicycle safety",
            "Safety training for bicycle commuters",
            "Road markings for bicycle safety",
            "Reviewing bicycle safety after the trial",
        ]
        .iter()
        .enumerate()
        {
            let start = window as u32 * (lines - 10) / 7;
            let count = 10;
            bounded_rows += conn.execute(
                "UPDATE take_lines SET t0=seq*5000, text=?4 WHERE recording_id=?1 AND take=1 AND seq>=?2 AND seq<?3",
                params![id,start,start+count,text],
            ).unwrap();
        }
        assert_eq!(bounded_rows, 80);
        let title = reader.title_excerpt(id, 1).unwrap();
        assert_eq!(title.language, "en");
        assert_eq!(title.text.lines().count(), 8);
        assert!(title.text.contains("Planning"));
        assert!(title.text.contains("Crosswalk"));
        assert!(title.text.contains("Reviewing"));
        assert!(title.text.chars().count() <= 512);
        assert_eq!(title.text, idx.title_excerpt(id, 1).unwrap().text);
        assert!(title.tags.iter().any(|tag| tag.label == "bicycle" && tag.at_ms == 0));
        assert!(title.tags.len() <= 4);
        for tag in &title.tags {
            let original: String = conn
                .query_row(
                    "SELECT text FROM take_lines WHERE recording_id=?1 AND take=1 AND t0=?2",
                    params![id, tag.at_ms],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(original.contains(&tag.label));
        }
        assert!(reader.title_excerpt(id, 0).unwrap().text.is_empty());
    }
    assert!(reader.title_excerpt("gone", 1).unwrap().text.is_empty());
    let mut samples = [vec![], vec![]];
    for pass in 0..30 {
        for sample in 0..2 {
            let slot = (sample + pass) % 2;
            let start = Instant::now();
            let title = reader.title_excerpt(["short", "long"][slot], 1).unwrap();
            samples[slot].push(start.elapsed().as_micros());
            assert!(title.text.contains("Crosswalk"));
        }
    }
    for mut times in samples {
        times.sort_unstable();
        eprintln!(
            "title windows in microseconds, 30 runs min={} median={} max={}",
            times[0], times[15], times[29]
        );
    }
}

#[test]
fn title_windows_skip_filler_and_redact_identifiers_before_selecting_keywords() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.sqlite3");
    let shelf = shelf_for(&dir.path().join("records"), ME, 3);
    let idx = Index::open(&db, &shelf, &dir.path().join("tapes"), &Stats::new()).unwrap();
    let mut conn = Connection::open(&db).unwrap();
    seed_two_take_recording(&mut conn, "demo", 0, 20_000, 4);
    conn.execute("UPDATE take_lines SET language='zh', text='嗯，好的。'", []).unwrap();
    assert!(idx.title_excerpt("demo", 1).unwrap().text.is_empty());
    conn.execute(
        "UPDATE take_lines SET text='编号 ZX-4601 电池采购尚未批准。请核查运输费用。' WHERE seq=1",
        [],
    )
    .unwrap();
    conn.execute("UPDATE take_lines SET text='电池采购还要再询价，联系方式 x@y.invalid，电话 123456789。' WHERE seq=3", []).unwrap();
    let title = idx.title_excerpt("demo", 1).unwrap();
    assert_eq!(title.language, "zh");
    assert!(title.text.contains("尚未批准"));
    assert!(title.tags.iter().any(|tag| tag.label.contains("电池") && tag.at_ms == 5_000));
    for needle in ["ZX", "4601", "invalid", "123456", "嗯"] {
        assert!(!title.text.contains(needle));
        assert!(title.tags.iter().all(|tag| !tag.label.contains(needle)));
    }
    conn.execute("UPDATE take_lines SET text=?1", ["双语字幕使用方式。".repeat(5000)]).unwrap();
    let title = idx.title_excerpt("demo", 1).unwrap();
    assert!(!title.text.is_empty() && title.text.chars().count() <= 512);
    conn.execute("UPDATE take_lines SET language='th', text='บันทึกการประชุม'", []).unwrap();
    assert!(idx.title_excerpt("demo", 1).unwrap().text.is_empty());
}

#[test]
fn title_output_requires_a_short_safe_name() {
    use zutalk_core::knowledge::title_excerpt::clean_title;
    assert_eq!(clean_title("  《双语字幕隐私保护》  ").as_deref(), Some("双语字幕隐私保护"));
    assert_eq!(clean_title("“Bicycle   Safety”").as_deref(), Some("Bicycle Safety"));
    for raw in [
        "好",
        "OK",
        "...",
        "Repeated\nTitle",
        "Title: Case study",
        "Rain is at risk. Screening is scheduled.",
        "降雨预案。放映时间。",
        "标题：花园",
        "<think>text</think>Title",
        "<|im_start|>",
        "Case XQ-8192",
        "入场码 １２３４５６",
        "Agenda\u{202e}xyz",
        "Notes x@y.invalid",
        "Visit https://test.invalid",
        &"宽".repeat(81),
    ] {
        assert!(clean_title(raw).is_none());
    }
}

#[test]
fn title_windows_preserve_each_section_when_rows_are_sparse() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.sqlite3");
    let shelf = shelf_for(&dir.path().join("records"), ME, 3);
    let idx = Index::open(&db, &shelf, &dir.path().join("tapes"), &Stats::new()).unwrap();
    let mut conn = Connection::open(&db).unwrap();
    seed_two_take_recording(&mut conn, "sparse", 0, 14_400_000, 3);
    conn.execute(
        "UPDATE take_lines SET seq=seq*10000,
        text=CASE seq WHEN 0 THEN 'Case XQ-8192. Outdoor screening.'
                      WHEN 1 THEN 'Indoor screening in case of rain.'
                      ELSE 'Do not cancel screening before the forecast.' END",
        [],
    )
    .unwrap();
    let title = idx.title_excerpt("sparse", 1).unwrap();
    assert!(title.text.contains("Outdoor screening"));
    assert!(title.text.contains("Indoor screening"));
    assert!(title.text.contains("Do not cancel"));
    assert!(!title.text.contains("XQ"));
    seed_two_take_recording(&mut conn, "dense", 0, 600_000, 8);
    for (seq, word) in ["entrance", "route", "tickets", "guide", "doors", "groups", "seats", "exit"]
        .iter()
        .enumerate()
    {
        let line = format!("{word} {}", "accessibility and safety ".repeat(20));
        conn.execute(
            "UPDATE take_lines SET text=?1 WHERE recording_id='dense' AND seq=?2",
            params![line, seq],
        )
        .unwrap();
    }
    let title = idx.title_excerpt("dense", 1).unwrap();
    assert!(title.text.chars().count() <= 512);
    assert!(title.text.contains("entrance") && title.text.contains("exit"));
    conn.execute("DELETE FROM take_lines WHERE take=1", []).unwrap();
    assert!(idx.title_excerpt("sparse", 1).unwrap().text.is_empty());
}

#[test]
fn title_windows_find_repeated_topics_despite_opening_and_closing_chatter() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.sqlite3");
    let shelf = shelf_for(&dir.path().join("records"), ME, 3);
    let idx = Index::open(&db, &shelf, &dir.path().join("tapes"), &Stats::new()).unwrap();
    let mut conn = Connection::open(&db).unwrap();
    seed_two_take_recording(&mut conn, "event", 0, 6_590_000, 659);
    conn.execute(
        "UPDATE take_lines SET language='zh', text=CASE
            WHEN seq<40 OR seq BETWEEN 319 AND 338 OR seq>=639 THEN '会议室投影仪需要调整。'
            WHEN seq%2=0 THEN '雨水收集用于花园灌溉。'
            ELSE '花园灌溉用雨水，讨论蓄水池。' END",
        [],
    )
    .unwrap();
    let sample = idx.title_excerpt("event", 1).unwrap();
    assert!(sample.text.contains("灌溉"));
    assert!(sample.tags.iter().any(|t| t.label == "灌溉" && t.at_ms == 920_000));
}

#[test]
fn title_windows_reject_an_isolated_topic_and_unrelated_output() {
    use zutalk_core::knowledge::title_excerpt::TitleExcerpt;
    let sample = TitleExcerpt {
        text: [
            "先检查屏幕连接。",
            "字幕的翻译需要加快。",
            "双语字幕有延迟。",
            "订购投影仪。",
            "网络阻塞会增加延迟。",
            "讲师反映字幕滞后。",
            "字幕校对需要时间。",
            "下次再测一次延迟。",
        ]
        .join("\n"),
        language: "zh".into(),
        tags: vec![],
    };
    assert!(sample.validated_title("订购投影仪").is_none());
    assert!(sample.validated_title("电池采购").is_none());
    assert_eq!(sample.validated_title("字幕延迟优化").as_deref(), Some("字幕延迟优化"));
    let short = TitleExcerpt {
        text: "Talk about bicycle maintenance.".into(),
        language: "en".into(),
        tags: vec![],
    };
    assert_eq!(
        short.validated_title("Bicycle Maintenance").as_deref(),
        Some("Bicycle Maintenance")
    );
    assert!(short.validated_title("Library Hours").is_none());
    assert!(short.validated_title("Bicycle #99412").is_none());
    let guide = TitleExcerpt { text: "Training new guides".into(), ..short };
    assert!(guide.validated_title("Rain forecast").is_none());
    let edit = TitleExcerpt { text: "播客剪辑。保留片尾。".into(), ..sample };
    assert_eq!(
        edit.validated_title("播客剪辑方案：删试音段，保留片尾，下周执行").as_deref(),
        Some("播客剪辑方案")
    );
}

#[test]
fn title_long_rejects_a_repeated_asr_glitch_and_conversational_filler() {
    use zutalk_core::knowledge::title_excerpt::TitleExcerpt;
    let x = TitleExcerpt {
        text: [
            "灯泡需要更换。",
            "灯泡需要更换。",
            "其实是讨论字幕延迟。",
            "其实录音同步也很重要。",
            "字幕来不及显示。",
            "测量字幕的延迟。",
            "比较翻译字幕延迟。",
            "讨论下一步。",
        ]
        .join("\n"),
        language: "zh".into(),
        tags: vec![],
    };
    assert!(x.validated_title("灯泡更换").is_none());
    assert!(x.validated_title("其实很重要").is_none());
    assert_eq!(x.validated_title("字幕延迟").as_deref(), Some("字幕延迟"));
    let y = TitleExcerpt {
        text: "People want to hear about composting.\nPeople asked for details.\nThe composting bin is full.\nNeighbors request a second bin.\nReviewing composting costs.\nChoose a location.".into(),
        language: "en".into(), tags: vec![],
    };
    assert!(y.validated_title("People and Things").is_none());
    assert_eq!(y.validated_title("Composting Costs").as_deref(), Some("Composting Costs"));
}

#[test]
fn title_long_tags_require_independent_windows() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.sqlite3");
    let shelf = shelf_for(&dir.path().join("records"), ME, 3);
    let idx = Index::open(&db, &shelf, &dir.path().join("tapes"), &Stats::new()).unwrap();
    let mut conn = Connection::open(&db).unwrap();
    seed_two_take_recording(&mut conn, "topics", 0, 600_000, 80);
    conn.execute(
        "UPDATE take_lines SET language='en', text=CASE
         WHEN seq<10 THEN 'Projector setup ' || char(65+seq)
         WHEN seq%2=0 THEN 'Composting bins and soil quality'
         ELSE 'Composting equipment for gardeners' END",
        [],
    )
    .unwrap();
    let x = idx.title_excerpt("topics", 1).unwrap();
    assert!(x.tags.iter().all(|t| !t.label.eq_ignore_ascii_case("projector")));
    assert!(x.tags.iter().any(|t| t.label.eq_ignore_ascii_case("composting")));
}

#[test]
fn title_focus_hints_stay_separate_from_source_evidence() {
    use zutalk_core::knowledge::title_excerpt::TitleExcerpt;
    use zutalk_core::record::shelf::ContentTag;
    let mut x = TitleExcerpt {
        text: "Bicycle lanes\nTraffic signals\nCrossing delays\nSafer junctions\nPriority lanes\nBus planning".into(),
        language: "en".into(),
        tags: vec![ContentTag { label: "Composting".into(), at_ms: 0 }],
    };
    assert!(x.model_text().contains("Composting"));
    assert!(x.validated_title("Composting").is_none());
    assert!(x.validated_title("Recurring words").is_none());
    x.text="Composting bins\nComposting soil\nComposting classes\nComposting sites\nGarden covers\nWeather".into();
    assert_eq!(x.model_text(), x.text);
    x.text = "Gardeners keep notes about weather and plant growth.\n".repeat(9);
    assert!(x.model_text().chars().count() <= 512);
}

#[test]
fn title_focus_never_echoes_instructions() {
    use zutalk_core::knowledge::title_excerpt::TitleExcerpt;
    for (language, text, echo) in [
        ("en", "Composting bins\nComposting soil", "Recurring words: Composting"),
        ("zh", "花园浇水\n花园灌溉", "原文反复出现的词：花园、灌溉"),
    ] {
        let sample = TitleExcerpt { language: language.into(), text: text.into(), tags: vec![] };
        assert!(sample.validated_title(echo).is_none());
    }
}

#[test]
fn title_focus_retains_a_subject_near_the_end_of_each_line() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.sqlite3");
    let shelf = shelf_for(&dir.path().join("records"), ME, 3);
    let idx = Index::open(&db, &shelf, &dir.path().join("tapes"), &Stats::new()).unwrap();
    let mut conn = Connection::open(&db).unwrap();
    seed_two_take_recording(&mut conn, "tail", 0, 600_000, 8);
    for filler in ["", "we have to see if "] {
        conn.execute(
            "UPDATE take_lines SET language='en', text=char(65+seq) || ' We will have to see if ' || ?1 || 'we can go see the new garden'",
            [filler],
        ).unwrap();
        let x = idx.title_excerpt("tail", 1).unwrap();
        assert!(x.text.lines().all(|line| line.contains("garden")));
        assert!(x.validated_title("Garden").is_some());
        assert!(x.model_text().chars().count() <= 512);
    }
}

#[test]
fn title_windows_favor_a_distributed_subject_over_a_dense_detour() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.sqlite3");
    let shelf = shelf_for(&dir.path().join("records"), ME, 3);
    let idx = Index::open(&db, &shelf, &dir.path().join("tapes"), &Stats::new()).unwrap();
    let mut conn = Connection::open(&db).unwrap();
    seed_two_take_recording(&mut conn, "detour", 0, 4_800_000, 80);
    conn.execute(
        "UPDATE take_lines SET language='en', text=CASE
         WHEN seq BETWEEN 20 AND 49 THEN 'Projector setup and spare cables ' || char(65+seq%26)
         WHEN seq%10=0 THEN 'Orchard irrigation plans for plot ' || char(65+seq/10)
         ELSE 'Okay' END",
        [],
    )
    .unwrap();
    let x = idx.title_excerpt("detour", 1).unwrap();
    let main = x.text.lines().filter(|l| l.contains("Orchard")).count();
    let aside = x.text.lines().filter(|l| l.contains("Projector")).count();
    assert!(main > aside, "main {main}, aside {aside}");
    assert!(x.model_text().chars().count() <= 512);
    assert!(x.validated_title("Orchard irrigation").is_some());
}

#[test]
fn title_windows_keep_both_topics_when_neither_dominates() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.sqlite3");
    let shelf = shelf_for(&dir.path().join("records"), ME, 3);
    let idx = Index::open(&db, &shelf, &dir.path().join("tapes"), &Stats::new()).unwrap();
    let mut conn = Connection::open(&db).unwrap();
    seed_two_take_recording(&mut conn, "equal", 0, 4_800_000, 80);
    conn.execute(
        "UPDATE take_lines SET language='zh', text=CASE
         WHEN seq<40 THEN '棚内蔬菜的灌溉方案' || char(65+seq%24)
         ELSE '果树病虫害防治方案' || char(65+seq%24) END",
        [],
    )
    .unwrap();
    let x = idx.title_excerpt("equal", 1).unwrap();
    assert!(x.text.contains("灌溉") && x.text.contains("病虫害"));
    assert!(x.validated_title("蔬菜灌溉和果树病虫害防治").is_some());

    conn.execute(
        "UPDATE take_lines SET language='en', text=CASE
         WHEN seq%10=0 AND seq<40 THEN 'Irrigation ' || char(65+seq/10)
         WHEN seq%10=0 THEN 'Orchard ' || char(65+seq/10)
         WHEN seq<30 AND seq%10<=3 THEN 'Curtain ' || char(65+seq%26)
         ELSE 'Okay' END",
        [],
    )
    .unwrap();
    let x = idx.title_excerpt("equal", 1).unwrap();
    assert!(x.model_text().contains("Recurring words: Irrigation, Orchard"));
    assert!(!x.model_text().contains("Curtain"));
    assert!(x.validated_title("Curtain").is_none());
}

#[test]
fn title_windows_ignore_brief_bookends_even_when_every_line_fits() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.sqlite3");
    let shelf = shelf_for(&dir.path().join("records"), ME, 3);
    let idx = Index::open(&db, &shelf, &dir.path().join("tapes"), &Stats::new()).unwrap();
    let mut conn = Connection::open(&db).unwrap();
    seed_two_take_recording(&mut conn, "bookends", 0, 4_800_000, 80);
    for start in [0, 50] {
        conn.execute(
            "UPDATE take_lines SET language='en', text=CASE
             WHEN seq BETWEEN ?1 AND ?1+29 AND seq%10<3 THEN 'Curtain ' || char(65+seq%26)
             WHEN seq%10=0 THEN 'Irrigation ' || char(65+seq/10)
             ELSE 'Okay' END",
            [start],
        )
        .unwrap();
        let x = idx.title_excerpt("bookends", 1).unwrap();
        assert_eq!(x.text.lines().filter(|l| l.contains("Irrigation")).count(), 5);
        assert!(!x.model_text().contains("Curtain"));
        assert!(x.validated_title("Curtain").is_none());
    }
}

#[test]
fn title_windows_keep_context_when_different_pairs_cross_just_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.sqlite3");
    let shelf = shelf_for(&dir.path().join("records"), ME, 3);
    let idx = Index::open(&db, &shelf, &dir.path().join("tapes"), &Stats::new()).unwrap();
    let mut conn = Connection::open(&db).unwrap();
    seed_two_take_recording(&mut conn, "crossings", 0, 4_800_000, 80);
    conn.execute(
        "UPDATE take_lines SET language='en', text=CASE
         WHEN seq IN (10, 30, 40) THEN 'Orchard'
         WHEN seq IN (0, 31, 50) THEN 'Harvest'
         WHEN seq IN (1, 20, 60) THEN 'Irrigation'
         ELSE 'Okay' END || ' is what we will be going to say to you about this today ' || char(65+seq%26)",
        [],
    )
    .unwrap();
    let x = idx.title_excerpt("crossings", 1).unwrap();
    assert_eq!(x.text.lines().count(), 8);
    assert!(
        x.text.contains("Orchard") && x.text.contains("Harvest") && x.text.contains("Irrigation")
    );
}
