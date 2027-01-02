//! Filing to a city's archive, end to end: the app, signed in, files a recording to a stand-in
//! city on a port of this machine, a Zu host as record.md, query.md and blob.md describe it.

use crate::hub::{App, ME, STORE, config, shelf, signed_in};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate, matchers::any};
use zu::{Blob, Cid, Codec, Held, PublicKey, Query, Record, SecretKey, Value};
use zutalk_core::app::proto::{Command, Progress, RecordingView};
use zutalk_core::capture::clock::{Block, Wide, wall_ms};
use zutalk_core::capture::codec::{Format, named};
use zutalk_core::capture::tape;
use zutalk_core::id::keys::{self, Me};
use zutalk_core::live::lines::Line;
use zutalk_core::out::city::{self, CITY_QUEUE_PARTS, Filer, Filing};
use zutalk_core::record::shelf::{
    About, FILING, LINE, NOTE, RECORDING, Recording, SPEAKER, Said, Words,
};
use zutalk_core::rt::stats::Stats;
use zutalk_core::rt::supervise::{AGAIN_MS, Tree};

const CITY: &str = "did:zu:citycitycitycitycitycity";
const ORGANIZER: &str = "did:zu:hosthosthosthosthosthost";
const NOW: i64 = 1_800_000_000_000;

fn key(by: &str) -> SecretKey {
    SecretKey::from_seed(&[if by == ME { 5 } else { 7 }; 32])
}

/// A recording kept here as the app keeps one: its text in two languages, a speaker's name, a
/// note, and `ms` of audio whose every sample says when it was taken, in tenths of a second.
fn recording(data: &Path, ms: u32) -> String {
    let id = records(data, ms);
    let mut tape =
        tape::Writer::create(&data.join("tape").join(&id), &keys::derive("tape", &id).unwrap())
            .unwrap();
    for t in 0..ms / 100 {
        tape.append(&Block { wide: None, t_ms: t * 100, pcm: vec![t as i16; 1600] }).unwrap();
    }
    id
}

/// The same recording taped in `format` (a wide tier) from two sources, and their 48 kHz frames
/// (microphone, computer): a sound that never repeats, so a part that starts in the wrong place
/// does not match.
fn recording_in(data: &Path, ms: u32, format: &'static Format) -> (String, Vec<[f32; 2]>) {
    let id = records(data, ms);
    let tape_key = keys::derive("tape", &id).unwrap();
    let mut reel = (tape::reels())(&data.join("tape").join(&id), &tape_key, format).unwrap();
    let mut sent = Vec::new();
    for t in 0..ms / 100 {
        let samples: Vec<f32> = (0..4_800)
            .flat_map(|i| {
                let k = (t * 4_800 + i) as f32;
                [0.3 * (k * 0.013 + (k * 0.0001).sin() * 3.0).sin(), 0.2 * (k * 0.007).cos()]
            })
            .map(|s| (s * 8_388_608.0).round() / 8_388_608.0)
            .collect();
        sent.extend(samples.chunks_exact(2).map(|frame| [frame[0], frame[1]]));
        let pcm: Vec<i16> = (0..1_600)
            .map(|i| {
                let base = i * 6;
                let mixed = samples[base] + samples[base + 1];
                (mixed * 32_767.0).round().clamp(-32_768.0, 32_767.0) as i16
            })
            .collect();
        let wide = Wide { rate_hz: 48_000, sources: 2, samples };
        let block = Block { t_ms: t * 100, pcm, wide: Some(Arc::new(wide)) };
        reel.append(&block).unwrap();
    }
    reel.sync().unwrap();
    (id, sent)
}

/// The recording's records, without its audio.
fn records(data: &Path, ms: u32) -> String {
    let (id, shelf) = (format!("{NOW:011x}00000007"), shelf(data));
    let (spoken, shown) = (vec!["en".into()], vec!["en".into(), "th".into()]);
    let about = About {
        started: NOW,
        length_ms: ms,
        title: "Budget".into(),
        spoken,
        shown,
        take: 1,
        ..About::default()
    };
    shelf.put(&id, RECORDING, &[(id.clone(), Some(about))], NOW).unwrap();
    let line = |n: u32, text: &str, th: &str| {
        let translations = [("th".to_owned(), th.to_owned())].into();
        let (speaker, language, text) = ("1".into(), "en".into(), text.into());
        let line = Line {
            t0: n * 1000,
            t1: n * 1000 + 900,
            speaker,
            language,
            text,
            translations,
            incomplete: false,
        };
        (format!("{id}.1.{n:05}"), Some(Said { line, via: BTreeMap::new() }))
    };
    shelf.put(&id, LINE, &[line(0, "Hello", "สวัสดี"), line(1, "Thanks", "ขอบคุณ")], NOW).unwrap();
    shelf
        .put(&id, SPEAKER, &[(format!("{id}.1"), Some(Words { text: "Chair".into() }))], NOW)
        .unwrap();
    shelf.put(&id, NOTE, &[(id.clone(), Some(Words { text: "Only mine".into() }))], NOW).unwrap();
    id
}

/// A city: a Zu host on a port of this machine. It confirms its DID, answers queries, takes
/// records signed by whom they say and meant for it, and the files its current records name.
/// What `refuse` names gets that answer instead: a type a word, or `audio` or `text` (the files
/// of that kind) or `query` (every reading of its records) a status.
#[derive(Clone, Default)]
struct City(Arc<Mutex<Hold>>);

#[derive(Default)]
struct Hold {
    held: Held,
    paginate: bool,
    files: BTreeMap<Cid, Vec<u8>>,
    refuse: Option<(&'static str, &'static str)>,
    gate: Option<Arc<(Mutex<bool>, std::sync::Condvar)>>,
}

struct PostGate(Arc<(Mutex<bool>, std::sync::Condvar)>);

impl Drop for PostGate {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.0;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }
}

impl Hold {
    /// The records the paths refer to, with their bodies.
    fn current(&self, query: &Query) -> Held {
        let paths = zu::record::paths(&self.held.records).into_values();
        let current = paths.filter_map(|records| records.first().copied().cloned());
        let records: Vec<Record> =
            current.filter(|r| r.body.is_some() && query.matches(r)).collect();
        let body = |r: &Record| Some((r.body?, self.held.bodies.get(&r.body?)?.clone()));
        Held { bodies: records.iter().filter_map(body).collect(), records }
    }
}

impl Respond for City {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        if request.method.as_str() == "POST"
            && let Some(gate) = self.0.lock().unwrap().gate.take()
        {
            let (lock, cvar) = &*gate;
            let mut open = lock.lock().unwrap();
            while !*open {
                open = cvar.wait(open).unwrap();
            }
        }
        let mut hold = self.0.lock().unwrap();
        crate::common::capture_archive_request(request);
        let (method, path) = (request.method.as_str(), request.url.path());
        let param = |name: &str| {
            request.url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned())
        };
        match (method, path) {
            ("GET", "/.well-known/zu-did") => ResponseTemplate::new(200).set_body_string(CITY),
            ("GET", "/.well-known/zu-recs") if matches!(hold.refuse, Some(("query", _))) => {
                let status = hold.refuse.map_or("503", |(_, status)| status);
                ResponseTemplate::new(status.parse::<u16>().unwrap())
            }
            ("GET", "/.well-known/zu-recs") => {
                let (by, to, ty, key) = (param("by"), param("to"), param("type"), param("key"));
                let mut held = hold.current(&Query { by, to, ty, key, ..Query::default() });
                let mut next = None;
                if hold.paginate {
                    let offset = param("from").map(|n| n.parse::<usize>().unwrap()).unwrap_or(0);
                    next = (offset + 1 < held.records.len()).then(|| (offset + 1).to_string());
                    held.records = held.records.into_iter().skip(offset).take(1).collect();
                    held.bodies.retain(|cid, _| held.records.iter().any(|r| r.body == Some(*cid)));
                }
                ResponseTemplate::new(200).set_body_bytes(zu::query::answer(&held, next.as_deref()))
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
                    let word = match hold.refuse {
                        Some((ty, word)) if ty == record.path.ty => word,
                        _ if signed.is_err() || record.to.as_deref() != Some(CITY) => "bad",
                        _ => "ok",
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
                    path.strip_prefix("/.well-known/zu-blob/").map(str::parse::<Cid>)
                else {
                    return ResponseTemplate::new(404);
                };
                let named = hold
                    .current(&Query::default())
                    .bodies
                    .values()
                    .flat_map(zu::blob::refs)
                    .find(|b| b.cid == cid);
                let kind = named
                    .as_ref()
                    .map(|b| if b.mime.starts_with("audio/") { "audio" } else { "text" });
                match hold.refuse {
                    Some((refused, status)) if Some(refused) == kind => {
                        ResponseTemplate::new(status.parse::<u16>().unwrap())
                    }
                    _ if named.is_none() => ResponseTemplate::new(403),
                    _ if zu::blob::check(&cid, &request.body).is_err() => {
                        ResponseTemplate::new(400)
                    }
                    _ => {
                        hold.files.insert(cid, request.body.clone());
                        ResponseTemplate::new(200)
                    }
                }
            }
            _ => ResponseTemplate::new(404),
        }
    }
}

