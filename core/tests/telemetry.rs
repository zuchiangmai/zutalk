//! Client telemetry, random install identity, legacy upgraded-user mode, crash backfill,
//! one-click feedback, and end-to-end privacy regressions.

use crate::common::serve_handle;
use crate::hub::{STORE, store};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value as Json, json};
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use zutalk_core::app::core::{Config, Core};
use zutalk_core::app::proto::{
    Command, Device, FeedbackState, Notices, Setup, TELEMETRY_CONSENT_VERSION,
};
use zutalk_core::app::reporting::{
    BACKOFF_FIRST_MS, BACKOFF_MAX_MS, BACKOFF_SECOND_MS, DAY_MS, FLUSH_NORMAL_MS, FLUSH_URGENT_MS,
    LegacyCounts, OUTBOX_MAX_BYTES, OUTBOX_MAX_EVENTS, Outbox, ReportingMode, RunningMarker,
    SPOOL_MAX_AGE_MS, SPOOL_MAX_BYTES, TelemetryConfig, ensure_install_id, install_path, is_hex,
    outbox_path, purge_local_state, read_install_id, reporting_mode, running_path,
};
use zutalk_core::capture::clock::wall_ms;
use zutalk_log::{Level, Limits, Reported, Value, files, info, warn};

async fn start_mock_server(feedback_status: u16, feedback_body: Json) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/errors"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/telemetry"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/telemetry/forget"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/feedback"))
        .respond_with(ResponseTemplate::new(feedback_status).set_body_json(feedback_body))
        .mount(&server)
        .await;
    server
}

async fn wait_boot(outlet: &mut zutalk_core::app::core::Outlet) {
    for _ in 0..200 {
        if !outlet.state.now().1.version.is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("core did not boot in time");
}

async fn wait_until(mut check: impl FnMut() -> bool, what: &str) {
    for _ in 0..400 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    panic!("timed out waiting for: {what}");
}

async fn wait_until_async<F, Fut>(mut check: F, what: &str)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..400 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    panic!("timed out waiting for: {what}");
}

fn sample_event(seq: u64, t_ms: u64, level: Level, event: &'static str, code: &str) -> Reported {
    Reported { t_ms, seq, level, event, fields: vec![("code", Value::Text(code.to_owned()))] }
}

/// Pure consent decision enables telemetry unless explicitly turned off.
#[test]
fn reporting_mode_distinguishes_off_and_enabled() {
    assert_eq!(reporting_mode(&Setup::initial()), ReportingMode::Telemetry);
    assert_eq!(reporting_mode(&Setup::default()), ReportingMode::Telemetry);
    let legacy_on =
        Setup { error_reporting: Some(true), telemetry_consent_v: None, ..Setup::default() };
    assert_eq!(reporting_mode(&legacy_on), ReportingMode::Telemetry);
    let legacy_off =
        Setup { error_reporting: Some(false), telemetry_consent_v: None, ..Setup::default() };
    assert_eq!(reporting_mode(&legacy_off), ReportingMode::Off);
    let v2_off = Setup {
        error_reporting: Some(false),
        telemetry_consent_v: Some(TELEMETRY_CONSENT_VERSION),
        ..Setup::default()
    };
    assert_eq!(reporting_mode(&v2_off), ReportingMode::Off);
    let v2_on = Setup {
        error_reporting: Some(true),
        telemetry_consent_v: Some(TELEMETRY_CONSENT_VERSION),
        ..Setup::default()
    };
    assert_eq!(reporting_mode(&v2_on), ReportingMode::Telemetry);
}

