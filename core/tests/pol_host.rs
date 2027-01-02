use crate::common;
use crate::hub::{App, ME, STORE, config_on, store, wav};
use crate::knowledge::{forbid_cloud_titles, generated, local_titles};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};
use zu::{SecretKey, Value, auth};
use zutalk_core::ai::titles::TitleModelStatus;
use zutalk_core::app::hub::Config;
use zutalk_core::app::proto::{Command, HostState, RefineStatus, Setup};
use zutalk_core::record::shelf::TitleBy;

const DRISL_CT: &str = "application/vnd.ipld.drisl";
const NOW_RESET_MS: i64 = 4_102_444_800_000;

#[derive(Default)]
pub(crate) struct PolCalls {
    quota: usize,
    pub(crate) live: Vec<(Option<String>, i64, i64)>,
    pub(crate) settled: Vec<(String, i64)>,
    uploads: Vec<(usize, bool)>,
    jobs: usize,
    translates: usize,
}

fn verify_zu_auth(req: &Request, origin: &str) {
    let hdr = req
        .headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .expect("Authorization: Zu header present");
    let pubkey = SecretKey::from_seed(&[5; 32]).public();
    let now_ms = zutalk_core::capture::clock::wall_ms() as i64;
    let verified =
        auth::verify(hdr, origin, now_ms, |did, key| did == ME && *key == pubkey, |_, _| true)
            .expect("valid zu::auth signature");
    assert_eq!(verified, ME);
}

fn drisl_reply(val: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).insert_header("content-type", DRISL_CT).set_body_bytes(val.encode())
}

fn quota_fields(left: i64) -> BTreeMap<String, Value> {
    BTreeMap::from([
        ("left".into(), Value::Int(left)),
        ("sonioxUsed".into(), Value::Int(1)),
        ("sonioxLimit".into(), Value::Int(40)),
        ("aiUsed".into(), Value::Int(1)),
        ("aiLimit".into(), Value::Int(120)),
        ("resetsAt".into(), Value::Int(NOW_RESET_MS)),
        ("sttReady".into(), Value::Bool(true)),
        ("aiReady".into(), Value::Bool(true)),
    ])
}

pub(crate) async fn mock_pol_host(calls: Arc<Mutex<PolCalls>>) -> MockServer {
    let server = MockServer::start().await;
    let origin = server.uri();

    {
        let calls = calls.clone();
        let origin = origin.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/quota"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                calls.lock().expect("lock").quota += 1;
                drisl_reply(Value::Map(quota_fields(720_000)))
            })
            .mount(&server)
            .await;
    }

    {
        let calls = calls.clone();
        let origin = origin.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/live"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                let Value::Map(args) = Value::decode(&req.body).expect("DRISL live args") else {
                    panic!("expected map");
                };
                let session = match args.get("session") {
                    Some(Value::Str(s)) => Some(s.clone()),
                    _ => None,
                };
                let lanes = match args.get("lanes") {
                    Some(Value::Int(n)) => *n,
                    _ => 1,
                };
                let count = match args.get("count") {
                    Some(Value::Int(n)) => *n,
                    _ => 1,
                };
                calls.lock().expect("lock").live.push((session, lanes, count));
                let keys: Vec<Value> =
                    (0..count).map(|i| Value::Str(format!("temp:ws-{}", i + 1))).collect();
                let mut out = quota_fields(500_000);
                out.insert("session".into(), Value::Str("sess-pol-1".into()));
                out.insert("keys".into(), Value::List(keys));
                out.insert("sessionCapS".into(), Value::Int(10_800));
                drisl_reply(Value::Map(out))
            })
            .mount(&server)
            .await;
    }

    {
        let calls = calls.clone();
        let origin = origin.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/settle"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                let Value::Map(args) = Value::decode(&req.body).expect("DRISL settle args") else {
                    panic!("expected map");
                };
                let Some(Value::Str(sess)) = args.get("session") else {
                    panic!("missing session");
                };
                let Some(Value::Int(used)) = args.get("usedSeconds") else {
                    panic!("missing usedSeconds");
                };
                calls.lock().expect("lock").settled.push((sess.clone(), *used));
                drisl_reply(Value::Map(BTreeMap::from([
                    ("left".into(), Value::Int(719_800)),
                    ("alreadyClosed".into(), Value::Bool(false)),
                ])))
            })
            .mount(&server)
            .await;
    }

    forbid_cloud_titles(&server).await;

    {
        let calls = calls.clone();
        let origin = origin.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/upload"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                let Value::Map(args) = Value::decode(&req.body).expect("DRISL upload args") else {
                    panic!("expected map");
                };
                let Some(Value::Bytes(chunk)) = args.get("chunk") else {
                    panic!("missing chunk bytes");
                };
                let done = matches!(args.get("done"), Some(Value::Bool(true)));
                let mut guard = calls.lock().expect("lock");
                if guard.uploads.is_empty() {
                    assert!(chunk.starts_with(b"OggS"));
                }
                if done {
                    assert_eq!(args.get("strictHints"), Some(&Value::Bool(true)));
                }
                guard.uploads.push((chunk.len(), done));
                drisl_reply(Value::Map(BTreeMap::from([(
                    "job".into(),
                    Value::Str("job-pol-1".into()),
                )])))
            })
            .mount(&server)
            .await;
    }

    {
        let calls = calls.clone();
        let origin = origin.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/job"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                calls.lock().expect("lock").jobs += 1;
                let words = ["Zuzalu", " is", " in", " Chiang", " Mai", "."];
                let tokens: Vec<Value> = words
                    .iter()
                    .enumerate()
                    .map(|(i, w)| {
                        Value::Map(BTreeMap::from([
                            ("text".into(), Value::Str((*w).into())),
                            ("startMs".into(), Value::Int((i * 200) as i64)),
                            ("endMs".into(), Value::Int((i * 200 + 180) as i64)),
                            ("speaker".into(), Value::Str("1".into())),
                            ("language".into(), Value::Str("en".into())),
                        ]))
                    })
                    .collect();
                drisl_reply(Value::Map(BTreeMap::from([
                    ("done".into(), Value::Bool(true)),
                    ("model".into(), Value::Str("stt-async-v6".into())),
                    ("tokens".into(), Value::List(tokens)),
                ])))
            })
            .mount(&server)
            .await;
    }

    {
        let calls = calls.clone();
        let origin = origin.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/translate"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                let Value::Map(args) = Value::decode(&req.body).expect("DRISL translate args")
                else {
                    panic!("expected map");
                };
                let Some(Value::List(lines)) = args.get("lines") else {
                    panic!("missing lines");
                };
                calls.lock().expect("lock").translates += 1;
                let answers: Vec<Value> = lines
                    .iter()
                    .map(|item| {
                        let Value::Map(m) = item else { panic!("expected line map") };
                        let Some(Value::Int(id)) = m.get("id") else { panic!("missing id") };
                        Value::Map(BTreeMap::from([
                            ("id".into(), Value::Int(*id)),
                            ("unclear".into(), Value::Bool(false)),
                            ("facts".into(), Value::List(Vec::new())),
                            (
                                "to".into(),
                                Value::Map(BTreeMap::from([(
                                    "zh".into(),
                                    Value::Str("Zuzalu 在清迈。".into()),
                                )])),
                            ),
                        ]))
                    })
                    .collect();
                drisl_reply(Value::Map(BTreeMap::from([
                    ("model".into(), Value::Str("deepseek-flash".into())),
                    ("answers".into(), Value::List(answers)),
                ])))
            })
            .mount(&server)
            .await;
    }

    server
}

