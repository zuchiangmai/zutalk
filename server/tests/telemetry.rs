//! What installs report: only events of the shared table are kept, each once, under limits,
//! and all of it goes when the install asks or when its 30 days are over.

use crate::common::*;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value as Json, json};
use tower::ServiceExt;
use zutalk_log::{Level, capture};
use zutalk_server::telemetry::store::{DAILY_KEPT_MS, DAY_MS, EVENTS_KEPT_MS};
use zutalk_server::telemetry::{
    BATCH_MAX_BYTES, BATCH_MAX_EVENTS, FORGET_MINUTE_MAX_MSGS, INSTALL_DAY_MAX_EVENTS,
    INSTALL_MINUTE_MAX_MSGS, MINUTE_MS, SOURCE_DAY_MAX_ROWS, SOURCE_MINUTE_MAX_MSGS,
};

/// A fixed instant all of these tests count from: 2027-01-02 00:00 UTC.
pub const T0: i64 = 1_798_848_000_000;

/// The number of a made-up install.
pub fn install(n: u32) -> String {
    format!("{n:032x}")
}

pub fn event(seq: u64, code: &str, fields: Json) -> Json {
    json!({"t_ms": T0 as u64 + seq, "seq": seq, "event": code, "f": fields})
}

pub fn started(seq: u64) -> Json {
    event(seq, "app.start", json!({"version": "0.9.41", "os": "macos", "arch": "aarch64"}))
}

pub fn said(seq: u64, code: &str) -> Json {
    event(seq, "notice.said", json!({"code": code}))
}

pub fn panicked(seq: u64, file: &str, line: u64) -> Json {
    event(seq, "app.panic", json!({"thread": "tape", "file": file, "line": line}))
}

pub fn batch_of(install: &str, session: &str, version: &str, events: Vec<Json>) -> Json {
    json!({
        "v": 1, "install": install, "session": session, "version": version,
        "os": "macos", "arch": "aarch64", "dropped": 0, "events": events,
    })
}

pub fn batch(n: u32, events: Vec<Json>) -> Vec<u8> {
    batch_of(&install(n), "0a0b0c0d", "0.9.41", events).to_string().into_bytes()
}

/// A request as the edge hands it on, naming the client it came from.
pub async fn send_from(
    bench: &Bench,
    source: &str,
    path: &str,
    body: Vec<u8>,
) -> (StatusCode, Json) {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-client", source)
        .body(Body::from(body))
        .unwrap();
    let answer = bench.app.clone().oneshot(request).await.unwrap();
    let status = answer.status();
    let bytes = http_body_util::BodyExt::collect(answer.into_body()).await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Json::Null))
}

pub fn edged() -> Bench {
    bench_with(|config| config.watch.source_header = Some("x-client".into()))
}

fn kept(bench: &Bench, n: u32) -> Vec<String> {
    let store = bench.server.telemetry_store();
    store.events(&install(n), 500, 0).unwrap().into_iter().map(|event| event.event).collect()
}

#[tokio::test]
async fn a_batch_is_kept_once_and_nothing_of_it_is_in_the_log() {
    let bench = edged();
    let seen = capture(Level::Debug);
    let sent = batch(7, vec![started(1), said(2, "disk"), panicked(3, "core/src/a.rs", 9)]);
    let (status, _) = send_from(&bench, "10.0.0.1", "/v1/telemetry", sent.clone()).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(kept(&bench, 7), ["app.panic", "notice.said", "app.start"]);
    let again =
        batch(7, vec![said(2, "disk"), panicked(3, "core/src/a.rs", 9), said(4, "settings")]);
    assert_eq!(
        send_from(&bench, "10.0.0.1", "/v1/telemetry", again).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(kept(&bench, 7).len(), 4);
    let batches = seen.of("telemetry.batch");
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0].names(), ["events", "added", "dropped", "fresh"]);
    assert_eq!((batches[1].u64("events"), batches[1].u64("added")), (Some(3), Some(1)));
    let logged = format!("{:?}", seen.all());
    assert!(!logged.contains(&install(7)) && !logged.contains("10.0.0.1"), "{logged}");
    assert_eq!(seen.refused(), 0);
}

