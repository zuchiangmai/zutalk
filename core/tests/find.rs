use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use zu::SecretKey;
use zutalk_core::live::lines::Line;
use zutalk_core::record::shelf::{About, LINE, RECORDING, Said, Shelf};
use zutalk_core::rt::stats::Stats;
use zutalk_core::rt::supervise::Tree;
use zutalk_core::view::index::{
    FIND_PAGE_DEFAULT_HITS, FIND_PAGE_MAX_HITS, FindPage, Index, LibraryFilter, LibrarySort,
    Reader, SearchHitKind,
};
use zutalk_core::view::query::{QUERY_BUDGET_MS, Query, QueryValue, ViewEngine};

const ME: &str = "did:zu:ewvi7nxzyoun6zhxrhs64oiz";
const DAY_MS: i64 = 86_400_000;
const MARCH: i64 = 1_741_996_800_000;
const APRIL: i64 = 1_744_675_200_000;
const LONG_TAKE_LINES: u32 = 6_000;

fn shelf_for(dir: &Path) -> Shelf {
    Shelf::new(dir, ME, Arc::new(SecretKey::from_seed(&[5; 32])))
}

fn said(at: u32, language: &str, text: &str, translations: &[(&str, &str)]) -> Said {
    let translations: BTreeMap<String, String> =
        translations.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
    Said {
        line: Line {
            t0: at * 1_000,
            t1: at * 1_000 + 900,
            speaker: "1".into(),
            language: language.into(),
            text: text.into(),
            translations,
            incomplete: false,
        },
        via: BTreeMap::from([("text".to_owned(), "stt-async-v6".to_owned())]),
    }
}

fn write_about(shelf: &Shelf, id: &str, started: i64, length_ms: u32, title: &str, take: u32) {
    let about = About {
        started,
        length_ms,
        title: title.into(),
        spoken: vec!["en".into()],
        shown: vec!["en".into(), "zh".into()],
        source: "mic".into(),
        take,
        ..About::default()
    };
    shelf.put(id, RECORDING, &[(id.to_owned(), Some(about))], started).expect("write about");
}

fn write_take(shelf: &Shelf, id: &str, take: u32, lines: &[Said], at: i64) {
    let entries: Vec<(String, Option<Said>)> = lines
        .iter()
        .enumerate()
        .map(|(n, s)| (format!("{id}.{take}.{n:05}"), Some(s.clone())))
        .collect();
    shelf.put(id, LINE, &entries, at).expect("write lines");
}

fn places(page: &FindPage) -> Vec<(u32, SearchHitKind, &str)> {
    page.hits.iter().map(|hit| (hit.seq, hit.kind, hit.lang.as_str())).collect()
}

#[test]
fn find_reads_one_recording_in_transcript_order_across_originals_and_translations() {
    let dir = tempfile::tempdir().expect("tempdir");
    let tapes = dir.path().join("tapes");
    let db = dir.path().join("index.sqlite3");
    let shelf = shelf_for(&dir.path().join("records"));

    write_about(&shelf, "talk", MARCH, 60_000, "Budget talk", 1);
    write_take(&shelf, "talk", 0, &[said(0, "en", "the draft budget", &[])], MARCH + 1);
    write_take(
        &shelf,
        "talk",
        1,
        &[
            said(0, "en", "The Budget opens the meeting.", &[("zh", "预算开场。")]),
            said(1, "en", "Nothing to see here.", &[("zh", "这里没有。")]),
            said(2, "en", "We cut it.", &[("zh", "我们削减了预算。")]),
            said(3, "en", "ＢＵＤＧＥＴ in full width, budget twice.", &[]),
            said(4, "th", "ทำงบประมาณ", &[("en", "Make a budget.")]),
        ],
        MARCH + 2,
    );
    write_about(&shelf, "other", MARCH + DAY_MS, 60_000, "Another budget", 1);
    write_take(&shelf, "other", 1, &[said(0, "en", "budget elsewhere", &[])], MARCH + DAY_MS + 1);

    let mut index = Index::open(&db, &shelf, &tapes, &Stats::new()).expect("open index");
    let reader = Reader::open(&db).expect("open reader");

    let english = reader.find("talk", 1, "  budget ", 0, 0).expect("find");
    assert_eq!(english.total, 3);
    assert_eq!(english.offset, 0);
    assert_eq!(
        places(&english),
        vec![
            (0, SearchHitKind::Line, "en"),
            (3, SearchHitKind::Line, "en"),
            (4, SearchHitKind::Translation, "en"),
        ]
    );
    assert_eq!(english.hits[0].key, "talk.1.00000");
    assert!(english.hits.iter().all(|hit| hit.key.starts_with("talk.1.")));

    let chinese = reader.find("talk", 1, "预算", 0, 0).expect("find zh");
    assert_eq!(
        places(&chinese),
        vec![(0, SearchHitKind::Translation, "zh"), (2, SearchHitKind::Translation, "zh")]
    );

    let phrase = reader.find("talk", 1, "cut it", 0, 0).expect("find phrase");
    assert_eq!(places(&phrase), vec![(2, SearchHitKind::Line, "en")]);
    assert_eq!(reader.find("talk", 1, "it cut", 0, 0).expect("reordered").total, 0);

    let paged = reader.find("talk", 1, "budget", 2, 1).expect("second range");
    assert_eq!(paged.total, 3);
    assert_eq!(paged.offset, 1);
    assert_eq!(
        places(&paged),
        vec![(3, SearchHitKind::Line, "en"), (4, SearchHitKind::Translation, "en")]
    );
    let past = reader.find("talk", 1, "budget", 2, 9).expect("past the end");
    assert_eq!((past.total, past.hits.len()), (3, 0));

    assert_eq!(reader.find("talk", 1, "zeppelin", 0, 0).expect("no hit"), FindPage::default());
    assert_eq!(reader.find("talk", 1, "   ", 0, 0).expect("blank"), FindPage::default());
    assert_eq!(reader.find("talk", 0, "budget", 0, 0).expect("old take"), FindPage::default());
    assert_eq!(reader.find("gone", 1, "budget", 0, 0).expect("unknown"), FindPage::default());
    assert_eq!(reader.find("talk", 1, "100%", 0, 0).expect("percent").total, 0);

    let corrected = said(1, "en", "Here is the budget after all.", &[("zh", "这里没有。")]);
    index.update_line(&shelf, "talk", "talk.1.00001", &corrected).expect("correct a line");
    let after = Reader::open(&db).expect("reopen").find("talk", 1, "budget", 0, 0).expect("after");
    assert_eq!(after.hits.iter().map(|hit| hit.seq).collect::<Vec<_>>(), vec![0, 1, 3, 4]);
}