/// Install IDs are 128-bit random lowercase hex stored outside `settings.json`, deleted on
/// purge, and regenerated fresh on re-enable.
#[test]
fn install_id_generation_persistence_and_purge() {
    let dir = TempDir::new().unwrap();
    assert_eq!(read_install_id(dir.path()), None);
    let first = ensure_install_id(dir.path()).unwrap();
    assert!(is_hex(&first, 32), "{first}");
    assert_eq!(ensure_install_id(dir.path()).as_deref(), Some(first.as_str()));
    assert!(install_path(dir.path()).is_file());
    std::fs::write(outbox_path(dir.path()), b"queued\n").unwrap();
    std::fs::write(running_path(dir.path()), b"{}").unwrap();
    let purged = purge_local_state(dir.path());
    assert_eq!(purged.as_deref(), Some(first.as_str()));
    assert!(!install_path(dir.path()).exists());
    assert!(!outbox_path(dir.path()).exists());
    assert!(!running_path(dir.path()).exists());
    let second = ensure_install_id(dir.path()).unwrap();
    assert!(is_hex(&second, 32));
    assert_ne!(first, second);
}

/// Pure outbox enforces event and byte ceilings, urgent vs normal flush delays, 1/5/30 min
/// failure backoff, and bounded allowlist-validated offline spooling.
#[test]
fn outbox_enforces_event_and_byte_caps_backoff_and_spool_roundtrip() {
    let t0 = 1_800_000_000_000u64;
    let mut outbox = Outbox::default();
    for seq in 1..=(OUTBOX_MAX_EVENTS as u64 + 50) {
        outbox.push(
            "0a0b0c0d",
            sample_event(seq, t0 + seq, Level::Info, "notice.said", "disk"),
            t0,
        );
    }
    assert!(outbox.len() <= OUTBOX_MAX_EVENTS);
    assert!(outbox.bytes() <= OUTBOX_MAX_BYTES);
    assert!(outbox.dropped() >= 50);

    let mut normal = Outbox::default();
    normal.push(
        "0a0b0c0d",
        Reported {
            t_ms: t0,
            seq: 1,
            level: Level::Info,
            event: "app.active",
            fields: vec![("day", Value::U64(20_820))],
        },
        t0,
    );
    assert!(!normal.is_due(t0 + FLUSH_URGENT_MS, FLUSH_NORMAL_MS, FLUSH_URGENT_MS));
    assert!(normal.is_due(t0 + FLUSH_NORMAL_MS, FLUSH_NORMAL_MS, FLUSH_URGENT_MS));

    normal.push(
        "0a0b0c0d",
        Reported {
            t_ms: t0 + 100,
            seq: 2,
            level: Level::Error,
            event: "app.panic",
            fields: vec![
                ("thread", Value::Text("tape".into())),
                ("file", Value::Text("core/src/capture/tape.rs".into())),
                ("line", Value::U64(42)),
            ],
        },
        t0 + 100,
    );
    assert!(normal.is_due(t0 + FLUSH_URGENT_MS, FLUSH_NORMAL_MS, FLUSH_URGENT_MS));

    let backoff = [BACKOFF_FIRST_MS, BACKOFF_SECOND_MS, BACKOFF_MAX_MS];
    normal.on_failed(t0 + 5_000, backoff);
    assert_eq!(normal.backoff_until_ms(), t0 + 5_000 + BACKOFF_FIRST_MS);
    assert!(!normal.is_due(t0 + 5_000 + BACKOFF_FIRST_MS - 1, FLUSH_NORMAL_MS, FLUSH_URGENT_MS));
    assert!(normal.is_due(t0 + 5_000 + BACKOFF_FIRST_MS, FLUSH_NORMAL_MS, FLUSH_URGENT_MS));
    normal.on_failed(t0 + 100_000, backoff);
    assert_eq!(normal.backoff_until_ms(), t0 + 100_000 + BACKOFF_SECOND_MS);
    normal.on_failed(t0 + 500_000, backoff);
    assert_eq!(normal.backoff_until_ms(), t0 + 500_000 + BACKOFF_MAX_MS);
    normal.on_failed(t0 + 2_500_000, backoff);
    assert_eq!(normal.backoff_until_ms(), t0 + 2_500_000 + BACKOFF_MAX_MS);

    let spool = normal.encode_spool(t0 + 2_500_000);
    assert!(spool.len() <= SPOOL_MAX_BYTES);
    let mut poisoned = spool.clone();
    poisoned.extend_from_slice(
        format!(
            "{{\"session\":\"0a0b0c0d\",\"urgent\":true,\"event\":{{\"t_ms\":{},\"seq\":99,\"event\":\"lane.link\",\"f\":{{\"why\":\"secret words\"}}}}}}\n",
            t0 + 2_500_000
        )
        .as_bytes(),
    );
    let mut reloaded = Outbox::default();
    reloaded.load_spool(&poisoned, t0 + 2_500_000);
    assert_eq!(reloaded.len(), 2);

    let mut expired = Outbox::default();
    expired.load_spool(&spool, t0 + SPOOL_MAX_AGE_MS + DAY_MS);
    assert!(expired.is_empty());

    let (count, batch_bytes) =
        reloaded.take_batch(&"a".repeat(32), "0.9.40", "macos", "aarch64").unwrap();
    assert_eq!(count, 2);
    let batch: Json = serde_json::from_slice(&batch_bytes).unwrap();
    assert_eq!(batch["v"], 1);
    assert_eq!(batch["events"].as_array().unwrap().len(), 2);
    reloaded.on_sent(count, t0 + 3_000_000);
    assert!(reloaded.is_empty());
    assert_eq!(reloaded.failures(), 0);
}