#[tokio::test]
async fn what_no_client_of_ours_sends_is_refused_whole() {
    let bench = edged();
    let good = || batch_of(&install(1), "0a0b0c0d", "0.9.41", vec![started(1), said(2, "disk")]);
    let with = |change: &dyn Fn(&mut Json)| {
        let mut sent = good();
        change(&mut sent);
        sent.to_string().into_bytes()
    };
    let long = "a".repeat(65);
    let many: Vec<Json> = (0..=BATCH_MAX_EVENTS as u64).map(started).collect();
    let wrong: Vec<(&str, Vec<u8>)> = vec![
        ("not json", b"{".to_vec()),
        ("a field no batch has", with(&|b| b["did"] = json!("did:zu:made-up-1"))),
        ("a field no event has", with(&|b| b["events"][0]["title"] = json!("x"))),
        ("another version of the protocol", with(&|b| b["v"] = json!(2))),
        ("an install that is no number", with(&|b| b["install"] = json!("someone"))),
        ("an install in upper case", with(&|b| b["install"] = json!("A".repeat(32)))),
        ("a session too long", with(&|b| b["session"] = json!("0a0b0c0d0e"))),
        ("a version that is a sentence", with(&|b| b["version"] = json!("latest build"))),
        ("a system not known", with(&|b| b["os"] = json!("plan9"))),
        ("an architecture not known", with(&|b| b["arch"] = json!("m68k"))),
        ("no events", with(&|b| b["events"] = json!([]))),
        ("too many events", with(&|b| b["events"] = json!(many))),
        ("an event outside the table", with(&|b| b["events"][0]["event"] = json!("lane.link"))),
        ("a field outside its row", with(&|b| b["events"][1]["f"]["rec"] = json!("19a3f0c2"))),
        ("words", with(&|b| b["events"][1]["f"]["code"] = json!("we talked about money"))),
        ("a path with a name in it", with(&|b| b["events"][1]["f"]["code"] = json!("/Users/a b"))),
        ("text too long", with(&|b| b["events"][0]["f"]["version"] = json!(long))),
        ("a nested value", with(&|b| b["events"][0]["f"]["os"] = json!({"name": "macos"}))),
        ("a list", with(&|b| b["events"][0]["f"]["os"] = json!(["macos"]))),
        ("a notice that is no failure", with(&|b| b["events"][1]["f"]["code"] = json!("copied"))),
        ("a notice with no code", with(&|b| b["events"][1]["f"] = json!({}))),
        ("a number past what JSON holds", with(&|b| b["events"][0]["seq"] = json!(1u64 << 60))),
        ("a negative time", with(&|b| b["events"][0]["t_ms"] = json!(-4))),
        (
            "a missing field",
            with(&|b| {
                b.as_object_mut().unwrap().remove("dropped");
            }),
        ),
        (
            "an unclean exit of no version",
            with(&|b| {
                b["events"][0] = event(1, "app.unclean_exit", json!({"version": "yesterday"}));
            }),
        ),
        (
            "a task that ended well",
            with(&|b| {
                b["events"][0] = event(1, "task.end", json!({"task": "hub", "code": "done"}));
            }),
        ),
    ];
    for (what, sent) in wrong {
        let (status, answer) = send_from(&bench, "10.0.0.1", "/v1/telemetry", sent).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{what}");
        assert_eq!(answer["error"], "telemetry.invalid", "{what}");
    }
    assert!(kept(&bench, 1).is_empty(), "a refused batch keeps nothing");
    let big = with(&|b| b["events"] = json!(vec![said(1, "disk"); BATCH_MAX_EVENTS]));
    let padded = [big, vec![b' '; BATCH_MAX_BYTES]].concat();
    let (status, _) = send_from(&bench, "10.0.0.1", "/v1/telemetry", padded).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    let (status, _) =
        send_from(&bench, "10.0.0.1", "/v1/telemetry", good().to_string().into_bytes()).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "the batch they were all made from is a good one");
}

#[test]
fn an_install_and_a_source_may_send_only_so_much() {
    let bench = bench();
    let one = |seq: u64| batch(1, vec![said(seq, "disk")]);
    let busy = |result: Result<Vec<_>, zutalk_server::Refusal>| {
        result.is_err_and(|refusal| refusal.0 == StatusCode::TOO_MANY_REQUESTS)
    };
    for seq in 0..INSTALL_MINUTE_MAX_MSGS {
        assert!(bench.server.report(&one(seq), "a", T0).is_ok(), "{seq}");
    }
    assert!(busy(bench.server.report(&one(99), "a", T0 + MINUTE_MS - 1)));
    assert!(bench.server.report(&one(99), "a", T0 + MINUTE_MS).is_ok(), "the next minute");

    let full: Vec<Json> =
        (0..BATCH_MAX_EVENTS as u64).map(|seq| said(1000 + seq, "disk")).collect();
    let mut at = T0 + 10 * MINUTE_MS;
    let mut taken = INSTALL_MINUTE_MAX_MSGS + 1;
    while taken + BATCH_MAX_EVENTS as u64 <= INSTALL_DAY_MAX_EVENTS {
        assert!(bench.server.report(&batch(1, full.clone()), "a", at).is_ok());
        taken += BATCH_MAX_EVENTS as u64;
        at += MINUTE_MS;
    }
    assert!(busy(bench.server.report(&batch(1, full.clone()), "a", at)));
    assert!(bench.server.report(&batch(1, full.clone()), "a", T0 + DAY_MS).is_ok(), "the next day");

    let from = T0 + 2 * DAY_MS;
    for n in 0..SOURCE_DAY_MAX_ROWS as u32 {
        let at = from + i64::from(n) * 1_000;
        assert!(bench.server.report(&batch(100 + n, vec![started(1)]), "b", at).is_ok(), "{n}");
    }
    let later = from + 3_600_000;
    assert!(busy(bench.server.report(&batch(999, vec![started(1)]), "b", later)));
    assert!(bench.server.report(&batch(100, vec![started(2)]), "b", later).is_ok(), "known");
    assert!(bench.server.report(&batch(999, vec![started(1)]), "c", later).is_ok(), "elsewhere");
    let rush = from + 2 * 3_600_000;
    let mut allowed = 0;
    for n in 0..SOURCE_MINUTE_MAX_MSGS as u32 + 5 {
        let sent = batch(100 + n % SOURCE_DAY_MAX_ROWS as u32, vec![started(10 + u64::from(n))]);
        allowed += u64::from(bench.server.report(&sent, "b", rush).is_ok());
    }
    assert_eq!(allowed, SOURCE_MINUTE_MAX_MSGS);
}