#[tokio::test(flavor = "multi_thread")]
async fn pol_host_live_recording_settles_draft_and_titles_then_manual_refine_writes_take_one() {
    let _store = STORE.lock().await;
    store(true);
    let calls = Arc::new(Mutex::new(PolCalls::default()));
    let pol = mock_pol_host(calls.clone()).await;
    let (rooms_origin, _rooms_dir) = common::serve().await;

    let soniox = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("ws port");
    let realtime = format!("ws://{}", soniox.local_addr().expect("ws addr"));
    let ws_task = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((stream, _)) = soniox.accept().await else { break };
            tokio::spawn(async move {
                let mut ws = accept_async(stream).await.expect("ws handshake");
                let Some(Ok(Message::Text(cfg))) = ws.next().await else {
                    panic!("missing ws setup");
                };
                assert!(cfg.contains("temp:ws-"), "expected temp ws key, got {cfg}");
                let is_translating = cfg.contains("\"translation\"");
                let tokens = if is_translating {
                    json!([
                        {"text": "Zuzalu lives in Chiang Mai.", "start_ms": 100, "end_ms": 800,
                         "is_final": true, "language": "en", "speaker": "1"},
                        {"text": "Zuzalu 在清迈生活。", "is_final": true,
                         "language": "zh", "speaker": "1", "translation_status": "translation"},
                        {"text": "<end>", "is_final": true}
                    ])
                } else {
                    json!([
                        {"text": "Zuzalu lives in Chiang Mai.", "start_ms": 100, "end_ms": 800,
                         "is_final": true, "language": "en", "speaker": "1"},
                        {"text": "<end>", "is_final": true}
                    ])
                };
                let reply = json!({ "tokens": tokens, "total_audio_proc_ms": 800 });
                let _ = ws.send(Message::text(reply.to_string())).await;
                while let Some(Ok(msg)) = ws.next().await {
                    if matches!(&msg, Message::Text(t) if t.is_empty()) {
                        let _ = ws
                            .send(Message::text(
                                json!({"tokens": [], "finished": true}).to_string(),
                            ))
                            .await;
                        break;
                    }
                }
            });
        }
    });

    let dir = tempfile::tempdir().expect("data dir");
    let title_model = local_titles(|sample| {
        assert!(sample.text.contains("Zuzalu"));
        generated(&["Zuzalu 讨论"], &[("Zuzalu", 200)])
    });
    let cfg = Config {
        title_model: Some(title_model.clone()),
        openrouter: format!("{}/api/v1", pol.uri()),
        realtime: realtime.clone(),
        rooms: rooms_origin.clone(),
        ..config_on(dir.path(), &pol.uri())
    };
    let mut app = App::with(cfg);
    app.until(|s| s.left == Some(720_000) && s.title_model == TitleModelStatus::Ready).await;

    let setup = Setup {
        spoken: vec!["en".into()],
        shown: vec!["en".into(), "zh".into()],
        ..Setup::default()
    };
    app.send(Command::Setup { setup });

    app.send(Command::HostArm { event: None, captions: true });
    let armed = app.until(|s| matches!(s.host, HostState::Armed { link: Some(_), .. })).await;
    if let HostState::Armed { link: Some(link), .. } = armed.host {
        assert!(link.starts_with(&format!("{rooms_origin}/r/")));
    }
    app.send(Command::HostCancel);
    app.until(|s| s.host == HostState::default()).await;

    app.send(Command::Start);
    let rec_id = app.session(|s| s.is_some()).await.expect("session").id;
    app.frame(|f| f.columns.iter().any(|c| !c.lines.is_empty())).await;
    let draft_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if !app.transcript(&rec_id, Some(0), 0).await.lines.is_empty() {
            break;
        }
        assert!(tokio::time::Instant::now() < draft_deadline, "draft line did not land");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;

    let settled_view = app
        .wait_recording(&rec_id, |v| {
            v.is_some_and(|r| r.row.title_by == TitleBy::Ai && !r.row.tags.is_empty())
        })
        .await
        .expect("settled recording view");

    assert!(settled_view.row.draft);
    assert_eq!(settled_view.take, 0);
    assert_eq!(settled_view.refine, RefineStatus::Draft { why: None });
    assert_eq!(settled_view.row.title, "Zuzalu 讨论");
    assert!(settled_view.row.tags.iter().any(|t| t.label == "Zuzalu"));

    {
        let snap = calls.lock().expect("lock");
        assert_eq!(snap.live.len(), 1, "lanes batched into one zutalk/live call");
        assert_eq!(snap.live[0].0, None);
        assert_eq!(snap.live[0].1, snap.live[0].2);
        assert_eq!(snap.settled.len(), 1, "live session settled on stop");
        assert_eq!(snap.settled[0].0, "sess-pol-1");
        assert!(snap.settled[0].1 >= 1);
        assert!(snap.uploads.is_empty(), "live draft on pol host must NOT auto-upload");
    }

    ws_task.abort();
    drop(app);

    let app2 = App::with(Config {
        title_model: Some(title_model),
        openrouter: format!("{}/api/v1", pol.uri()),
        rooms: rooms_origin,
        ..config_on(dir.path(), &pol.uri())
    });
    app2.wait_library(|rows| rows.iter().any(|r| r.id == rec_id)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        calls.lock().expect("lock").uploads.is_empty(),
        "boot survey must keep pol host live draft at take 0 without auto-uploading"
    );

    app2.send(Command::Refine { id: rec_id.clone() });
    app2.wait_library(|rows| rows.iter().any(|r| r.id == rec_id && !r.draft)).await;
    let refined_view = app2
        .wait_recording(&rec_id, |v| {
            v.is_some_and(|r| r.refine == RefineStatus::Refined { take: 1 } && !r.row.draft)
        })
        .await
        .expect("manual refine completed");
    assert_eq!(refined_view.take, 1);

    let chunk = app2.transcript(&rec_id, Some(1), 0).await;
    assert_eq!(chunk.lines.len(), 1);
    assert_eq!(chunk.lines[0].1.line.text, "Zuzalu is in Chiang Mai.");
    assert_eq!(
        chunk.lines[0].1.line.translations.get("zh").map(String::as_str),
        Some("Zuzalu 在清迈。")
    );

    pol.verify().await;
    for request in pol.received_requests().await.unwrap() {
        let title = settled_view.row.title.as_bytes();
        assert!(
            !request.body.windows(title.len()).any(|bytes| bytes == title),
            "local title must not be reused as cloud context"
        );
    }
    let snap = calls.lock().expect("lock");
    assert!(!snap.uploads.is_empty());
    assert!(snap.jobs >= 1);
    assert!(snap.translates >= 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn caption_quota_on_renewal_keeps_recording_until_explicit_reconnect() {
    use tokio::time::timeout;
    use zutalk_core::app::proto::Status;

    /// A local handshake and the first captured block must fit in the hub test deadline.
    const WAIT_MS: u64 = 20_000;
    let wait = Duration::from_millis(WAIT_MS);
    let _store = STORE.lock().await;
    store(true);
    let calls = Arc::new(Mutex::new(PolCalls::default()));
    let pol = mock_pol_host(calls.clone()).await;
    let source = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("local caption service");
    let realtime = format!("ws://{}", source.local_addr().expect("local address"));
    let say = async |text: &str| {
        let (stream, _) = source.accept().await.expect("caption connection");
        let mut ws = accept_async(stream).await.expect("handshake");
        assert!(matches!(ws.next().await, Some(Ok(Message::Text(_)))));
        assert!(matches!(ws.next().await, Some(Ok(Message::Binary(_)))));
        let reply = json!({
            "tokens": [
                {"text":text, "start_ms":0, "end_ms":100, "language":"en", "is_final":true},
                {"text":"<end>", "is_final":true}
            ],
            "total_audio_proc_ms":100
        });
        ws.send(Message::text(reply.to_string())).await.expect("caption");
        ws
    };
    let dir = tempfile::tempdir().expect("recording directory");
    let mut app = App::with(Config { realtime, ..config_on(dir.path(), &pol.uri()) });
    app.until(|s| s.left == Some(720_000)).await;
    app.send(Command::Setup {
        setup: Setup {
            spoken: vec!["en".into()],
            shown: vec!["en".into(), "zh".into()],
            ..Setup::default()
        },
    });
    app.send(Command::Start);
    let id = app.session(|s| s.is_some()).await.expect("recording").id;
    let mut first = timeout(wait, say("Before.")).await.expect("initial captions");
    let before = |c: &zutalk_core::live::frame::Column| c.lines.iter().any(|l| l.text == "Before.");
    app.frame(|f| f.columns.iter().any(before)).await;
    Mock::given(method("POST"))
        .and(path("/.well-known/zu-svc/zutalk/live"))
        .respond_with(
            ResponseTemplate::new(402).insert_header("content-type", DRISL_CT).set_body_bytes(
                Value::Map(BTreeMap::from([("err".into(), Value::Str("quota".into()))])).encode(),
            ),
        )
        .up_to_n_times(1)
        .expect(1)
        .with_priority(1)
        .mount(&pol)
        .await;
    first.close(None).await.expect("renew the caption connection");
    app.session(|s| s.is_some_and(|s| s.status.why() == "keys.quota")).await;
    let (_, interrupted) = app.outlet.frame.now();
    assert!(interrupted.columns.iter().any(before));
    let at = app.outlet.level.now().1.at_ms.expect("audio at interruption");
    let during = timeout(wait, async {
        loop {
            let (_, level) = app.outlet.level.next().await.expect("capture continues");
            if let Some(ms) = level.at_ms
                && ms > at
            {
                break ms;
            }
        }
    })
    .await
    .expect("audio advances while captions are unavailable");

    app.send(Command::RefreshQuota);
    app.notice("quota.refreshed").await;
    let (_, still) = app.outlet.session.now();
    assert_eq!(still.as_ref().as_ref().expect("still recording").status.why(), "keys.quota");
    assert_eq!(app.seen.count("lane.reconnect"), 0);
    app.send(Command::Reconnect);
    let mut second = timeout(wait, say("After.")).await.expect("resumed captions");
    app.frame(|f| f.columns.iter().any(|c| c.lines.iter().any(|l| l.text == "After."))).await;
    let resumed = app.session(|s| s.is_some_and(|s| s.status == Status::Recording)).await;
    assert_eq!(resumed.expect("resumed").id, id);
    assert_eq!(app.seen.count("lane.reconnect"), 1);
    assert!(app.seen.of("lane.gap").iter().any(|l| l.text("why") == Some("keys.quota")));
    assert!(calls.lock().expect("calls").uploads.is_empty());
    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;
    second
        .send(Message::text(json!({"tokens": [], "finished": true}).to_string()))
        .await
        .expect("finish the resumed stream");
    let rows = app.wait_library(|rows| rows.iter().any(|r| r.id == id && r.length_ms > 0)).await;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].audio);
    assert!(rows[0].length_ms >= during);
    let draft = app.transcript(&id, Some(0), 0).await;
    assert!(draft.lines.iter().any(|(_, said)| said.line.text == "Before."));
    assert!(draft.lines.iter().any(|(_, said)| said.line.incomplete && said.line.text == "…"));
    assert!(draft.lines.iter().any(|(_, said)| said.line.text == "After."));
}