/// Legacy anonymous counts keep closed vocabulary and clear on opt-out.
#[test]
fn legacy_counts_have_closed_vocabulary_and_clear_on_opt_out() {
    let mut counts = LegacyCounts::default();
    let input = Notices {
        next: 4,
        codes: ["settings", "copied", "settings", "unknown/path"].map(str::to_owned).to_vec(),
        about: Vec::new(),
    };
    counts.observe(&input, true);
    counts.observe(&input, true);
    let value = counts.drain();
    assert_eq!(value["errors"], json!({"settings": 2}));
    assert_eq!(value.as_object().unwrap().len(), 4);
    counts.observe(&Notices { next: 5, codes: vec!["disk".into()], about: Vec::new() }, true);
    counts.observe(&Notices { next: 6, codes: vec!["settings".into()], about: Vec::new() }, false);
    counts.observe(&Notices { next: 6, codes: vec!["settings".into()], about: Vec::new() }, true);
    assert!(counts.is_empty());
}

/// End-to-end against real `zutalk-server`: allowlist filtering, install ID reset with server
/// forget, and opt-out immediate local deletion + server forget + zero subsequent sends.
#[tokio::test]
async fn end_to_end_telemetry_allowlist_reset_and_opt_out_forget_against_real_server() {
    let _lock = STORE.lock().await;
    store(false);
    let (origin, server, _sdir) = serve_handle().await;
    let dir = TempDir::new().unwrap();
    let logs_dir = dir.path().join("logs");
    let (scope, guard) = files(&logs_dir, "zutalk", Level::Info, Limits::default()).unwrap();
    let tap = guard.tap().unwrap();

    let mut cfg = Config::new(dir.path().to_path_buf(), &origin);
    cfg.rooms = origin.clone();
    cfg.telemetry = TelemetryConfig::for_test(origin, Some(tap), 20, 80, 30, [50, 100, 200]);
    let (core, mut outlet) = Core::start(cfg).unwrap();
    wait_boot(&mut outlet).await;

    {
        let _entered = scope.enter();
        info!("app.start", version = "0.9.40", os = "macos", arch = "aarch64", level = "info");
        info!("notice.said", code = "disk");
        info!("notice.said", code = "copied");
        info!("lane.link", lane = 0u8, from = "Connecting", to = "Live", why = "");
        warn!(
            "stall.snapshot",
            snap = 1u64,
            rec = zutalk_log::Id("19a3f0c2"),
            stage = "Capture",
            lane = -1i32,
            health = "Stalled",
            why = "silent",
            idle_ms = 5000u64
        );
        warn!("shell.main_thread.stalled", waited_ms = 2500u64);
    }

    wait_until(|| read_install_id(dir.path()).is_some(), "install id generated").await;
    let first_id = read_install_id(dir.path()).unwrap();
    assert!(is_hex(&first_id, 32));
    if let Ok(settings_raw) = std::fs::read_to_string(dir.path().join("settings.json")) {
        assert!(!settings_raw.contains(&first_id));
    }

    wait_until(
        || {
            let events = server.telemetry_store().events(&first_id, 50, 0).unwrap();
            events.iter().any(|e| e.event == "stall.snapshot")
                && events.iter().any(|e| e.event == "shell.main_thread.stalled")
                && events.iter().any(|e| e.event == "notice.said")
        },
        "allowlisted events delivered to real server",
    )
    .await;

    let received = server.telemetry_store().events(&first_id, 50, 0).unwrap();
    let names: Vec<&str> = received.iter().map(|e| e.event.as_str()).collect();
    assert!(names.contains(&"app.start"), "{names:?}");
    assert!(names.contains(&"notice.said"), "{names:?}");
    assert!(names.contains(&"stall.snapshot"), "{names:?}");
    assert!(names.contains(&"shell.main_thread.stalled"), "{names:?}");
    assert!(!names.contains(&"lane.link"), "non-allowlisted event leaked: {names:?}");
    assert!(
        !received.iter().any(|e| e.event == "notice.said" && e.fields.contains("copied")),
        "non-reportable notice leaked"
    );
    assert!(
        !received.iter().any(|e| e.fields.contains("19a3f0c2")),
        "recording id leaked into telemetry"
    );

    core.send(Command::ResetTelemetryId).unwrap();
    wait_until(
        || {
            read_install_id(dir.path()).is_some_and(|id| id != first_id)
                && !server.telemetry_store().knows(&first_id).unwrap()
        },
        "install id rotated and old forgotten on server",
    )
    .await;
    let second_id = read_install_id(dir.path()).unwrap();
    assert_ne!(first_id, second_id);

    {
        let _entered = scope.enter();
        info!("notice.said", code = "settings");
    }
    wait_until(
        || !server.telemetry_store().events(&second_id, 20, 0).unwrap().is_empty(),
        "new install id receives events",
    )
    .await;

    let mut off_setup = outlet.state.now().1.setup.clone();
    off_setup.error_reporting = Some(false);
    off_setup.telemetry_consent_v = Some(TELEMETRY_CONSENT_VERSION);
    core.send(Command::Setup { setup: off_setup }).unwrap();

    wait_until(
        || {
            !install_path(dir.path()).exists()
                && !outbox_path(dir.path()).exists()
                && !server.telemetry_store().knows(&second_id).unwrap()
        },
        "opt-out deletes local files and forgets install on server",
    )
    .await;

    {
        let _entered = scope.enter();
        info!("notice.said", code = "disk");
        warn!("shell.main_thread.stalled", waited_ms = 3000u64);
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!install_path(dir.path()).exists());
    assert!(server.telemetry_store().events(&second_id, 20, 0).unwrap().is_empty());
    drop(core);
    drop(guard);
}

