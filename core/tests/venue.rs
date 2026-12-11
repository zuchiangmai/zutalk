//! End-to-end tests for Venue Mode: `space/item` lookup with HTTP `Date` clock-offset alignment,
//! `tape/reel` signing, Ogg CRC-32 `.ogg.part` power-loss recovery, plaintext `.ogg` spooling,
//! `< 50 ms` hot space switching without microphone reopen, `Pause 30m` physical mic release,
//! and incremental `POST /.well-known/zu-recs` + `PUT /.well-known/zu-blob/<cid>` background sync.

mod hub;

use hub::{App, ME, STORE, config_on, signed_in};
use ogg::reading::PacketReader;
use serde_json::json;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Cursor, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate, matchers::any};
use zu::{Cid, Codec, Held, PublicKey, Query, Record, SecretKey, Value};
use zutalk_core::app::proto::{
    Command, HostEvent, Query as AppQuery, QueryValue, Setup, Topic, TranslationPair, VenuePhase,
    VenueSetup, VenueTransferState,
};
use zutalk_core::capture::audio::{Hear, Hearing, Sink, Source, Tell};
use zutalk_core::capture::clock::Block;
use zutalk_core::capture::codec::{Encoder, Format, named};
use zutalk_core::id::keys::Me;
use zutalk_core::knowledge::glossary::Term;
use zutalk_core::out::audio::{OggOpus, opus_packets};
use zutalk_core::out::city::{
    self, REEL_TYPE, ReelPart, ReelSpec, ReelState, SPACE_TYPE, parse_http_date_ms, sign_reel,
};
use zutalk_core::out::venue::{
    ReelManifest, VENUE_SPOOL_DIR, ogg_page_crc32, recover_ogg_part_file, recover_spool,
};
use zutalk_core::rt::http;
use zutalk_core::rt::stats::Stats;
use zutalk_core::rt::supervise::End;

const CITY: &str = "did:zu:venuecityvenuecityvenue";
const ORGANIZER: &str = "did:zu:organizer";

fn key(by: &str) -> SecretKey {
    SecretKey::from_seed(&[if by == ME { 5 } else { 9 }; 32])
}

#[derive(Clone, Default)]
struct VenueCity(Arc<Mutex<CityHold>>);

#[derive(Default)]
struct CityHold {
    held: Held,
    files: BTreeMap<Cid, Vec<u8>>,
    date_header: Option<String>,
}

impl CityHold {
    fn seed_space(&mut self, key_name: &str, body: serde_json::Value, at: i64) {
        let val = Value::from_json(&body.to_string()).expect("valid space json");
        let cid = Cid::of(Codec::Drisl, &val.encode());
        let path = zu::Path::new(ORGANIZER, SPACE_TYPE, key_name).expect("valid path");
        let rec = Record::sign(&key(ORGANIZER), path, Some(cid), [], at, Some(CITY))
            .expect("signed space");
        self.held.bodies.insert(cid, val);
        self.held.records.push(rec);
    }

    fn current(&self, query: &Query) -> Held {
        let paths = zu::record::paths(&self.held.records).into_values();
        let current = paths.filter_map(|records| records.first().copied().cloned());
        let records: Vec<Record> =
            current.filter(|r| r.body.is_some() && query.matches(r)).collect();
        let body = |r: &Record| Some((r.body?, self.held.bodies.get(&r.body?)?.clone()));
        Held { bodies: records.iter().filter_map(body).collect(), records }
    }
}