impl City {
    async fn open() -> (City, MockServer) {
        let (city, server) = (City::default(), MockServer::start().await);
        Mock::given(any()).respond_with(city.clone()).mount(&server).await;
        (city, server)
    }

    /// Holds the next `POST` in flight until the returned guard is dropped, so transient
    /// `State.filing` progress is deterministically observable on `Outlet.state`.
    fn hold_next_post(&self) -> PostGate {
        let pair = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        self.0.lock().unwrap().gate = Some(pair.clone());
        PostGate(pair)
    }

    /// An event in its calendar, by its organizer: its path.
    fn event(&self, name: &str, body: serde_json::Value) -> String {
        self.put(ORGANIZER, "ev/event", name, NOW, [], body);
        zu::Path::new(ORGANIZER, "ev/event", name).unwrap().to_string()
    }

    fn put(
        &self,
        by: &str,
        ty: &str,
        name: &str,
        at: i64,
        prev: impl IntoIterator<Item = Cid>,
        body: serde_json::Value,
    ) -> Cid {
        let body = Value::from_json(&body.to_string()).unwrap();
        let cid = Cid::of(Codec::Drisl, &body.encode());
        let path = zu::Path::new(by, ty, name).unwrap();
        let record = Record::sign(&key(by), path, Some(cid), prev, at, Some(CITY)).unwrap();
        let id = record.cid();
        let mut hold = self.0.lock().unwrap();
        hold.held.records.push(record);
        hold.held.bodies.insert(cid, body);
        id
    }

    fn coordinator(&self, by: &str) -> Cid {
        let member = json!({"who":by, "kind":"resident", "ok":true});
        let join = self.put(by, "city/role", "join", NOW - 3, [], member.clone());
        let enter = self.put(CITY, "city/role", "admit", NOW - 2, [join], member);
        self.put(
            CITY,
            "city/role",
            "grant",
            NOW - 1,
            [enter],
            json!({"who":by, "kind":"coordinator", "ok":true}),
        )
    }

    /// The bodies of the records the city holds now at the paths of `key` (the take's, and its
    /// note's `tape-<key>`), by type and key.
    fn bodies(&self, key: &str) -> BTreeMap<(String, String), serde_json::Value> {
        let held =
            self.0.lock().unwrap().current(&Query { by: Some(ME.into()), ..Query::default() });
        let body = |r: &Record| {
            serde_json::from_str(&held.bodies[&r.body.unwrap()].to_json().unwrap()).unwrap()
        };
        let ours = held.records.iter().filter(|r| r.path.key.ends_with(key));
        ours.map(|r| ((r.path.ty.clone(), r.path.key.clone()), body(r))).collect()
    }
}

fn filed(rec: Option<&RecordingView>) -> Option<&Filing> {
    rec?.filed.as_ref().filter(|f| !f.state.is_empty())
}

#[test]
fn a_city_is_named_by_its_domain_or_by_a_port_of_this_machine() {
    assert_eq!(city::origin(" pol.4seas.org/ "), Ok("https://pol.4seas.org".into()));
    assert_eq!(city::origin("https://Pol.4seas.org"), Ok("https://pol.4seas.org".into()));
    assert_eq!(city::origin("http://127.0.0.1:8080"), Ok("http://127.0.0.1:8080".into()));
    for not in ["http://pol.4seas.org", "pol.example", "localhost", "http://localhost:x", "a b", ""]
    {
        assert_eq!(city::origin(not), Err("city.address"), "{not}");
    }
}

#[test]
fn what_goes_is_the_persons_own_records_meant_for_the_city_and_never_the_note() {
    let _store = STORE.blocking_lock();
    signed_in();
    let data = tempfile::tempdir().unwrap();
    let id = recording(data.path(), 1_000);
    let read = shelf(data.path()).read(&id).unwrap().unwrap();
    let me = Me { did: ME.into(), key: Arc::new(key(ME)) };
    let filing = Filing {
        did: CITY.into(),
        event: "zu://did:zu:organizer/ev/event/e1".into(),
        key: "f".repeat(32),
        ..Filing::default()
    };
    let file = Blob::of(b"RIFF", "audio/wav").unwrap();
    let papers = city::records(&me, &filing, &read, &[(0, file.clone())], NOW).unwrap();
    let held = &papers.held;
    let keys: Vec<_> =
        held.records.iter().map(|r| (r.path.ty.as_str(), r.path.key.clone())).collect();
    assert_eq!(
        keys,
        [("tape/take", filing.key.clone()), ("arc/item", format!("tape-{}", filing.key))]
    );
    for (n, record) in held.records.iter().enumerate() {
        assert_eq!(
            (record.path.by.as_str(), record.to.as_deref(), record.at),
            (ME, Some(CITY), NOW + n as i64)
        );
        record.verify(|_, pubkey, _| *pubkey == key(ME).public(), |_| None).unwrap();
    }
    let mut text: Vec<String> = held.bodies.values().map(|body| body.to_json().unwrap()).collect();
    text.extend(papers.texts.iter().map(|(_, bytes)| String::from_utf8(bytes.clone()).unwrap()));
    assert!(text.iter().all(|body| !body.contains("Only mine") && !body.contains(&id)), "{text:?}");
    let take = &held.bodies[&held.records[0].body.unwrap()];
    let mut named = vec![file];
    named.extend(papers.texts.iter().map(|(blob, _)| blob.clone()));
    assert_eq!(zu::blob::refs(take), named, "{take:?}");
    assert_eq!(papers.texts.len(), 3);
}

/// A line as these tests give it: when it starts and ends, who, what, and its translations.
type Spoken<'a> = (u32, u32, &'a str, &'a str, &'a [(&'a str, &'a str)]);

fn lines(id: &str, said: &[Spoken]) -> Vec<(String, Said)> {
    let line =
        |n: usize, &(t0, t1, speaker, text, tr): &(u32, u32, &str, &str, &[(&str, &str)])| {
            let translations = tr.iter().map(|(l, t)| ((*l).to_owned(), (*t).to_owned())).collect();
            let line = Line {
                t0,
                t1,
                speaker: speaker.into(),
                language: "en".into(),
                text: text.into(),
                translations,
                incomplete: false,
            };
            (format!("{id}.1.{n:05}"), Said { line, via: BTreeMap::new() })
        };
    said.iter().enumerate().map(|(n, s)| line(n, s)).collect()
}

fn made(
    filing_title: &str,
    title: &str,
    length_ms: u32,
    lines: Vec<(String, Said)>,
    speakers: &[(&str, &str)],
) -> (Filing, Recording) {
    let about = About { started: NOW, length_ms, title: title.into(), take: 1, ..About::default() };
    let speakers = speakers.iter().map(|(l, n)| ((*l).to_owned(), (*n).to_owned())).collect();
    let id = format!("{NOW:011x}00000042");
    let recording =
        Recording { id, about, lines, speakers, note: String::new(), notes: Vec::new() };
    let filing = Filing {
        did: CITY.into(),
        event: format!("zu://{ORGANIZER}/ev/event/e1"),
        title: filing_title.into(),
        key: "d".repeat(32),
        ..Filing::default()
    };
    (filing, recording)
}

fn json_of(body: &Value) -> serde_json::Value {
    serde_json::from_str(&body.to_json().unwrap()).unwrap()
}