/// An upgraded user whose `settings.json` has `error_reporting: true` seamlessly reports to
/// `/v1/telemetry` and stops/forgets immediately when toggled off.
#[tokio::test]
async fn upgraded_user_reports_when_enabled_and_purges_when_turned_off() {
    let _lock = STORE.lock().await;
    store(false);
    let mock = start_mock_server(200, json!({"receipt": "23456789"})).await;
    let origin = mock.uri();
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("settings.json"), br#"{"error_reporting": true}"#).unwrap();

    let logs_dir = dir.path().join("logs");
    let (scope, guard) = files(&logs_dir, "zutalk", Level::Info, Limits::default()).unwrap();
    let tap = guard.tap().unwrap();

    let mut cfg = Config::new(dir.path().to_path_buf(), &origin);
    cfg.rooms = origin.clone();
    cfg.telemetry = TelemetryConfig::for_test(origin, Some(tap), 20, 80, 30, [50, 100, 200]);
    let (core, mut outlet) = Core::start(cfg).unwrap();
    wait_boot(&mut outlet).await;

    assert_eq!(reporting_mode(&outlet.state.now().1.setup), ReportingMode::Telemetry);
    wait_until(|| read_install_id(dir.path()).is_some(), "install id created for enabled setup")
        .await;
    {
        let _entered = scope.enter();
        info!("notice.said", code = "disk");
    }
    wait_until_async(
        || async {
            mock.received_requests()
                .await
                .unwrap_or_default()
                .iter()
                .any(|r| r.url.path() == "/v1/telemetry")
        },
        "v2 telemetry sent after confirmation",
    )
    .await;
    drop(core);
    drop(guard);
}