#[tokio::test(flavor = "multi_thread")]
async fn find_pages_a_hit_far_into_a_long_recording_within_the_query_budget() {
    let dir = tempfile::tempdir().expect("tempdir");
    let tapes = dir.path().join("tapes");
    let db = dir.path().join("index.sqlite3");
    let shelf = Arc::new(shelf_for(&dir.path().join("records")));

    let lines: Vec<Said> = (0..LONG_TAKE_LINES)
        .map(|n| {
            let text = if n == LONG_TAKE_LINES - 7 {
                "the single lighthouse of the night".to_owned()
            } else if n % 2 == 0 {
                format!("common harbour words number {n}")
            } else {
                format!("plain filler sentence number {n}")
            };
            said(n, "en", &text, &[("zh", "港口的话")])
        })
        .collect();
    write_about(&shelf, "long", MARCH, LONG_TAKE_LINES * 1_000, "Six hours", 1);
    write_take(&shelf, "long", 1, &lines, MARCH + 1);

    let stats = Stats::new();
    let _index = Index::open(&db, &shelf, &tapes, &stats).expect("open index");
    let tree = Tree::root("core", stats).child("work");
    let (engine, _changes) = ViewEngine::new(tree, tapes);

    let ask = |text: &str, limit: u32, offset: u32| Query::Find {
        id: "long".into(),
        take: 1,
        query: text.into(),
        limit,
        offset,
    };
    assert_eq!(engine.query(ask("lighthouse", 0, 0)).await.unwrap_err(), "starting");
    engine.set_source(Some(shelf.clone()), Some(db.clone()), false, true);

    let page = |value: QueryValue| match value {
        QueryValue::Find(page) => page,
        other => panic!("expected find hits, got {other:?}"),
    };

    let rare = page(engine.query(ask("LIGHTHOUSE", 0, 0)).await.expect("rare").value);
    assert_eq!(rare.total, 1);
    assert_eq!(rare.hits[0].seq, LONG_TAKE_LINES - 7);
    assert_eq!(rare.hits[0].key, format!("long.1.{:05}", LONG_TAKE_LINES - 7));

    let started = Instant::now();
    let common = page(engine.query(ask("harbour", 0, 0)).await.expect("common").value);
    let took_ms = started.elapsed().as_millis() as u64;
    assert_eq!(common.total, LONG_TAKE_LINES / 2);
    assert_eq!(common.hits.len(), FIND_PAGE_DEFAULT_HITS as usize);
    assert_eq!(common.hits[1].seq, 2);
    assert!(took_ms <= QUERY_BUDGET_MS, "find took {took_ms} ms > {QUERY_BUDGET_MS} ms");

    let capped = page(engine.query(ask("港口", 10_000, 0)).await.expect("capped").value);
    assert_eq!(capped.total, LONG_TAKE_LINES);
    assert_eq!(capped.hits.len(), FIND_PAGE_MAX_HITS as usize);

    let last =
        page(engine.query(ask("harbour", 50, LONG_TAKE_LINES / 2 - 3)).await.expect("tail").value);
    assert_eq!(last.hits.len(), 3);
    assert_eq!(last.hits[2].seq, LONG_TAKE_LINES - 2);

    let query: Query =
        serde_json::from_str(r#"{"view":"Find","id":"long","take":1,"query":"lighthouse"}"#)
            .expect("limit and offset are optional");
    assert_eq!(page(engine.query(query).await.expect("defaults").value).total, 1);
}

fn ids(rows: &[zutalk_core::view::index::LibraryRow]) -> Vec<&str> {
    rows.iter().map(|row| row.id.as_str()).collect()
}

#[test]
fn library_pages_in_each_order_without_overlap_and_with_filters() {
    let dir = tempfile::tempdir().expect("tempdir");
    let tapes = dir.path().join("tapes");
    let db = dir.path().join("index.sqlite3");
    let shelf = shelf_for(&dir.path().join("records"));
    let stats = Stats::new();

    let empty = Index::open(&db, &shelf, &tapes, &stats).expect("open empty");
    for sort in [LibrarySort::Newest, LibrarySort::Oldest, LibrarySort::Longest, LibrarySort::Title]
    {
        let filter = LibraryFilter { sort: Some(sort), ..LibraryFilter::default() };
        let page = empty.library_recent(&filter, 10, 0).expect("empty library");
        assert_eq!((page.total, page.rows.len(), page.has_more), (0, 0, false));
    }
    drop(empty);

    write_about(&shelf, "a", MARCH, 90_000, "delta", 1);
    write_about(&shelf, "b", MARCH + DAY_MS, 30_000, "Alpha", 0);
    write_about(&shelf, "c", MARCH + 2 * DAY_MS, 90_000, "", 1);
    write_about(&shelf, "d", APRIL, 600_000, "charlie", 0);
    write_about(&shelf, "e", APRIL + DAY_MS, 5_000, "Bravo", 1);
    write_about(&shelf, "f", APRIL + 2 * DAY_MS, 0, "", 1);
    let mut index = Index::open(&db, &shelf, &tapes, &stats).expect("open");
    index.rebuild(&shelf, &tapes).expect("rebuild");

    let all = |sort: Option<LibrarySort>| {
        let filter = LibraryFilter { sort, ..LibraryFilter::default() };
        let mut ids = Vec::new();
        let mut offset = 0;
        loop {
            let page = index.library_recent(&filter, 4, offset).expect("page");
            assert_eq!(page.total, 6);
            ids.extend(page.rows.iter().map(|row| row.id.clone()));
            offset += page.rows.len() as u32;
            if !page.has_more {
                break;
            }
        }
        ids.join("")
    };
    assert_eq!(all(None), "fedcba");
    assert_eq!(all(Some(LibrarySort::Newest)), "fedcba");
    assert_eq!(all(Some(LibrarySort::Oldest)), "abcdef");
    assert_eq!(all(Some(LibrarySort::Longest)), "dcabef");
    assert_eq!(all(Some(LibrarySort::Title)), "bedafc");

    let second = index
        .library_recent(
            &LibraryFilter { sort: Some(LibrarySort::Longest), ..LibraryFilter::default() },
            2,
            2,
        )
        .expect("second page");
    assert_eq!(ids(&second.rows), vec!["a", "b"]);
    assert!(second.has_more);

    let drafts = index
        .library_recent(
            &LibraryFilter {
                draft_only: true,
                sort: Some(LibrarySort::Title),
                ..LibraryFilter::default()
            },
            10,
            0,
        )
        .expect("drafts by title");
    assert_eq!(ids(&drafts.rows), vec!["b", "d"]);
    assert_eq!((drafts.total, drafts.has_more), (2, false));

    let march = index
        .library_month(
            "2025-03",
            0,
            &LibraryFilter { sort: Some(LibrarySort::Oldest), ..LibraryFilter::default() },
            2,
            0,
        )
        .expect("oldest of march");
    assert_eq!(ids(&march.rows), vec!["a", "b"]);
    assert_eq!((march.total, march.has_more), (3, true));
    let rest = index
        .library_month(
            "2025-03",
            0,
            &LibraryFilter { sort: Some(LibrarySort::Oldest), ..LibraryFilter::default() },
            2,
            2,
        )
        .expect("rest of march");
    assert_eq!(ids(&rest.rows), vec!["c"]);
    assert!(!rest.has_more);

    let unsorted: LibraryFilter =
        serde_json::from_str(r#"{"audio_only":false}"#).expect("sort is optional");
    assert_eq!(unsorted.sort, None);
    let sorted: LibraryFilter =
        serde_json::from_str(r#"{"sort":"Longest"}"#).expect("sort by name");
    assert_eq!(sorted.sort, Some(LibrarySort::Longest));
}