#[tokio::test(flavor = "multi_thread")]
async fn caption_recovery_leaves_the_other_two_languages_connected() {
    use tokio::time::timeout;
    use zutalk_core::rt::water::Health;

    /// Same limit as the test hub's wait for a frame.
    const WAIT_MS: u64 = 20_000;
    let wait = Duration::from_millis(WAIT_MS);
    let _store = STORE.lock().await;
    store(true);
    let pol = mock_pol_host(Arc::new(Mutex::new(PolCalls::default()))).await;
    let source = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("local caption service");
    let realtime = format!("ws://{}", source.local_addr().expect("local address"));
    let open = async || {
        let (stream, _) = source.accept().await.expect("caption connection");
        let mut ws = accept_async(stream).await.expect("handshake");
        assert!(matches!(ws.next().await, Some(Ok(Message::Text(_)))));
        assert!(matches!(ws.next().await, Some(Ok(Message::Binary(_)))));
        ws.send(Message::text(json!({"tokens": [], "total_audio_proc_ms":100}).to_string()))
            .await
            .expect("audio received");
        ws
    };
    let dir = tempfile::tempdir().expect("recording directory");
    let mut app = App::with(Config { realtime, ..config_on(dir.path(), &pol.uri()) });
    app.until(|s| s.left == Some(720_000)).await;
    app.send(Command::Setup {
        setup: Setup {
            spoken: vec!["th".into(), "zh".into(), "en".into()],
            shown: vec!["en".into(), "zh".into(), "th".into()],
            ..Setup::default()
        },
    });
    app.send(Command::Start);
    app.session(|s| s.is_some()).await;
    let first = timeout(wait, open()).await.expect("first caption stream");
    let mut second = timeout(wait, open()).await.expect("second caption stream");
    let third = timeout(wait, open()).await.expect("third caption stream");
    second
        .send(Message::text(json!({"error_code":402,"error_type":"quota"}).to_string()))
        .await
        .expect("one language reaches the limit");
    app.frame(|f| {
        f.columns.len() == 3
            && f.columns.iter().filter(|c| matches!(c.health, Health::Dead { .. })).count() == 1
    })
    .await;
    app.send(Command::Reconnect);
    let recovered = timeout(wait, open()).await.expect("replacement stream");
    assert_eq!(app.seen.count("lane.reconnect"), 1);
    /// Allow the two untouched streams longer than the first retry backoff to reconnect.
    const CONTINUITY_MS: u64 = 1_000;
    assert!(
        timeout(Duration::from_millis(CONTINUITY_MS), source.accept()).await.is_err(),
        "reconnecting one language also disconnected a working caption stream"
    );
    assert!(!app.seen.of("lane.link").iter().any(|l| l.text("why") == Some("silent")));
    app.frame(|f| f.columns.len() == 3 && f.columns.iter().all(|c| c.health == Health::Live)).await;
    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;
    for mut ws in [first, recovered, third] {
        ws.send(Message::text(json!({"tokens": [], "finished": true}).to_string()))
            .await
            .expect("finish a connected caption stream");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pol_host_import_waits_for_manual_transcription_even_after_restart() {
    let _store = STORE.lock().await;
    store(true);
    let calls = Arc::new(Mutex::new(PolCalls::default()));
    let pol = mock_pol_host(calls.clone()).await;

    let dir = tempfile::tempdir().expect("data dir");
    let local_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let tap = local_calls.clone();
    let title_model = local_titles(move |sample| {
        assert!(sample.text.contains("Zuzalu"));
        tap.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        generated(&["Imported discussion"], &[("Zuzalu", 200)])
    });
    let config = || Config {
        title_model: Some(title_model.clone()),
        openrouter: format!("{}/api/v1", pol.uri()),
        ..config_on(dir.path(), &pol.uri())
    };
    let mut app = App::with(config());
    app.until(|s| s.left == Some(720_000) && s.title_model == TitleModelStatus::Ready).await;

    let setup = Setup {
        spoken: vec!["en".into()],
        shown: vec!["en".into(), "zh".into()],
        ..Setup::default()
    };
    app.send(Command::Setup { setup });

    let audio_file = dir.path().join("imported.wav");
    wav(&audio_file, 1_200);
    app.send(Command::Import { paths: vec![audio_file.to_string_lossy().into()] });

    let imported = app.wait_library(|rows| rows.iter().any(|r| r.audio && r.length_ms > 0)).await;
    app.wait_progress(|p| p.imports.is_empty()).await;
    let id = imported[0].id.clone();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(calls.lock().unwrap().uploads.is_empty(), "import submitted audio");
    assert!(app.recording(&id).await.unwrap().row.draft);
    drop(app);

    let mut app = App::with(config());
    app.until(|s| s.left == Some(720_000) && s.title_model == TitleModelStatus::Ready).await;
    app.wait_library(|rows| rows.iter().any(|r| r.id == id && r.audio && r.draft)).await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(calls.lock().unwrap().uploads.is_empty(), "restart submitted audio");
    app.send(Command::Refine { id: id.clone() });
    app.wait_library(|rows| rows.iter().any(|r| r.id == id && !r.draft)).await;
    app.wait_progress(|p| p.refine.is_none() && p.title.is_none()).await;
    let rec_id = id;
    let protected = app.recording(&rec_id).await.expect("imported recording view");
    assert_eq!(protected.row.title_by, TitleBy::File);
    assert!(!protected.row.title.is_empty());
    assert!(protected.row.tags.is_empty());
    assert!(!protected.title_candidates.iter().any(|c| c.by == TitleBy::Ai));
    assert_eq!(local_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    app.send(Command::GenerateTitle { id: rec_id.clone() });
    let imported_view = app
        .wait_recording(&rec_id, |v| {
            v.is_some_and(|r| r.row.tags.iter().any(|t| t.label == "Zuzalu"))
        })
        .await
        .expect("explicit title request");
    assert_eq!(local_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(imported_view.row.title, protected.row.title);
    assert_eq!(imported_view.row.title_by, TitleBy::File);
    assert!(
        imported_view
            .title_candidates
            .iter()
            .any(|c| c.by == TitleBy::Ai && c.text == "Imported discussion")
    );
    assert!(
        imported_view
            .title_candidates
            .iter()
            .any(|c| c.by == TitleBy::File && c.text == protected.row.title)
    );

    let chunk = app.transcript(&rec_id, Some(1), 0).await;
    assert_eq!(chunk.lines.len(), 1);
    assert_eq!(chunk.lines[0].1.line.text, "Zuzalu is in Chiang Mai.");
    assert_eq!(
        chunk.lines[0].1.line.translations.get("zh").map(String::as_str),
        Some("Zuzalu 在清迈。")
    );

    pol.verify().await;
    let snap = calls.lock().expect("lock");
    assert!(!snap.uploads.is_empty());
    assert!(snap.jobs >= 1);
    assert!(snap.translates >= 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn connected_caption_stream_without_words_never_submits_audio_on_stop() {
    let _store = STORE.lock().await;
    store(true);
    let calls = Arc::new(Mutex::new(PolCalls::default()));
    let pol = mock_pol_host(calls.clone()).await;
    let source = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let realtime = format!("ws://{}", source.local_addr().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::with(Config { realtime, ..config_on(dir.path(), &pol.uri()) });
    app.until(|s| s.left == Some(720_000)).await;
    app.send(Command::Setup {
        setup: Setup { spoken: vec!["en".into()], shown: vec!["en".into()], ..Setup::default() },
    });
    app.send(Command::Start);
    let id = app.session(|s| s.is_some()).await.unwrap().id;
    let mut ws = accept_async(source.accept().await.unwrap().0).await.unwrap();
    assert!(matches!(ws.next().await, Some(Ok(Message::Text(_)))));
    for n in 1..=5 {
        assert!(matches!(ws.next().await, Some(Ok(Message::Binary(_)))));
        ws.send(Message::text(json!({"tokens":[],"total_audio_proc_ms":n*100}).to_string()))
            .await
            .unwrap();
    }
    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;
    ws.send(Message::text(json!({"tokens":[],"finished":true}).to_string())).await.unwrap();
    app.wait_library(|rows| rows.iter().any(|r| r.id == id && r.audio && r.length_ms > 0)).await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    {
        let snap = calls.lock().unwrap();
        assert_eq!(snap.settled.len(), 1);
        assert!(snap.uploads.is_empty(), "stop submitted audio");
    }
    assert!(app.recording(&id).await.unwrap().row.draft);
    app.send(Command::Refine { id: id.clone() });
    app.wait_recording(&id, |v| v.is_some_and(|r| r.take == 1)).await;
    assert_eq!(calls.lock().unwrap().uploads.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn pol_host_three_language_concurrent_lanes_single_flight_under_tight_daily_quota() {
    three_language_recording(None).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn late_startup_quota_cannot_reopen_a_settled_live_reservation() {
    three_language_recording(Some(720_000)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn late_zero_quota_cannot_erase_a_live_refund() {
    three_language_recording(Some(0)).await;
}

async fn three_language_recording(delayed_balance: Option<i64>) {
    let _store = STORE.lock().await;
    store(true);
    let server = MockServer::start().await;
    let origin = server.uri();
    let free_micros = Arc::new(Mutex::new(720_000i64));
    let live_calls = Arc::new(Mutex::new(Vec::<(Option<String>, i64, i64)>::new()));
    let settled_calls = Arc::new(Mutex::new(Vec::<(String, i64)>::new()));

    {
        let origin = origin.clone();
        let free = free_micros.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/quota"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                let left = *free.lock().expect("lock");
                if let Some(balance) = delayed_balance {
                    let mut quota = quota_fields(balance);
                    quota.insert("maxAsyncPerUser".into(), Value::Int(2));
                    return drisl_reply(Value::Map(quota)).set_delay(Duration::from_secs(1));
                }
                drisl_reply(Value::Map(quota_fields(left))).set_delay(Duration::from_millis(150))
            })
            .mount(&server)
            .await;
    }

    {
        let origin = origin.clone();
        let free = free_micros.clone();
        let live_calls = live_calls.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/live"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                let Value::Map(args) = Value::decode(&req.body).expect("DRISL live args") else {
                    panic!("expected map");
                };
                let session = match args.get("session") {
                    Some(Value::Str(s)) => Some(s.clone()),
                    _ => None,
                };
                let lanes = match args.get("lanes") {
                    Some(Value::Int(n)) => *n,
                    _ => 1,
                };
                let count = match args.get("count") {
                    Some(Value::Int(n)) => *n,
                    _ => 1,
                };
                live_calls.lock().expect("lock").push((session.clone(), lanes, count));
                let mut rem = free.lock().expect("lock");
                if session.is_none() {
                    let free_s = *rem / 50;
                    let wanted_s = 10_800 * lanes;
                    let mut reserved_s = wanted_s.min(free_s);
                    reserved_s -= reserved_s % lanes;
                    if reserved_s < lanes {
                        let body = Value::Map(BTreeMap::from([
                            ("err".into(), Value::Str("quota".into())),
                            ("text".into(), Value::Str("out of quota".into())),
                        ]));
                        return ResponseTemplate::new(402)
                            .insert_header("content-type", DRISL_CT)
                            .set_body_bytes(body.encode())
                            .set_delay(Duration::from_millis(40));
                    }
                    *rem -= reserved_s * 50;
                }
                let keys: Vec<Value> =
                    (0..count).map(|i| Value::Str(format!("temp:tri-{}", i + 1))).collect();
                let mut out = quota_fields(*rem);
                out.insert("session".into(), Value::Str("sess-tri-1".into()));
                out.insert("keys".into(), Value::List(keys));
                out.insert("sessionCapS".into(), Value::Int(4_800));
                drisl_reply(Value::Map(out)).set_delay(Duration::from_millis(40))
            })
            .mount(&server)
            .await;
    }

    {
        let origin = origin.clone();
        let free = free_micros.clone();
        let settled_calls = settled_calls.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/settle"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                let Value::Map(args) = Value::decode(&req.body).expect("DRISL settle args") else {
                    panic!("expected map");
                };
                let Some(Value::Str(sess)) = args.get("session") else { panic!("missing session") };
                let Some(Value::Int(used)) = args.get("usedSeconds") else {
                    panic!("missing usedSeconds");
                };
                settled_calls.lock().expect("lock").push((sess.clone(), *used));
                let mut rem = free.lock().expect("lock");
                *rem = (720_000 - used * 50).max(0);
                drisl_reply(Value::Map(BTreeMap::from([
                    ("left".into(), Value::Int(*rem)),
                    ("alreadyClosed".into(), Value::Bool(false)),
                ])))
            })
            .mount(&server)
            .await;
    }

    let soniox = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("ws port");
    let realtime = format!("ws://{}", soniox.local_addr().expect("ws addr"));
    let ws_task = tokio::spawn(async move {
        while let Ok((stream, _)) = soniox.accept().await {
            tokio::spawn(async move {
                let mut ws = accept_async(stream).await.expect("ws handshake");
                let Some(Ok(Message::Text(cfg))) = ws.next().await else { return };
                assert!(cfg.contains("temp:tri-"), "expected temp key, got {cfg}");
                let target = if cfg.contains("\"target_language\":\"en\"") {
                    ("en", "Hello everyone.")
                } else if cfg.contains("\"target_language\":\"zh\"") {
                    ("zh", "大家好。")
                } else {
                    ("th", "สวัสดีทุกคน")
                };
                let tokens = if target.0 == "th" {
                    json!([
                        {"text": "สวัสดีทุกคน", "start_ms": 100, "end_ms": 700,
                         "is_final": true, "language": "th", "speaker": "1"},
                        {"text": "<end>", "is_final": true}
                    ])
                } else {
                    json!([
                        {"text": "สวัสดีทุกคน", "start_ms": 100, "end_ms": 700,
                         "is_final": true, "language": "th", "speaker": "1"},
                        {"text": target.1, "is_final": true, "language": target.0,
                         "source_language": "th", "speaker": "1",
                         "translation_status": "translation"},
                        {"text": "<end>", "is_final": true}
                    ])
                };
                let _ = ws
                    .send(Message::text(
                        json!({ "tokens": tokens, "total_audio_proc_ms": 700 }).to_string(),
                    ))
                    .await;
                while let Some(Ok(msg)) = ws.next().await {
                    if matches!(&msg, Message::Text(t) if t.is_empty()) {
                        let _ = ws
                            .send(Message::text(
                                json!({"tokens": [], "finished": true}).to_string(),
                            ))
                            .await;
                        break;
                    }
                }
            });
        }
    });

    let dir = tempfile::tempdir().expect("data dir");
    let tri_setup = Setup {
        spoken: vec!["th".into(), "zh".into(), "en".into()],
        shown: vec!["en".into(), "zh".into(), "th".into()],
        ..Setup::default()
    };
    std::fs::write(
        dir.path().join("settings.json"),
        serde_json::to_vec(&tri_setup).expect("serialize setup"),
    )
    .expect("seed 3-lane settings before boot prewarm");
    let cfg = Config { realtime, ..config_on(dir.path(), &server.uri()) };
    let mut app = App::with(cfg);
    app.until(|s| s.me.is_some() && s.setup.shown.len() == 3).await;

    app.send(Command::Start);
    let _rec_id = app.session(|s| s.is_some()).await.expect("session").id;
    let frame =
        app.frame(|f| f.columns.len() == 3 && f.columns.iter().all(|c| !c.lines.is_empty())).await;
    assert_eq!(frame.columns[0].lines[0].text, "Hello everyone.");
    assert_eq!(frame.columns[1].lines[0].text, "大家好。");
    assert_eq!(frame.columns[2].lines[0].text, "สวัสดีทุกคน");

    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;
    if delayed_balance.is_some() {
        assert_eq!(app.seen.count("quota.updated"), 0);
        app.until(|s| s.quota.as_ref().and_then(|q| q.max_async_per_user) == Some(2)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;

    let live_snap = live_calls.lock().expect("lock").clone();
    assert_eq!(live_snap, vec![(None, 3, 3)]);
    let settled_snap = settled_calls.lock().expect("lock").clone();
    assert_eq!(settled_snap.len(), 1);
    assert_eq!(settled_snap[0].0, "sess-tri-1");
    if delayed_balance.is_some() {
        let settled_left = 720_000 - settled_snap[0].1 * 50;
        assert_eq!(app.outlet.state.now().1.left, Some(settled_left as u64));
    }
    ws_task.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn pol_host_unsettled_session_persists_across_failed_stop_and_recovers_on_next_boot() {
    let _store = STORE.lock().await;
    store(true);
    let server = MockServer::start().await;
    let origin = server.uri();
    let reserved = Arc::new(Mutex::new(false));
    let fail_settle = Arc::new(Mutex::new(true));
    let settled_calls = Arc::new(Mutex::new(Vec::<(String, i64)>::new()));

    {
        let origin = origin.clone();
        let reserved = reserved.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/quota"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                let left = if *reserved.lock().expect("lock") { 0 } else { 720_000 };
                drisl_reply(Value::Map(quota_fields(left)))
            })
            .mount(&server)
            .await;
    }

    {
        let origin = origin.clone();
        let reserved = reserved.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/live"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                let mut res_guard = reserved.lock().expect("lock");
                if *res_guard {
                    let body = Value::Map(BTreeMap::from([
                        ("err".into(), Value::Str("quota".into())),
                        ("text".into(), Value::Str("out of quota".into())),
                    ]));
                    return ResponseTemplate::new(402)
                        .insert_header("content-type", DRISL_CT)
                        .set_body_bytes(body.encode());
                }
                *res_guard = true;
                let mut out = quota_fields(0);
                out.insert("session".into(), Value::Str("sess-recover-1".into()));
                out.insert("keys".into(), Value::List(vec![Value::Str("temp:rec-1".into())]));
                out.insert("sessionCapS".into(), Value::Int(10_800));
                drisl_reply(Value::Map(out))
            })
            .mount(&server)
            .await;
    }

    {
        let origin = origin.clone();
        let reserved = reserved.clone();
        let fail_settle = fail_settle.clone();
        let settled_calls = settled_calls.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/settle"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                if *fail_settle.lock().expect("lock") {
                    return ResponseTemplate::new(503);
                }
                let Value::Map(args) = Value::decode(&req.body).expect("DRISL settle args") else {
                    panic!("expected map");
                };
                let Some(Value::Str(sess)) = args.get("session") else { panic!("missing session") };
                let Some(Value::Int(used)) = args.get("usedSeconds") else {
                    panic!("missing usedSeconds");
                };
                *reserved.lock().expect("lock") = false;
                settled_calls.lock().expect("lock").push((sess.clone(), *used));
                drisl_reply(Value::Map(BTreeMap::from([
                    ("left".into(), Value::Int(719_900)),
                    ("alreadyClosed".into(), Value::Bool(false)),
                ])))
            })
            .mount(&server)
            .await;
    }

    let soniox = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("ws port");
    let realtime = format!("ws://{}", soniox.local_addr().expect("ws addr"));
    let ws_task = tokio::spawn(async move {
        while let Ok((stream, _)) = soniox.accept().await {
            tokio::spawn(async move {
                let mut ws = accept_async(stream).await.expect("ws handshake");
                let Some(Ok(Message::Text(_))) = ws.next().await else { return };
                let tokens = json!([
                    {"text": "Hello.", "start_ms": 100, "end_ms": 500,
                     "is_final": true, "language": "en", "speaker": "1"},
                    {"text": "<end>", "is_final": true}
                ]);
                let _ = ws
                    .send(Message::text(
                        json!({ "tokens": tokens, "total_audio_proc_ms": 500 }).to_string(),
                    ))
                    .await;
                while let Some(Ok(msg)) = ws.next().await {
                    if matches!(&msg, Message::Text(t) if t.is_empty()) {
                        let _ = ws
                            .send(Message::text(
                                json!({"tokens": [], "finished": true}).to_string(),
                            ))
                            .await;
                        break;
                    }
                }
            });
        }
    });

    let dir = tempfile::tempdir().expect("data dir");
    let mut app1 =
        App::with(Config { realtime: realtime.clone(), ..config_on(dir.path(), &server.uri()) });
    app1.until(|s| s.left == Some(720_000)).await;
    app1.send(Command::Setup {
        setup: Setup { spoken: vec!["en".into()], shown: vec!["en".into()], ..Setup::default() },
    });
    app1.send(Command::Start);
    app1.frame(|f| f.columns.first().is_some_and(|c| !c.lines.is_empty())).await;
    app1.send(Command::Stop);
    app1.session(|s| s.is_none()).await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(settled_calls.lock().expect("lock").is_empty());
    drop(app1);

    *fail_settle.lock().expect("lock") = false;
    let mut app2 = App::with(Config { realtime, ..config_on(dir.path(), &server.uri()) });
    app2.until(|s| s.left == Some(719_900) || s.left == Some(720_000)).await;
    app2.send(Command::Start);
    app2.frame(|f| f.columns.first().is_some_and(|c| !c.lines.is_empty())).await;
    app2.send(Command::Stop);
    app2.session(|s| s.is_none()).await;
    tokio::time::sleep(Duration::from_millis(250)).await;

    let settled = settled_calls.lock().expect("lock").clone();
    assert!(
        settled.iter().any(|(id, _)| id == "sess-recover-1"),
        "expected persisted recovery settle for sess-recover-1, got {settled:?}"
    );
    ws_task.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn pol_host_idle_prewarm_caches_keys_for_zero_wait_start() {
    let _store = STORE.lock().await;
    store(true);
    let server = MockServer::start().await;
    let origin = server.uri();
    let live_calls = Arc::new(Mutex::new(0usize));

    {
        let origin = origin.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/quota"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                drisl_reply(Value::Map(quota_fields(720_000)))
            })
            .mount(&server)
            .await;
    }

    {
        let origin = origin.clone();
        let live_calls = live_calls.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/live"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                *live_calls.lock().expect("lock") += 1;
                let mut out = quota_fields(540_000);
                out.insert("session".into(), Value::Str("sess-warm-1".into()));
                out.insert("keys".into(), Value::List(vec![Value::Str("temp:warm-1".into())]));
                out.insert("sessionCapS".into(), Value::Int(4_800));
                drisl_reply(Value::Map(out)).set_delay(Duration::from_millis(120))
            })
            .mount(&server)
            .await;
    }

    {
        let origin = origin.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/settle"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                drisl_reply(Value::Map(BTreeMap::from([
                    ("left".into(), Value::Int(719_900)),
                    ("alreadyClosed".into(), Value::Bool(false)),
                ])))
            })
            .mount(&server)
            .await;
    }

    let soniox = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("ws port");
    let realtime = format!("ws://{}", soniox.local_addr().expect("ws addr"));
    let ws_task = tokio::spawn(async move {
        while let Ok((stream, _)) = soniox.accept().await {
            tokio::spawn(async move {
                let mut ws = accept_async(stream).await.expect("ws handshake");
                let Some(Ok(Message::Text(cfg))) = ws.next().await else { return };
                assert!(cfg.contains("temp:warm-1"), "expected prewarmed key, got {cfg}");
                while let Some(Ok(msg)) = ws.next().await {
                    if matches!(&msg, Message::Text(t) if t.is_empty()) {
                        let _ = ws
                            .send(Message::text(
                                json!({"tokens": [], "finished": true}).to_string(),
                            ))
                            .await;
                        break;
                    }
                }
            });
        }
    });

    let dir = tempfile::tempdir().expect("data dir");
    let mut app = App::with(Config { realtime, ..config_on(dir.path(), &server.uri()) });
    app.until(|s| s.left == Some(720_000)).await;

    let warm_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while *live_calls.lock().expect("lock") == 0 {
        assert!(tokio::time::Instant::now() < warm_deadline, "idle warm_live did not fire");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(160)).await;

    app.send(Command::Start);
    app.session(|s| s.as_ref().is_some_and(|sess| sess.status.code() == "Recording")).await;

    let opens = app.seen.of("lane.open");
    assert_eq!(opens.len(), 1);
    assert_eq!(opens[0].text("code"), Some("ok"));
    assert!(
        opens[0].u64("keys_ms").unwrap_or(999) < 20,
        "expected cached key lease in <20ms despite 120ms server delay, got {:?}",
        opens[0]
    );
    assert_eq!(*live_calls.lock().expect("lock"), 1);

    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;
    ws_task.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn pol_host_error_codes_warm_refresh_and_offline_ws_zero_settlement() {
    use std::sync::atomic::AtomicU8;
    use zutalk_core::id::keys::{BACKEND_UNKNOWN, Me, Ours};
    use zutalk_core::rt::supervise::End;

    let _store = STORE.lock().await;
    store(true);
    let server = MockServer::start().await;
    let origin = server.uri();
    let warm_flags = Arc::new(Mutex::new(Vec::<bool>::new()));
    let settled = Arc::new(Mutex::new(Vec::<(String, i64)>::new()));
    let held_micros = Arc::new(Mutex::new(0i64));

    {
        let origin = origin.clone();
        let held = held_micros.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/quota"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                let hold = *held.lock().expect("lock");
                drisl_reply(Value::Map(quota_fields(3_600_000 - hold)))
            })
            .mount(&server)
            .await;
    }

    {
        let origin = origin.clone();
        let warm_flags = warm_flags.clone();
        let held = held_micros.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/live"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                let Value::Map(args) = Value::decode(&req.body).expect("DRISL live args") else {
                    panic!("expected map");
                };
                let is_warm = matches!(args.get("warm"), Some(Value::Bool(true)));
                warm_flags.lock().expect("lock").push(is_warm);
                let hold = if is_warm { 45_000 } else { 540_000 };
                *held.lock().expect("lock") = hold;
                let mut out = quota_fields(3_600_000 - hold);
                out.insert("session".into(), Value::Str("sess-warm-refresh".into()));
                out.insert("keys".into(), Value::List(vec![Value::Str("temp:wr-1".into())]));
                out.insert("sessionCapS".into(), Value::Int(if is_warm { 900 } else { 10_800 }));
                drisl_reply(Value::Map(out))
            })
            .mount(&server)
            .await;
    }

    {
        let origin = origin.clone();
        let settled = settled.clone();
        let held = held_micros.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/settle"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                let Value::Map(args) = Value::decode(&req.body).expect("DRISL settle args") else {
                    panic!("expected map");
                };
                let Some(Value::Str(sess)) = args.get("session") else { panic!("missing session") };
                let Some(Value::Int(used)) = args.get("usedSeconds") else {
                    panic!("missing usedSeconds");
                };
                *held.lock().expect("lock") = 0;
                settled.lock().expect("lock").push((sess.clone(), *used));
                drisl_reply(Value::Map(BTreeMap::from([
                    ("left".into(), Value::Int(3_600_000 - used * 50)),
                    ("alreadyClosed".into(), Value::Bool(false)),
                ])))
            })
            .mount(&server)
            .await;
    }

    let dir = tempfile::tempdir().expect("data dir");
    let cfg =
        Config { realtime: "ws://127.0.0.1:9".into(), ..config_on(dir.path(), &server.uri()) };
    let mut app = App::with(cfg);
    app.until(|s| s.left == Some(3_600_000)).await;

    let warm_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while warm_flags.lock().expect("lock").is_empty() {
        assert!(tokio::time::Instant::now() < warm_deadline, "boot warm_live did not fire");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(warm_flags.lock().expect("lock").as_slice(), &[true]);

    app.send(Command::RefreshQuota);
    app.notice("quota.refreshed").await;
    let refreshed = app.until(|s| s.left == Some(3_600_000)).await;
    assert_eq!(refreshed.left, Some(3_600_000));
    assert_eq!(
        settled.lock().expect("lock").as_slice(),
        &[("sess-warm-refresh".to_string(), 0)],
        "manual RefreshQuota must retire idle pre-warm hold at 0s before querying quota"
    );
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        warm_flags.lock().expect("lock").len(),
        1,
        "manual RefreshQuota must not immediately place another idle warm hold"
    );

    settled.lock().expect("lock").clear();
    app.send(Command::Start);
    let _rec_id = app.session(|s| s.is_some()).await.expect("session").id;
    tokio::time::sleep(Duration::from_millis(250)).await;
    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;
    let settle_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while settled.lock().expect("lock").is_empty() {
        assert!(tokio::time::Instant::now() < settle_deadline, "stop did not settle");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        settled.lock().expect("lock")[0].1,
        0,
        "unreachable Soniox WebSocket must settle 0 transmitted seconds rather than local tape duration"
    );
    drop(app);

    let err_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/.well-known/zu-svc/zutalk/deny"))
        .respond_with(
            ResponseTemplate::new(403).insert_header("content-type", DRISL_CT).set_body_bytes(
                Value::Map(BTreeMap::from([
                    ("err".into(), Value::Str("deny".into())),
                    ("text".into(), Value::Str("not a resident".into())),
                ]))
                .encode(),
            ),
        )
        .mount(&err_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/.well-known/zu-svc/zutalk/nokey"))
        .respond_with(
            ResponseTemplate::new(503).insert_header("content-type", DRISL_CT).set_body_bytes(
                Value::Map(BTreeMap::from([
                    ("err".into(), Value::Str("busy".into())),
                    ("text".into(), Value::Str("no soniox key is configured for this city".into())),
                ]))
                .encode(),
            ),
        )
        .mount(&err_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/.well-known/zu-svc/zutalk/ratelimit"))
        .respond_with(
            ResponseTemplate::new(503).insert_header("content-type", DRISL_CT).set_body_bytes(
                Value::Map(BTreeMap::from([
                    ("err".into(), Value::Str("busy".into())),
                    ("text".into(), Value::Str("soniox rate limited (429)".into())),
                ]))
                .encode(),
            ),
        )
        .mount(&err_server)
        .await;

    let ours = Ours::new(
        err_server.uri(),
        Me { did: ME.into(), key: Arc::new(SecretKey::from_seed(&[5; 32])) },
        zutalk_core::rt::http::client().expect("http"),
    );
    let backend = AtomicU8::new(BACKEND_UNKNOWN);
    assert_eq!(
        ours.call_zu_svc("deny", Value::Map(BTreeMap::new()), &backend).await,
        Err(End::Fatal("keys.refused"))
    );
    assert_eq!(
        ours.call_zu_svc("nokey", Value::Map(BTreeMap::new()), &backend).await,
        Err(End::Fatal("keys.none"))
    );
    assert_eq!(
        ours.call_zu_svc("ratelimit", Value::Map(BTreeMap::new()), &backend).await,
        Err(End::Retry("busy"))
    );
}

#[tokio::test]
async fn zu_svc_429_triggers_shared_cooldown_until_cleared_by_reconnect() {
    use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
    use zutalk_core::id::keys::{BACKEND_UNKNOWN, Me, Ours};
    use zutalk_core::rt::supervise::End;

    let server = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    {
        let calls = calls.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/quota"))
            .respond_with(move |_req: &Request| {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    ResponseTemplate::new(429)
                        .insert_header("content-type", "text/plain; charset=utf-8")
                        .set_body_string("Too Many Requests")
                } else {
                    drisl_reply(Value::Map(BTreeMap::from([("left".into(), Value::Int(3_600))])))
                }
            })
            .mount(&server)
            .await;
    }

    let ours = Ours::new(
        server.uri(),
        Me { did: ME.into(), key: Arc::new(SecretKey::from_seed(&[6; 32])) },
        zutalk_core::rt::http::client().expect("http"),
    );
    let cloned = ours.clone();
    let backend = AtomicU8::new(BACKEND_UNKNOWN);

    assert_eq!(
        ours.call_zu_svc("quota", Value::Map(BTreeMap::new()), &backend).await,
        Err(End::Retry("busy"))
    );
    assert!(ours.busy_remaining_ms() > 0, "429 must arm shared host cooldown");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    assert_eq!(
        cloned.call_zu_svc("quota", Value::Map(BTreeMap::new()), &backend).await,
        Err(End::Retry("busy"))
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "cloned Ours must fail fast during cooldown without sending another HTTP POST"
    );

    ours.clear_busy_cooldown();
    assert_eq!(ours.busy_remaining_ms(), 0);
    let recovered = cloned.call_zu_svc("quota", Value::Map(BTreeMap::new()), &backend).await;
    assert!(recovered.is_ok(), "clearing cooldown on reconnect must let fresh probe succeed");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn ai_429_does_not_block_live_caption_lease_or_other_calls() {
    use std::sync::atomic::{AtomicU8, Ordering};
    use zutalk_core::id::keys::{BACKEND_UNKNOWN, Me, Ours};
    use zutalk_core::rt::supervise::End;

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/.well-known/zu-svc/zutalk/translate"))
        .respond_with(ResponseTemplate::new(429).set_body_string("Too Many Requests"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/.well-known/zu-svc/zutalk/live"))
        .respond_with(drisl_reply(Value::Map(BTreeMap::from([
            ("key".into(), Value::Str("live-k".into())),
            ("session".into(), Value::Str("s-1".into())),
            ("capMs".into(), Value::Int(120_000)),
        ]))))
        .mount(&server)
        .await;

    let ours = Ours::new(
        server.uri(),
        Me { did: ME.into(), key: Arc::new(SecretKey::from_seed(&[6; 32])) },
        zutalk_core::rt::http::client().expect("http"),
    );
    let backend = AtomicU8::new(BACKEND_UNKNOWN);

    assert_eq!(
        ours.call_zu_svc("translate", Value::Map(BTreeMap::new()), &backend).await,
        Err(End::Retry("busy"))
    );
    assert!(ours.busy_remaining_ms() > 0);
    assert_eq!(
        ours.live_busy_remaining_ms(),
        0,
        "AI translation 429 must never arm live-caption cooldown"
    );

    let live_res = ours.call_zu_svc("live", Value::Map(BTreeMap::new()), &backend).await;
    assert!(live_res.is_ok(), "live lease must succeed immediately while AI is throttled");
    assert_eq!(backend.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn reserved_live_balance_maps_to_quota_held_without_arming_rate_limit_cooldown() {
    use std::sync::atomic::AtomicU8;
    use zutalk_core::id::keys::{BACKEND_UNKNOWN, Me, Ours};
    use zutalk_core::rt::supervise::End;

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/.well-known/zu-svc/zutalk/upload"))
        .respond_with(
            ResponseTemplate::new(503)
                .insert_header("content-type", "application/vnd.ipld.drisl")
                .set_body_bytes(
                    Value::Map(BTreeMap::from([
                        ("err".into(), Value::Str("busy".into())),
                        (
                            "text".into(),
                            Value::Str(
                                "balance temporarily reserved by an active live session".into(),
                            ),
                        ),
                    ]))
                    .encode(),
                ),
        )
        .mount(&server)
        .await;

    let ours = Ours::new(
        server.uri(),
        Me { did: ME.into(), key: Arc::new(SecretKey::from_seed(&[9; 32])) },
        zutalk_core::rt::http::client().expect("http"),
    );
    let backend = AtomicU8::new(BACKEND_UNKNOWN);

    assert_eq!(
        ours.call_zu_svc("upload", Value::Map(BTreeMap::new()), &backend).await,
        Err(End::Retry("quota.held"))
    );
    assert_eq!(ours.busy_remaining_ms(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn unsettled_half_line_settles_as_live_draft_and_progress_resets_retry_backoff() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zutalk_core::app::proto::{Query, QueryValue};

    let _store = STORE.lock().await;
    store(true);
    let calls = Arc::new(Mutex::new(PolCalls::default()));
    let translate_batches: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(Vec::new()));
    let translate_attempt = Arc::new(AtomicUsize::new(0));

    let pol = MockServer::start().await;
    let origin = pol.uri();

    {
        let origin = origin.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/quota"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                drisl_reply(Value::Map(quota_fields(720_000)))
            })
            .mount(&pol)
            .await;
    }
    {
        let origin = origin.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/live"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                let Value::Map(args) = Value::decode(&req.body).expect("live args") else {
                    panic!("expected map");
                };
                let count = match args.get("count") {
                    Some(Value::Int(n)) => *n,
                    _ => 1,
                };
                let keys: Vec<Value> =
                    (0..count).map(|i| Value::Str(format!("temp:ws-{}", i + 1))).collect();
                let mut out = quota_fields(630_000);
                out.insert("session".into(), Value::Str("sess-half-1".into()));
                out.insert("keys".into(), Value::List(keys));
                out.insert("sessionCapS".into(), Value::Int(1_800));
                drisl_reply(Value::Map(out))
            })
            .mount(&pol)
            .await;
    }
    {
        let origin = origin.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/settle"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                drisl_reply(Value::Map(BTreeMap::from([
                    ("left".into(), Value::Int(719_800)),
                    ("alreadyClosed".into(), Value::Bool(false)),
                ])))
            })
            .mount(&pol)
            .await;
    }
    forbid_cloud_titles(&pol).await;
    {
        let calls = calls.clone();
        let origin = origin.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/upload"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                let Value::Map(args) = Value::decode(&req.body).expect("upload args") else {
                    panic!("expected map");
                };
                let done = matches!(args.get("done"), Some(Value::Bool(true)));
                calls.lock().expect("lock").uploads.push((1, done));
                drisl_reply(Value::Map(BTreeMap::from([(
                    "job".into(),
                    Value::Str("job-batch-25".into()),
                )])))
            })
            .mount(&pol)
            .await;
    }
    {
        let calls = calls.clone();
        let origin = origin.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/job"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                calls.lock().expect("lock").jobs += 1;
                let mut tokens = Vec::new();
                for idx in 0..25i64 {
                    let base = idx * 3_000;
                    tokens.push(Value::Map(BTreeMap::from([
                        ("text".into(), Value::Str(format!("Sentence {}", idx + 1))),
                        ("startMs".into(), Value::Int(base)),
                        ("endMs".into(), Value::Int(base + 400)),
                        ("speaker".into(), Value::Str("1".into())),
                        ("language".into(), Value::Str("en".into())),
                    ])));
                    tokens.push(Value::Map(BTreeMap::from([
                        ("text".into(), Value::Str(".".into())),
                        ("startMs".into(), Value::Int(base + 400)),
                        ("endMs".into(), Value::Int(base + 450)),
                        ("speaker".into(), Value::Str("1".into())),
                        ("language".into(), Value::Str("en".into())),
                    ])));
                }
                drisl_reply(Value::Map(BTreeMap::from([
                    ("done".into(), Value::Bool(true)),
                    ("model".into(), Value::Str("stt-async-v6".into())),
                    ("tokens".into(), Value::List(tokens)),
                ])))
            })
            .mount(&pol)
            .await;
    }
    {
        let origin = origin.clone();
        let batches = translate_batches.clone();
        let attempt = translate_attempt.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/translate"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                let Value::Map(args) = Value::decode(&req.body).expect("translate args") else {
                    panic!("expected map");
                };
                let Some(Value::List(lines)) = args.get("lines") else {
                    panic!("missing lines");
                };
                batches.lock().expect("lock").push(lines.len());
                let n = attempt.fetch_add(1, Ordering::SeqCst);
                if n == 1 {
                    return ResponseTemplate::new(503)
                        .insert_header("content-type", DRISL_CT)
                        .set_body_bytes(
                            Value::Map(BTreeMap::from([
                                ("err".into(), Value::Str("busy".into())),
                                ("text".into(), Value::Str("upstream timeout".into())),
                            ]))
                            .encode(),
                        );
                }
                let answers: Vec<Value> = lines
                    .iter()
                    .map(|item| {
                        let Value::Map(m) = item else { panic!("expected line map") };
                        let Some(Value::Int(id)) = m.get("id") else { panic!("missing id") };
                        Value::Map(BTreeMap::from([
                            ("id".into(), Value::Int(*id)),
                            ("unclear".into(), Value::Bool(false)),
                            ("facts".into(), Value::List(Vec::new())),
                            (
                                "to".into(),
                                Value::Map(BTreeMap::from([(
                                    "zh".into(),
                                    Value::Str(format!("第 {} 句。", id + 1)),
                                )])),
                            ),
                        ]))
                    })
                    .collect();
                drisl_reply(Value::Map(BTreeMap::from([
                    ("model".into(), Value::Str("deepseek-flash".into())),
                    ("answers".into(), Value::List(answers)),
                ])))
            })
            .mount(&pol)
            .await;
    }

    let soniox = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("ws port");
    let realtime = format!("ws://{}", soniox.local_addr().expect("addr"));
    let ws_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = soniox.accept().await else { break };
            tokio::spawn(async move {
                let mut ws = accept_async(stream).await.expect("ws");
                let _ = ws.next().await;
                let half = json!({
                    "tokens": [
                        {
                            "text": "Speaking mid sentence when stopped",
                            "start_ms": 100,
                            "end_ms": 500,
                            "is_final": false,
                            "language": "en",
                            "speaker": "1"
                        }
                    ],
                    "total_audio_proc_ms": 550
                });
                let _ = ws.send(Message::text(half.to_string())).await;
                while let Some(Ok(_)) = ws.next().await {}
            });
        }
    });

    let dir = tempfile::tempdir().expect("data dir");
    let mut app = App::with(Config {
        realtime,
        title_model: Some(local_titles(|sample| {
            assert!(sample.text.contains("Speaking"));
            generated(&["未封口半句现场稿"], &[("现场", 120)])
        })),
        openrouter: format!("{}/api/v1", pol.uri()),
        ..config_on(dir.path(), &pol.uri())
    });
    app.until(|s| s.left == Some(720_000) && s.title_model == TitleModelStatus::Ready).await;
    app.send(Command::Setup {
        setup: Setup {
            spoken: vec!["en".into()],
            shown: vec!["en".into(), "zh".into()],
            ..Setup::default()
        },
    });

    app.send(Command::Start);
    let rec_id = app.session(|s| s.is_some()).await.expect("session").id;
    app.frame(|f| f.columns.iter().any(|c| !c.lines.is_empty())).await;
    tokio::time::sleep(Duration::from_millis(350)).await;
    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;

    app.wait_library(|rows| {
        rows.iter().any(|r| r.id == rec_id && r.title_by == TitleBy::Ai && r.length_ms > 0)
    })
    .await;
    let settled = app
        .wait_recording(&rec_id, |v| {
            v.is_some_and(|r| r.row.title_by == TitleBy::Ai && r.row.length_ms > 0)
        })
        .await
        .expect("settled live draft");
    assert!(settled.row.draft);
    assert_eq!(settled.row.title, "未封口半句现场稿");
    assert_eq!(settled.take, 0);
    assert_eq!(settled.refine, RefineStatus::Draft { why: None });
    let draft_chunk = app.transcript(&rec_id, Some(0), 0).await;
    assert!(!draft_chunk.lines.is_empty());
    assert!(draft_chunk.lines.iter().any(|(_, s)| s.line.incomplete));
    assert!(
        calls.lock().expect("lock").uploads.is_empty(),
        "unsettled trailing half-line must settle as live draft without automatic refine"
    );

    ws_task.abort();
    tokio::time::sleep(Duration::from_millis(30)).await;

    app.send(Command::Refine { id: rec_id.clone() });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(35);
    loop {
        if let Ok(reply) = app.core.query(Query::Recording { id: rec_id.clone() }).await
            && let QueryValue::Recording(Some(view)) = reply.value
            && matches!(view.refine, RefineStatus::Refined { take: 1 })
            && !view.row.draft
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "manual refine did not finish in 35s");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    assert_eq!(
        translate_batches.lock().expect("lock").as_slice(),
        &[20, 5, 5],
        "25 lines must split into 20+5 batches and retry only the uncheckpointed 5-line batch"
    );
    assert_eq!(calls.lock().expect("lock").jobs, 1, "audio must not be re-transcribed on retry");
    pol.verify().await;
    let again_logs = app.seen.of("job.again");
    let write_agains: Vec<_> =
        again_logs.iter().filter(|l| l.text("kind") == Some("write")).collect();
    assert_eq!(write_agains.len(), 1);
    assert_eq!(write_agains[0].u64("n"), Some(1));
    let wait_ms = write_agains[0].u64("wait_ms").expect("wait_ms");
    assert!((15_000..=16_000).contains(&wait_ms), "expected ~15s progress retry, got {wait_ms}");
}

