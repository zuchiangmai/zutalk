//! Parallel engine verification (`PARALLEL.md`): multi-slot import/refine/filing concurrency,
//! decoupled background import vs live capture isolation, single-writer `desk` commits,
//! elastic `refine_bg` scaling, progressive Soniox polling, per-id cancellation, and water guards.

use crate::hub::{App, ME, NOWHERE, STORE, config, config_on, shelf, signed_in, store, wav};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use wiremock::matchers::{any, method, path, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};
use zu::{Cid, Codec, Held, PublicKey, Query, Record, SecretKey, Value};
use zutalk_core::ai::write::{POLL_INITIAL_MS, POLL_MAX_MS, POLL_MID_MS, poll_wait_ms, wav_header};
use zutalk_core::app::hub::Config;
use zutalk_core::app::proto::{
    Change, Command, From, IMPORT_BATCH_MAX_FILES, PROGRESS_MAX_ROWS, Query as ViewQuery,
    QueryValue, Quota, ServiceQuota, Setup, TitleBy,
};
use zutalk_core::app::work::{
    FILE_AT_ONCE_JOBS, IMPORT_AT_ONCE_JOBS, REFINE_CITY_DEFAULT_JOBS, REFINE_MAX_JOBS,
    REFINE_OWN_JOBS, refine_limit_for,
};
use zutalk_core::capture::clock::{BLOCK, Block, Wide};
use zutalk_core::capture::codec::{Format, named};
use zutalk_core::capture::tape::{self, Reel, Reels, Writer};
use zutalk_core::id::keys;
use zutalk_core::id::quota::{is_exhausted, parse_zu_svc};
use zutalk_core::out::city::Filing;
use zutalk_core::record::shelf::{About, FILING, RECORDING};
use zutalk_core::rt::supervise::AGAIN_MS;

const CITY: &str = "did:zu:4seascity4seascity4seas";
const ORGANIZER: &str = "did:zu:organizer";
const NOW: i64 = 1_800_000_000_000;
const NOW_RESET_MS: i64 = 1_764_000_000_000;

fn key(by: &str) -> SecretKey {
    SecretKey::from_seed(&[if by == ME { 5 } else { 7 }; 32])
}

#[derive(Clone, Default)]
struct MockCity(Arc<Mutex<CityHold>>);

#[derive(Default)]
struct CityHold {
    held: Held,
    files: BTreeMap<Cid, Vec<u8>>,
    gate: Option<Arc<(Mutex<bool>, Condvar)>>,
}

struct PostGate(Arc<(Mutex<bool>, Condvar)>);

impl Drop for PostGate {
    fn drop(&mut self) {
        let (lock, cv) = &*self.0;
        *lock.lock().expect("post gate lock") = true;
        cv.notify_all();
    }
}

impl CityHold {
    fn current(&self, query: &Query) -> Held {
        let paths = zu::record::paths(&self.held.records).into_values();
        let current = paths.filter_map(|records| records.first().copied().cloned());
        let records: Vec<Record> =
            current.filter(|r| r.body.is_some() && query.matches(r)).collect();
        let body = |r: &Record| Some((r.body?, self.held.bodies.get(&r.body?)?.clone()));
        Held { bodies: records.iter().filter_map(body).collect(), records }
    }
}

impl Respond for MockCity {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        if request.method.as_str() == "POST"
            && let Some(gate) = self.0.lock().expect("city lock").gate.take()
        {
            let (lock, cv) = &*gate;
            let mut open = lock.lock().expect("gate lock");
            while !*open {
                open = cv.wait(open).expect("gate wait");
            }
        }
        let mut hold = self.0.lock().expect("city lock");
        let (method_str, req_path) = (request.method.as_str(), request.url.path());
        let param = |name: &str| {
            request.url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned())
        };
        match (method_str, req_path) {
            ("GET", "/.well-known/zu-did") => ResponseTemplate::new(200).set_body_string(CITY),
            ("GET", "/.well-known/zu-recs") => {
                let (by, to, ty, key) = (param("by"), param("to"), param("type"), param("key"));
                let held = hold.current(&Query { by, to, ty, key, ..Query::default() });
                ResponseTemplate::new(200).set_body_bytes(zu::query::answer(&held, None))
            }
            ("POST", "/.well-known/zu-recs") => {
                let Ok((given, _)) = Query::default().read(&request.body) else {
                    return ResponseTemplate::new(400);
                };
                let mut stat = BTreeMap::new();
                for record in given.records {
                    let signer = key(&record.path.by).public();
                    let signed = record.verify(
                        |by, pubkey: &PublicKey, _| by == ME && *pubkey == signer,
                        |_| None,
                    );
                    let word = if signed.is_ok() && record.to.as_deref() == Some(CITY) {
                        "ok"
                    } else {
                        "bad"
                    };
                    stat.insert(record.cid().to_string(), Value::Str(word.into()));
                    if let (true, Some(body)) =
                        (word == "ok", record.body.and_then(|cid| given.bodies.get(&cid)))
                    {
                        hold.held.bodies.insert(record.body.unwrap(), body.clone());
                        hold.held.records.push(record);
                    }
                }
                let answer = Value::Map([("stat".to_owned(), Value::Map(stat))].into());
                ResponseTemplate::new(200).set_body_bytes(answer.encode())
            }
            ("PUT", _) => {
                let Some(Ok(cid)) =
                    req_path.strip_prefix("/.well-known/zu-blob/").map(str::parse::<Cid>)
                else {
                    return ResponseTemplate::new(404);
                };
                let named = hold
                    .current(&Query::default())
                    .bodies
                    .values()
                    .flat_map(zu::blob::refs)
                    .find(|b| b.cid == cid);
                if named.is_none() {
                    return ResponseTemplate::new(403);
                }
                if zu::blob::check(&cid, &request.body).is_err() {
                    return ResponseTemplate::new(400);
                }
                hold.files.insert(cid, request.body.clone());
                ResponseTemplate::new(200)
            }
            _ => ResponseTemplate::new(404),
        }
    }
}

impl MockCity {
    async fn open() -> (Self, MockServer) {
        let city = Self::default();
        let server = MockServer::start().await;
        Mock::given(any()).respond_with(city.clone()).mount(&server).await;
        (city, server)
    }

    fn hold_next_post(&self) -> PostGate {
        let pair = Arc::new((Mutex::new(false), Condvar::new()));
        self.0.lock().expect("city lock").gate = Some(pair.clone());
        PostGate(pair)
    }

    fn event(&self, name: &str, body: serde_json::Value) -> String {
        let body = Value::from_json(&body.to_string()).expect("event json");
        let (cid, ev_path) = (
            Cid::of(Codec::Drisl, &body.encode()),
            zu::Path::new(ORGANIZER, "ev/event", name).expect("event path"),
        );
        let record = Record::sign(&key(ORGANIZER), ev_path.clone(), Some(cid), [], NOW, Some(CITY))
            .expect("sign event");
        let mut hold = self.0.lock().expect("city lock");
        hold.held.records.push(record);
        hold.held.bodies.insert(cid, body);
        ev_path.to_string()
    }
}

fn seed_finished_recording(data: &Path, id: &str, title: &str, ms: u32) {
    let person = shelf(data);
    let about = About {
        started: NOW,
        length_ms: ms,
        title: title.into(),
        spoken: vec!["en".into()],
        shown: vec!["en".into()],
        take: 1,
        ..About::default()
    };
    person.put(id, RECORDING, &[(id.to_owned(), Some(about))], NOW).expect("seed about");
    let line = zutalk_core::live::lines::Line {
        t0: 0,
        t1: ms.min(900),
        speaker: "1".into(),
        language: "en".into(),
        text: format!("Transcript of {title}."),
        translations: BTreeMap::new(),
        incomplete: false,
    };
    let said = zutalk_core::record::shelf::Said { line, via: BTreeMap::new() };
    person
        .put(id, zutalk_core::record::shelf::LINE, &[(format!("{id}.1.00000"), Some(said))], NOW)
        .expect("seed line");
    let mut tape =
        tape::Writer::create(&data.join("tape").join(id), &keys::derive("tape", id).expect("key"))
            .expect("tape writer");
    for t in 0..ms / 100 {
        tape.append(&Block { wide: None, t_ms: t * 100, pcm: vec![t as i16; BLOCK] })
            .expect("block");
    }
}

fn seed_wide_recording(data: &Path, id: &str, title: &str, ms: u32, format: &'static Format) {
    let person = shelf(data);
    let about = About {
        started: NOW,
        length_ms: ms,
        title: title.into(),
        spoken: vec!["en".into()],
        shown: vec!["en".into()],
        take: 1,
        ..About::default()
    };
    person.put(id, RECORDING, &[(id.to_owned(), Some(about))], NOW).expect("seed about");
    let line = zutalk_core::live::lines::Line {
        t0: 0,
        t1: ms.min(900),
        speaker: "1".into(),
        language: "en".into(),
        text: format!("Transcript of {title}."),
        translations: BTreeMap::new(),
        incomplete: false,
    };
    let said = zutalk_core::record::shelf::Said { line, via: BTreeMap::new() };
    person
        .put(id, zutalk_core::record::shelf::LINE, &[(format!("{id}.1.00000"), Some(said))], NOW)
        .expect("seed line");
    let key = keys::derive("tape", id).expect("key");
    let mut reel = (tape::reels())(&data.join("tape").join(id), &key, format).expect("wide reel");
    let frames = (format.rate_hz / 10) as usize;
    let sources = format.channels;
    for t in 0..ms / 100 {
        let samples: Vec<f32> = (0..frames)
            .flat_map(|i| {
                let k = (t as usize * frames + i) as f32;
                let left = 0.3 * (k * 0.013).sin();
                let right = 0.2 * (k * 0.007).cos();
                [left, right].into_iter().take(usize::from(sources))
            })
            .map(|s| (s * 8_388_608.0).round() / 8_388_608.0)
            .collect();
        let wide = Wide { rate_hz: format.rate_hz, sources, samples };
        reel.append(&Block { t_ms: t * 100, pcm: vec![0; BLOCK], wide: Some(Arc::new(wide)) })
            .expect("wide block");
    }
    reel.sync().expect("sync wide reel");
}