#[test]
fn the_take_names_its_event_parts_speakers_and_text_files_as_pol_reads_them() {
    let id = format!("{NOW:011x}00000042");
    let said = lines(
        &id,
        &[
            (0, 900, "1", "Hello", &[("th", "สวัสดี")]),
            (1_000, 1_800, "1", "   ", &[]),
            (2_000, 2_500, "2", "Ça va \"bien\"", &[("th", "สบายดี"), ("zh", "你好")]),
        ],
    );
    let long = format!("{}😀", "会".repeat(79));
    let (filing, recording) =
        made(&long, "Budget", 304_000, said, &[("1", "Chair"), ("2", &"n".repeat(50))]);
    let me = Me { did: ME.into(), key: Arc::new(key(ME)) };
    let (a, b) =
        (Blob::of(b"RIFF-a", "audio/wav").unwrap(), Blob::of(b"RIFF-b", "audio/wav").unwrap());
    let audio = [(0, a.clone()), (300_000, b.clone())];
    let papers = city::records(&me, &filing, &recording, &audio, NOW).unwrap();
    let held = &papers.held;
    let take = json_of(&held.bodies[&held.records[0].body.unwrap()]);
    let note = json_of(&held.bodies[&held.records[1].body.unwrap()]);

    let title = "会".repeat(79);
    assert_eq!(take["event"], format!("{ORGANIZER}~e1"));
    assert_eq!(take["title"], title);
    assert_eq!((take["start"].as_i64(), take["end"].as_i64()), (Some(NOW), Some(NOW + 304_000)));
    assert_eq!(take["mime"], "audio/wav");
    let parts = take["parts"].as_array().unwrap();
    let want = [(0, &a, 0, 300_000), (1, &b, 300_000, 4_000)];
    assert_eq!(parts.len(), 2);
    for (part, (n, blob, t0, dur)) in parts.iter().zip(want) {
        assert_eq!(part["n"], n);
        assert_eq!(part["file"], blob.cid.to_string());
        assert_eq!(part["size"], blob.size);
        assert_eq!((part["t0"].as_u64(), part["dur"].as_u64()), (Some(t0), Some(dur)));
        assert_eq!((part["mime"].as_str(), part["lv"].as_str()), (Some("audio/wav"), Some("")));
        assert_eq!(part["blob"], json_of(&blob.value()));
    }
    assert_eq!(
        take["speakers"],
        json!([{ "sp": "1", "name": "Chair" }, { "sp": "2", "name": "n".repeat(40) }])
    );

    let transcript = r#"{"segs":[{"t":0,"d":900,"sp":"1","text":"Hello"},{"t":2000,"d":500,"sp":"2","text":"Ça va \"bien\""}]}"#;
    let english =
        r#"{"lang":"en","segs":[{"t":0,"text":"Hello"},{"t":2000,"text":"Ça va \"bien\""}]}"#;
    let thai = r#"{"lang":"th","segs":[{"t":0,"text":"สวัสดี"},{"t":2000,"text":"สบายดี"}]}"#;
    let chinese = r#"{"lang":"zh","segs":[{"t":2000,"text":"你好"}]}"#;
    let files: Vec<(&str, &[u8])> =
        papers.texts.iter().map(|(blob, bytes)| (blob.mime.as_str(), bytes.as_slice())).collect();
    assert_eq!(
        files,
        [
            ("application/json", transcript.as_bytes()),
            ("application/json", english.as_bytes()),
            ("application/json", thai.as_bytes()),
            ("application/json", chinese.as_bytes())
        ]
    );
    for (blob, bytes) in &papers.texts {
        assert_eq!((blob.cid, blob.size), (Cid::of(Codec::Raw, bytes), bytes.len() as u64));
    }
    let entry = |(blob, _): &(Blob, Vec<u8>)| json!({ "file": blob.cid.to_string(), "size": blob.size, "blob": json_of(&blob.value()) });
    assert_eq!(take["text"], entry(&papers.texts[0]));
    let mut en = entry(&papers.texts[1]);
    en["lang"] = json!("en");
    let mut th = entry(&papers.texts[2]);
    th["lang"] = json!("th");
    let mut zh = entry(&papers.texts[3]);
    zh["lang"] = json!("zh");
    assert_eq!(take["translations"], json!([en, th, zh]));

    assert_eq!(
        note,
        json!({
            "kind": "note",
            "title": format!("录音 · {title}"),
            "text": "时长 05:04",
            "event": format!("{ORGANIZER}~e1"),
            "tags": ["录制"]
        })
    );
}

#[test]
fn bilingual_editions_combine_spoken_lines_with_cross_language_translations() {
    let id = format!("{NOW:011x}00000043");
    let entry = |n: usize, t0: u32, t1: u32, language: &str, text: &str, tr: &[(&str, &str)]| {
        let translations = tr.iter().map(|(l, s)| ((*l).to_owned(), (*s).to_owned())).collect();
        let line = Line {
            t0,
            t1,
            speaker: "1".into(),
            language: language.into(),
            text: text.into(),
            translations,
            incomplete: false,
        };
        (format!("{id}.1.{n:05}"), Said { line, via: BTreeMap::new() })
    };
    let said = vec![
        entry(0, 0, 900, "en", "Posture shapes the spine.", &[("zh", "体态塑造脊柱。")]),
        entry(1, 1_000, 1_800, "zh", "大家能听到吗？", &[("en", "Can everyone hear me?")]),
        entry(2, 2_000, 3_200, "en", "Ergonomics reduces strain.", &[("zh", "人体工学减少劳损。")]),
        entry(3, 3_500, 4_100, "fr", "Merci.", &[("en", "Thank you."), ("zh", "谢谢。")]),
    ];
    let (filing, mut recording) = made("Day 1", "Ergonomics", 5_000, said, &[("1", "Speaker")]);
    recording.about.shown = vec!["en".into(), "zh".into()];
    let me = Me { did: ME.into(), key: Arc::new(key(ME)) };
    let papers = city::records(&me, &filing, &recording, &[], NOW).unwrap();
    let take = json_of(&papers.held.bodies[&papers.held.records[0].body.unwrap()]);
    let trs = take["translations"].as_array().unwrap();
    let langs: Vec<&str> = trs.iter().map(|x| x["lang"].as_str().unwrap()).collect();
    assert_eq!(langs, ["en", "zh"]);

    let by_cid: BTreeMap<String, String> = papers
        .texts
        .iter()
        .map(|(blob, bytes)| (blob.cid.to_string(), String::from_utf8(bytes.clone()).unwrap()))
        .collect();
    let en: serde_json::Value =
        serde_json::from_str(&by_cid[trs[0]["file"].as_str().unwrap()]).unwrap();
    let zh: serde_json::Value =
        serde_json::from_str(&by_cid[trs[1]["file"].as_str().unwrap()]).unwrap();
    assert_eq!(
        en,
        json!({
            "lang": "en",
            "segs": [
                { "t": 0, "text": "Posture shapes the spine." },
                { "t": 1_000, "text": "Can everyone hear me?" },
                { "t": 2_000, "text": "Ergonomics reduces strain." },
                { "t": 3_500, "text": "Thank you." }
            ]
        })
    );
    assert_eq!(
        zh,
        json!({
            "lang": "zh",
            "segs": [
                { "t": 0, "text": "体态塑造脊柱。" },
                { "t": 1_000, "text": "大家能听到吗？" },
                { "t": 2_000, "text": "人体工学减少劳损。" },
                { "t": 3_500, "text": "谢谢。" }
            ]
        })
    );
}

#[test]
fn a_title_is_cut_by_utf16_length_and_long_recordings_keep_their_minutes() {
    let (filing, recording) = made("", &"😀".repeat(70), 3 * 3_600_000 + 5_000, Vec::new(), &[]);
    let me = Me { did: ME.into(), key: Arc::new(key(ME)) };
    let papers = city::records(&me, &filing, &recording, &[], NOW).unwrap();
    let held = &papers.held;
    let take = json_of(&held.bodies[&held.records[0].body.unwrap()]);
    let note = json_of(&held.bodies[&held.records[1].body.unwrap()]);
    assert_eq!(take["title"], "😀".repeat(40));
    assert_eq!(note["title"], format!("录音 · {}", "😀".repeat(40)));
    assert_eq!(note["text"], "时长 180:05");
}