#[tokio::test(flavor = "multi_thread")]
async fn sign_out_closes_paid_captions_once_and_preserves_the_original_recording() {
    let _store = STORE.lock().await;
    store(true);
    let calls = Arc::new(Mutex::new(PolCalls::default()));
    let pol = mock_pol_host(calls.clone()).await;
    let source = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let realtime = format!("ws://{}", source.local_addr().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::with(Config { realtime, ..config_on(dir.path(), &pol.uri()) });
    app.until(|s| s.left == Some(720_000)).await;
    app.send(Command::Setup {
        setup: Setup { spoken: vec!["en".into()], shown: vec!["en".into()], ..Setup::default() },
    });
    app.send(Command::Start);
    let id = app.session(|s| s.is_some()).await.unwrap().id;
    let wait = Duration::from_secs(10);
    let (stream, _) = tokio::time::timeout(wait, source.accept()).await.unwrap().unwrap();
    let mut ws = accept_async(stream).await.unwrap();
    assert!(matches!(ws.next().await, Some(Ok(Message::Text(_)))));
    assert!(matches!(
        tokio::time::timeout(wait, ws.next()).await.unwrap(),
        Some(Ok(Message::Binary(_)))
    ));
    app.send(Command::SignOut);
    app.until(|s| s.me.is_none() && s.left.is_none() && s.quota.is_none()).await;
    app.session(|s| s.is_some_and(|s| s.id == id && s.status.why() == "captions.off")).await;
    app.send(Command::Reconnect);
    app.notice("captions.off").await;
    app.send(Command::Pause);
    app.session(|s| s.is_some_and(|s| s.status == zutalk_core::app::proto::Status::Paused)).await;
    app.send(Command::Resume);
    app.session(|s| s.is_some_and(|s| s.id == id && s.status.why() == "captions.off")).await;
    tokio::time::timeout(wait, async {
        while calls.lock().unwrap().settled.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(350), source.accept()).await.is_err());
    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;
    let shelf = crate::hub::shelf(dir.path());
    tokio::time::timeout(wait, async {
        while shelf.about(&id).unwrap().is_none_or(|row| row.about.length_ms < 300) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(app.library().await.is_empty());
    let snapshot = calls.lock().unwrap();
    assert_eq!(snapshot.settled.len(), 1);
    assert!(snapshot.settled[0].1 > 0);
    assert!(snapshot.uploads.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn settlement_recovery_keeps_unrelated_receipts_and_replays_only_this_account() {
    use zutalk_core::id::keys;
    let _store = STORE.lock().await;
    store(true);
    let calls = Arc::new(Mutex::new(PolCalls::default()));
    let pol = mock_pol_host(calls.clone()).await;
    let entry = |id: &str, did: &str, used: i64| {
        json!({
            "did": did, "server": pol.uri(), "session_id": id, "used_seconds": used
        })
    };
    let other = entry("foreign", "did:zu:bbbbbbbbbbbbbbbbbbbbbbbb", 7);
    let journal = json!([entry("previous-a", ME, 9), other, entry("previous-b", ME, 11)]);
    keys::set("live.pending_settle", Some(&serde_json::to_vec(&journal).unwrap())).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::with(config_on(dir.path(), &pol.uri()));
    app.until(|s| s.left == Some(720_000)).await;
    let recovered = calls.lock().unwrap().settled.clone();
    assert_eq!(recovered, vec![("previous-a".to_owned(), 9), ("previous-b".to_owned(), 11)]);
    let kept = keys::get("live.pending_settle").unwrap().unwrap();
    let saved: Vec<serde_json::Value> = serde_json::from_slice(&kept).unwrap();
    assert!(saved.contains(&other));
    assert!(
        !saved.iter().any(|item| item["session_id"].as_str().unwrap().starts_with("previous-"))
    );
}

#[tokio::test]
async fn settlement_requires_a_receipt_and_preserves_the_sent_seconds_across_retries() {
    use zutalk_core::id::keys::{self, Chain, Me, Ours};
    let _store = STORE.lock().await;
    store(true);
    let server = MockServer::start().await;
    let ours = Ours::new(
        server.uri(),
        Me { did: ME.into(), key: Arc::new(SecretKey::from_seed(&[5; 32])) },
        zutalk_core::rt::http::client().unwrap(),
    );
    let chain = Chain::new(Some(ours));
    let entry = json!({"did": ME, "server": server.uri(), "session_id": "settle-retry", "used_seconds": 37});
    keys::set("live.pending_settle", Some(&serde_json::to_vec(&entry).unwrap())).unwrap();
    let attempts = Arc::new(Mutex::new(0));
    let seen = attempts.clone();
    Mock::given(method("POST"))
        .and(path("/.well-known/zu-svc/zutalk/settle"))
        .respond_with(move |req: &Request| {
            let Value::Map(args) = Value::decode(&req.body).unwrap() else {
                panic!("missing request")
            };
            assert_eq!(args.get("session"), Some(&Value::Str("settle-retry".into())));
            assert_eq!(args.get("usedSeconds"), Some(&Value::Int(37)));
            let mut n = seen.lock().unwrap();
            *n += 1;
            match *n {
                1 => ResponseTemplate::new(401),
                2 => drisl_reply(Value::Map(BTreeMap::new())),
                _ => drisl_reply(Value::Map(BTreeMap::from([
                    ("left".into(), Value::Int(998_150)),
                    ("alreadyClosed".into(), Value::Bool(true)),
                ]))),
            }
        })
        .mount(&server)
        .await;
    for attempt in 1..=2 {
        chain.flush_pending_settle().await;
        assert_eq!(*attempts.lock().unwrap(), attempt);
        assert!(keys::get("live.pending_settle").unwrap().is_some());
        assert_eq!(chain.left(), None);
    }
    chain.flush_pending_settle().await;
    assert_eq!(*attempts.lock().unwrap(), 3);
    assert_eq!(chain.left(), Some(998_150));
    assert!(keys::get("live.pending_settle").unwrap().is_none());
    chain.flush_pending_settle().await;
    assert_eq!(*attempts.lock().unwrap(), 3);
}

#[tokio::test]
async fn live_cost_uses_the_issued_connection_and_rounds_combined_lane_time_once() {
    use zutalk_core::id::keys::{Chain, Keys, Me, Ours, Service};
    let _store = STORE.lock().await;
    store(true);
    let calls = Arc::new(Mutex::new(PolCalls::default()));
    let pol = mock_pol_host(calls.clone()).await;
    let ours = Ours::new(
        pol.uri(),
        Me { did: ME.into(), key: Arc::new(SecretKey::from_seed(&[5; 32])) },
        zutalk_core::rt::http::client().unwrap(),
    );
    let chain = Chain::new(Some(ours));
    let other: Vec<_> = (0..12).map(|n| json!({
        "did": "did:zu:other", "server": pol.uri(), "session_id": format!("other-{n}"), "used_seconds": 10
    })).collect();
    zutalk_core::id::keys::set("live.pending_settle", Some(&serde_json::to_vec(&other).unwrap()))
        .unwrap();
    let run = chain.begin_live(3);
    let a = chain.lease(Service::Soniox).await.unwrap();
    let b = chain.lease(Service::Soniox).await.unwrap();
    let c = chain.lease(Service::Soniox).await.unwrap();
    a.meter.as_ref().unwrap().note_sent(500);
    b.meter.as_ref().unwrap().note_sent(500);
    chain.own(Service::Soniox, Some("sk-own-test")).unwrap();
    c.meter.as_ref().unwrap().note_sent(100);
    let own = chain.lease(Service::Soniox).await.unwrap();
    chain.own(Service::Soniox, None).unwrap();
    assert!(own.meter.is_none());
    assert_eq!(chain.live_sent_seconds(), 2);
    chain.checkpoint_live(run).unwrap();
    let saved = zutalk_core::id::keys::get("live.pending_settle").unwrap().unwrap();
    let pending: serde_json::Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(pending[other.len()]["used_seconds"], 2);
    assert!(chain.retire_live(run));
    chain.flush_pending_settle().await;
    chain.checkpoint_live(run).unwrap();
    let final_rows = zutalk_core::id::keys::get("live.pending_settle").unwrap().unwrap();
    assert_eq!(serde_json::from_slice::<Vec<serde_json::Value>>(&final_rows).unwrap(), other);
    assert_eq!(calls.lock().unwrap().settled, vec![("sess-pol-1".to_owned(), 2)]);
    if let Some(dir) = std::env::var_os("ZUTALK_ARCHIVE_FIXTURES") {
        let requests = pol.received_requests().await.unwrap();
        for call in ["live", "settle"] {
            let path = format!("/.well-known/zu-svc/zutalk/{call}");
            let matching: Vec<_> = requests.iter().filter(|r| r.url.path() == path).collect();
            assert_eq!(matching.len(), 1);
            std::fs::write(
                std::path::Path::new(&dir).join(format!("{call}.drisl")),
                &matching[0].body,
            )
            .unwrap();
        }
    }
}

#[tokio::test]
async fn a_lost_live_response_can_be_reconciled_without_a_second_reservation() {
    use zutalk_core::id::keys::{self, Chain, Keys, Me, Ours, Service};
    let _store = STORE.lock().await;
    store(true);
    let server = MockServer::start().await;
    let ours = Ours::new(
        server.uri(),
        Me { did: ME.into(), key: Arc::new(SecretKey::from_seed(&[5; 32])) },
        zutalk_core::rt::http::client().unwrap(),
    );
    let intent = Arc::new(Mutex::new(None));
    let sent = intent.clone();
    Mock::given(method("POST"))
        .and(path("/.well-known/zu-svc/zutalk/live"))
        .respond_with(move |req: &Request| {
            let Value::Map(args) = Value::decode(&req.body).unwrap() else {
                panic!("expected live args")
            };
            let Some(Value::Str(id)) = args.get("intent") else { panic!("expected intent") };
            assert_eq!(id.len(), 32);
            let saved = keys::get("live.pending_settle").unwrap().unwrap();
            let pending: serde_json::Value = serde_json::from_slice(&saved).unwrap();
            assert_eq!(pending[0]["session_id"], *id);
            *sent.lock().unwrap() = Some(id.clone());
            ResponseTemplate::new(502)
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/.well-known/zu-svc/zutalk/settle"))
        .respond_with(move |req: &Request| {
            let Value::Map(args) = Value::decode(&req.body).unwrap() else {
                panic!("expected settle args")
            };
            assert_eq!(
                args.get("session"),
                Some(&Value::Str(intent.lock().unwrap().clone().unwrap()))
            );
            assert_eq!(args.get("usedSeconds"), Some(&Value::Int(0)));
            drisl_reply(Value::Map(BTreeMap::from([
                ("left".into(), Value::Int(900_000)),
                ("alreadyClosed".into(), Value::Bool(false)),
            ])))
        })
        .expect(1)
        .mount(&server)
        .await;
    let chain = Chain::new(Some(ours.clone()));
    let mut fields = quota_fields(900_000);
    fields.insert("liveIntent".into(), Value::Bool(true));
    fields.insert("microsPerSecond".into(), Value::Int(125));
    let (left, q) = zutalk_core::id::quota::parse_zu_svc(&Value::Map(fields)).unwrap();
    chain.set_quota(left, q);
    let (_, next) =
        zutalk_core::id::quota::parse_zu_svc(&Value::Map(quota_fields(700_000))).unwrap();
    chain.set_quota(700_000, next);
    assert_eq!(chain.quota().unwrap().micros_per_second, Some(125));
    chain.warm_live(3).await.unwrap();
    assert!(server.received_requests().await.unwrap().is_empty());
    chain.begin_live(3);
    assert!(chain.lease(Service::Soniox).await.is_err());
    drop(chain);
    let restarted = Chain::new(Some(ours));
    restarted.flush_pending_settle().await;
    assert_eq!(restarted.left(), Some(900_000));
    assert!(keys::get("live.pending_settle").unwrap().is_none());
}