fn verify_zu_auth(req: &Request, expected_origin: &str) {
    let auth = req.headers.get("authorization").and_then(|v| v.to_str().ok()).expect("ZuAuth");
    let pubkey = SecretKey::from_seed(&[5; 32]).public();
    let now_ms = zutalk_core::capture::clock::wall_ms() as i64;
    let verified = zu::auth::verify(
        auth,
        expected_origin,
        now_ms,
        |did, k| did == ME && *k == pubkey,
        |_, _| true,
    )
    .expect("valid ZuAuth");
    assert_eq!(verified, ME);
}

fn drisl_reply(val: Value) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "application/vnd.ipld.drisl")
        .set_body_bytes(val.encode())
}

fn pol_quota_map(left: i64, max_async_per_user: i64) -> BTreeMap<String, Value> {
    BTreeMap::from([
        ("left".into(), Value::Int(left)),
        ("sonioxUsed".into(), Value::Int(0)),
        ("sonioxLimit".into(), Value::Int(40)),
        ("aiUsed".into(), Value::Int(0)),
        ("aiLimit".into(), Value::Int(120)),
        ("resetsAt".into(), Value::Int(NOW_RESET_MS)),
        ("sttReady".into(), Value::Bool(true)),
        ("aiReady".into(), Value::Bool(true)),
        ("maxAsyncPerUser".into(), Value::Int(max_async_per_user)),
    ])
}

async fn mount_pol_translate(server: &MockServer, origin: &str) {
    let origin = origin.to_owned();
    Mock::given(method("POST"))
        .and(path("/.well-known/zu-svc/zutalk/translate"))
        .respond_with(move |req: &Request| {
            verify_zu_auth(req, &origin);
            let Value::Map(args) = Value::decode(&req.body).expect("DRISL translate args") else {
                panic!("expected map");
            };
            let Some(Value::List(lines)) = args.get("lines") else {
                panic!("missing lines");
            };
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
                                Value::Str("并发转写完成。".into()),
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
        .mount(server)
        .await;
}

async fn mount_pol_host(
    max_async_per_user: i64,
    upload_delay_ms: u64,
) -> (MockServer, Arc<AtomicUsize>) {
    let server = MockServer::start().await;
    let origin = server.uri();
    let active_uploads = Arc::new(AtomicUsize::new(0));
    let peak_uploads = Arc::new(AtomicUsize::new(0));
    let job_seq = Arc::new(AtomicUsize::new(0));

    {
        let origin = origin.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/quota"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                drisl_reply(Value::Map(pol_quota_map(720_000, max_async_per_user)))
            })
            .mount(&server)
            .await;
    }

    {
        let origin = origin.clone();
        let active = active_uploads.clone();
        let peak = peak_uploads.clone();
        let job_seq = job_seq.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/upload"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(cur, Ordering::SeqCst);
                let n = job_seq.fetch_add(1, Ordering::SeqCst) + 1;
                let mut reply = drisl_reply(Value::Map(BTreeMap::from([(
                    "job".into(),
                    Value::Str(format!("job-pol-{n}")),
                )])));
                if upload_delay_ms > 0 {
                    reply = reply.set_delay(Duration::from_millis(upload_delay_ms));
                }
                reply
            })
            .mount(&server)
            .await;
    }

    {
        let origin = origin.clone();
        let active = active_uploads.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/job"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                active.fetch_sub(1, Ordering::SeqCst);
                let tokens = vec![Value::Map(BTreeMap::from([
                    ("text".into(), Value::Str("Parallel grant.".into())),
                    ("startMs".into(), Value::Int(0)),
                    ("endMs".into(), Value::Int(400)),
                    ("speaker".into(), Value::Str("1".into())),
                    ("language".into(), Value::Str("en".into())),
                ]))];
                drisl_reply(Value::Map(BTreeMap::from([
                    ("done".into(), Value::Bool(true)),
                    ("model".into(), Value::Str("stt-async-v6".into())),
                    ("tokens".into(), Value::List(tokens)),
                ])))
            })
            .mount(&server)
            .await;
    }

    mount_pol_translate(&server, &origin).await;
    (server, peak_uploads)
}