impl Respond for VenueCity {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut hold = self.0.lock().unwrap();
        let (method, path) = (request.method.as_str(), request.url.path());
        let param = |name: &str| {
            request.url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned())
        };
        let with_date = |tpl: ResponseTemplate, date: &Option<String>| {
            if let Some(d) = date { tpl.insert_header("Date", d.as_str()) } else { tpl }
        };
        match (method, path) {
            ("GET", "/.well-known/zu-did") => {
                with_date(ResponseTemplate::new(200).set_body_string(CITY), &hold.date_header)
            }
            ("GET", "/.well-known/zu-recs") => {
                let (by, to, ty, key_q) = (param("by"), param("to"), param("type"), param("key"));
                let held = hold.current(&Query { by, to, ty, key: key_q, ..Query::default() });
                with_date(
                    ResponseTemplate::new(200).set_body_bytes(zu::query::answer(&held, None)),
                    &hold.date_header,
                )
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
                    let word = if signed.is_err() || record.to.as_deref() != Some(CITY) {
                        "bad"
                    } else {
                        "ok"
                    };
                    stat.insert(record.cid().to_string(), Value::Str(word.into()));
                    if word == "ok"
                        && let Some(body) = record.body.and_then(|cid| given.bodies.get(&cid))
                    {
                        hold.held.bodies.insert(record.body.unwrap(), body.clone());
                        hold.held.records.push(record);
                    }
                }
                let answer = Value::Map([("stat".to_owned(), Value::Map(stat))].into());
                with_date(
                    ResponseTemplate::new(200).set_body_bytes(answer.encode()),
                    &hold.date_header,
                )
            }
            ("PUT", _) => {
                let Some(Ok(cid)) =
                    path.strip_prefix("/.well-known/zu-blob/").map(str::parse::<Cid>)
                else {
                    return ResponseTemplate::new(404);
                };
                let named = hold
                    .current(&Query::default())
                    .bodies
                    .values()
                    .flat_map(zu::blob::refs)
                    .find(|b| b.cid == cid && b.mime == "audio/ogg");
                if named.is_none() || Cid::of(Codec::Raw, &request.body) != cid {
                    return ResponseTemplate::new(403);
                }
                let existed = hold.files.insert(cid, request.body.clone()).is_some();
                ResponseTemplate::new(if existed { 204 } else { 201 })
            }
            _ => ResponseTemplate::new(404),
        }
    }
}

struct FakeMicHandle {
    active: Arc<AtomicUsize>,
    sinks: Arc<Mutex<Vec<Sink>>>,
}

impl Hearing for FakeMicHandle {
    fn pause(&self) {}
    fn resume(&self) {}
}

impl Drop for FakeMicHandle {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
        self.sinks.lock().unwrap().clear();
    }
}

#[derive(Clone, Default)]
struct FakeMic {
    opens: Arc<AtomicUsize>,
    active: Arc<AtomicUsize>,
    sinks: Arc<Mutex<Vec<Sink>>>,
}

impl FakeMic {
    fn hear(&self) -> Hear {
        let opens = self.opens.clone();
        let active = self.active.clone();
        let sinks = self.sinks.clone();
        Arc::new(
            move |_source: Source,
                  _format: &'static Format,
                  sink: Sink,
                  _notice: Tell,
                  _stats: &Stats|
                  -> Result<Box<dyn Hearing>, End> {
                opens.fetch_add(1, Ordering::AcqRel);
                active.fetch_add(1, Ordering::AcqRel);
                sinks.lock().unwrap().push(sink);
                Ok(Box::new(FakeMicHandle { active: active.clone(), sinks: sinks.clone() }))
            },
        )
    }

    fn push_block(&self, t_ms: u32, pcm: Vec<i16>) {
        let block = Block { t_ms, pcm, wide: None };
        for sink in self.sinks.lock().unwrap().iter_mut() {
            sink(block.clone());
        }
    }