#[tokio::test]
async fn an_install_that_asks_is_forgotten() {
    let bench = edged();
    for n in [1, 2] {
        let sent = batch(n, vec![started(1), said(2, "disk")]);
        assert_eq!(
            send_from(&bench, "10.0.0.1", "/v1/telemetry", sent).await.0,
            StatusCode::NO_CONTENT
        );
    }
    let note = json!({"v": 1, "install": install(1), "version": "0.9.41", "os": "macos",
        "arch": "aarch64", "note": "it stopped"});
    let receipt = bench.server.feedback(note.to_string().as_bytes(), "10.0.0.1", T0).unwrap();
    let forget = |n: u32| json!({"install": install(n)}).to_string().into_bytes();
    let (status, _) = send_from(&bench, "10.0.0.1", "/v1/telemetry/forget", forget(1)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(kept(&bench, 1).is_empty());
    assert_eq!(kept(&bench, 2).len(), 2, "another install's events stay");
    {
        let store = bench.server.telemetry_store();
        assert!(!store.knows(&install(1)).unwrap() && store.knows(&install(2)).unwrap());
        let feedback = store.feedback(Some(&receipt), 1, 0).unwrap();
        assert_eq!(feedback[0].install, None, "the feedback stays, without the number");
        assert_eq!(feedback[0].note, "it stopped");
    }
    assert_eq!(
        send_from(&bench, "10.0.0.1", "/v1/telemetry/forget", forget(77)).await.0,
        StatusCode::NO_CONTENT
    );
    for wrong in
        [json!({"install": "nobody"}), json!({"install": install(1), "also": 1}), json!([])]
    {
        let sent = wrong.to_string().into_bytes();
        assert_eq!(
            send_from(&bench, "10.0.0.1", "/v1/telemetry/forget", sent).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let mut refused = 0;
    for _ in 0..FORGET_MINUTE_MAX_MSGS + 2 {
        let status = send_from(&bench, "10.0.0.9", "/v1/telemetry/forget", forget(5)).await.0;
        refused += u64::from(status == StatusCode::TOO_MANY_REQUESTS);
    }
    assert_eq!(refused, 2);
}

#[test]
fn time_removes_events_after_30_days_and_days_after_13_months() {
    let bench = bench();
    bench.server.report(&batch(1, vec![started(1), said(2, "disk")]), "a", T0).unwrap();
    bench.server.report(&batch(2, vec![started(1)]), "a", T0 + 10 * DAY_MS).unwrap();
    assert!(bench.server.watch(T0 + 10 * DAY_MS + 1).is_empty());
    bench.server.watch(T0 + EVENTS_KEPT_MS - 1);
    assert_eq!(kept(&bench, 1).len(), 2, "a second before its 30 days are over");
    bench.server.watch(T0 + EVENTS_KEPT_MS + 3_600_000);
    assert!(kept(&bench, 1).is_empty());
    assert_eq!(kept(&bench, 2).len(), 1);
    {
        let store = bench.server.telemetry_store();
        assert!(!store.knows(&install(1)).unwrap() && store.knows(&install(2)).unwrap());
        let days = store.days(500).unwrap();
        let first = days.iter().find(|day| day.day == T0 / DAY_MS).unwrap();
        assert_eq!(
            (first.installs, first.fresh),
            (1, 1),
            "what the day came to outlives its events"
        );
    }
    bench.server.watch(T0 + DAILY_KEPT_MS + 2 * DAY_MS);
    let days = bench.server.telemetry_store().days(500).unwrap();
    assert!(days.iter().all(|day| day.day != T0 / DAY_MS), "{days:?}");
}