#[test]
fn without_audio_or_lines_the_take_says_only_what_there_is() {
    let id = format!("{NOW:011x}00000042");
    let said = lines(&id, &[(0, 900, "1", "Hello", &[])]);
    let (filing, recording) = made("Town hall", "Budget", 1_000, said, &[]);
    let me = Me { did: ME.into(), key: Arc::new(key(ME)) };
    let papers = city::records(&me, &filing, &recording, &[], NOW).unwrap();
    let held = &papers.held;
    let types: Vec<&str> = held.records.iter().map(|r| r.path.ty.as_str()).collect();
    assert_eq!(types, ["tape/take", "arc/item"]);
    let take = json_of(&held.bodies[&held.records[0].body.unwrap()]);
    for absent in ["parts", "mime", "speakers", "translations"] {
        assert!(take.get(absent).is_none(), "{absent}: {take}");
    }
    assert_eq!(papers.texts.len(), 1);
    assert_eq!(take["text"]["file"], papers.texts[0].0.cid.to_string());
    assert_eq!(take["title"], "Town hall");

    let (filing, recording) = made(" ", "Budget", 1_000, Vec::new(), &[]);
    let papers = city::records(&me, &filing, &recording, &[], NOW).unwrap();
    let take = json_of(&papers.held.bodies[&papers.held.records[0].body.unwrap()]);
    assert!(take.get("text").is_none() && papers.texts.is_empty(), "{take}");
    assert_eq!(take["title"], "Budget");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recording_goes_to_an_event_of_the_city_with_its_audio_and_again_without() {
    let _store = STORE.lock().await;
    signed_in();
    let (city, server) = City::open().await;
    let event = city.event("e1", json!({ "title": "Provisional event", "start": NOW - 90_000 }));
    city.coordinator(ME);
    city.put(
        ME,
        "ev/edit",
        &format!("{ORGANIZER}~e1"),
        NOW + 1,
        [],
        json!({ "title": "Quarterly review", "start": NOW - 60_000 }),
    );
    city.event("e2", json!({ "start": NOW })); // no title: it cannot be chosen
    let data = tempfile::tempdir().unwrap();
    let id = recording(data.path(), 300_000 + 4_000);
    let mut app = App::with(config(data.path()));
    app.wait_library(|rows| rows.len() == 1).await;
    // Filed nowhere yet: there is no city to file to, and what is no city's address is said.
    app.send(Command::File { id: id.clone(), event: event.clone(), audio: true });
    app.notice("city.none").await;
    app.send(Command::City { address: "not a city".into() });
    app.notice("city.address").await;
    let silent = MockServer::start().await;
    app.send(Command::City { address: silent.uri() });
    app.notice("city.unknown").await;
    app.send(Command::City { address: server.uri() });
    let calendar = app.wait_calendar(|c| c.is_some()).await.unwrap();
    assert_eq!((calendar.did.as_str(), calendar.events.len()), (CITY, 1));
    assert_eq!(
        (calendar.events[0].path.as_str(), calendar.events[0].title.as_str()),
        (event.as_str(), "Quarterly review")
    );
    // Filed with its audio: the records first, then two files, each part of the audio as WAV.
    let release = city.hold_next_post();
    app.send(Command::File { id: id.clone(), event: event.clone(), audio: true });
    app.wait_progress(|p| p.file.as_ref().is_some_and(|w| w.id == id)).await;
    drop(release);
    app.notice("city.filed").await;
    app.wait_progress(|p| p.file.is_none()).await;
    let rec = app.wait_recording(&id, |r| filed(r).is_some()).await;
    let filing = filed(rec.as_ref()).unwrap().clone();
    assert_eq!(
        (filing.state.as_str(), filing.audio, filing.did.as_str()),
        ("city.filed", true, CITY)
    );
    assert_eq!(
        (filing.title.as_str(), filing.event.as_str()),
        ("Quarterly review", event.as_str())
    );
    assert!(!filing.key.contains(&id) && filing.key.len() == 32);
    let bodies = city.bodies(&filing.key);
    assert_eq!(bodies.len(), 2, "{:?}", bodies.keys());
    let take = &bodies[&("tape/take".into(), filing.key.clone())];
    let event_ref = event.strip_prefix("zu://").unwrap().replace("/ev/event/", "~");
    assert_eq!(
        (take["title"].as_str(), take["event"].as_str(), take["start"].as_i64()),
        (Some("Quarterly review"), Some(&*event_ref), Some(NOW))
    );
    assert_eq!(take["speakers"], json!([{ "sp": "1", "name": "Chair" }]));
    let note = &bodies[&("arc/item".into(), format!("tape-{}", filing.key))];
    assert_eq!(
        (note["kind"].as_str(), note["event"].as_str(), note["text"].as_str()),
        (Some("note"), Some(&*event_ref), Some("时长 05:04"))
    );
    let parts = take["parts"].as_array().unwrap();
    assert_eq!(parts.iter().map(|p| p["t0"].as_u64().unwrap()).collect::<Vec<_>>(), [0, 300_000]);
    let files = city.0.lock().unwrap().files.clone();
    assert_eq!(files.len(), 5);
    let named = |entry: &serde_json::Value| -> Vec<u8> {
        files[&entry["file"].as_str().unwrap().parse::<Cid>().unwrap()].clone()
    };
    assert_eq!(
        String::from_utf8(named(&take["text"])).unwrap(),
        r#"{"segs":[{"t":0,"d":900,"sp":"1","text":"Hello"},{"t":1000,"d":900,"sp":"1","text":"Thanks"}]}"#
    );
    assert_eq!(
        String::from_utf8(named(&take["translations"][0])).unwrap(),
        r#"{"lang":"en","segs":[{"t":0,"text":"Hello"},{"t":1000,"text":"Thanks"}]}"#
    );
    assert_eq!(
        String::from_utf8(named(&take["translations"][1])).unwrap(),
        r#"{"lang":"th","segs":[{"t":0,"text":"สวัสดี"},{"t":1000,"text":"ขอบคุณ"}]}"#
    );
    for (part, (t0, blocks)) in parts.iter().zip([(0, 3_000), (3_000, 40)]) {
        let cid: Cid = part["file"].as_str().unwrap().parse().unwrap();
        let wav = &files[&cid];
        assert_eq!((&wav[..4], wav.len()), (&b"RIFF"[..], 44 + blocks * 3_200));
        assert_eq!(i16::from_le_bytes([wav[44], wav[45]]), t0 as i16); // where the part starts
    }
    // Filed again without its audio: what goes now replaces what went, and names no file.
    app.send(Command::File { id: id.clone(), event: event.clone(), audio: false });
    app.notice("city.filed").await;
    app.wait_progress(|p| p.file.is_none()).await;
    let rec = app.wait_recording(&id, |r| filed(r).is_some_and(|f| !f.audio)).await;
    assert_eq!(filed(rec.as_ref()).unwrap().key, filing.key);
    let take = &city.bodies(&filing.key)[&("tape/take".into(), filing.key.clone())];
    assert!(take.get("parts").is_none() && take.get("mime").is_none(), "{take}");
    assert!(take["text"]["file"].is_string(), "{take}");
}

#[tokio::test(flavor = "multi_thread")]
async fn each_refusal_is_said_and_kept_and_the_audio_alone_can_be_refused() {
    let _store = STORE.lock().await;
    signed_in();
    let (city, server) = City::open().await;
    let event = city.event("e1", json!({ "title": "Open mic" }));
    let data = tempfile::tempdir().unwrap();
    let id = recording(data.path(), 2_000);
    let mut app = App::with(config(data.path()));
    app.wait_library(|rows| rows.len() == 1).await;
    app.send(Command::City { address: server.uri() });
    app.wait_calendar(|c| c.is_some()).await;
    let refused = [
        (("tape/take", "full"), "city.full"),
        (("arc/item", "bad"), "city.bad"),
        (("tape/take", "nope"), "city.deny"),
        (("text", "403"), "city.deny"),
        (("text", "413"), "city.big"),
        (("audio", "413"), "city.audio.big"),
        (("audio", "403"), "city.audio.deny"),
    ];
    for (refuse, code) in refused {
        city.0.lock().unwrap().refuse = Some(refuse);
        app.send(Command::File { id: id.clone(), event: event.clone(), audio: true });
        app.notice(code).await;
        app.wait_progress(|p| p.file.is_none()).await;
        app.wait_recording(&id, |r| filed(r).is_some_and(|f| f.state == code)).await;
    }
    // An event taken out of the calendar since it was read takes nothing.
    city.0.lock().unwrap().refuse = None;
    city.0.lock().unwrap().held.records.retain(|r| r.path.ty != "ev/event");
    app.send(Command::File { id: id.clone(), event, audio: true });
    app.notice("city.event.gone").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn interrupted_filing_requires_review_and_a_new_explicit_audio_choice() {
    let _store = STORE.lock().await;
    signed_in();
    let (city, server) = City::open().await;
    let event = city.event("e1", json!({ "title": "Open mic" }));
    let data = tempfile::tempdir().unwrap();
    let id = recording(data.path(), 2_000);
    let key = "a".repeat(32);
    let owed = Filing {
        city: server.uri(),
        did: CITY.into(),
        event: event.clone(),
        title: "Open mic".into(),
        audio: true,
        key: key.clone(),
        state: String::new(),
    };
    shelf(data.path()).put("", FILING, &[(id.clone(), Some(owed))], NOW).unwrap();
    let mut app = App::with(config(data.path()));

    let rec = app.wait_recording(&id, |r| filed(r).is_some_and(|f| !f.state.is_empty())).await;
    let interrupted = filed(rec.as_ref()).unwrap();
    assert_eq!(interrupted.state, "city.interrupted");
    assert!(!interrupted.audio);
    assert_eq!(interrupted.key, key);
    assert!(city.bodies(&key).is_empty());
    assert!(city.0.lock().unwrap().files.is_empty());
    assert!(server.received_requests().await.unwrap().is_empty());

    app.send(Command::City { address: server.uri() });
    app.wait_calendar(|c| c.is_some()).await;
    app.send(Command::File { id: id.clone(), event, audio: false });
    app.notice("city.filed").await;
    let bodies = city.bodies(&key);
    assert_eq!(bodies.len(), 2);
    assert!(bodies[&("tape/take".into(), key)].get("parts").is_none());
    assert_eq!(city.0.lock().unwrap().files.len(), 3);
    let rec = app.wait_recording(&id, |r| filed(r).is_some()).await;
    assert_eq!(filed(rec.as_ref()).unwrap().state, "city.filed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_city_that_does_not_answer_is_said_and_a_busy_one_is_waited_for_in_the_open() {
    let _store = STORE.lock().await;
    signed_in();
    let (city, server) = City::open().await;
    let event = city.event("e1", json!({ "title": "Open mic" }));
    let data = tempfile::tempdir().unwrap();
    let id = recording(data.path(), 2_000);
    let mut app = App::with(config(data.path()));
    app.wait_library(|rows| rows.len() == 1).await;
    let nobody_listens = {
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://127.0.0.1:{}", taken.local_addr().unwrap().port())
    };
    app.send(Command::City { address: nobody_listens });
    app.notice("city.unreachable").await;
    assert!(app.calendar().await.is_none());
    app.send(Command::File { id: id.clone(), event: event.clone(), audio: false });
    app.notice("city.none").await;
    assert!(filed(app.recording(&id).await.as_ref()).is_none());

    app.send(Command::City { address: server.uri() });
    app.wait_calendar(|c| c.is_some()).await;
    city.0.lock().unwrap().refuse = Some(("text", "503"));
    app.send(Command::File { id: id.clone(), event, audio: false });
    let waiting = |p: &zutalk_core::app::proto::Progress| {
        p.file.as_ref().is_some_and(|w| w.id == id && w.step == "city.busy")
    };
    app.wait_progress(waiting).await;
    let rec = app.recording(&id).await.unwrap();
    assert_eq!(rec.filed.as_ref().map(|f| f.state.as_str()), Some(""));
    assert!(city.0.lock().unwrap().files.is_empty());
}

/// A filing of `id` waiting to try again because of `why`.
fn waits_for<'a>(id: &'a str, why: &'a str) -> impl Fn(&Progress) -> bool + 'a {
    move |p| p.file.as_ref().is_some_and(|w| w.id == id && w.step == why && w.retry_at_ms.is_some())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_filing_says_when_it_tries_again_and_tries_at_once_when_asked() {
    let _store = STORE.lock().await;
    signed_in();
    let (city, server) = City::open().await;
    let event = city.event("e1", json!({ "title": "Open mic" }));
    let data = tempfile::tempdir().unwrap();
    let id = recording(data.path(), 2_000);
    let mut app = App::with(config(data.path()));
    app.wait_library(|rows| rows.len() == 1).await;
    app.send(Command::RetryFile { id: id.clone() });
    app.notice("city.file.none").await;
    app.send(Command::CancelFile { id: id.clone() });
    app.notice("city.file.none").await;

    app.send(Command::City { address: server.uri() });
    app.wait_calendar(|c| c.is_some()).await;
    city.0.lock().unwrap().refuse = Some(("text", "503"));
    let asked = wall_ms() as i64;
    app.send(Command::File { id: id.clone(), event, audio: false });
    let waiting = app.wait_progress(waits_for(&id, "city.busy")).await;
    let retry_at = waiting.file.unwrap().retry_at_ms.unwrap();
    let heard = wall_ms() as i64;
    assert!(retry_at >= asked + AGAIN_MS as i64 && retry_at <= heard + AGAIN_MS as i64);
    assert!(city.0.lock().unwrap().files.is_empty());

    city.0.lock().unwrap().refuse = None;
    app.send(Command::RetryFile { id: id.clone() });
    app.notice_about("city.filed", &id).await;
    assert!((wall_ms() as i64) < retry_at, "the wait was skipped");
    app.wait_progress(|p| p.file.is_none()).await;
    let rec = app.wait_recording(&id, |r| filed(r).is_some()).await;
    assert_eq!(filed(rec.as_ref()).unwrap().state, "city.filed");
    assert_eq!(city.0.lock().unwrap().files.len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_filing_taken_back_before_the_city_took_anything_is_cancelled_and_can_go_again() {
    let _store = STORE.lock().await;
    signed_in();
    let (city, server) = City::open().await;
    let event = city.event("e1", json!({ "title": "Open mic" }));
    let data = tempfile::tempdir().unwrap();
    let id = recording(data.path(), 2_000);
    let mut app = App::with(config(data.path()));
    app.wait_library(|rows| rows.len() == 1).await;
    app.send(Command::City { address: server.uri() });
    app.wait_calendar(|c| c.is_some()).await;

    city.0.lock().unwrap().refuse = Some(("query", "503"));
    app.send(Command::File { id: id.clone(), event: event.clone(), audio: true });
    app.wait_progress(waits_for(&id, "city.busy")).await;
    app.send(Command::CancelFile { id: id.clone() });
    app.notice_about("city.cancelled", &id).await;
    app.wait_progress(|p| p.file.is_none() && p.queued_files == 0).await;
    let rec = app.wait_recording(&id, |r| filed(r).is_some()).await;
    let cancelled = filed(rec.as_ref()).unwrap().clone();
    assert_eq!((cancelled.state.as_str(), cancelled.audio), ("city.cancelled", false));
    assert!(city.bodies(&cancelled.key).is_empty(), "the city took no record of it");
    assert!(city.0.lock().unwrap().files.is_empty());
    app.send(Command::CancelFile { id: id.clone() });
    app.notice("city.file.none").await;

    city.0.lock().unwrap().refuse = None;
    app.send(Command::File { id: id.clone(), event, audio: true });
    app.notice_about("city.filed", &id).await;
    let rec = app.wait_recording(&id, |r| filed(r).is_some_and(|f| f.state == "city.filed")).await;
    let again = filed(rec.as_ref()).unwrap();
    assert_eq!((again.key.as_str(), again.audio), (cancelled.key.as_str(), true));
    let take = &city.bodies(&again.key)[&("tape/take".into(), again.key.clone())];
    assert_eq!(take["parts"].as_array().map(Vec::len), Some(1), "{take}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_filing_taken_back_after_the_city_took_only_part_of_its_records_does_not_say_nothing_went()
 {
    let _store = STORE.lock().await;
    signed_in();
    let (city, server) = City::open().await;
    let event = city.event("e1", json!({ "title": "Open mic" }));
    let data = tempfile::tempdir().unwrap();
    let id = recording(data.path(), 2_000);
    let mut app = App::with(config(data.path()));
    app.wait_library(|rows| rows.len() == 1).await;
    app.send(Command::City { address: server.uri() });
    app.wait_calendar(|c| c.is_some()).await;

    city.0.lock().unwrap().refuse = Some(("tape/take", "busy"));
    app.send(Command::File { id: id.clone(), event, audio: false });
    app.wait_progress(waits_for(&id, "city.busy")).await;
    app.send(Command::CancelFile { id: id.clone() });
    app.notice_about("city.cancelled.sent", &id).await;
    let rec = app.wait_recording(&id, |r| filed(r).is_some()).await;
    let cancelled = filed(rec.as_ref()).unwrap();
    assert_eq!(cancelled.state, "city.cancelled.sent");
    let held = city.bodies(&cancelled.key);
    assert_eq!(held.len(), 1, "the city took the note and not the take: {held:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_filing_taken_back_while_its_audio_goes_says_the_text_stays_in_the_open() {
    let _store = STORE.lock().await;
    signed_in();
    let (city, server) = City::open().await;
    let event = city.event("e1", json!({ "title": "Open mic" }));
    let data = tempfile::tempdir().unwrap();
    let id = recording(data.path(), 2_000);
    let mut app = App::with(config(data.path()));
    app.wait_library(|rows| rows.len() == 1).await;
    app.send(Command::City { address: server.uri() });
    app.wait_calendar(|c| c.is_some()).await;

    city.0.lock().unwrap().refuse = Some(("audio", "503"));
    app.send(Command::File { id: id.clone(), event: event.clone(), audio: true });
    app.wait_progress(waits_for(&id, "city.busy")).await;
    app.send(Command::CancelFile { id: id.clone() });
    app.notice_about("city.cancelled.sent", &id).await;
    let rec = app.wait_recording(&id, |r| filed(r).is_some()).await;
    let cancelled = filed(rec.as_ref()).unwrap().clone();
    assert_eq!((cancelled.state.as_str(), cancelled.audio), ("city.cancelled.sent", false));
    assert_eq!(city.bodies(&cancelled.key).len(), 2, "the take and its note are at the city");
    let texts = city.0.lock().unwrap().files.len();
    assert!(texts >= 1, "the transcript went before the audio");

    city.0.lock().unwrap().refuse = None;
    app.send(Command::File { id: id.clone(), event, audio: true });
    app.notice_about("city.filed", &id).await;
    let rec = app.wait_recording(&id, |r| filed(r).is_some_and(|f| f.state == "city.filed")).await;
    assert_eq!(filed(rec.as_ref()).unwrap().key, cancelled.key);
    assert_eq!(city.0.lock().unwrap().files.len(), texts + 1);
}

#[test]
fn a_filing_requires_an_explicit_audio_option() {
    let missing = json!({ "do": "File", "id": "rec", "event": "ev" });
    assert!(serde_json::from_value::<Command>(missing).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn reading_the_tape_is_a_named_task_and_its_queue_is_counted() {
    let _store = STORE.lock().await;
    signed_in();
    let seen = zutalk_log::capture(zutalk_log::Level::Info);
    let (city, server) = City::open().await;
    let event = city.event("e1", json!({ "title": "Named task" }));
    let data = tempfile::tempdir().unwrap();
    let id = recording(data.path(), 2_000);
    let _ = rustls::crypto::ring::default_provider().install_default();
    let filer = Filer {
        http: reqwest::Client::new(),
        me: Me { did: ME.into(), key: Arc::new(key(ME)) },
        shelf: Arc::new(shelf(data.path())),
        tapes: data.path().join("tape"),
    };
    let filing = Filing {
        city: server.uri(),
        did: CITY.into(),
        event,
        title: "Named task".into(),
        audio: true,
        key: "b".repeat(32),
        state: String::new(),
    };
    let stats = Stats::new();
    let tree = Tree::root("test", stats.clone());
    let said = city::file(&tree, &filer, &id, filing, |_| {}).await;
    assert_eq!(said, "city.filed");
    tree.wait().await;

    let starts = seen.of("task.start");
    assert!(
        starts.iter().any(|l| l.text("task") == Some("city.audio")),
        "expected task.start(city.audio), got {starts:?}"
    );
    let ends = seen.of("task.end");
    assert!(
        ends.iter().any(|l| l.text("task") == Some("city.audio") && l.text("code") == Some("done")),
        "expected task.end(city.audio, done), got {ends:?}"
    );
    let tally = stats.tally();
    let q = tally
        .queues
        .iter()
        .find(|q| q.name == "city.audio")
        .unwrap_or_else(|| panic!("expected city.audio queue in {:?}", tally.queues));
    assert!(q.sent > 0, "expected sent > 0, got {q:?}");
    assert!(
        q.deepest <= CITY_QUEUE_PARTS as u64,
        "expected deepest <= {CITY_QUEUE_PARTS}, got {q:?}"
    );
    assert_eq!(seen.refused(), 0);
}

#[test]
fn archive_types_table_matches_packed_records() {
    assert_eq!(city::ARCHIVE_TYPES.event, "ev/event");
    assert_eq!(city::ARCHIVE_TYPES.take, "tape/take");
    assert_eq!(city::ARCHIVE_TYPES.note, "arc/item");

    let id = format!("{NOW:011x}00000042");
    let said = lines(&id, &[(0, 500, "1", "Hi", &[])]);
    let (filing, recording) = made("Check", "Archive check", 1_000, said, &[("1", "Host")]);
    let me = Me { did: ME.into(), key: Arc::new(key(ME)) };
    let papers = city::records(&me, &filing, &recording, &[], NOW).unwrap();
    let types: Vec<&str> = papers.held.records.iter().map(|r| r.path.ty.as_str()).collect();
    assert_eq!(types, vec![city::ARCHIVE_TYPES.take, city::ARCHIVE_TYPES.note]);
}

#[tokio::test]
async fn calendar_uses_the_event_path_and_the_office_held_at_edit_time() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (city, server) = City::open().await;
    city.0.lock().unwrap().paginate = true;
    let path = city.event("talk", json!({"title":"Draft", "start":100}));
    city.event("second", json!({"title":"Other", "start":200}));
    let grant = city.coordinator(ME);
    let reference = format!("{ORGANIZER}~talk");
    city.put(ME, "ev/edit", &reference, NOW + 1, [], json!({"title":"Final", "start":300}));
    city.put(
        CITY,
        "city/role",
        "remove",
        NOW + 2,
        [grant],
        json!({"who":ME, "kind":"coordinator", "ok":false}),
    );
    city.put(
        ME,
        "ev/edit",
        &format!("{ORGANIZER}~second"),
        NOW + 3,
        [],
        json!({"title":"After leaving office", "start":400}),
    );
    city.put(
        "did:zu:visitor",
        "ev/edit",
        &reference,
        NOW + 4,
        [],
        json!({"title":"Unrelated edit", "start":500}),
    );
    city.put(
        ME,
        "ev/edit",
        &format!("{ME}~talk"),
        NOW + 1,
        [],
        json!({"title":"Same key, different creator", "start":600}),
    );
    let cal = city::calendar(&reqwest::Client::new(), &server.uri()).await.unwrap();
    assert_eq!(cal.events.len(), 2);
    assert_eq!(cal.events[0].title, "Other");
    assert_eq!(
        json!(cal.events[1]),
        json!({"path":path, "title":"Final", "start":300, "aliases":["Draft"]})
    );
}

#[tokio::test]
async fn calendar_projects_the_revised_interval_and_only_visible_names() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (city, server) = City::open().await;
    city.coordinator(ME);
    let path = city.event(
        "talk",
        json!({"title":"Draft", "start":100, "end":200, "place":"North", "tz":"UTC"}),
    );
    let reference = format!("{ORGANIZER}~talk");
    let prev =
        city.put(ORGANIZER, "ev/edit", &reference, NOW + 1, [], json!({"title":"Superseded"}));
    city.put(ORGANIZER, "ev/edit", &reference, NOW + 2, [prev], json!({"title":"Workshop"}));
    city.put(
        ME,
        "ev/edit",
        &reference,
        NOW + 3,
        [],
        json!({"title":"Panel", "start":86_390_000, "end":86_500_000, "place":"South", "tz":"Etc/UTC"}),
    );
    city.put("did:zu:visitor", "ev/edit", &reference, NOW + 4, [], json!({"title":"Visitor"}));
    let cal = city::calendar(&reqwest::Client::new(), &server.uri()).await.unwrap();
    assert_eq!(
        json!(cal.events),
        json!([{"path":path, "title":"Panel", "start":86_390_000, "end":86_500_000,
                "place":"South", "tz":"Etc/UTC", "aliases":["Draft","Workshop"]}])
    );
    let requests = server.received_requests().await.unwrap();
    assert!(requests.iter().all(|r| !r.url.query_pairs().any(|(k, _)| k == "all")));
}

#[tokio::test]
async fn calendar_keeps_restricted_and_withdrawn_names_out_of_search() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (city, server) = City::open().await;
    city.coordinator(ME);
    city.event("link", json!({"title":"Unlisted", "scope":"link"}));
    city.event("polis", json!({"title":"Members", "scope":"polis"}));
    let path = city.event("talk", json!({"title":"Private", "scope":"polis"}));
    let reference = format!("{ORGANIZER}~talk");
    let old = city.put(ORGANIZER, "ev/edit", &reference, NOW + 1, [], json!({"title":"Withdrawn"}));
    let edit = zu::Path::new(ORGANIZER, "ev/edit", &reference).unwrap();
    let remove = Record::sign(&key(ORGANIZER), edit, None, [old], NOW + 2, Some(CITY)).unwrap();
    city.0.lock().unwrap().held.records.push(remove);
    city.put(ME, "ev/edit", &reference, NOW + 3, [], json!({"title":"Open", "scope":"public"}));
    let cal = city::calendar(&reqwest::Client::new(), &server.uri()).await.unwrap();
    assert_eq!(json!(cal.events), json!([{"path":path, "title":"Open", "start":null}]));
}

#[tokio::test]
async fn calendar_omits_unknown_details_and_repeated_or_restored_names() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (city, server) = City::open().await;
    city.coordinator(ME);
    let unscheduled = city.event("any", json!({"title":"TBD", "place":" ", "tz":""}));
    let restored = city.event("back", json!({"title":"Draft", "start":100, "end":200}));
    let reference = format!("{ORGANIZER}~back");
    city.put(ORGANIZER, "ev/edit", &reference, NOW + 1, [], json!({"title":"Interim"}));
    city.put(ME, "ev/edit", &reference, NOW + 2, [], json!({"title":"Draft", "start":300}));
    let repeated = city
        .event("same", json!({"title":"Same", "start":400, "end":450, "place":"Hall", "tz":"UTC"}));
    let reference = format!("{ORGANIZER}~same");
    city.put(ORGANIZER, "ev/edit", &reference, NOW + 1, [], json!({"title":"Same"}));
    city.put(ME, "ev/edit", &reference, NOW + 2, [], json!({"title":"Last"}));
    let legacy = city.event("old", json!({"title":"Legacy", "start":500, "end":0}));
    let invalid = city.event("bad", json!({"title":"Past", "start":600, "end":"unknown"}));
    let cal = city::calendar(&reqwest::Client::new(), &server.uri()).await.unwrap();
    assert_eq!(
        json!(cal.events),
        json!([
            {"path":unscheduled, "title":"TBD", "start":null},
            {"path":restored, "title":"Draft", "start":300, "aliases":["Interim"]},
            {"path":repeated, "title":"Last", "start":400, "end":450, "place":"Hall", "tz":"UTC",
                "aliases":["Same"]},
            {"path":legacy, "title":"Legacy", "start":500},
            {"path":invalid, "title":"Past", "start":600}
        ])
    );
}

#[tokio::test]
async fn calendar_follows_host_changes_and_ignores_earlier_or_invalid_edits() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (city, server) = City::open().await;
    let reference = format!("{ORGANIZER}~talk");
    let path = city.event("talk", json!({"title":"Original", "start":100}));
    city.put(ORGANIZER, "ev/hosts", &reference, NOW + 1, [], json!({"hosts":[ME]}));
    city.put(ME, "ev/edit", &reference, NOW + 2, [], json!({"title":"Updated", "start":101}));
    city.put(ORGANIZER, "ev/edit", &reference, NOW + 3, [], json!({"title":"No longer hosting"}));
    city.put(
        "did:zu:visitor",
        "ev/hosts",
        &reference,
        NOW + 4,
        [],
        json!({"hosts":["did:zu:visitor"]}),
    );
    city.put("did:zu:visitor", "ev/edit", &reference, NOW + 5, [], json!({"title":"Not a host"}));
    for (name, at, edit) in [
        ("older", NOW - 1, json!({"title":"Before"})),
        ("blank", NOW + 1, json!({"title":"   "})),
        ("wrong", NOW + 2, json!({"title":"Wrong", "start":"tomorrow"})),
        ("end", NOW + 2, json!({"title":"Wrong", "start":100, "end":99})),
        ("bad-end", NOW + 2, json!({"title":"Wrong", "end":"later"})),
        ("overflow", NOW + 2, json!({"title":"Wrong", "start":8_640_000_000_000_001_i64})),
        ("bad-zone", NOW + 2, json!({"title":"Wrong", "tz":true})),
        ("bad-place", NOW + 2, json!({"title":"Wrong", "place":1})),
    ] {
        city.event(name, json!({"title":"Kept", "start":200}));
        city.put(ORGANIZER, "ev/edit", &format!("{ORGANIZER}~{name}"), at, [], edit);
    }
    let cal = city::calendar(&reqwest::Client::new(), &server.uri()).await.unwrap();
    assert_eq!(cal.events.len(), 9);
    assert_eq!(
        json!(cal.events[0]),
        json!({"path":path, "title":"Updated", "start":101, "aliases":["Original"]})
    );
    assert!(cal.events[1..].iter().all(|e| e.title == "Kept" && json!(e).get("aliases").is_none()));
}

#[tokio::test]
async fn calendar_applies_cancellation_and_restoration_after_the_latest_edit() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (city, server) = City::open().await;
    for (name, state) in [("gone", "removed"), ("cancel", "cancelled"), ("back", "live")] {
        city.event(name, json!({"title":"Original", "start":1, "cancelled":name=="back"}));
        city.put(
            ORGANIZER,
            "ev/edit",
            &format!("{ORGANIZER}~{name}"),
            NOW + 1,
            [],
            json!({"title":"Revised", "start":2, "state":state}),
        );
    }
    city.event("series", json!({"title":"Series", "kind":"season"}));
    city.event("group", json!({"title":"Group"}));
    city.put(
        ORGANIZER,
        "ev/edit",
        &format!("{ORGANIZER}~group"),
        NOW + 1,
        [],
        json!({"title":"Group of events", "kind":"season"}),
    );
    let cal = city::calendar(&reqwest::Client::new(), &server.uri()).await.unwrap();
    assert_eq!(cal.events.len(), 1);
    assert!(cal.events[0].path.ends_with("/back"));
    assert_eq!(cal.events[0].title, "Revised");
    assert!(json!(cal.events[0]).get("aliases").is_none());
}

#[tokio::test]
async fn calendar_allows_an_imported_host_only_while_their_account_is_linked() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (city, server) = City::open().await;
    city.coordinator(ME);
    let path = city.event(
        "import",
        json!({"title":"Original", "start":100, "src":{"id":"a"}, "srcHosts":[{"id":"h"}]}),
    );
    let host = "did:zu:speaker";
    let reference = format!("{ORGANIZER}~import");
    let link = |by, at, on| {
        city.put(by, "sola/account", "h", at, [], json!({"from":"source","who":host,"on":on}));
    };
    link(ME, NOW + 1, true);
    city.put(host, "ev/edit", &reference, NOW + 2, [], json!({"title":"Updated"}));
    city.put(ORGANIZER, "ev/edit", &reference, NOW + 3, [], json!({"title":"Importer"}));
    link(ORGANIZER, NOW + 4, false);
    let http = reqwest::Client::new();
    let cal = city::calendar(&http, &server.uri()).await.unwrap();
    assert_eq!(
        json!(cal.events),
        json!([{"path":path, "title":"Updated", "start":100, "aliases":["Original"]}])
    );
    link(ME, NOW + 5, false);
    link(ORGANIZER, NOW + 6, true);
    let cal = city::calendar(&http, &server.uri()).await.unwrap();
    assert_eq!(cal.events[0].title, "Original");
}

#[tokio::test]
async fn calendar_skips_cancelled_events() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (city, server) = City::open().await;
    let active = city.event("open", json!({ "title": "Active talk", "start": 200 }));
    city.event("gone", json!({ "title": "Cancelled talk", "start": 100, "cancelled": true }));

    let cal = city::calendar(&reqwest::Client::new(), &server.uri()).await.unwrap();
    assert_eq!(cal.events.len(), 1);
    assert_eq!(cal.events[0].path, active);
    assert_eq!(cal.events[0].title, "Active talk");
}

#[tokio::test]
async fn filed_audio_parts_carry_per_second_waveform_levels_and_note() {
    let _store = STORE.lock().await;
    let _ = rustls::crypto::ring::default_provider().install_default();
    signed_in();
    let (city, server) = City::open().await;
    let event = city.event("wave", json!({ "title": "Waveform talk", "start": 100 }));
    let data = tempfile::tempdir().unwrap();
    let id = recording(data.path(), 2_000);
    let filer = Filer {
        http: reqwest::Client::new(),
        me: Me { did: ME.into(), key: Arc::new(key(ME)) },
        shelf: Arc::new(shelf(data.path())),
        tapes: data.path().join("tape"),
    };
    let filing_key = "c".repeat(32);
    let filing = Filing {
        city: server.uri(),
        did: CITY.into(),
        event,
        title: "Waveform talk".into(),
        audio: true,
        key: filing_key.clone(),
        state: String::new(),
    };
    let tree = Tree::root("test", Stats::new());
    let said = city::file(&tree, &filer, &id, filing, |_| {}).await;
    assert_eq!(said, "city.filed");
    tree.wait().await;

    let bodies = city.bodies(&filing_key);
    assert!(bodies.contains_key(&("arc/item".into(), format!("tape-{filing_key}"))));
    let take = &bodies[&("tape/take".into(), filing_key)];
    let parts = take["parts"].as_array().unwrap();
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0]["dur"], 2_000);
    let lv = parts[0]["lv"].as_str().unwrap();
    assert_eq!(lv.len(), 2, "expected one loudness digit per second, got {lv:?}");
    assert!(lv.chars().all(|c| c.is_ascii_digit()), "lv must contain only 0-9 digits: {lv:?}");
}

/// Files a recording taped in `tier` to a stand-in city and gives back each audio part's entry
/// in the take and its file.
async fn filed_parts(tier: &str, ms: u32) -> (Vec<[f32; 2]>, Vec<(serde_json::Value, Vec<u8>)>) {
    let _store = STORE.lock().await;
    let _ = rustls::crypto::ring::default_provider().install_default();
    signed_in();
    let (city, server) = City::open().await;
    let event = city.event("kept", json!({ "title": "Kept talk", "start": 100 }));
    let data = tempfile::tempdir().unwrap();
    let (id, sent) = recording_in(data.path(), ms, named(tier).unwrap());
    let filer = Filer {
        http: reqwest::Client::new(),
        me: Me { did: ME.into(), key: Arc::new(key(ME)) },
        shelf: Arc::new(shelf(data.path())),
        tapes: data.path().join("tape"),
    };
    let filing_key = "d".repeat(32);
    let filing = Filing {
        city: server.uri(),
        did: CITY.into(),
        event,
        title: "Kept talk".into(),
        audio: true,
        key: filing_key.clone(),
        state: String::new(),
    };
    let tree = Tree::root("test", Stats::new());
    assert_eq!(city::file(&tree, &filer, &id, filing, |_| {}).await, "city.filed");
    tree.wait().await;
    let take = &city.bodies(&filing_key)[&("tape/take".into(), filing_key)];
    let files = city.0.lock().unwrap().files.clone();
    let parts = take["parts"].as_array().unwrap().iter().map(|part| {
        let cid = part["file"].as_str().unwrap();
        (part.clone(), files[&cid.parse::<Cid>().unwrap()].clone())
    });
    (sent, parts.collect())
}

#[tokio::test(flavor = "multi_thread")]
async fn master_goes_to_the_city_as_flac_parts_each_whole_on_its_own() {
    let (sent, parts) = filed_parts("master", 300_000 + 2_000).await;
    let starts: Vec<_> = parts.iter().map(|(part, _)| part["t0"].as_u64().unwrap()).collect();
    assert_eq!(starts, [0, 300_000]);
    let (part, flac) = &parts[1];
    assert_eq!((part["dur"].as_u64(), part["mime"].as_str()), (Some(2_000), Some("audio/flac")));
    assert_eq!(&flac[..4], b"fLaC");
    let first_frame = &flac[4 + 4 + 34..];
    assert_eq!((first_frame[0], first_frame[1] & 0xFE, first_frame[4]), (0xFF, 0xF8, 0));
    let frames = flac_frames(flac);
    assert_eq!(frames.len(), 2 * 48_000);
    assert!(frames == sent[300 * 48_000..], "the second part is not the tape from five minutes on");
}

#[tokio::test(flavor = "multi_thread")]
async fn podcast_goes_to_the_city_as_ogg_opus_parts_that_start_where_they_say() {
    let (sent, parts) = filed_parts("podcast", 300_000 + 2_000).await;
    let (part, ogg) = &parts[1];
    assert_eq!((part["t0"].as_u64(), part["mime"].as_str()), (Some(300_000), Some("audio/ogg")));
    let played = ogg_played(ogg);
    assert!(played.len() + 480 >= 2 * 48_000, "{} samples", played.len());
    let mixed: Vec<f32> =
        sent[300 * 48_000..].iter().map(|[mic, computer]| mic + computer).collect();
    let window = 2_400..48_000;
    let energy = |s: &[f32]| s.iter().map(|x| x * x).sum::<f32>();
    let error: Vec<f32> = window.clone().map(|i| played[i] - mixed[i]).collect();
    let ratio = energy(&error) / energy(&mixed[window]);
    assert!(ratio < 0.1, "the part is {ratio} of its own loudness away from the tape");
}

#[tokio::test(flavor = "multi_thread")]
async fn meeting_goes_to_the_city_as_ogg_opus_parts_with_48khz_pre_skip() {
    let _store = STORE.lock().await;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    signed_in();
    let format = named("meeting").unwrap();
    assert!(format.files_as_kept);
    let delay = zutalk_core::capture::codec::Encoder::new(format).unwrap().delay().unwrap();

    let ms = 300_000 + 2_000;
    let id = records(data, ms);
    let tape_key = keys::derive("tape", &id).unwrap();
    let mut reel = (tape::reels())(&data.join("tape").join(&id), &tape_key, format).unwrap();
    for t in 0..(ms / 100) {
        let pcm: Vec<i16> = if (2_980..=3_000).contains(&t) {
            vec![0i16; 1_600]
        } else {
            (0..1_600)
                .map(|i| {
                    let k = (t * 1_600 + i) as f32;
                    ((0.35 * (k * 0.118).sin()) * 32_767.0).round() as i16
                })
                .collect()
        };
        reel.append(&Block { t_ms: t * 100, pcm, wide: None }).unwrap();
    }
    reel.sync().unwrap();

    let (city, server) = City::open().await;
    let event = city.event("talk", json!({ "title": "Talk", "start": NOW }));
    let filer = Filer {
        http: reqwest::Client::new(),
        me: Me { did: ME.into(), key: Arc::new(key(ME)) },
        shelf: Arc::new(shelf(data)),
        tapes: data.join("tape"),
    };
    let filing_key = "m".repeat(32);
    let filing = Filing {
        city: server.uri(),
        did: CITY.into(),
        event,
        title: "Talk".into(),
        audio: true,
        key: filing_key.clone(),
        state: String::new(),
    };
    let tree = Tree::root("test", Stats::new());
    assert_eq!(city::file(&tree, &filer, &id, filing, |_| {}).await, "city.filed");
    tree.wait().await;

    let take_body = &city.bodies(&filing_key)[&("tape/take".into(), filing_key)];
    let files = city.0.lock().unwrap().files.clone();
    let parts_json = take_body["parts"].as_array().unwrap();
    assert_eq!(parts_json.len(), 2);

    let cid0: Cid = parts_json[0]["file"].as_str().unwrap().parse().unwrap();
    let ogg0 = &files[&cid0];
    assert_eq!(
        (parts_json[0]["t0"].as_u64(), parts_json[0]["mime"].as_str()),
        (Some(0), Some("audio/ogg"))
    );
    assert!(ogg0.len() < 1_800_000, "5-min meeting Ogg Opus part too big: {} B", ogg0.len());
    let (head0_skip, head0_rate) = ogg_opus_head(ogg0);
    assert_eq!(head0_rate, 16_000);
    assert_eq!(u32::from(head0_skip), delay * 3);

    let cid1: Cid = parts_json[1]["file"].as_str().unwrap().parse().unwrap();
    let ogg1 = &files[&cid1];
    assert_eq!(
        (parts_json[1]["t0"].as_u64(), parts_json[1]["mime"].as_str()),
        (Some(300_000), Some("audio/ogg"))
    );
    let (head1_skip, head1_rate) = ogg_opus_head(ogg1);
    assert_eq!(head1_rate, 16_000);
    assert_eq!(u32::from(head1_skip), (delay + 4 * 320) * 3);

    let played = ogg_played(ogg1);
    assert!(played.len() + 480 >= 2 * 48_000, "{} samples", played.len());
    let heard_48k = played.iter().position(|s| s.abs() > 0.1).unwrap();
    assert!(
        heard_48k.abs_diff(4_800) <= 96,
        "100 ms silence onset at part 1 decoded at {heard_48k} instead of 4800 (48 kHz)"
    );
    let energy = |s: &[f32]| s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32;
    let ratio = energy(&played[9_600..48_000]) / (0.35 * 0.35 * 0.5);
    assert!((0.7..1.3).contains(&ratio), "meeting decoded loudness ratio {ratio}");
}

fn ogg_opus_head(bytes: &[u8]) -> (u16, u32) {
    let mut reader = ogg::reading::PacketReader::new(std::io::Cursor::new(bytes.to_vec()));
    let head = reader.read_packet().unwrap().unwrap().data;
    assert_eq!(&head[..8], b"OpusHead");
    let pre_skip = u16::from_le_bytes([head[10], head[11]]);
    let rate = u32::from_le_bytes([head[12], head[13], head[14], head[15]]);
    (pre_skip, rate)
}

fn flac_frames(flac: &[u8]) -> Vec<[f32; 2]> {
    use symphonia::core::formats::TrackType;
    let stream = symphonia::core::io::MediaSourceStream::new(
        Box::new(std::io::Cursor::new(flac.to_vec())),
        Default::default(),
    );
    let mut hint = symphonia::core::formats::probe::Hint::new();
    hint.with_extension("flac");
    let mut reader = symphonia::default::get_probe()
        .probe(&hint, stream, Default::default(), Default::default())
        .unwrap();
    let params = reader.default_track(TrackType::Audio).unwrap().codec_params.clone().unwrap();
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params.audio().unwrap(), &Default::default())
        .unwrap();
    let (mut frames, mut buffer) = (Vec::new(), Vec::new());
    while let Some(packet) = reader.next_packet().unwrap() {
        decoder.decode(&packet).unwrap().copy_to_vec_interleaved(&mut buffer);
        frames.extend(buffer.chunks_exact(2).map(|frame| [frame[0], frame[1]]));
    }
    frames
}