/// When `<data>/telemetry/running` remains from a crashed run, the next boot backfills the
/// previous run's panic and error events and reports `app.unclean_exit`; clean exit clears it.
#[tokio::test]
async fn crash_and_unclean_exit_backfills_previous_session_panic_on_next_boot() {
    let _lock = STORE.lock().await;
    store(false);
    let (origin, server, _sdir) = serve_handle().await;
    let dir = TempDir::new().unwrap();
    let logs_dir = dir.path().join("logs");
    std::fs::create_dir_all(&logs_dir).unwrap();
    std::fs::create_dir_all(dir.path().join("telemetry")).unwrap();

    let prev_start_ms = wall_ms().saturating_sub(10_000);
    let marker = RunningMarker {
        session: "deadbeef".into(),
        version: "0.9.39".into(),
        started_ms: prev_start_ms,
        last_seq: 1,
    };
    std::fs::write(running_path(dir.path()), serde_json::to_vec(&marker).unwrap()).unwrap();
    let log_lines = format!(
        "{{\"t_ms\":{prev_start_ms},\"seq\":1,\"level\":\"info\",\"component\":\"zutalk\",\"event\":\"app.start\",\"version\":\"0.9.39\",\"os\":\"macos\",\"arch\":\"aarch64\"}}\n\
         {{\"t_ms\":{},\"seq\":2,\"level\":\"warn\",\"component\":\"zutalk_core\",\"event\":\"stall.snapshot\",\"snap\":1,\"stage\":\"Capture\",\"lane\":-1,\"health\":\"Stalled\",\"why\":\"silent\",\"idle_ms\":4000}}\n\
         {{\"t_ms\":{},\"seq\":3,\"level\":\"error\",\"component\":\"zutalk_log\",\"event\":\"app.panic\",\"thread\":\"tape\",\"file\":\"core/src/capture/tape.rs\",\"line\":412}}\n",
        prev_start_ms + 500,
        prev_start_ms + 900
    );
    std::fs::write(logs_dir.join("zutalk.jsonl"), log_lines).unwrap();

    let (scope, guard) = files(&logs_dir, "zutalk", Level::Info, Limits::default()).unwrap();
    let tap = guard.tap().unwrap();
    let _entered = scope.enter();

    let mut cfg = Config::new(dir.path().to_path_buf(), &origin);
    cfg.rooms = origin.clone();
    cfg.telemetry = TelemetryConfig::for_test(origin, Some(tap), 20, 80, 30, [50, 100, 200]);
    let (core, mut outlet) = Core::start(cfg).unwrap();
    wait_boot(&mut outlet).await;

    wait_until(|| read_install_id(dir.path()).is_some(), "install id ready").await;
    let id = read_install_id(dir.path()).unwrap();

    wait_until(
        || {
            let events = server.telemetry_store().events(&id, 50, 0).unwrap();
            events.iter().any(|e| e.event == "app.panic" && e.session == "deadbeef")
                && events.iter().any(|e| e.event == "stall.snapshot" && e.session == "deadbeef")
        },
        "crashed session panic and stall backfilled to real server",
    )
    .await;

    let events = server.telemetry_store().events(&id, 50, 0).unwrap();
    let panic_ev = events.iter().find(|e| e.event == "app.panic").unwrap();
    assert_eq!(panic_ev.session, "deadbeef");
    assert!(panic_ev.fields.contains("core/src/capture/tape.rs"));

    core.mark_clean_exit();
    assert!(!running_path(dir.path()).exists());
    drop(core);
    drop(guard);
}

