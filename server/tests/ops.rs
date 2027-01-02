//! The operator's pages: not there without a key, closed without the right one, and what
//! they show is escaped and bounded.

use crate::common::*;
use crate::feedback::{diagnostics, sent as feedback_of};
use crate::telemetry::{T0, batch, install, panicked, said, started};
use axum::body::Body;
use axum::http::{StatusCode, header};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use http_body_util::BodyExt;
use zutalk_server::now;
use zutalk_server::ops::{OPS_MINUTE_MAX_TIMES, escape};

const KEY: &str = "made-up-operator-key-0001";
const PAGES: [&str; 4] =
    ["/ops", "/ops/install", "/ops/feedback", "/ops/feedback/bundle?receipt=ABCDEFGH"];

fn keyed() -> Bench {
    bench_with(|config| config.watch.ops_key = Some(KEY.into()))
}

fn basic(password: &str) -> String {
    format!("Basic {}", STANDARD.encode(format!("operator:{password}")))
}

async fn get(bench: &Bench, path: &str, authorization: Option<&str>) -> (StatusCode, String) {
    let answer = send(&bench.app, "GET", path, authorization, Body::empty()).await;
    let status = answer.status();
    let bytes = answer.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn without_a_key_set_the_pages_are_not_there() {
    let bench = bench();
    for page in PAGES {
        for authorization in [None, Some(basic(KEY)), Some(format!("Bearer {KEY}"))] {
            let (status, body) = get(&bench, page, authorization.as_deref()).await;
            assert_eq!((status, body.as_str()), (StatusCode::NOT_FOUND, ""), "{page}");
        }
    }
}

#[tokio::test]
async fn only_the_key_opens_the_pages() {
    let bench = keyed();
    for page in PAGES {
        let answer = send(&bench.app, "GET", page, None, Body::empty()).await;
        assert_eq!(answer.status(), StatusCode::UNAUTHORIZED, "{page}");
        let ask = answer.headers()[header::WWW_AUTHENTICATE].to_str().unwrap();
        assert!(ask.starts_with("Basic "), "{ask}");
    }
    for wrong in [
        basic("guess"),
        basic(""),
        format!("Bearer {KEY}x"),
        format!("Bearer {}", &KEY[..8]),
        KEY.to_owned(),
    ] {
        assert_eq!(get(&bench, "/ops", Some(&wrong)).await.0, StatusCode::UNAUTHORIZED, "{wrong}");
    }
    for right in [basic(KEY), format!("Bearer {KEY}")] {
        let answer = send(&bench.app, "GET", "/ops", Some(&right), Body::empty()).await;
        assert_eq!(answer.status(), StatusCode::OK);
        assert!(
            answer.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("default-src 'none'")
        );
        assert_eq!(answer.headers()[header::CACHE_CONTROL], "no-store");
    }
    let guessed = keyed();
    let mut refused = 0;
    for n in 0..OPS_MINUTE_MAX_TIMES + 4 {
        let status = get(&guessed, "/ops", Some(&basic(&format!("guess-{n}")))).await.0;
        refused += u64::from(status == StatusCode::TOO_MANY_REQUESTS);
    }
    assert_eq!(refused, 4);
    assert_eq!(
        get(&guessed, "/ops", Some(&basic(KEY))).await.0,
        StatusCode::TOO_MANY_REQUESTS,
        "rate-limited source stays blocked until the window resets"
    );
}

#[tokio::test]
async fn the_overview_counts_failures_by_code_and_by_version() {
    let bench = keyed();
    let at = now();
    for n in 1..=3 {
        bench.server.report(&batch(n, vec![started(1), said(2, "disk")]), "a", at - 1_000).unwrap();
    }
    bench
        .server
        .report(&batch(1, vec![panicked(3, "core/src/capture/tape.rs", 412)]), "a", at - 500)
        .unwrap();
    let (status, page) = get(&bench, "/ops", Some(&basic(KEY))).await;
    assert_eq!(status, StatusCode::OK);
    let row =
        |cells: &[&str]| page.split("<tr>").any(|row| cells.iter().all(|cell| row.contains(cell)));
    assert!(row(&["notice.said", "disk", "<td class=\"n\">3</td>"]), "{page}");
    assert!(
        row(&["app.panic", "core/src/capture/tape.rs:412", "<td class=\"n\">1</td>"]),
        "{page}"
    );
    assert!(row(&["0.9.41", "<td class=\"n\">3</td>"]), "{page}");
    assert!(page.contains("core/src/capture/tape.rs:412"));
    assert!(!page.contains(&install(1)), "the overview names no install");
    let (status, wide) = get(&bench, "/ops?hours=99999", Some(&basic(KEY))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(wide.contains("value=\"720\""), "the window is clamped to what is kept");
}

#[tokio::test]
async fn an_install_is_found_by_its_number_and_its_events_come_a_page_at_a_time() {
    let bench = keyed();
    let at = now();
    let mut seq = 0;
    for _ in 0..3 {
        let events = (0..100)
            .map(|_| {
                seq += 1;
                said(seq, "disk")
            })
            .collect();
        bench.server.report(&batch(0xabc123, events), "a", at).unwrap();
    }
    bench.server.report(&batch(0xabc124, vec![started(1)]), "a", at).unwrap();
    let whole = install(0xabc123);
    let (status, page) = get(&bench, &format!("/ops/install?id={whole}"), Some(&basic(KEY))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page.matches("<code>notice.said</code>").count(), 200, "one page, not all 300");
    assert!(page.contains(&format!("/ops/install?id={whole}&amp;page=1")));
    let (_, second) =
        get(&bench, &format!("/ops/install?id={whole}&page=1"), Some(&basic(KEY))).await;
    assert_eq!(second.matches("<code>notice.said</code>").count(), 100);
    assert!(!second.contains("page=2"));
    let (_, listed) =
        get(&bench, &format!("/ops/install?id={}", &whole[..6]), Some(&basic(KEY))).await;
    assert!(listed.contains(&whole) && listed.contains(&install(0xabc124)), "{listed}");
    for wrong in ["abc", "zzzzzzzz", "%3Cscript%3Ealert(1)%3C/script%3E"] {
        let (status, page) =
            get(&bench, &format!("/ops/install?id={wrong}"), Some(&basic(KEY))).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!page.contains("<script>") && !page.contains("notice.said"), "{wrong}");
    }
}

#[tokio::test]
async fn feedback_is_listed_escaped_a_page_at_a_time_with_its_diagnostics() {
    let bench = keyed();
    let note = "<script>alert('x')</script> & \"quotes\"\nsecond line";
    let zip = diagnostics();
    let body = feedback_of(note, Some(5), Some(&zip)).to_string();
    let receipt = bench.server.feedback(body.as_bytes(), "a", T0 + 100).unwrap();
    for n in 0..24 {
        let body = feedback_of(&format!("note {n}"), None, None).to_string();
        bench.server.feedback(body.as_bytes(), &format!("s{n}"), T0 + n).unwrap();
    }
    let (status, page) = get(&bench, "/ops/feedback", Some(&basic(KEY))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!page.contains("<script>alert"), "what a person wrote is text, never markup");
    assert!(page.contains(&escape(note)) && page.contains("&lt;script&gt;"), "{page}");
    assert!(page.contains(&receipt) && page.contains(&install(5)[..6]));
    assert_eq!(page.matches("class=\"note\"").count(), 20, "a page of twenty, not all 25");
    let (_, second) = get(&bench, "/ops/feedback?page=1", Some(&basic(KEY))).await;
    assert_eq!(second.matches("class=\"note\"").count(), 5);
    let (_, one) =
        get(&bench, &format!("/ops/feedback?receipt={receipt}"), Some(&basic(KEY))).await;
    assert_eq!(one.matches("class=\"note\"").count(), 1);

    let path = format!("/ops/feedback/bundle?receipt={receipt}");
    assert_eq!(get(&bench, &path, None).await.0, StatusCode::UNAUTHORIZED);
    let answer = send(&bench.app, "GET", &path, Some(&basic(KEY)), Body::empty()).await;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(answer.headers()[header::CONTENT_TYPE], "application/zip");
    assert_eq!(answer.into_body().collect().await.unwrap().to_bytes().as_ref(), zip.as_slice());
    for missing in ["ABCDEFGH", "../../ledger", "abcdefgh"] {
        let path = format!("/ops/feedback/bundle?receipt={missing}");
        assert_eq!(
            get(&bench, &path, Some(&basic(KEY))).await.0,
            StatusCode::NOT_FOUND,
            "{missing}"
        );
    }
}