#[test]
fn unit_contracts_for_quota_polling_serde_and_refine_limit() {
    assert_eq!(IMPORT_AT_ONCE_JOBS, 2);
    assert_eq!(FILE_AT_ONCE_JOBS, 4);
    assert_eq!(REFINE_OWN_JOBS, 8);
    assert_eq!(REFINE_CITY_DEFAULT_JOBS, 5);
    assert_eq!(REFINE_MAX_JOBS, 16);
    assert_eq!(PROGRESS_MAX_ROWS, 16);
    assert_eq!(IMPORT_BATCH_MAX_FILES, 64);

    assert_eq!(poll_wait_ms(0, 10_000), POLL_INITIAL_MS);
    assert_eq!(poll_wait_ms(1, 10_000), POLL_INITIAL_MS);
    assert_eq!(poll_wait_ms(2, 10_000), POLL_MID_MS);
    assert_eq!(poll_wait_ms(5, 10_000), POLL_MID_MS);
    assert_eq!(poll_wait_ms(6, 10_000), POLL_MAX_MS);
    assert_eq!(poll_wait_ms(10, 400), 400);

    let zero_limit_quota = Quota {
        resets_at: 2_000,
        services: vec![ServiceQuota { service: "soniox".into(), used: 0, limit: 0, remaining: 0 }],
        max_async_per_user: None,
        micros_per_second: None,
        ..Quota::default()
    };
    assert!(!is_exhausted(&zero_limit_quota, zutalk_core::id::keys::Service::Soniox, 1_000));

    let mut fields = pol_quota_map(42_000, 3);
    fields.insert("microsPerSecond".into(), Value::Int(125));
    fields.insert("grantLeft".into(), Value::Int(10000));
    fields.insert("monthlyLeft".into(), Value::Int(32000));
    fields.insert("heldMicros".into(), Value::Int(9000));
    fields.insert("grantExpiresAt".into(), Value::Int(60000));
    let val = Value::Map(fields);
    let (left, parsed) = parse_zu_svc(&val).expect("parse zu-svc quota");
    assert_eq!(left, 42_000);
    assert_eq!(parsed.max_async_per_user, Some(3));
    assert_eq!(parsed.micros_per_second, Some(125));
    assert_eq!(
        (parsed.monthly_left, parsed.grant_left, parsed.held_micros, parsed.grant_expires_at),
        (Some(32000), Some(10000), Some(9000), Some(60000))
    );

    assert_eq!(refine_limit_for(From::Own, Some(&parsed)), REFINE_OWN_JOBS);
    assert_eq!(refine_limit_for(From::Granted, None), REFINE_CITY_DEFAULT_JOBS);
    assert_eq!(
        refine_limit_for(
            From::Granted,
            Some(&Quota { max_async_per_user: Some(0), ..parsed.clone() })
        ),
        1
    );
    assert_eq!(refine_limit_for(From::Granted, Some(&parsed)), 3);
    assert_eq!(
        refine_limit_for(From::Granted, Some(&Quota { max_async_per_user: Some(99), ..parsed })),
        REFINE_MAX_JOBS
    );

    let legacy: Command =
        serde_json::from_str(r#"{"do":"Import","path":"/tmp/one.wav"}"#).expect("legacy path");
    assert_eq!(legacy, Command::Import { paths: vec!["/tmp/one.wav".into()] });
    let batch: Command =
        serde_json::from_str(r#"{"do":"Import","paths":["/tmp/a.wav","/tmp/b.wav"]}"#)
            .expect("batch paths");
    assert_eq!(batch, Command::Import { paths: vec!["/tmp/a.wav".into(), "/tmp/b.wav".into()] });
}

async fn wait_sealed(app: &App, task: &str, expected: usize) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while app
            .seen
            .of("task.end")
            .iter()
            .filter(|e| e.text("task") == Some(task) && e.text("code") == Some("done"))
            .count()
            < expected
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("sealing finished");
}

async fn refine_imports(app: &App, count: usize) {
    wait_sealed(app, "job.import", count).await;
    let rows = app
        .wait_library(|rows| {
            rows.iter().filter(|r| r.title_by == TitleBy::File && r.length_ms > 0).count() == count
        })
        .await;
    for row in rows.into_iter().filter(|r| r.title_by == TitleBy::File) {
        assert!(row.draft && row.audio);
        assert!(matches!(
            app.recording(&row.id).await.expect("imported").refine,
            zutalk_core::app::proto::RefineStatus::Draft { why: None }
        ));
        app.send(Command::Refine { id: row.id });
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_recording_three_parallel_imports_and_two_filings_run_concurrently() {
    let _store = STORE.lock().await;
    signed_in();
    keys::set("openrouter", Some(b"sk-or-test")).expect("openrouter key");

    let (city, city_server) = MockCity::open().await;
    let event = city.event("opening", json!({ "title": "Opening Plenary", "start": NOW }));

    let stt = MockServer::start().await;
    let file_seq = Arc::new(AtomicUsize::new(0));
    {
        let file_seq = file_seq.clone();
        Mock::given(method("POST"))
            .and(path("/v1/files"))
            .respond_with(move |_req: &Request| {
                let n = file_seq.fetch_add(1, Ordering::SeqCst) + 1;
                ResponseTemplate::new(201).set_body_json(json!({ "id": format!("file-{n}") }))
            })
            .mount(&stt)
            .await;
    }
    let tr_seq = Arc::new(AtomicUsize::new(0));
    {
        let tr_seq = tr_seq.clone();
        Mock::given(method("POST"))
            .and(path("/v1/transcriptions"))
            .respond_with(move |_req: &Request| {
                let n = tr_seq.fetch_add(1, Ordering::SeqCst) + 1;
                ResponseTemplate::new(201).set_body_json(json!({ "id": format!("tr-{n}") }))
            })
            .mount(&stt)
            .await;
    }
    Mock::given(method("GET"))
        .and(path_regex("^/v1/transcriptions/[^/]+$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "status": "completed" })))
        .mount(&stt)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/v1/transcriptions/[^/]+/transcript$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tokens": [
                { "text": "Zuzalu", "start_ms": 0, "end_ms": 200, "speaker": "1", "language": "en" },
                { "text": " rocks.", "start_ms": 210, "end_ms": 500, "speaker": "1", "language": "en" }
            ]
        })))
        .mount(&stt)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex("^/v1/(files|transcriptions)/"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&stt)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/v1/(files|transcriptions)$"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({ "files": [], "transcriptions": [], "next_page_cursor": null }),
            ),
        )
        .mount(&stt)
        .await;

    let openrouter = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "message": {
                    "content": serde_json::to_string(&json!({
                        "lines": [{ "id": 0, "unclear": false, "facts": [], "to": { "zh": "Zuzalu 太棒了。" } }]
                    })).expect("json")
                }
            }]
        })))
        .mount(&openrouter)
        .await;

    let dir = tempfile::tempdir().expect("dir");
    let data = dir.path();
    let f_seed_a = format!("{NOW:011x}00000a01");
    let f_seed_b = format!("{NOW:011x}00000b02");
    seed_finished_recording(data, &f_seed_a, "Seeded A", 1_000);
    seed_finished_recording(data, &f_seed_b, "Seeded B", 1_000);

    let mut cfg = config(data);
    cfg.soniox = format!("{}/v1", stt.uri());
    cfg.openrouter = format!("{}/api/v1", openrouter.uri());

    let mut app = App::with(cfg);
    app.until(|s| s.me.as_deref() == Some(ME)).await;

    let setup = Setup {
        spoken: vec!["en".into()],
        shown: vec!["en".into(), "zh".into()],
        ..Setup::default()
    };
    app.send(Command::Setup { setup });
    app.send(Command::City { address: city_server.uri() });
    app.wait_calendar(|c| c.is_some()).await;

    let w1 = data.join("Alpha.wav");
    let w2 = data.join("Beta.wav");
    let w3 = data.join("Gamma.wav");
    wav(&w1, 1_200);
    wav(&w2, 1_200);
    wav(&w3, 1_200);

    app.send(Command::Start);
    let live_session = app.session(|s| s.is_some()).await.expect("live session");

    app.send(Command::Import {
        paths: vec![
            w1.to_string_lossy().into(),
            w2.to_string_lossy().into(),
            w3.to_string_lossy().into(),
        ],
    });
    app.send(Command::File { id: f_seed_a.clone(), event: event.clone(), audio: true });
    app.send(Command::File { id: f_seed_b.clone(), event, audio: true });
    refine_imports(&app, 3).await;

    let rows = app
        .wait_library(|rows| {
            ["Alpha", "Beta", "Gamma"]
                .iter()
                .all(|name| rows.iter().any(|r| r.title == *name && !r.draft && r.length_ms > 0))
                && [f_seed_a.as_str(), f_seed_b.as_str()]
                    .iter()
                    .all(|fid| rows.iter().any(|r| r.id == *fid && r.filed))
        })
        .await;

    for title in ["Alpha", "Beta", "Gamma"] {
        let row = rows.iter().find(|r| r.title == title).expect("imported row");
        let chunk = app.transcript(&row.id, Some(1), 0).await;
        assert!(!chunk.lines.is_empty(), "missing transcript for {title}");
        assert_eq!(
            chunk.lines[0].1.line.translations.get("zh").map(String::as_str),
            Some("Zuzalu 太棒了。")
        );
    }

    let current_session = app.outlet.session.now().1;
    assert_eq!(current_session.as_ref().as_ref().map(|s| &s.id), Some(&live_session.id));
    assert!(
        app.seen
            .of("judge.verdict")
            .iter()
            .all(|l| !matches!(l.text("to"), Some("Stalled" | "Dead"))),
        "unexpected water stall while parallel jobs ran"
    );

    let disk_filings = shelf(data).kept::<Filing>(FILING).expect("filings pack");
    assert_eq!(
        disk_filings
            .iter()
            .filter(|(id, f)| (id == &f_seed_a || id == &f_seed_b) && f.state == "city.filed")
            .count(),
        2,
        "both concurrent filings must survive single-writer desk commit: {disk_filings:?}"
    );
    let reply =
        app.query(ViewQuery::Outbound { limit: 0, offset: 0 }).await.expect("outbound query");
    let QueryValue::Outbound(outbound) = reply.value else { panic!("expected outbound") };
    let outbound = outbound.rows;
    assert!(outbound.iter().any(|o| o.id == f_seed_a && o.filing.state == "city.filed"));
    assert!(outbound.iter().any(|o| o.id == f_seed_b && o.filing.state == "city.filed"));

    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;
    wait_sealed(&app, "recording", 1).await;
    let live = app
        .wait_recording(&live_session.id, |r| {
            r.is_some_and(|r| r.row.draft && r.row.audio && r.row.length_ms > 0)
        })
        .await
        .expect("sealed recording");
    assert!(live.row.draft && live.row.audio && live.row.length_ms > 0);
    assert_eq!(tr_seq.load(Ordering::SeqCst), 3);
    app.send(Command::Refine { id: live_session.id.clone() });
    app.wait_library(|rows| rows.iter().any(|r| r.id == live_session.id && !r.draft)).await;
    assert_eq!(tr_seq.load(Ordering::SeqCst), 4);
    assert_eq!(app.seen.refused(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn corrupt_file_isolation_and_cancel_mid_flight_clean_up_without_collateral_damage() {
    let _store = STORE.lock().await;
    store(true);

    let dir = tempfile::tempdir().expect("dir");
    let data = dir.path();

    let mut app = App::start(data);
    app.until(|s| s.me.as_deref() == Some(ME)).await;

    let good1 = data.join("GoodOne.wav");
    let corrupt = data.join("BrokenFile.wav");
    let good2 = data.join("GoodTwo.wav");
    wav(&good1, 1_000);
    fs::write(&corrupt, b"not-valid-audio-header").expect("corrupt file");
    wav(&good2, 1_000);

    app.send(Command::Start);
    let live = app.session(|s| s.is_some()).await.expect("live session");

    app.send(Command::Import {
        paths: vec![
            good1.to_string_lossy().into(),
            corrupt.to_string_lossy().into(),
            good2.to_string_lossy().into(),
        ],
    });
    app.notice("audio.file.format").await;
    let rows = app
        .wait_library(|rows| {
            ["GoodOne", "GoodTwo"]
                .iter()
                .all(|t| rows.iter().any(|r| r.title == *t && r.length_ms > 0))
        })
        .await;
    assert!(rows.iter().all(|r| r.title != "BrokenFile"), "corrupt file placeholder must vanish");
    assert_eq!(app.outlet.session.now().1.as_ref().as_ref().map(|s| &s.id), Some(&live.id));

    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;
    assert_eq!(app.seen.refused(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remove_cancels_in_flight_import_refine_and_filing() {
    let _store = STORE.lock().await;
    signed_in();

    let decode_gate = Arc::new((Mutex::new((true, 0usize)), Condvar::new()));
    let gate_cb = decode_gate.clone();

    struct GatedCancelReel {
        writer: Writer,
        gate: Arc<(Mutex<(bool, usize)>, Condvar)>,
    }

    impl Reel for GatedCancelReel {
        fn append(&mut self, block: &Block) -> std::io::Result<()> {
            {
                let (lock, cv) = &*self.gate;
                let mut g = lock.lock().expect("lock");
                if g.0 {
                    g.1 += 1;
                    let (mut g, _) =
                        cv.wait_timeout_while(g, Duration::from_secs(5), |s| s.0).expect("wait");
                    g.1 = g.1.saturating_sub(1);
                }
            }
            self.writer.append(block)
        }

        fn sync(&mut self) -> std::io::Result<()> {
            self.writer.sync()
        }
    }

    let reels: Reels = Arc::new(move |dir, key, _format| {
        let writer = Writer::create(dir, key)?;
        Ok(Box::new(GatedCancelReel { writer, gate: gate_cb.clone() }) as Box<dyn Reel>)
    });

    let (city, city_server) = MockCity::open().await;
    let event = city.event("talk", json!({ "title": "Cancel Test", "start": NOW }));

    let stt = MockServer::start().await;
    let stt_gate = Arc::new((Mutex::new(false), Condvar::new()));
    let stt_gate_req = stt_gate.clone();
    Mock::given(method("POST"))
        .and(path("/v1/files"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": "file-1" })))
        .mount(&stt)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/transcriptions"))
        .respond_with(move |_req: &Request| {
            let (lock, cv) = &*stt_gate_req;
            let open = lock.lock().expect("lock");
            let _ = cv.wait_timeout_while(open, Duration::from_secs(5), |ready| !*ready);
            ResponseTemplate::new(201).set_body_json(json!({ "id": "tr-1" }))
        })
        .mount(&stt)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex("^/v1/(files|transcriptions)/"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&stt)
        .await;

    let dir = tempfile::tempdir().expect("dir");
    let data = dir.path();
    let refine_id = format!("{NOW:011x}00000c03");
    let file_id = format!("{NOW:011x}00000d04");
    seed_finished_recording(data, &refine_id, "Cancel Refine", 1_000);
    seed_finished_recording(data, &file_id, "Cancel File", 1_000);

    let mut cfg = Config { reels, soniox: format!("{}/v1", stt.uri()), ..config(data) };
    cfg.openrouter = NOWHERE.into();
    let mut app = App::with(cfg);
    app.until(|s| s.me.as_deref() == Some(ME)).await;

    let imp_file = data.join("CancelImport.wav");
    wav(&imp_file, 1_500);
    app.send(Command::Import { paths: vec![imp_file.to_string_lossy().into()] });
    let prog = app.wait_progress(|p| !p.imports.is_empty()).await;
    let import_id = prog.imports[0].id.clone();

    app.send(Command::Remove { id: import_id.clone() });
    {
        let (lock, cv) = &*decode_gate;
        lock.lock().expect("lock").0 = false;
        cv.notify_all();
    }
    app.wait_progress(|p| p.imports.iter().all(|w| w.id != import_id)).await;
    app.wait_library(|rows| rows.iter().all(|r| r.id != import_id)).await;

    app.send(Command::Refine { id: refine_id.clone() });
    app.wait_progress(|p| p.refines.iter().any(|w| w.id == refine_id)).await;
    app.send(Command::Remove { id: refine_id.clone() });
    app.wait_progress(|p| p.refines.iter().all(|w| w.id != refine_id)).await;
    app.wait_library(|rows| rows.iter().all(|r| r.id != refine_id)).await;
    {
        let (lock, cv) = &*stt_gate;
        *lock.lock().expect("lock") = true;
        cv.notify_all();
    }

    app.send(Command::City { address: city_server.uri() });
    app.wait_calendar(|c| c.is_some()).await;
    let post_gate = city.hold_next_post();
    app.send(Command::File { id: file_id.clone(), event, audio: true });
    app.wait_progress(|p| p.files.iter().any(|w| w.id == file_id)).await;
    app.send(Command::Remove { id: file_id.clone() });
    drop(post_gate);
    app.wait_progress(|p| p.files.iter().all(|w| w.id != file_id)).await;
    app.wait_library(|rows| rows.iter().all(|r| r.id != file_id)).await;

    let remaining_filings = shelf(data).kept::<Filing>(FILING).expect("filings pack");
    assert!(
        remaining_filings.iter().all(|(id, _)| id != &file_id),
        "cancelled filing must be tombstoned on disk: {remaining_filings:?}"
    );
    assert!(
        app.outlet.said.now().1.codes.is_empty(),
        "unexpected error notice: {:?}",
        app.outlet.said.now().1.codes
    );
    assert_eq!(app.seen.refused(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removing_a_recording_during_city_upload_clears_its_retry_nonce() {
    let _store = STORE.lock().await;
    store(true);
    let (server, uploads) = mount_pol_host(1, 15_000).await;
    let dir = tempfile::tempdir().unwrap();
    let id = format!("{NOW:011x}0000ab01");
    seed_finished_recording(dir.path(), &id, "Remove during upload", 1_000);
    let tape = dir.path().join("tape").join(&id);
    let mut app = App::with(config_on(dir.path(), &server.uri()));
    app.until(|s| s.quota.as_ref().and_then(|q| q.max_async_per_user) == Some(1)).await;
    app.send(Command::Refine { id: id.clone() });
    tokio::time::timeout(Duration::from_secs(5), async {
        while uploads.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let pending = zutalk_core::ai::write::Journal::load(&tape).unwrap();
    assert!(pending.segments[0].city_nonce.is_some());
    assert!(pending.segments[0].city_job.is_none());
    app.send(Command::Remove { id: id.clone() });
    app.wait_library(|rows| rows.iter().all(|r| r.id != id)).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while tape.join(zutalk_core::ai::write::Journal::FILE).exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let received = server.received_requests().await.unwrap();
    assert_eq!(received.iter().filter(|r| r.url.path().ends_with("/upload")).count(), 1);
    assert!(!received.iter().any(|r| r.url.path().ends_with("/job")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn granted_quota_scales_refine_concurrency_and_releases_slot_on_retry() {
    let _store = STORE.lock().await;
    store(true);

    let (pol_1, peak_1) = mount_pol_host(1, 200).await;
    let dir_1 = tempfile::tempdir().expect("dir1");
    let mut app_1 = App::with(config_on(dir_1.path(), &pol_1.uri()));
    app_1.until(|s| s.quota.as_ref().and_then(|q| q.max_async_per_user) == Some(1)).await;
    let w1a = dir_1.path().join("GrantOneA.wav");
    let w1b = dir_1.path().join("GrantOneB.wav");
    wav(&w1a, 1_000);
    wav(&w1b, 1_000);
    app_1.send(Command::Import {
        paths: vec![w1a.to_string_lossy().into(), w1b.to_string_lossy().into()],
    });
    refine_imports(&app_1, 2).await;
    app_1.wait_library(|rows| rows.iter().filter(|r| !r.draft).count() == 2).await;
    assert_eq!(peak_1.load(Ordering::SeqCst), 1, "maxAsyncPerUser=1 must serialize uploads");
    drop(app_1);

    let (pol_3, peak_3) = mount_pol_host(3, 250).await;
    let dir_3 = tempfile::tempdir().expect("dir3");
    let mut app_3 = App::with(config_on(dir_3.path(), &pol_3.uri()));
    app_3.until(|s| s.quota.as_ref().and_then(|q| q.max_async_per_user) == Some(3)).await;
    let w3a = dir_3.path().join("GrantThreeA.wav");
    let w3b = dir_3.path().join("GrantThreeB.wav");
    let w3c = dir_3.path().join("GrantThreeC.wav");
    wav(&w3a, 1_000);
    wav(&w3b, 1_000);
    wav(&w3c, 1_000);
    app_3.send(Command::Import {
        paths: vec![
            w3a.to_string_lossy().into(),
            w3b.to_string_lossy().into(),
            w3c.to_string_lossy().into(),
        ],
    });
    refine_imports(&app_3, 3).await;
    app_3.wait_library(|rows| rows.iter().filter(|r| !r.draft).count() == 3).await;
    let observed = peak_3.load(Ordering::SeqCst);
    assert!(
        (2..=3).contains(&observed),
        "expected concurrent uploads within 2..=3, got {observed}"
    );
    drop(app_3);

    store(true);
    let pol_retry = MockServer::start().await;
    let origin_retry = pol_retry.uri();
    let upload_calls = Arc::new(AtomicUsize::new(0));
    {
        let origin = origin_retry.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/quota"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                drisl_reply(Value::Map(pol_quota_map(720_000, 1)))
            })
            .mount(&pol_retry)
            .await;
    }
    {
        let origin = origin_retry.clone();
        let calls = upload_calls.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/upload"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    ResponseTemplate::new(503)
                } else {
                    drisl_reply(Value::Map(BTreeMap::from([(
                        "job".into(),
                        Value::Str("job-pol-ok".into()),
                    )])))
                }
            })
            .mount(&pol_retry)
            .await;
    }
    {
        let origin = origin_retry.clone();
        Mock::given(method("POST"))
            .and(path("/.well-known/zu-svc/zutalk/job"))
            .respond_with(move |req: &Request| {
                verify_zu_auth(req, &origin);
                let tokens = vec![Value::Map(BTreeMap::from([
                    ("text".into(), Value::Str("Second ok.".into())),
                    ("startMs".into(), Value::Int(0)),
                    ("endMs".into(), Value::Int(300)),
                    ("speaker".into(), Value::Str("1".into())),
                    ("language".into(), Value::Str("en".into())),
                ]))];
                drisl_reply(Value::Map(BTreeMap::from([
                    ("done".into(), Value::Bool(true)),
                    ("model".into(), Value::Str("stt-async-v6".into())),
                    ("tokens".into(), Value::List(tokens)),
                ])))
            })
            .mount(&pol_retry)
            .await;
    }
    mount_pol_translate(&pol_retry, &origin_retry).await;

    let dir_retry = tempfile::tempdir().expect("dir retry");
    let mut app_retry = App::with(config_on(dir_retry.path(), &pol_retry.uri()));
    app_retry.until(|s| s.quota.as_ref().and_then(|q| q.max_async_per_user) == Some(1)).await;
    let r1 = dir_retry.path().join("RetryOne.wav");
    let r2 = dir_retry.path().join("RetryTwo.wav");
    wav(&r1, 1_000);
    wav(&r2, 1_000);
    let started = tokio::time::Instant::now();
    app_retry.send(Command::Import {
        paths: vec![r1.to_string_lossy().into(), r2.to_string_lossy().into()],
    });
    refine_imports(&app_retry, 2).await;
    app_retry.wait_library(|rows| rows.iter().any(|r| !r.draft)).await;
    assert!(
        started.elapsed() < Duration::from_millis(AGAIN_MS / 2),
        "second job waited through AGAIN_MS retry backoff even though first job should drop its only permit"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn single_writer_commit_take_preserves_concurrent_about_edits() {
    let _store = STORE.lock().await;
    signed_in();

    let stt = MockServer::start().await;
    let poll_gate = Arc::new((Mutex::new(false), Condvar::new()));
    let poll_entered = Arc::new(AtomicBool::new(false));
    Mock::given(method("POST"))
        .and(path("/v1/files"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": "file-1" })))
        .mount(&stt)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/transcriptions"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": "tr-1" })))
        .mount(&stt)
        .await;
    {
        let gate = poll_gate.clone();
        let entered = poll_entered.clone();
        Mock::given(method("GET"))
            .and(path("/v1/transcriptions/tr-1"))
            .respond_with(move |_req: &Request| {
                entered.store(true, Ordering::Release);
                let (lock, cv) = &*gate;
                let open = lock.lock().expect("lock");
                let _ = cv.wait_timeout_while(open, Duration::from_secs(10), |ready| !*ready);
                ResponseTemplate::new(200).set_body_json(json!({ "status": "completed" }))
            })
            .mount(&stt)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/v1/transcriptions/tr-1/transcript"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tokens": [{ "text": "Merged cleanly.", "start_ms": 0, "end_ms": 500, "speaker": "1", "language": "en" }]
        })))
        .mount(&stt)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex("^/v1/(files|transcriptions)/"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&stt)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/v1/(files|transcriptions)$"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({ "files": [], "transcriptions": [], "next_page_cursor": null }),
            ),
        )
        .mount(&stt)
        .await;

    let dir = tempfile::tempdir().expect("dir");
    let data = dir.path();
    let rec_id = format!("{NOW:011x}00000e05");
    seed_finished_recording(data, &rec_id, "Original Title", 1_000);
    let about = shelf(data).about(&rec_id).expect("about").expect("exists").about;
    shelf(data)
        .put(&rec_id, RECORDING, &[(rec_id.clone(), Some(About { take: 0, ..about }))], NOW)
        .expect("draft");

    let mut app = App::with(zutalk_core::app::hub::Config {
        soniox: format!("{}/v1", stt.uri()),
        openrouter: NOWHERE.into(),
        ..config(data)
    });
    app.until(|s| s.me.as_deref() == Some(ME)).await;

    let original = app.recording(&rec_id).await.expect("original draft");
    assert!(original.row.draft && original.row.audio);
    assert!(!poll_entered.load(Ordering::Acquire));
    app.send(Command::Refine { id: rec_id.clone() });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !poll_entered.load(Ordering::Acquire) {
        assert!(tokio::time::Instant::now() < deadline, "write_job did not enter Soniox poll");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    app.send(Command::Change {
        id: rec_id.clone(),
        change: Change::Title { text: "Hand Edited Title".into() },
    });
    app.send(Command::Change {
        id: rec_id.clone(),
        change: Change::Speaker { label: "1".into(), name: "Alice".into() },
    });
    app.send(Command::Change {
        id: rec_id.clone(),
        change: Change::Note { text: "Keep this note".into() },
    });
    app.wait_recording(&rec_id, |v| {
        v.is_some_and(|r| r.row.title == "Hand Edited Title" && r.note == "Keep this note")
    })
    .await;

    {
        let (lock, cv) = &*poll_gate;
        *lock.lock().expect("lock") = true;
        cv.notify_all();
    }

    let final_view = app
        .wait_recording(&rec_id, |v| v.is_some_and(|r| !r.row.draft))
        .await
        .expect("final recording view");
    assert_eq!(final_view.row.title, "Hand Edited Title");
    assert_eq!(final_view.row.title_by, TitleBy::Hand);
    assert_eq!(final_view.note, "Keep this note");
    assert_eq!(final_view.speakers.get("1").map(String::as_str), Some("Alice"));
    assert_eq!(final_view.row.preview, "Merged cleanly.");
    assert_eq!(app.seen.refused(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn batch_limits_and_bounded_progress_depth() {
    let _store = STORE.lock().await;
    store(true);

    let gate = Arc::new((Mutex::new(true), Condvar::new()));
    let gate_cb = gate.clone();

    struct HoldReel {
        writer: Writer,
        gate: Arc<(Mutex<bool>, Condvar)>,
    }

    impl Reel for HoldReel {
        fn append(&mut self, block: &Block) -> std::io::Result<()> {
            let (lock, cv) = &*self.gate;
            let guard = lock.lock().expect("lock");
            let _ = cv.wait_timeout_while(guard, Duration::from_secs(5), |hold| *hold).expect("cv");
            self.writer.append(block)
        }

        fn sync(&mut self) -> std::io::Result<()> {
            self.writer.sync()
        }
    }

    let reels: Reels = Arc::new(move |dir, key, _format| {
        let writer = Writer::create(dir, key)?;
        Ok(Box::new(HoldReel { writer, gate: gate_cb.clone() }) as Box<dyn Reel>)
    });

    let dir = tempfile::tempdir().expect("dir");
    let mut app = App::with(zutalk_core::app::hub::Config { reels, ..config(dir.path()) });
    app.until(|s| s.me.as_deref() == Some(ME)).await;

    app.send(Command::Import { paths: vec![] });
    app.send(Command::Import { paths: vec!["bad.wav".into(); IMPORT_BATCH_MAX_FILES + 1] });
    app.notice("import.too_many").await;

    let mut batch = Vec::new();
    for i in 0..20 {
        let p = dir.path().join(format!("Batch{i:02}.wav"));
        let samples = 300 * 16;
        let pcm = vec![0u8; samples * 2];
        fs::write(&p, [wav_header(samples as u32), pcm].concat()).expect("wav");
        batch.push(p.to_string_lossy().into_owned());
    }
    app.send(Command::Import { paths: batch });

    let prog =
        app.wait_progress(|p| p.imports.len() == IMPORT_AT_ONCE_JOBS && p.queued_imports > 0).await;
    let active_import = prog.imports[0].id.clone();
    app.send(Command::Export {
        id: active_import,
        exporter: "audio".into(),
        languages: vec![],
        to: dir.path().join("blocked-import").to_string_lossy().into_owned(),
    });
    app.notice("recording.writing").await;
    assert!(prog.imports.len() <= PROGRESS_MAX_ROWS);
    assert!(prog.refines.len() <= PROGRESS_MAX_ROWS);
    assert!(prog.files.len() <= PROGRESS_MAX_ROWS);
    assert_eq!(prog.imports.len() + prog.queued_imports as usize, 20);

    {
        let (lock, cv) = &*gate;
        *lock.lock().expect("lock") = false;
        cv.notify_all();
    }

    app.wait_library(|rows| rows.len() == 20 && rows.iter().all(|r| r.length_ms == 300)).await;
    app.wait_progress(|p| p.imports.is_empty() && p.queued_imports == 0).await;
    assert_eq!(app.seen.refused(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cross_session_water_guard_keeps_new_session_water_alive() {
    let _store = STORE.lock().await;
    store(false);

    let dir = tempfile::tempdir().expect("dir");
    let mut app = App::start(dir.path());
    app.until(|_| true).await;

    app.send(Command::Start);
    let first = app.session(|s| s.is_some()).await.expect("first session");
    tokio::time::sleep(Duration::from_millis(250)).await;
    app.send(Command::Stop);
    app.send(Command::Start);

    let second = app.session(|s| s.is_some_and(|cur| cur.id != first.id)).await.expect("second");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if !app.outlet.water.now().1.marks.is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "second session water marks did not arrive: {:?}",
            app.outlet.water.now().1
        );
        let _ = tokio::time::timeout(Duration::from_millis(200), app.outlet.water.next()).await;
    }
    app.wait_library(|rows| rows.iter().any(|r| r.id == first.id)).await;
    tokio::time::sleep(Duration::from_millis(1_100)).await;

    let water = app.outlet.water.now().1;
    assert!(!water.marks.is_empty(), "new session water marks must remain active: {water:?}");
    assert_eq!(app.outlet.session.now().1.as_ref().as_ref().map(|s| &s.id), Some(&second.id));

    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;
    assert_eq!(app.seen.refused(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn podcast_and_master_kept_parts_file_concurrently_through_file_bg_and_desk() {
    let _store = STORE.lock().await;
    signed_in();

    let (city, city_server) = MockCity::open().await;
    let event = city.event("kept-parallel", json!({ "title": "Kept Tiers", "start": NOW }));

    let dir = tempfile::tempdir().expect("dir");
    let data = dir.path();
    let podcast_id = format!("{NOW:011x}00000f01");
    let master_id = format!("{NOW:011x}00000f02");
    seed_wide_recording(
        data,
        &podcast_id,
        "Podcast Kept",
        1_500,
        named("podcast").expect("podcast"),
    );
    seed_wide_recording(data, &master_id, "Master Kept", 1_500, named("master").expect("master"));

    let mut app = App::with(config(data));
    app.until(|s| s.me.as_deref() == Some(ME)).await;
    app.send(Command::City { address: city_server.uri() });
    app.wait_calendar(|c| c.is_some()).await;

    app.send(Command::File { id: podcast_id.clone(), event: event.clone(), audio: true });
    app.send(Command::File { id: master_id.clone(), event, audio: true });

    app.wait_library(|rows| {
        [podcast_id.as_str(), master_id.as_str()]
            .iter()
            .all(|fid| rows.iter().any(|r| r.id == *fid && r.filed))
    })
    .await;

    let disk_filings = shelf(data).kept::<Filing>(FILING).expect("filings pack");
    let pod_filing = disk_filings
        .iter()
        .find(|(id, f)| id == &podcast_id && f.state == "city.filed" && f.audio)
        .map(|(_, f)| f.clone())
        .expect("podcast filing persisted on desk");
    let master_filing = disk_filings
        .iter()
        .find(|(id, f)| id == &master_id && f.state == "city.filed" && f.audio)
        .map(|(_, f)| f.clone())
        .expect("master filing persisted on desk");

    let reply =
        app.query(ViewQuery::Outbound { limit: 0, offset: 0 }).await.expect("outbound query");
    let QueryValue::Outbound(outbound) = reply.value else { panic!("expected outbound") };
    let outbound = outbound.rows;
    assert!(outbound.iter().any(|o| o.id == podcast_id && o.filing.state == "city.filed"));
    assert!(outbound.iter().any(|o| o.id == master_id && o.filing.state == "city.filed"));

    let hold = city.0.lock().expect("city lock");
    let held = hold.current(&Query {
        by: Some(ME.into()),
        ty: Some("tape/take".into()),
        ..Query::default()
    });
    let find_take = |key: &str| {
        let rec = held.records.iter().find(|r| r.path.key == key).expect("take record");
        let body = &held.bodies[&rec.body.expect("take body")];
        serde_json::from_str::<serde_json::Value>(&body.to_json().expect("json")).expect("parse")
    };
    let pod_take = find_take(&pod_filing.key);
    let master_take = find_take(&master_filing.key);
    assert_eq!(pod_take["mime"], "audio/ogg");
    assert_eq!(master_take["mime"], "audio/flac");

    let pod_cid: Cid = pod_take["parts"][0]["file"].as_str().expect("cid").parse().expect("cid");
    let master_cid: Cid =
        master_take["parts"][0]["file"].as_str().expect("cid").parse().expect("cid");
    assert_eq!(&hold.files[&pod_cid][..4], b"OggS");
    assert_eq!(&hold.files[&master_cid][..4], b"fLaC");
    assert_eq!(app.seen.refused(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_first_derive_uses_single_master_secret() {
    let _store = STORE.lock().await;
    for _ in 0..8 {
        store(true);
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let handles: Vec<_> = (0..4)
            .map(|i| {
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    let id = format!("rec-{i}");
                    (id.clone(), keys::derive("tape", &id).expect("derive"))
                })
            })
            .collect();
        for handle in handles {
            let (id, key_at_creation) = handle.join().expect("derive thread");
            assert_eq!(
                keys::derive("tape", &id).expect("re-derive"),
                key_at_creation,
                "concurrent derive overwrote fresh master secret for {id}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_64_file_import_batch_completes_without_stats_full_task_overflow() {
    let _store = STORE.lock().await;
    signed_in();
    keys::set("openrouter", Some(b"sk-or-test")).expect("openrouter key");

    let stt = MockServer::start().await;
    let file_seq = Arc::new(AtomicUsize::new(0));
    {
        let file_seq = file_seq.clone();
        Mock::given(method("POST"))
            .and(path("/v1/files"))
            .respond_with(move |_req: &Request| {
                let n = file_seq.fetch_add(1, Ordering::SeqCst) + 1;
                ResponseTemplate::new(201).set_body_json(json!({ "id": format!("f64-{n}") }))
            })
            .mount(&stt)
            .await;
    }
    let tr_seq = Arc::new(AtomicUsize::new(0));
    {
        let tr_seq = tr_seq.clone();
        Mock::given(method("POST"))
            .and(path("/v1/transcriptions"))
            .respond_with(move |_req: &Request| {
                let n = tr_seq.fetch_add(1, Ordering::SeqCst) + 1;
                ResponseTemplate::new(201).set_body_json(json!({ "id": format!("t64-{n}") }))
            })
            .mount(&stt)
            .await;
    }
    Mock::given(method("GET"))
        .and(path_regex("^/v1/transcriptions/[^/]+$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "status": "completed" })))
        .mount(&stt)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/v1/transcriptions/[^/]+/transcript$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tokens": [
                { "text": "Batch item.", "start_ms": 0, "end_ms": 250, "speaker": "1", "language": "en" }
            ]
        })))
        .mount(&stt)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex("^/v1/(files|transcriptions)/"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&stt)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/v1/(files|transcriptions)$"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({ "files": [], "transcriptions": [], "next_page_cursor": null }),
            ),
        )
        .mount(&stt)
        .await;

    let openrouter = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "message": {
                    "content": serde_json::to_string(&json!({
                        "titles": ["Batch Note"],
                        "tags": [{ "label": "batch", "at_ms": 0 }]
                    })).expect("json")
                },
                "finish_reason": "stop"
            }]
        })))
        .mount(&openrouter)
        .await;

    let dir = tempfile::tempdir().expect("dir");
    let mut cfg = config(dir.path());
    cfg.soniox = format!("{}/v1", stt.uri());
    cfg.openrouter = format!("{}/api/v1", openrouter.uri());

    let mut app = App::with(cfg);
    app.until(|s| s.me.as_deref() == Some(ME)).await;

    let mut paths = Vec::with_capacity(IMPORT_BATCH_MAX_FILES);
    for i in 0..IMPORT_BATCH_MAX_FILES {
        let p = dir.path().join(format!("Batch64_{i:02}.wav"));
        let samples = 300 * 16;
        let pcm = vec![0u8; samples * 2];
        fs::write(&p, [wav_header(samples as u32), pcm].concat()).expect("wav");
        paths.push(p.to_string_lossy().into_owned());
    }

    app.send(Command::Import { paths });
    refine_imports(&app, IMPORT_BATCH_MAX_FILES).await;
    app.wait_library(|rows| {
        rows.len() == IMPORT_BATCH_MAX_FILES && rows.iter().all(|r| !r.draft && r.length_ms == 300)
    })
    .await;
    app.wait_progress(|p| {
        p.imports.is_empty()
            && p.queued_imports == 0
            && p.refines.is_empty()
            && p.queued_refines == 0
            && p.title.is_none()
    })
    .await;

    assert_eq!(file_seq.load(Ordering::SeqCst), IMPORT_BATCH_MAX_FILES);
    assert_eq!(tr_seq.load(Ordering::SeqCst), IMPORT_BATCH_MAX_FILES);
    let full_events = app.seen.of("stats.full");
    assert!(
        full_events.is_empty(),
        "64-file import batch must never overflow TREE_MOST_TASKS: {full_events:?}"
    );
    assert_eq!(app.seen.refused(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remove_mid_refine_deletes_remote_soniox_transcription_and_file_and_clears_journal() {
    remove_during_transcription(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remove_before_creation_reply_only_deletes_the_matching_remote_job() {
    remove_during_transcription(true).await;
}

async fn remove_during_transcription(before_reply: bool) {
    let _store = STORE.lock().await;
    signed_in();

    let stt = MockServer::start().await;
    let rec_id = format!("{NOW:011x}0000aa01");
    let ready_to_cancel = Arc::new(AtomicBool::new(false));
    let deleted = Arc::new(Mutex::new(Vec::<String>::new()));

    Mock::given(method("POST"))
        .and(path("/v1/files"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": "file-orphan-1" })))
        .mount(&stt)
        .await;
    let entered = ready_to_cancel.clone();
    Mock::given(method("POST"))
        .and(path("/v1/transcriptions"))
        .respond_with(move |_req: &Request| {
            let reply = ResponseTemplate::new(201).set_body_json(json!({ "id": "tr-orphan-1" }));
            if before_reply {
                entered.store(true, Ordering::Release);
                reply.set_delay(Duration::from_secs(30))
            } else {
                reply
            }
        })
        .mount(&stt)
        .await;
    {
        let entered = ready_to_cancel.clone();
        Mock::given(method("GET"))
            .and(path("/v1/transcriptions/tr-orphan-1"))
            .respond_with(move |_req: &Request| {
                entered.store(true, Ordering::Release);
                ResponseTemplate::new(200).set_body_json(json!({ "status": "queued" }))
            })
            .mount(&stt)
            .await;
    }
    let name = format!("zutalk-{rec_id}.ogg");
    let jobs = if before_reply {
        json!([
            {"id":"tr-orphan-1", "client_reference_id":name, "file_id":"file-orphan-1"},
            {"id":"unrelated", "client_reference_id":name, "file_id":"other-file"}
        ])
    } else {
        json!([])
    };
    Mock::given(method("GET"))
        .and(path_regex("^/v1/(files|transcriptions)$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({ "files": [], "transcriptions": jobs, "next_page_cursor": null }),
        ))
        .mount(&stt)
        .await;
    {
        let deleted = deleted.clone();
        Mock::given(method("DELETE"))
            .and(path_regex("^/v1/(files|transcriptions)/"))
            .respond_with(move |req: &Request| {
                deleted.lock().expect("deleted lock").push(format!(
                    "{} {}",
                    req.method,
                    req.url.path()
                ));
                ResponseTemplate::new(204)
            })
            .mount(&stt)
            .await;
    }

    let dir = tempfile::tempdir().expect("dir");
    let data = dir.path();
    seed_finished_recording(data, &rec_id, "Cancel Remote Cleanup", 1_000);

    let mut cfg = config(data);
    cfg.soniox = format!("{}/v1", stt.uri());
    cfg.openrouter = NOWHERE.into();
    let mut app = App::with(cfg);
    app.until(|s| s.me.as_deref() == Some(ME)).await;

    app.send(Command::Refine { id: rec_id.clone() });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !ready_to_cancel.load(Ordering::Acquire) {
        assert!(tokio::time::Instant::now() < deadline, "refine did not reach cancellation point");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    app.send(Command::Remove { id: rec_id.clone() });
    app.wait_library(|rows| rows.iter().all(|r| r.id != rec_id)).await;

    let clean_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let journal = data.join("tape").join(&rec_id).join(zutalk_core::ai::write::Journal::FILE);
    while deleted.lock().expect("deleted lock").len() < 2 || journal.exists() {
        assert!(
            tokio::time::Instant::now() < clean_deadline,
            "cancellation incomplete (journal present: {}): {:?}",
            journal.exists(),
            deleted.lock().expect("deleted lock")
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert_eq!(
        *deleted.lock().expect("deleted lock"),
        vec![
            "DELETE /v1/transcriptions/tr-orphan-1".to_string(),
            "DELETE /v1/files/file-orphan-1".to_string(),
        ]
    );
    assert!(
        !data.join("tape").join(&rec_id).join(zutalk_core::ai::write::Journal::FILE).exists(),
        "write.json must be cleaned up when refinement is cancelled"
    );
    assert_eq!(app.seen.refused(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn destroy_audio_and_zero_day_retain_protect_in_flight_refining_and_filing_audio() {
    let _store = STORE.lock().await;
    signed_in();

    let (city, city_server) = MockCity::open().await;
    let event = city.event("protect", json!({ "title": "Protected Audio", "start": NOW }));

    let stt = MockServer::start().await;
    let hold_refine = Arc::new(AtomicBool::new(true));
    let refine_entered = Arc::new(AtomicBool::new(false));
    let held_job_id = Arc::new(Mutex::new(String::new()));

    let dir = tempfile::tempdir().expect("dir");
    let data = dir.path();
    let refine_id = format!("{NOW:011x}0000bb01");
    let file_id = format!("{NOW:011x}0000bb02");
    seed_finished_recording(data, &refine_id, "InFlight Refine", 1_000);
    seed_finished_recording(data, &file_id, "InFlight Filing", 1_000);

    let file_seq = Arc::new(AtomicUsize::new(0));
    {
        let file_seq = file_seq.clone();
        Mock::given(method("POST"))
            .and(path("/v1/files"))
            .respond_with(move |_req: &Request| {
                let n = file_seq.fetch_add(1, Ordering::SeqCst) + 1;
                ResponseTemplate::new(201).set_body_json(json!({ "id": format!("pf-{n}") }))
            })
            .mount(&stt)
            .await;
    }
    let tr_seq = Arc::new(AtomicUsize::new(0));
    {
        let tr_seq = tr_seq.clone();
        let refine_target = format!("zutalk-{refine_id}.ogg");
        let held_job_id = held_job_id.clone();
        Mock::given(method("POST"))
            .and(path("/v1/transcriptions"))
            .respond_with(move |req: &Request| {
                let n = tr_seq.fetch_add(1, Ordering::SeqCst) + 1;
                let id = format!("pt-{n}");
                let body = String::from_utf8_lossy(&req.body);
                if body.contains(&refine_target) {
                    *held_job_id.lock().expect("job lock") = id.clone();
                }
                ResponseTemplate::new(201).set_body_json(json!({ "id": id }))
            })
            .mount(&stt)
            .await;
    }
    {
        let hold_refine = hold_refine.clone();
        let refine_entered = refine_entered.clone();
        let held_job_id = held_job_id.clone();
        Mock::given(method("GET"))
            .and(path_regex("^/v1/transcriptions/pt-[0-9]+$"))
            .respond_with(move |req: &Request| {
                let target_job = held_job_id.lock().expect("job lock").clone();
                if !target_job.is_empty()
                    && req.url.path() == format!("/v1/transcriptions/{target_job}")
                {
                    refine_entered.store(true, Ordering::Release);
                    if hold_refine.load(Ordering::Acquire) {
                        return ResponseTemplate::new(200)
                            .set_body_json(json!({ "status": "queued" }));
                    }
                }
                ResponseTemplate::new(200).set_body_json(json!({ "status": "completed" }))
            })
            .mount(&stt)
            .await;
    }
    Mock::given(method("GET"))
        .and(path_regex("^/v1/transcriptions/[^/]+/transcript$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tokens": [{ "text": "Protected transcript.", "start_ms": 0, "end_ms": 400, "speaker": "1", "language": "en" }]
        })))
        .mount(&stt)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex("^/v1/(files|transcriptions)/"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&stt)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/v1/(files|transcriptions)$"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({ "files": [], "transcriptions": [], "next_page_cursor": null }),
            ),
        )
        .mount(&stt)
        .await;

    let mut cfg = config(data);
    cfg.soniox = format!("{}/v1", stt.uri());
    cfg.openrouter = NOWHERE.into();
    let mut app = App::with(cfg);
    app.until(|s| s.me.as_deref() == Some(ME)).await;

    let setup = Setup { spoken: vec!["en".into()], keep: Some(0), ..Setup::default() };
    app.send(Command::Setup { setup });
    app.until(|s| s.setup.keep == Some(0)).await;

    app.send(Command::City { address: city_server.uri() });
    app.wait_calendar(|c| c.is_some()).await;

    app.send(Command::Refine { id: refine_id.clone() });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !refine_entered.load(Ordering::Acquire) {
        assert!(tokio::time::Instant::now() < deadline, "re-refine did not enter poll");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let post_gate = city.hold_next_post();
    app.send(Command::File { id: file_id.clone(), event, audio: true });
    app.wait_progress(|p| p.files.iter().any(|w| w.id == file_id)).await;

    app.send(Command::DestroyAudio { id: refine_id.clone() });
    app.notice("recording.writing").await;
    app.send(Command::DestroyAudio { id: file_id.clone() });
    app.notice("recording.writing").await;

    let trigger_wav = data.join("SweepTrigger.wav");
    wav(&trigger_wav, 600);
    app.send(Command::Import { paths: vec![trigger_wav.to_string_lossy().into()] });
    refine_imports(&app, 1).await;
    let rows = app
        .wait_library(|rows| rows.iter().any(|r| r.title == "SweepTrigger" && !r.draft && !r.audio))
        .await;

    assert!(
        tape::kept(&data.join("tape").join(&refine_id)),
        "in-flight refining recording audio must survive keep=Some(0) sweep"
    );
    assert!(
        tape::kept(&data.join("tape").join(&file_id)),
        "in-flight filing recording audio must survive keep=Some(0) sweep"
    );
    assert!(rows.iter().any(|r| r.id == refine_id && r.audio));
    assert!(rows.iter().any(|r| r.id == file_id && r.audio));

    hold_refine.store(false, Ordering::Release);
    drop(post_gate);

    app.wait_library(|rows| {
        rows.iter().any(|r| r.id == file_id && r.filed && !r.audio)
            && rows.iter().any(|r| r.id == refine_id && !r.audio)
    })
    .await;
    let view = app.recording(&refine_id).await.expect("refined recording");
    assert_eq!(view.row.preview, "Protected transcript.");
    assert!(!city.0.lock().expect("city lock").files.is_empty(), "city must receive audio blob");
    assert_eq!(app.seen.refused(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn filing_commit_failure_on_desk_surfaces_shelf_error_without_false_filed_state() {
    let _store = STORE.lock().await;
    signed_in();

    let (city, city_server) = MockCity::open().await;
    let event = city.event("shelf-err", json!({ "title": "Shelf Failure", "start": NOW }));

    let dir = tempfile::tempdir().expect("dir");
    let data = dir.path();
    let file_id = format!("{NOW:011x}0000cc01");
    seed_finished_recording(data, &file_id, "Unwritable Filing", 1_000);

    let mut app = App::with(config(data));
    app.until(|s| s.me.as_deref() == Some(ME)).await;
    app.send(Command::City { address: city_server.uri() });
    app.wait_calendar(|c| c.is_some()).await;

    let post_gate = city.hold_next_post();
    app.send(Command::File { id: file_id.clone(), event, audio: false });
    app.wait_progress(|p| p.files.iter().any(|w| w.id == file_id)).await;

    let filings_pack = shelf(data).pack_path("", FILING);
    fs::remove_file(&filings_pack).expect("remove initial filings.jsonl");
    fs::create_dir(&filings_pack).expect("block filings.jsonl with directory");

    drop(post_gate);
    app.notice("shelf").await;
    app.wait_progress(|p| p.files.is_empty() && p.queued_files == 0).await;

    let rows = app.library().await;
    let row = rows.iter().find(|r| r.id == file_id).expect("filing row");
    assert!(!row.filed, "failed FILING pack commit must not mark SQLite row as filed");
    assert_eq!(app.seen.refused(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn post_stop_title_edit_is_preserved_when_recording_sealed_commits_on_desk() {
    let _store = STORE.lock().await;
    store(false);

    let sync_gate = Arc::new((Mutex::new(true), Condvar::new()));
    let sync_entered = Arc::new(AtomicBool::new(false));

    struct PauseSyncReel {
        writer: Writer,
        entered: Arc<AtomicBool>,
        gate: Arc<(Mutex<bool>, Condvar)>,
    }

    impl Reel for PauseSyncReel {
        fn append(&mut self, block: &Block) -> std::io::Result<()> {
            self.writer.append(block)
        }

        fn sync(&mut self) -> std::io::Result<()> {
            self.writer.sync()?;
            self.entered.store(true, Ordering::Release);
            let (lock, cv) = &*self.gate;
            let guard = lock.lock().expect("sync lock");
            let _ =
                cv.wait_timeout_while(guard, Duration::from_secs(10), |hold| *hold).expect("wait");
            Ok(())
        }
    }

    let gate_cb = sync_gate.clone();
    let entered_cb = sync_entered.clone();
    let reels: Reels = Arc::new(move |dir, key, _format| {
        let writer = Writer::create(dir, key)?;
        Ok(Box::new(PauseSyncReel { writer, entered: entered_cb.clone(), gate: gate_cb.clone() })
            as Box<dyn Reel>)
    });

    let dir = tempfile::tempdir().expect("dir");
    let mut app = App::with(Config { reels, ..config(dir.path()) });
    app.until(|_| true).await;

    app.send(Command::Start);
    let rec_id = app.session(|s| s.is_some()).await.expect("session").id;
    app.wait_library(|rows| rows.iter().any(|r| r.id == rec_id)).await;
    tokio::time::sleep(Duration::from_millis(250)).await;

    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !sync_entered.load(Ordering::Acquire) {
        assert!(tokio::time::Instant::now() < deadline, "recording did not enter tape sync");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    app.send(Command::Change {
        id: rec_id.clone(),
        change: Change::Title { text: "Post-Stop Title".into() },
    });
    app.wait_recording(&rec_id, |v| {
        v.is_some_and(|r| r.row.title == "Post-Stop Title" && r.row.title_by == TitleBy::Hand)
    })
    .await;

    {
        let (lock, cv) = &*sync_gate;
        *lock.lock().expect("sync lock") = false;
        cv.notify_all();
    }

    let sealed_view = app
        .wait_recording(&rec_id, |v| v.is_some_and(|r| r.row.length_ms > 0))
        .await
        .expect("sealed recording view");
    assert_eq!(sealed_view.row.title, "Post-Stop Title");
    assert_eq!(sealed_view.row.title_by, TitleBy::Hand);
    assert!(sealed_view.row.length_ms >= 100);
    assert_eq!(app.seen.refused(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn command_file_during_refining_queues_and_auto_uploads_after_write_while_live_records() {
    let _store = STORE.lock().await;
    signed_in();

    let (city, city_server) = MockCity::open().await;
    let event = city.event("auto-archive", json!({ "title": "Auto Archive Event", "start": NOW }));

    let stt = MockServer::start().await;
    let hold_refine = Arc::new(AtomicBool::new(true));
    let refine_entered = Arc::new(AtomicBool::new(false));
    let held_job_id = Arc::new(Mutex::new(String::new()));

    let dir = tempfile::tempdir().expect("dir");
    let data = dir.path();
    let refine_id = format!("{NOW:011x}0000cc01");
    seed_finished_recording(data, &refine_id, "Queue While Refining", 1_000);

    let file_seq = Arc::new(AtomicUsize::new(0));
    {
        let file_seq = file_seq.clone();
        Mock::given(method("POST"))
            .and(path("/v1/files"))
            .respond_with(move |_req: &Request| {
                let n = file_seq.fetch_add(1, Ordering::SeqCst) + 1;
                ResponseTemplate::new(201).set_body_json(json!({ "id": format!("qf-{n}") }))
            })
            .mount(&stt)
            .await;
    }
    {
        let tr_seq = Arc::new(AtomicUsize::new(0));
        let refine_target = format!("zutalk-{refine_id}.ogg");
        let held_job_id = held_job_id.clone();
        Mock::given(method("POST"))
            .and(path("/v1/transcriptions"))
            .respond_with(move |req: &Request| {
                let n = tr_seq.fetch_add(1, Ordering::SeqCst) + 1;
                let id = format!("qt-{n}");
                let body = String::from_utf8_lossy(&req.body);
                if body.contains(&refine_target) {
                    *held_job_id.lock().expect("job lock") = id.clone();
                }
                ResponseTemplate::new(201).set_body_json(json!({ "id": id }))
            })
            .mount(&stt)
            .await;
    }
    {
        let hold_refine = hold_refine.clone();
        let refine_entered = refine_entered.clone();
        let held_job_id = held_job_id.clone();
        Mock::given(method("GET"))
            .and(path_regex("^/v1/transcriptions/qt-[0-9]+$"))
            .respond_with(move |req: &Request| {
                let target_job = held_job_id.lock().expect("job lock").clone();
                if !target_job.is_empty()
                    && req.url.path() == format!("/v1/transcriptions/{target_job}")
                {
                    refine_entered.store(true, Ordering::Release);
                    if hold_refine.load(Ordering::Acquire) {
                        return ResponseTemplate::new(200)
                            .set_body_json(json!({ "status": "queued" }));
                    }
                }
                ResponseTemplate::new(200).set_body_json(json!({ "status": "completed" }))
            })
            .mount(&stt)
            .await;
    }
    Mock::given(method("GET"))
        .and(path_regex("^/v1/transcriptions/[^/]+/transcript$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tokens": [{ "text": "Refined transcript.", "start_ms": 0, "end_ms": 400, "speaker": "1", "language": "en" }]
        })))
        .mount(&stt)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex("^/v1/(files|transcriptions)/"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&stt)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/v1/(files|transcriptions)$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "files": [], "transcriptions": [], "next_page_cursor": null
        })))
        .mount(&stt)
        .await;

    let mut cfg = config(data);
    cfg.soniox = format!("{}/v1", stt.uri());
    cfg.openrouter = NOWHERE.into();
    let mut app = App::with(cfg);
    app.until(|s| s.me.as_deref() == Some(ME)).await;

    app.send(Command::City { address: city_server.uri() });
    app.wait_calendar(|c| c.is_some()).await;

    app.send(Command::Refine { id: refine_id.clone() });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !refine_entered.load(Ordering::Acquire) {
        assert!(tokio::time::Instant::now() < deadline, "refine did not enter poll");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    app.send(Command::Start);
    let live_id = app.session(|s| s.is_some()).await.expect("live recording active").id;
    tokio::time::sleep(Duration::from_millis(150)).await;

    app.send(Command::File { id: refine_id.clone(), event, audio: true });
    app.wait_recording(&refine_id, |v| {
        v.is_some_and(|r| r.filed.as_ref().is_some_and(|f| f.state.is_empty()))
    })
    .await;
    assert!(
        city.0.lock().expect("city lock").files.is_empty(),
        "must not upload draft to city while whole-session refine is still running"
    );

    hold_refine.store(false, Ordering::Release);
    app.wait_library(|rows| rows.iter().any(|r| r.id == refine_id && !r.draft && r.filed)).await;

    let filed_view = app.recording(&refine_id).await.expect("filed recording");
    assert_eq!(filed_view.row.preview, "Refined transcript.");
    assert!(
        !city.0.lock().expect("city lock").files.is_empty(),
        "city must receive refined upload"
    );

    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;
    let live_sealed = app
        .wait_recording(&live_id, |v| v.is_some_and(|r| r.row.length_ms > 0))
        .await
        .expect("concurrent live recording sealed");
    assert!(live_sealed.row.length_ms >= 100);
    assert_eq!(app.seen.refused(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manual_re_refine_stays_local_until_another_explicit_filing() {
    let _store = STORE.lock().await;
    signed_in();

    let (city, city_server) = MockCity::open().await;
    let event = city.event("refile-event", json!({ "title": "Refile Event", "start": NOW }));

    let stt = MockServer::start().await;
    let dir = tempfile::tempdir().expect("dir");
    let data = dir.path();
    let rec_id = format!("{NOW:011x}0000dd01");
    seed_finished_recording(data, &rec_id, "Refile Recording", 1_000);

    let file_seq = Arc::new(AtomicUsize::new(0));
    Mock::given(method("POST"))
        .and(path("/v1/files"))
        .respond_with(move |_req: &Request| {
            let n = file_seq.fetch_add(1, Ordering::SeqCst) + 1;
            ResponseTemplate::new(201).set_body_json(json!({ "id": format!("rf-{n}") }))
        })
        .mount(&stt)
        .await;
    let tr_seq = Arc::new(AtomicUsize::new(0));
    Mock::given(method("POST"))
        .and(path("/v1/transcriptions"))
        .respond_with(move |_req: &Request| {
            let n = tr_seq.fetch_add(1, Ordering::SeqCst) + 1;
            ResponseTemplate::new(201).set_body_json(json!({ "id": format!("rt-{n}") }))
        })
        .mount(&stt)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/v1/transcriptions/rt-[0-9]+$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "status": "completed" })))
        .mount(&stt)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/v1/transcriptions/[^/]+/transcript$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tokens": [{ "text": "Second pass transcript.", "start_ms": 0, "end_ms": 400, "speaker": "1", "language": "en" }]
        })))
        .mount(&stt)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex("^/v1/(files|transcriptions)/"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&stt)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/v1/(files|transcriptions)$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "files": [], "transcriptions": [], "next_page_cursor": null
        })))
        .mount(&stt)
        .await;

    let mut cfg = config(data);
    cfg.soniox = format!("{}/v1", stt.uri());
    cfg.openrouter = NOWHERE.into();
    let mut app = App::with(cfg);
    app.until(|s| s.me.as_deref() == Some(ME)).await;

    app.send(Command::City { address: city_server.uri() });
    app.wait_calendar(|c| c.is_some()).await;

    app.send(Command::File { id: rec_id.clone(), event: event.clone(), audio: true });
    app.notice("city.filed").await;
    let first_view = app
        .wait_recording(&rec_id, |v| {
            v.is_some_and(|r| r.filed.as_ref().is_some_and(|f| f.state == "city.filed"))
        })
        .await
        .expect("first filing completed");
    let first_key = first_view.filed.as_ref().expect("filed info").key.clone();
    let first_records = city.0.lock().expect("city lock").held.records.len();

    app.send(Command::Refine { id: rec_id.clone() });

    app.wait_recording(&rec_id, |v| {
        v.is_some_and(|r| r.take == 2 && r.row.preview == "Second pass transcript." && !r.row.draft)
    })
    .await;
    app.wait_progress(|p| p.refines.is_empty() && p.queued_refines == 0).await;
    let local = app.recording(&rec_id).await.expect("refined recording");
    assert_eq!(local.filed.as_ref(), first_view.filed.as_ref());
    {
        let held = city.0.lock().expect("city lock");
        assert_eq!(held.held.records.len(), first_records);
        assert!(
            !held.files.values().any(|bytes| {
                String::from_utf8_lossy(bytes).contains("Second pass transcript.")
            })
        );
    }
    app.send(Command::File { id: rec_id.clone(), event, audio: false });
    app.notice("city.filed").await;
    let second_view = app
        .wait_recording(&rec_id, |v| {
            v.is_some_and(|r| r.filed.as_ref().is_some_and(|f| f.state == "city.filed" && !f.audio))
        })
        .await
        .expect("manual submission of refined recording");
    let second_key = second_view.filed.as_ref().expect("re-filed info").key.clone();
    assert_eq!(second_key, first_key, "re-filing must keep the original archive key to overwrite");
    let hold = city.0.lock().expect("city lock");
    assert!(
        hold.held.records.len() > first_records,
        "explicit filing must post updated records to city"
    );
    assert!(
        hold.files
            .values()
            .any(|bytes| String::from_utf8_lossy(bytes).contains("Second pass transcript.")),
        "updated transcript blob must reach city archive"
    );
    assert_eq!(app.seen.refused(), 0);
}
