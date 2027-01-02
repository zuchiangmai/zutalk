//! The three alerts and the day's digest: when each is raised, when it is not, and what goes
//! to the bot. The bot here is a listener on this machine.

use crate::common::*;
use crate::feedback::sent as feedback_of;
use crate::telemetry::{T0, batch, batch_of, event, install, panicked, said, started};
use axum::Json as Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde_json::{Value as Json, json};
use std::sync::{Arc, Mutex};
use zutalk_log::{Level, capture};
use zutalk_server::alert::{
    ALERT_AGAIN_MS, ALERT_HOUR_MAX_MSGS, Alert, SILENT_AFTER_MS, SPIKE_WINDOW_MS, is_silent,
    may_alert, spike_floor,
};
use zutalk_server::telemetry::store::DAY_MS;
use zutalk_server::{Telegram, app};

const TOKEN: &str = "123456:made-up-bot-token";

type Heard = Arc<Mutex<Vec<(String, Json)>>>;

/// A bot API on this machine: it keeps what it is sent, and answers `status`.
async fn bot(status: StatusCode) -> (String, Heard) {
    let heard: Heard = Arc::default();
    let take = |State(heard): State<Heard>, Path(token): Path<String>, Body(body): Body<Json>| async move {
        heard.lock().unwrap().push((token, body));
    };
    let router = axum::Router::new()
        .route("/{token}/sendMessage", axum::routing::post(take))
        .layer(axum::middleware::map_response(
            move |_: axum::response::Response| async move { status },
        ))
        .with_state(heard.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    (origin, heard)
}

fn with_bot(api: &str) -> Bench {
    _ = rustls::crypto::ring::default_provider().install_default();
    let telegram = Telegram {
        http: reqwest::Client::new(),
        api: api.to_owned(),
        token: TOKEN.to_owned(),
        chat: "-1001234".to_owned(),
    };
    bench_with(|config| config.watch.telegram = Some(telegram))
}

async fn heard_n(heard: &Heard, n: usize) -> Vec<(String, Json)> {
    for _ in 0..400 {
        if heard.lock().unwrap().len() >= n {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    heard.lock().unwrap().clone()
}

#[test]
fn the_rules_are_functions_of_values_and_a_time() {
    assert_eq!([0, 1, 60, 61, 100, 101, 1000].map(spike_floor), [3, 3, 3, 4, 5, 6, 50]);
    assert!(!is_silent(None, T0), "a server that never heard a batch is new, not silent");
    assert!(
        !is_silent(Some(T0), T0 + SILENT_AFTER_MS - 1) && is_silent(Some(T0), T0 + SILENT_AFTER_MS)
    );
    assert!(may_alert(None, T0) && !may_alert(Some(T0), T0 + ALERT_AGAIN_MS - 1));
    assert!(may_alert(Some(T0), T0 + ALERT_AGAIN_MS));
}

#[tokio::test]
async fn a_crash_at_a_place_not_seen_before_goes_to_the_bot_at_once() {
    let (api, heard) = bot(StatusCode::OK).await;
    let bench = with_bot(&api);
    let seen = capture(Level::Debug);
    let first = batch(0xabcdef, vec![started(1), panicked(2, "core/src/capture/tape.rs", 412)]);
    let answer = post(&app(bench.server.clone()), "/v1/telemetry", first).await.0;
    assert_eq!(answer, StatusCode::NO_CONTENT);
    let messages = heard_n(&heard, 1).await;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].0, format!("bot{TOKEN}"));
    assert_eq!(messages[0].1["chat_id"], "-1001234");
    let text = messages[0].1["text"].as_str().unwrap();
    assert!(text.contains("0.9.41") && text.contains("core/src/capture/tape.rs:412"), "{text}");
    let whole = install(0xabcdef);
    assert!(text.contains(&whole[..6]) && !text.contains(&whole[..12]), "{text}");

    let again = batch(2, vec![panicked(1, "core/src/capture/tape.rs", 412)]);
    assert!(bench.server.report(&again, "a", T0).unwrap().is_empty());
    let moved = batch(2, vec![panicked(2, "core/src/capture/tape.rs", 413)]);
    assert_eq!(bench.server.report(&moved, "a", T0).unwrap().len(), 1);
    let newer = batch_of(
        &install(2),
        "0a0b0c0d",
        "0.9.42",
        vec![panicked(3, "core/src/capture/tape.rs", 412)],
    );
    let crashes = bench.server.report(newer.to_string().as_bytes(), "a", T0).unwrap();
    assert_eq!(crashes.iter().map(|crash| crash.version.as_str()).collect::<Vec<_>>(), ["0.9.42"]);
    let resent = batch(2, vec![panicked(2, "core/src/capture/tape.rs", 413)]);
    assert!(bench.server.report(&resent, "a", T0).unwrap().is_empty(), "an event sent twice");

    let raised = seen.of("alert.raised");
    assert_eq!(raised.len(), 1);
    assert_eq!((raised[0].text("rule"), raised[0].bool("sent")), (Some("crash"), Some(true)));
    let logged = format!("{:?}", seen.all());
    assert!(!logged.contains("made-up-bot-token") && !logged.contains(&whole), "{logged}");
}

#[tokio::test]
async fn a_bot_that_fails_is_said_by_its_status_and_never_by_its_address() {
    let (api, heard) = bot(StatusCode::FORBIDDEN).await;
    let bench = with_bot(&api);
    let seen = capture(Level::Debug);
    bench.server.report(&batch(1, vec![panicked(1, "core/src/a.rs", 1)]), "a", T0).unwrap();
    assert!(bench.server.watch(T0).is_empty());
    let first = batch(1, vec![panicked(2, "core/src/a.rs", 2)]);
    assert_eq!(post(&bench.app, "/v1/telemetry", first).await.0, StatusCode::NO_CONTENT);
    heard_n(&heard, 1).await;
    bench.server.shutdown().await;
    let unsent = seen.of("alert.unsent");
    assert_eq!(unsent.len(), 1);
    assert_eq!((unsent[0].text("rule"), unsent[0].u64("status")), (Some("crash"), Some(403)));
    assert!(!format!("{:?}", seen.all()).contains("made-up-bot-token"));

    let gone = with_bot("http://127.0.0.1:9");
    let seen = capture(Level::Debug);
    let first = batch(1, vec![panicked(2, "core/src/a.rs", 2)]);
    assert_eq!(post(&gone.app, "/v1/telemetry", first).await.0, StatusCode::NO_CONTENT);
    gone.server.shutdown().await;
    assert_eq!(seen.of("alert.unsent")[0].u64("status"), Some(0));
    assert!(!format!("{:?}", seen.all()).contains("made-up-bot-token"));
}

#[test]
fn a_failure_reaching_more_installs_than_usual_alerts_once_in_six_hours() {
    let bench = bench();
    let seen = capture(Level::Debug);
    let fail = |n: u32, seq: u64, at: i64| {
        bench.server.report(&batch(n, vec![said(seq, "disk")]), "a", at).unwrap();
    };
    fail(1, 1, T0);
    fail(2, 1, T0 + 1);
    fail(1, 2, T0 + 2);
    assert!(bench.server.watch(T0 + 1_000).is_empty(), "two installs are not three");
    fail(3, 1, T0 + 2_000);
    let alerts = bench.server.watch(T0 + 3_000);
    assert_eq!(
        alerts,
        [Alert::Spike {
            event: "notice.said".into(),
            code: "disk".into(),
            installs: 3,
            floor: 3,
            active: 3
        }]
    );
    let text = alerts[0].text();
    assert!(text.contains("notice.said disk") && text.contains('3'), "{text}");
    fail(4, 1, T0 + 4_000);
    assert!(bench.server.watch(T0 + 5_000).is_empty(), "told already");
    for n in 1..=3 {
        fail(n, 50, T0 + ALERT_AGAIN_MS);
    }
    assert_eq!(bench.server.watch(T0 + 3_000 + ALERT_AGAIN_MS).len(), 1);
    assert!(
        bench
            .server
            .watch(T0 + 2 * ALERT_AGAIN_MS + SPIKE_WINDOW_MS)
            .iter()
            .all(|a| a.rule() != "spike")
    );
    let raised = seen.of("alert.raised");
    assert!(raised.iter().all(|line| line.bool("sent") == Some(false)), "no bot: only the log");
    assert_eq!(raised.iter().filter(|line| line.text("rule") == Some("spike")).count(), 2);

    let busy = crate::common::bench();
    for n in 0..100 {
        busy.server.report(&batch(100 + n, vec![started(1)]), &format!("s{}", n % 4), T0).unwrap();
    }
    for n in 0..4 {
        busy.server.report(&batch(100 + n, vec![said(2, "settings")]), "s0", T0 + 60_000).unwrap();
    }
    assert!(busy.server.watch(T0 + 61_000).is_empty(), "four of a hundred, and the floor is five");
    busy.server.report(&batch(104, vec![said(2, "settings")]), "s0", T0 + 62_000).unwrap();
    let alerts = busy.server.watch(T0 + 63_000);
    assert!(
        matches!(alerts.as_slice(), [Alert::Spike { installs: 5, floor: 5, active: 100, .. }]),
        "{alerts:?}"
    );
}

#[test]
fn six_hours_without_a_report_alert_once_and_a_new_server_never() {
    let bench = bench();
    assert!(bench.server.watch(T0).is_empty());
    assert!(bench.server.watch(T0 + 3 * SILENT_AFTER_MS).is_empty(), "never heard from anyone");
    let heard = T0 + 3 * SILENT_AFTER_MS + 1;
    bench.server.report(&batch(1, vec![started(1)]), "a", heard).unwrap();
    assert!(bench.server.watch(heard + SILENT_AFTER_MS - 1).iter().all(|a| a.rule() != "silent"));
    let alerts = bench.server.watch(heard + SILENT_AFTER_MS);
    let silent: Vec<&Alert> = alerts.iter().filter(|alert| alert.rule() == "silent").collect();
    assert_eq!(silent, [&Alert::Silent { idle_ms: SILENT_AFTER_MS }]);
    assert!(silent[0].text().contains('6'));
    assert!(
        bench.server.watch(heard + SILENT_AFTER_MS + 60_000).iter().all(|a| a.rule() != "silent")
    );
    let later = bench.server.watch(heard + SILENT_AFTER_MS + ALERT_AGAIN_MS);
    assert_eq!(later.iter().filter(|alert| alert.rule() == "silent").count(), 1, "still silent");
    bench.server.report(&batch(1, vec![started(2)]), "a", heard + 2 * DAY_MS).unwrap();
    assert!(bench.server.watch(heard + 2 * DAY_MS + 1).iter().all(|a| a.rule() != "silent"));
}

#[test]
fn a_day_is_told_once_when_it_is_over_and_holds_no_word_a_person_wrote() {
    let bench = bench();
    assert!(bench.server.watch(T0).is_empty(), "a first day has no yesterday");
    let day = T0 + 3_600_000;
    bench.server.report(&batch(1, vec![started(1), said(2, "disk")]), "a", day).unwrap();
    bench.server.report(&batch(2, vec![started(1), said(2, "disk")]), "a", day).unwrap();
    let exit =
        event(3, "app.unclean_exit", json!({"version": "0.9.40", "panicked": true, "events": 1}));
    bench.server.report(&batch(2, vec![exit, panicked(4, "core/src/a.rs", 1)]), "a", day).unwrap();
    let note = "我们在会上谈了裁员名单";
    let body = feedback_of(note, Some(1), None).to_string();
    bench.server.feedback(body.as_bytes(), "a", day).unwrap();
    assert!(
        bench.server.watch(day + 1).iter().all(|alert| alert.rule() != "digest"),
        "not over yet"
    );

    let alerts = bench.server.watch(T0 + DAY_MS + 60_000);
    let digests: Vec<&Alert> = alerts.iter().filter(|alert| alert.rule() == "digest").collect();
    let [Alert::Digest(digest)] = digests.as_slice() else { panic!("{alerts:?}") };
    assert_eq!((digest.day, digest.installs, digest.fresh), (T0 / DAY_MS, 2, 2));
    assert_eq!((digest.starts, digest.unclean, digest.panics, digest.feedback), (2, 1, 1, 1));
    assert_eq!(digest.failing[0].code, "disk");
    assert_eq!(digest.failing[0].installs, 2);
    let text = digests[0].text();
    assert!(text.contains("2027-01-02") && text.contains("notice.said disk"), "{text}");
    assert!(text.contains("0.9.41") && text.contains("0.9.40"), "{text}");
    for private in [note, "裁员", install(1).as_str(), install(2).as_str()] {
        assert!(!text.contains(private), "{text}");
    }
    assert!(bench.server.watch(T0 + DAY_MS + 120_000).iter().all(|alert| alert.rule() != "digest"));
    assert_eq!(
        bench.server.watch(T0 + 2 * DAY_MS + 1).iter().filter(|a| a.rule() == "digest").count(),
        1
    );
}

#[test]
fn a_client_inventing_crashes_fills_an_hours_allowance_not_a_chat() {
    let bench = bench();
    let seen = capture(Level::Debug);
    let app = app(bench.server.clone());
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        for n in 0..ALERT_HOUR_MAX_MSGS + 3 {
            let sent = batch(n as u32 % 4, vec![panicked(n, "core/src/made_up.rs", n)]);
            assert_eq!(post(&app, "/v1/telemetry", sent).await.0, StatusCode::NO_CONTENT);
        }
    });
    assert_eq!(seen.of("alert.raised").len() as u64, ALERT_HOUR_MAX_MSGS);
    assert_eq!(seen.of("alert.dropped").len(), 3);
}