fn ogg_played(bytes: &[u8]) -> Vec<f32> {
    let mut reader = ogg::reading::PacketReader::new(std::io::Cursor::new(bytes.to_vec()));
    let head = reader.read_packet().unwrap().unwrap().data;
    let pre_skip = usize::from(u16::from_le_bytes([head[10], head[11]]));
    reader.read_packet().unwrap();
    let mut decoder = opus::Decoder::new(48_000, opus::Channels::Mono).unwrap();
    let (mut played, mut frame) = (Vec::new(), vec![0.0f32; 5_760]);
    while let Some(packet) = reader.read_packet().unwrap() {
        let n = decoder.decode_float(&packet.data, &mut frame, false).unwrap();
        played.extend_from_slice(&frame[..n]);
    }
    played.split_off(pre_skip)
}

#[test]
fn sign_reel_encodes_bounded_spoken_shown_and_terms_only_when_non_empty() {
    use zutalk_core::out::city::{
        REEL_LANG_UNITS, REEL_LANGS_MAX, REEL_TERM_UNITS, REEL_TERMS_MAX, ReelPart, ReelSpec,
        ReelState, sign_reel,
    };

    let me = Me { did: ME.into(), key: Arc::new(key(ME)) };
    let blob = Blob { cid: Cid::of(Codec::Raw, b"ogg"), mime: "audio/ogg".into(), size: 3 };
    let part = ReelPart { t0: 0, dur: 1_000, lv: "5".into(), file: blob };

    let empty_held = sign_reel(
        &me,
        CITY,
        "reel-empty-meta",
        &ReelSpec {
            space: format!("{ORGANIZER}~main-stage"),
            space_name: Some("Main Stage".into()),
            start: NOW,
            end: NOW + 1_000,
            state: ReelState::Recording,
            parts: vec![part.clone()],
            spoken: vec!["   ".into()],
            shown: Vec::new(),
            terms: vec!["".into()],
        },
        NOW + 1_000,
    )
    .unwrap();
    let empty_body = json_of(&empty_held.bodies[&empty_held.records[0].body.unwrap()]);
    assert!(empty_body.get("spoken").is_none());
    assert!(empty_body.get("shown").is_none());
    assert!(empty_body.get("terms").is_none());

    let mut raw_spoken: Vec<String> = (0..25).map(|i| format!("lang-{i}")).collect();
    raw_spoken[0] = format!("  {}  ", "z".repeat(60));
    let mut raw_terms: Vec<String> = (0..210).map(|i| format!("Term {i}")).collect();
    raw_terms.insert(0, "  Zuzalu  ".into());
    raw_terms.insert(1, "Zuzalu".into());
    raw_terms.insert(2, "清".repeat(140));

    let rich_held = sign_reel(
        &me,
        CITY,
        "reel-rich-meta",
        &ReelSpec {
            space: format!("{ORGANIZER}~main-stage"),
            space_name: Some("Main Stage".into()),
            start: NOW,
            end: NOW + 1_000,
            state: ReelState::Sealed,
            parts: vec![part],
            spoken: raw_spoken,
            shown: vec!["zh".into(), "en".into(), "zh".into()],
            terms: raw_terms,
        },
        NOW + 2_000,
    )
    .unwrap();
    let rich_body = json_of(&rich_held.bodies[&rich_held.records[0].body.unwrap()]);
    let spoken = rich_body["spoken"].as_array().unwrap();
    assert_eq!(spoken.len(), REEL_LANGS_MAX);
    assert_eq!(spoken[0].as_str().unwrap().encode_utf16().count(), REEL_LANG_UNITS);

    assert_eq!(rich_body["shown"], json!(["zh", "en"]));

    let terms = rich_body["terms"].as_array().unwrap();
    assert_eq!(terms.len(), REEL_TERMS_MAX);
    assert_eq!(terms[0], "Zuzalu");
    assert_eq!(terms[1].as_str().unwrap().encode_utf16().count(), REEL_TERM_UNITS);
}