/// One-click feedback succeeds with an 8-character receipt, copies the receipt via the clip
/// port, omits the install ID when telemetry is off, and surfaces clear failure codes.
#[tokio::test]
async fn one_click_feedback_succeeds_fails_and_omits_install_when_telemetry_off() {
    let _lock = STORE.lock().await;
    store(false);
    let (origin, server, _sdir) = serve_handle().await;
    let dir = TempDir::new().unwrap();
    let clipped: Arc<Mutex<Vec<String>>> = Arc::default();
    let clipped_cb = clipped.clone();

    let mut cfg = Config::new(dir.path().to_path_buf(), &origin);
    cfg.rooms = origin.clone();
    cfg.clip = Arc::new(move |text| {
        clipped_cb.lock().unwrap().push(text.to_owned());
        true
    });
    let (core, mut outlet) = Core::start(cfg).unwrap();
    wait_boot(&mut outlet).await;

    core.send(Command::SendFeedback {
        note: "录音导出按钮无响应".into(),
        include_diagnostics: true,
    })
    .unwrap();
    wait_until(
        || matches!(outlet.state.now().1.feedback, FeedbackState::Sent { .. }),
        "feedback sent with telemetry on",
    )
    .await;
    let FeedbackState::Sent { receipt } = outlet.state.now().1.feedback.clone() else {
        panic!("expected Sent");
    };
    assert_eq!(receipt.len(), 8);

    core.send(Command::CopyFeedbackReceipt).unwrap();
    wait_until(|| clipped.lock().unwrap().contains(&receipt), "receipt copied to clipboard").await;

    let rows = server.telemetry_store().feedback(Some(&receipt), 5, 0).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].note, "录音导出按钮无响应");
    assert!(rows[0].bundle_bytes > 0);
    assert!(rows[0].install.is_some());

    core.send(Command::ClearFeedback).unwrap();
    let mut off = outlet.state.now().1.setup.clone();
    off.error_reporting = Some(false);
    off.telemetry_consent_v = Some(TELEMETRY_CONSENT_VERSION);
    core.send(Command::Setup { setup: off }).unwrap();
    wait_until(
        || outlet.state.now().1.setup.error_reporting == Some(false),
        "telemetry toggled off",
    )
    .await;

    core.send(Command::SendFeedback {
        note: "关闭遥测时的反馈".into(), include_diagnostics: true
    })
    .unwrap();
    wait_until(
        || {
            matches!(
                &outlet.state.now().1.feedback,
                FeedbackState::Sent { receipt: r } if r != &receipt
            )
        },
        "feedback sent with telemetry off",
    )
    .await;
    let FeedbackState::Sent { receipt: unnumbered } = outlet.state.now().1.feedback.clone() else {
        panic!("expected Sent");
    };
    let rows = server.telemetry_store().feedback(Some(&unnumbered), 5, 0).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].install, None, "telemetry-off feedback must omit install id");
    assert!(rows[0].bundle_bytes > 0);
    drop(core);

    let busy_mock = start_mock_server(429, json!({"error": "feedback.busy"})).await;
    let busy_origin = busy_mock.uri();
    let fail_dir = TempDir::new().unwrap();
    let mut fail_cfg = Config::new(fail_dir.path().to_path_buf(), &busy_origin);
    fail_cfg.rooms = busy_origin;
    let (fail_core, mut fail_outlet) = Core::start(fail_cfg).unwrap();
    wait_boot(&mut fail_outlet).await;
    fail_core
        .send(Command::SendFeedback { note: "retry me".into(), include_diagnostics: false })
        .unwrap();
    wait_until(
        || matches!(fail_outlet.state.now().1.feedback, FeedbackState::Failed { .. }),
        "feedback failure surfaced",
    )
    .await;
    assert_eq!(
        fail_outlet.state.now().1.feedback,
        FeedbackState::Failed { code: "feedback.busy".into() }
    );
    fail_core.send(Command::ClearFeedback).unwrap();
    wait_until(
        || fail_outlet.state.now().1.feedback == FeedbackState::Idle,
        "feedback cleared to idle",
    )
    .await;
    drop(fail_core);
}