    async fn wait_active(&self, expected: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.active.load(Ordering::Acquire) != expected {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("microphone active count reached expected value");
    }
}

fn speech_pcm(block_idx: u32) -> Vec<i16> {
    (0..1_600)
        .map(|i| {
            let t = (block_idx * 1_600 + i) as f32 / 16_000.0;
            let syllable = (2.0 * std::f32::consts::PI * 4.2 * t).sin().max(0.0).powi(2);
            let carrier = (2.0 * std::f32::consts::PI * 210.0 * t).sin() * 0.7
                + (2.0 * std::f32::consts::PI * 510.0 * t).sin() * 0.3;
            ((syllable * carrier * 0.25 + 0.001) * 32_767.0).round().clamp(-32_768.0, 32_767.0)
                as i16
        })
        .collect()
}

fn ambient_pcm(block_idx: u32) -> Vec<i16> {
    (0..1_600)
        .map(|i| {
            let t = (block_idx * 1_600 + i) as f32 / 16_000.0;
            (((2.0 * std::f32::consts::PI * 100.0 * t).sin() * 0.002) * 32_767.0).round() as i16
        })
        .collect()
}

#[tokio::test]
async fn spaces_query_sorts_active_spaces_and_parses_http_date_clock_offset() {
    assert_eq!(parse_http_date_ms("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
    assert_eq!(parse_http_date_ms("Wed, 10 Dec 2025 08:30:15 GMT"), Some(1_765_355_415_000));

    let server = MockServer::start().await;
    let city = VenueCity::default();
    {
        let mut hold = city.0.lock().unwrap();
        hold.date_header = Some("Wed, 10 Dec 2036 12:00:00 GMT".into());
        hold.seed_space(
            "workshop-b",
            json!({ "name": "Workshop B", "place": "2F", "order": 20 }),
            100,
        );
        hold.seed_space(
            "main-stage",
            json!({ "name": "Main Stage", "place": "1F Hall", "order": 10 }),
            101,
        );
        hold.seed_space(
            "closed-room",
            json!({ "name": "Closed Room", "order": 1, "off": true }),
            102,
        );
    }
    Mock::given(any()).respond_with(city).mount(&server).await;

    let client = http::client().unwrap();
    let (did, offset_ms, spaces) = city::spaces(&client, &server.uri()).await.unwrap();
    assert_eq!(did, CITY);
    assert!(offset_ms.abs() > 60_000, "skewed HTTP Date header must produce non-zero offset");
    assert_eq!(spaces.len(), 2);
    assert_eq!(spaces[0].name, "Main Stage");
    assert_eq!(spaces[0].place.as_deref(), Some("1F Hall"));
    assert_eq!(spaces[0].path, format!("{ORGANIZER}~main-stage"));
    assert_eq!(spaces[1].name, "Workshop B");

    let me = Me { did: ME.into(), key: Arc::new(key(ME)) };
    let blob =
        zu::Blob { cid: Cid::of(Codec::Raw, b"ogg-bytes"), mime: "audio/ogg".into(), size: 9 };
    let held = sign_reel(
        &me,
        CITY,
        "1800000000000-aabbccdd",
        &ReelSpec {
            space: spaces[0].path.clone(),
            space_name: Some("Main Stage".into()),
            start: 1_800_000_000_000,
            end: 1_800_000_300_000,
            state: ReelState::Sealed,
            parts: vec![ReelPart { t0: 0, dur: 300_000, lv: "AAAA".into(), file: blob }],
            spoken: vec!["zh".into(), "en".into()],
            shown: vec!["zh".into(), "en".into(), "th".into()],
            terms: vec!["Zuzalu".into(), "ZuChiangMai".into()],
        },
        1_800_000_300_100,
    )
    .unwrap();
    assert_eq!(held.records.len(), 1);
    assert_eq!(held.records[0].path.ty, REEL_TYPE);
    assert_eq!(held.records[0].to.as_deref(), Some(CITY));
    let body_json: serde_json::Value =
        serde_json::from_str(&held.bodies.values().next().unwrap().to_json().unwrap()).unwrap();
    assert_eq!(body_json["state"], "sealed");
    assert_eq!(body_json["mime"], "audio/ogg");
    assert_eq!(body_json["spaceName"], "Main Stage");
    assert_eq!(body_json["spoken"], json!(["zh", "en"]));
    assert_eq!(body_json["shown"], json!(["zh", "en", "th"]));
    assert_eq!(body_json["terms"], json!(["Zuzalu", "ZuChiangMai"]));
}

#[test]
fn power_loss_ogg_part_truncates_to_last_valid_crc_page_and_stamps_eos() {
    let tmp = tempfile::tempdir().unwrap();
    let spool = tmp.path().join(VENUE_SPOOL_DIR);
    let reel_dir = spool.join("1800000000000-deadbeef");
    fs::create_dir_all(&reel_dir).unwrap();

    let format = named("meeting").unwrap();
    let mut enc = Encoder::new(format).unwrap();
    let delay = enc.delay().unwrap();
    let part_path = reel_dir.join("000.ogg.part");
    {
        let out_file = fs::File::create(&part_path).unwrap();
        let mut ogg = OggOpus::new(out_file, format, delay).unwrap();
        for b in 0..25u32 {
            let floats: Vec<f32> =
                speech_pcm(b).into_iter().map(|s| f32::from(s) / 32_768.0).collect();
            let coded = enc.block(b, &floats).unwrap();
            for pkt in opus_packets(&coded).unwrap() {
                ogg.push(pkt).unwrap();
            }
        }
    }

    {
        let mut f = OpenOptions::new().append(true).open(&part_path).unwrap();
        f.write_all(b"OggS\x00\x00truncated_corrupt_tail_bytes").unwrap();
    }

    let manifest = ReelManifest {
        reel_key: "1800000000000-deadbeef".into(),
        city: "127.0.0.1:9".into(),
        city_did: CITY.into(),
        space: format!("zu://{ORGANIZER}/{SPACE_TYPE}/main-stage"),
        space_name: "Main Stage".into(),
        start: 1_800_000_000_000,
        end: 1_800_000_001_000,
        state: ReelState::Recording,
        spoken: vec!["zh".into()],
        shown: vec!["zh".into(), "en".into()],
        terms: vec!["ZuChiangMai".into()],
        ..ReelManifest::default()
    };
    fs::write(reel_dir.join("reel.json"), serde_json::to_vec(&manifest).unwrap()).unwrap();

    let recovered = recover_spool(&spool);
    assert_eq!(recovered, 1);
    assert!(!part_path.exists());
    let final_ogg = reel_dir.join("000.ogg");
    assert!(final_ogg.is_file());

    let raw = fs::read(&final_ogg).unwrap();
    let mut reader = PacketReader::new(Cursor::new(&raw));
    let mut packets = 0usize;
    while let Some(pkt) = reader.read_packet().unwrap() {
        packets += 1;
        if pkt.last_in_stream() {
            break;
        }
    }
    assert!(packets >= 100, "recovered Ogg stream must decode cleanly with EOS page");

    let saved: ReelManifest =
        serde_json::from_slice(&fs::read(reel_dir.join("reel.json")).unwrap()).unwrap();
    let expected_dur = ((100u64 * 960 - u64::from(delay) * 3) * 1_000 / 48_000) as u32;
    assert_eq!(saved.state, ReelState::Sealed);
    assert_eq!(saved.parts.len(), 1);
    assert_eq!(saved.parts[0].dur, expected_dur);
    assert_eq!(saved.spoken, vec!["zh"]);
    assert_eq!(saved.shown, vec!["zh", "en"]);
    assert_eq!(saved.terms, vec!["ZuChiangMai"]);

    let empty_part = reel_dir.join("001.ogg.part");
    fs::write(&empty_part, b"corrupt").unwrap();
    assert!(recover_ogg_part_file(&empty_part).unwrap().is_none());
    assert!(!empty_part.exists());
    assert_ne!(ogg_page_crc32(b"OggS\x00\x02"), 0);
}

#[tokio::test]
async fn venue_mode_spools_unencrypted_ogg_hot_switches_space_releases_mic_on_pause_and_uploads() {
    let _guard = STORE.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    signed_in();

    let server = MockServer::start().await;
    let city = VenueCity::default();
    {
        let mut hold = city.0.lock().unwrap();
        hold.seed_space("main-stage", json!({ "name": "Main Stage", "order": 1 }), 100);
        hold.seed_space("workshop-b", json!({ "name": "Workshop B", "order": 2 }), 101);
    }
    Mock::given(any()).respond_with(city.clone()).mount(&server).await;

    let mic = FakeMic::default();
    let mut cfg = config_on(tmp.path(), &server.uri());
    cfg.hear = mic.hear();
    let mut app = App::with(cfg);
    let initial = app.until(|s| s.me.as_deref() == Some(ME)).await;

    app.send(Command::VenueStart);
    app.notice("city.none").await;

    app.send(Command::Term {
        said: "Zuzalu".into(),
        written: Some([("zh".into(), "祖扎鲁".into())].into()),
    });
    app.send(Command::SaveTopic {
        topic: Topic {
            id: "longevity-summit".into(),
            name: "Longevity Summit".into(),
            terms: vec![Term {
                said: "Cordis".into(),
                written: [("zh".into(), "科迪斯".into())].into(),
            }],
            translation_terms: vec![TranslationPair {
                source: "City Archive".into(),
                target: "城邦档案馆".into(),
            }],
            ..Topic::default()
        },
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(reply) = app.query(AppQuery::Topics).await
                && let QueryValue::Topics(list) = reply.value
                && list.iter().any(|t| t.id == "longevity-summit")
                && list.iter().any(|t| t.pinned && t.terms_count >= 1)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("topics persisted before VenueStart");

    let mut setup = initial.setup.clone();
    setup.spoken = vec!["zh".into(), "en".into()];
    setup.shown = vec!["zh".into(), "en".into(), "th".into()];
    setup.topics = vec!["longevity-summit".into()];
    setup.venue = VenueSetup {
        enabled: true,
        city: server.uri(),
        space: String::new(),
        space_name: String::new(),
        quiet_hours_on: false,
        quiet_start_min: 23 * 60 + 30,
        quiet_end_min: 7 * 60 + 30,
        live_captions: false,
        stage_view: false,
        tz_offset_min: 0,
    };
    app.send(Command::Setup { setup });

    let loaded = app
        .until(|s| {
            s.venue.spaces.len() == 2
                && !s.setup.venue.space.is_empty()
                && s.setup.topics == vec!["longevity-summit".to_owned()]
        })
        .await;
    assert_eq!(
        loaded.venue.phase,
        VenuePhase::Off,
        "enabling Venue settings must keep VenuePhase::Off until Command::VenueStart"
    );
    assert_eq!(mic.opens.load(Ordering::Acquire), 0, "Setup must never auto-arm microphone");
    assert_eq!(mic.active.load(Ordering::Acquire), 0);

    app.send(Command::Start);
    app.session(|s| s.is_some()).await;
    mic.wait_active(1).await;
    app.send(Command::VenueStart);
    app.notice("recording.under_way").await;
    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;
    mic.wait_active(0).await;

    let mic_opens_before_venue = mic.opens.load(Ordering::Acquire);
    app.send(Command::VenueStart);
    let armed = app.until(|s| s.venue.phase == VenuePhase::Armed).await;
    assert_eq!(armed.venue.space_name, "Main Stage");
    assert_eq!(mic.opens.load(Ordering::Acquire), mic_opens_before_venue + 1);
    assert_eq!(mic.active.load(Ordering::Acquire), 1);

    app.send(Command::Start);
    app.notice("recording.under_way").await;
    app.send(Command::HostArm {
        event: Some(HostEvent {
            city: server.uri(),
            event: "zu://did:zu:organizer/ev/event/e1".into(),
            title: "Talk".into(),
            start: None,
        }),
        captions: true,
    });
    app.notice("recording.under_way").await;

    let mut block_idx = 0u32;
    for _ in 0..20 {
        mic.push_block(block_idx * 100, ambient_pcm(block_idx));
        block_idx += 1;
    }
    for _ in 0..65 {
        mic.push_block(block_idx * 100, speech_pcm(block_idx));
        block_idx += 1;
    }

    let capturing = app.until(|s| s.venue.phase == VenuePhase::Capturing).await;
    assert_eq!(capturing.venue.space_name, "Main Stage");

    let workshop_path = armed.venue.spaces[1].path.clone();
    let switch_started = Instant::now();
    app.send(Command::VenueSwitchSpace {
        space: workshop_path.clone(),
        space_name: "Workshop B".into(),
    });
    let switched = app.until(|s| s.venue.space == workshop_path).await;
    assert!(
        switch_started.elapsed() < Duration::from_millis(250),
        "hot space switch must complete without device restart"
    );
    assert_eq!(switched.venue.space_name, "Workshop B");
    assert_eq!(
        mic.opens.load(Ordering::Acquire),
        mic_opens_before_venue + 1,
        "mid-stream space switch must keep existing microphone stream open"
    );
    assert_eq!(mic.active.load(Ordering::Acquire), 1);

    for _ in 0..20 {
        mic.push_block(block_idx * 100, speech_pcm(block_idx));
        block_idx += 1;
    }
    app.until(|s| s.venue.space == workshop_path && s.venue.elapsed_ms >= 1_500).await;

    app.send(Command::VenuePause { minutes: 30 });
    let paused =
        app.until(|s| s.venue.phase == VenuePhase::Paused && s.venue.synced_reels >= 2).await;
    assert_eq!(
        mic.active.load(Ordering::Acquire),
        0,
        "Pause 30m must physically drop the Hearing handle so the OS mic indicator turns off"
    );
    assert!(paused.venue.paused_until_ms.is_some());
    assert!(
        paused.venue.transfers.iter().all(|t| t.state == VenueTransferState::Synced),
        "both sealed reels must upload and sync cleanly"
    );

    let spool_root = tmp.path().join(VENUE_SPOOL_DIR);
    let leftover_dirs: Vec<_> = fs::read_dir(&spool_root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .collect();
    assert!(
        leftover_dirs.is_empty(),
        "sealed and uploaded reel directories must be deleted from venue-spool"
    );

    {
        let hold = city.0.lock().unwrap();
        let reels = hold.current(&Query {
            ty: Some(REEL_TYPE.into()),
            to: Some(CITY.into()),
            ..Query::default()
        });
        assert_eq!(reels.records.len(), 2, "two distinct tape/reel records delivered to city");
        assert_eq!(hold.files.len(), 2, "two playable .ogg blobs uploaded via PUT");
        for bytes in hold.files.values() {
            assert_eq!(&bytes[..4], b"OggS");
        }
        for body in reels.bodies.values() {
            let reel_json: serde_json::Value =
                serde_json::from_str(&body.to_json().unwrap()).unwrap();
            assert_eq!(reel_json["spoken"], json!(["zh", "en"]));
            assert_eq!(reel_json["shown"], json!(["zh", "en", "th"]));
            let terms: Vec<&str> = reel_json["terms"]
                .as_array()
                .unwrap_or_else(|| panic!("missing terms in reel_json: {reel_json}"))
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            for expected in ["Zuzalu", "祖扎鲁", "Cordis", "科迪斯", "City Archive", "城邦档案馆"]
            {
                assert!(terms.contains(&expected), "missing term {expected} in {terms:?}");
            }
        }
    }

    app.send(Command::VenueResume);
    let resumed = app.until(|s| s.venue.phase == VenuePhase::Armed).await;
    assert_eq!(resumed.venue.paused_until_ms, None);
    assert_eq!(mic.opens.load(Ordering::Acquire), mic_opens_before_venue + 2);
    assert_eq!(mic.active.load(Ordering::Acquire), 1);

    app.send(Command::VenueStop);
    let stopped = app.until(|s| s.venue.phase == VenuePhase::Off).await;
    assert_eq!(stopped.venue.phase, VenuePhase::Off);
    assert_eq!(
        mic.active.load(Ordering::Acquire),
        0,
        "Command::VenueStop must release microphone immediately"
    );
}

#[tokio::test]
async fn boot_with_venue_enabled_stays_off_and_uploads_recovered_spool_in_background() {
    let _guard = STORE.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    signed_in();

    let server = MockServer::start().await;
    let city = VenueCity::default();
    {
        let mut hold = city.0.lock().unwrap();
        hold.seed_space("main-stage", json!({ "name": "Main Stage", "order": 1 }), 100);
    }
    Mock::given(any()).respond_with(city.clone()).mount(&server).await;

    let spool_dir = tmp.path().join(VENUE_SPOOL_DIR).join("1800000000000-crashboot");
    fs::create_dir_all(&spool_dir).unwrap();
    let format = named("meeting").unwrap();
    let mut enc = Encoder::new(format).unwrap();
    let delay = enc.delay().unwrap();
    let part_path = spool_dir.join("0000.ogg.part");
    {
        let out_file = fs::File::create(&part_path).unwrap();
        let mut ogg = OggOpus::new(out_file, format, delay).unwrap();
        for b in 0..20u32 {
            let floats: Vec<f32> =
                speech_pcm(b).into_iter().map(|s| f32::from(s) / 32_768.0).collect();
            let coded = enc.block(b, &floats).unwrap();
            for pkt in opus_packets(&coded).unwrap() {
                ogg.push(pkt).unwrap();
            }
        }
    }
    let crash_manifest = ReelManifest {
        reel_key: "1800000000000-crashboot".into(),
        city: server.uri(),
        city_did: CITY.into(),
        space: format!("{ORGANIZER}~main-stage"),
        space_name: "Main Stage".into(),
        start: 1_800_000_000_000,
        end: 1_800_000_002_000,
        state: ReelState::Recording,
        spoken: vec!["zh".into()],
        shown: vec!["zh".into(), "en".into()],
        terms: vec!["RecoveredTerm".into()],
        ..ReelManifest::default()
    };
    fs::write(spool_dir.join("reel.json"), serde_json::to_vec(&crash_manifest).unwrap()).unwrap();

    let mut persisted = Setup::initial();
    persisted.venue = VenueSetup {
        enabled: true,
        city: server.uri(),
        space: format!("{ORGANIZER}~main-stage"),
        space_name: "Main Stage".into(),
        quiet_hours_on: false,
        stage_view: true,
        ..VenueSetup::default()
    };
    fs::write(tmp.path().join("settings.json"), serde_json::to_vec(&persisted).unwrap()).unwrap();

    let mic = FakeMic::default();
    let mut cfg = config_on(tmp.path(), &server.uri());
    cfg.hear = mic.hear();
    let mut app = App::with(cfg);

    let synced = app
        .until(|s| {
            s.me.as_deref() == Some(ME) && s.venue.spaces.len() == 1 && s.venue.synced_reels == 1
        })
        .await;
    assert_eq!(synced.venue.phase, VenuePhase::Off, "boot must never auto-enter VenuePhase::Armed");
    assert_eq!(mic.opens.load(Ordering::Acquire), 0, "boot must never open microphone");
    assert_eq!(mic.active.load(Ordering::Acquire), 0);

    let hold = city.0.lock().unwrap();
    let reels = hold.current(&Query {
        ty: Some(REEL_TYPE.into()),
        to: Some(CITY.into()),
        ..Query::default()
    });
    assert_eq!(reels.records.len(), 1);
    let body_json: serde_json::Value =
        serde_json::from_str(&reels.bodies.values().next().unwrap().to_json().unwrap()).unwrap();
    assert_eq!(body_json["state"], "sealed");
    assert_eq!(body_json["spoken"], json!(["zh"]));
    assert_eq!(body_json["shown"], json!(["zh", "en"]));
    assert_eq!(body_json["terms"], json!(["RecoveredTerm"]));
    assert_eq!(hold.files.len(), 1);
}