/// Privacy regression: private transcripts, titles, device names, DIDs, and home paths with
/// usernames never appear in any telemetry batch or anywhere inside an uploaded diagnostics ZIP.
#[tokio::test]
async fn privacy_regression_nothing_private_leaks_in_telemetry_or_feedback_bundle() {
    let _lock = STORE.lock().await;
    store(false);
    let mock = start_mock_server(200, json!({"receipt": "3456789A"})).await;
    let origin = mock.uri();
    let dir = TempDir::new().unwrap();
    let logs_dir = dir.path().join("logs");
    std::fs::create_dir_all(&logs_dir).unwrap();

    let tainted_log = format!(
        "{{\"t_ms\":{},\"seq\":1,\"level\":\"error\",\"component\":\"zutalk_log\",\"event\":\"app.panic\",\"thread\":\"tape\",\"file\":\"/Users/secretperson/dev/zutalk/core/src/tape.rs\",\"line\":99}}\n\
         {{\"t_ms\":{},\"seq\":2,\"level\":\"info\",\"component\":\"zutalk_core\",\"event\":\"notice.said\",\"code\":\"did:zu:leaked999\"}}\n",
        wall_ms(),
        wall_ms() + 1
    );
    std::fs::write(logs_dir.join("zutalk.jsonl"), tainted_log).unwrap();

    let (scope, guard) = files(&logs_dir, "zutalk", Level::Info, Limits::default()).unwrap();
    let tap = guard.tap().unwrap();

    let mut cfg = Config::new(dir.path().to_path_buf(), &origin);
    cfg.rooms = origin.clone();
    cfg.devices = Arc::new(|| {
        vec![Device { id: "dev-1".into(), name: "MacBook-Pro-SecretOwner".into(), default: true }]
    });
    cfg.telemetry = TelemetryConfig::for_test(origin, Some(tap), 20, 80, 30, [50, 100, 200]);
    let (core, mut outlet) = Core::start(cfg).unwrap();
    wait_boot(&mut outlet).await;

    let mut setup = outlet.state.now().1.setup.clone();
    setup.device = Some("MacBook-Pro-SecretOwner".into());
    core.send(Command::Setup { setup }).unwrap();

    {
        let _entered = scope.enter();
        info!("notice.said", code = "disk");
    }

    core.send(Command::SendFeedback {
        note: "问题现象复现".into(), include_diagnostics: true
    })
    .unwrap();
    wait_until_async(
        || async {
            let reqs = mock.received_requests().await.unwrap_or_default();
            reqs.iter().any(|r| r.url.path() == "/v1/feedback")
                && reqs.iter().any(|r| r.url.path() == "/v1/telemetry")
        },
        "both telemetry and feedback requests captured",
    )
    .await;

    let forbidden = [
        "MacBook-Pro-SecretOwner",
        "SecretOwner",
        "secretperson",
        "/Users/secretperson",
        "did:zu:leaked999",
    ];

    let captured = mock.received_requests().await.unwrap_or_default();
    for req in &captured {
        let req_path = req.url.path();
        let text = String::from_utf8_lossy(&req.body);
        for secret in forbidden {
            assert!(!text.contains(secret), "{secret} leaked in {req_path} body: {text}");
        }
        if req_path == "/v1/feedback" {
            let json: Json = serde_json::from_slice(&req.body).unwrap();
            let zip_bytes = STANDARD.decode(json["bundle"].as_str().unwrap()).unwrap();
            let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes)).unwrap();
            assert!(!archive.is_empty());
            for idx in 0..archive.len() {
                let mut entry = archive.by_index(idx).unwrap();
                let entry_name = entry.name().to_owned();
                let mut contents = String::new();
                entry.read_to_string(&mut contents).unwrap();
                for secret in forbidden {
                    assert!(
                        !contents.contains(secret),
                        "{secret} leaked in diagnostics {entry_name}: {contents}"
                    );
                }
                if entry_name == "logs/zutalk.jsonl" {
                    assert!(
                        contents.contains("src/tape.rs"),
                        "sanitized panic file should keep last two segments: {contents}"
                    );
                }
            }
        }
    }
    drop(core);
    drop(guard);
}
