//! A city's archive: the one place a recording goes in the open, to stay, and the one place
//! besides its transcription that its audio may go (`tape::Pass::City`). A city is a Zu host
//! (record.md, query.md, blob.md), and ZuTalk is no app of the city's: what goes is the person's
//! own records, signed with the identity they already have and addressed to the city in `to`.
//! They are written as the city's own software reads a recording (pol: `kinds/tape.ts`,
//! `market/tape`): one `tape/take` naming its transcript, a file for each language it was
//! translated into, its speakers' names and any audio included in this submission; and one
//! `arc/item` note that puts the take on its event's page in the archive. Never its note. No
//! request needs another proof: records are signed, and a file is taken only when a record
//! names it.

use crate::ai::write::wav_header;
use crate::capture::clock::wall_ms;
use crate::capture::codec::{self, Codec as AudioCodec, Format, OPUS_PACKETS_PER_BLOCK};
use crate::capture::tape::{self, Pass, coded::Coded};
use crate::id::keys::{self, Me};
use crate::out::audio;
use crate::record::shelf::{FILING, Recording, Shelf};
use crate::rt::queue::{self, Full};
use crate::rt::stats::Counter;
use crate::rt::supervise::{End, Tree, again_hurried};
use reqwest::{
    Client, Response, StatusCode,
    header::{CONTENT_TYPE, DATE},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, VecDeque};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::{Notify, OnceCell, OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use ts_rs::TS;
use zu::{Blob, Cid, Codec, Held, Path, Query, Record, Value};
use zutalk_log::{info, warn};

mod events;

/// Record types read from and delivered to a city archive (`DECISIONS.md` #6): pol's own, so
/// that its archive plays what is filed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveTypes {
    pub event: &'static str,
    pub take: &'static str,
    pub note: &'static str,
}

/// Current city-archive record types (`DECISIONS.md` #6).
pub const ARCHIVE_TYPES: ArchiveTypes =
    ArchiveTypes { event: "ev/event", take: "tape/take", note: "arc/item" };

/// City space record type (`pol` `kinds/spaces.ts`).
pub const SPACE_TYPE: &str = "space/item";
/// Raw venue audio reel record type (`pol` `kinds/tape.ts`).
pub const REEL_TYPE: &str = "tape/reel";
/// Maximum 5-minute parts allowed on a single `tape/reel` record (`pol` `ReelBody` limit).
pub const REEL_PARTS_MAX: usize = 64;
/// Maximum `spoken` or `shown` language entries carried on a `tape/reel` record.
pub const REEL_LANGS_MAX: usize = 20;
/// Maximum UTF-16 code units per language code on a `tape/reel` record.
pub const REEL_LANG_UNITS: usize = 40;
/// Maximum glossary terms carried on a `tape/reel` record.
pub const REEL_TERMS_MAX: usize = 200;
/// Maximum UTF-16 code units per glossary term on a `tape/reel` record.
pub const REEL_TERM_UNITS: usize = 120;

/// The note's key is the take's after this, as pol's archive finds a take by its note.
const NOTE_KEY_PREFIX: &str = "tape-";
/// The note's title before the take's, its text before the length, and its one tag, as pol's
/// recorder writes them.
const NOTE_TITLE_PREFIX: &str = "录音 · ";
const NOTE_LENGTH_PREFIX: &str = "时长 ";
const NOTE_TAG: &str = "录制";
/// What a take is called when neither its event nor the recording has a title: pol needs one.
const UNTITLED: &str = "录音";
/// The media types of the audio's parts and of the transcript and translation files.
const AUDIO_TYPE: &str = "audio/wav";
const TEXT_TYPE: &str = "application/json";

/// What pol's archive takes at most (`kinds/tape.ts`, `kinds/archive.ts`): text in UTF-16 code
/// units, as JavaScript counts a string's length, and lists in entries. A title or a name is cut
/// to fit; what cannot be cut without losing part of the recording is too large for the city.
const TAKE_TITLE_UNITS: usize = 80;
const NOTE_TITLE_UNITS: usize = 120;
const EVENT_REF_UNITS: usize = 600;
const SPEAKER_LABEL_UNITS: usize = 8;
const SPEAKER_NAME_UNITS: usize = 40;
const LANGUAGE_UNITS: usize = 40;
const PARTS_MAX: usize = 2000;
const LV_MAX_UNITS: usize = 3_600;
const SPEAKERS_MAX: usize = 200;
const TRANSLATIONS_MAX: usize = 20;
/// Capture tape PCM sample rate (`capture::clock`), used to derive exact segment durations.
const TAPE_RATE_HZ: u32 = 16_000;
/// One waveform loudness bucket per second of audio, matching `pol` archive `lv` bars.
const LV_WINDOW_MS: u32 = 1_000;

/// Progress step emitted while filing a recording to a city archive (`layers.sh`: keeps `out`
/// independent of `app::proto`). While it waits to try again, `step` is the code of what it
/// waits for and `wait_ms` how long the wait is; otherwise `wait_ms` is zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilingStep {
    pub step: String,
    pub done: u32,
    pub of: u32,
    pub wait_ms: u64,
}

/// A filing the person took back before any of it was sent to the city.
pub const CANCELLED: &str = "city.cancelled";
/// A filing the person took back once its records had been sent: the city may hold some or all of
/// them, a request under way may still land, and what it holds is in the open and stays there,
/// since a city's archive takes no withdrawal from here.
pub const CANCELLED_SENT: &str = "city.cancelled.sent";

/// What the person may do to a filing under way: take it back (`withdrawn`, then `cancel`), or
/// ask for its next try now (`hurry`). `cancel` alone ends it without a word, as a removal does.
#[derive(Clone, Default)]
pub(crate) struct FileControl {
    pub cancel: CancellationToken,
    pub withdrawn: Arc<AtomicBool>,
    pub hurry: Arc<Notify>,
}

/// `filing` as it is kept once the person took it back: no audio went whole, and the state says
/// whether its records had been sent to the city (`reached`).
pub(crate) fn withdrawn(filing: Filing, reached: bool) -> (&'static str, Filing) {
    let said = if reached { CANCELLED_SENT } else { CANCELLED };
    (said, Filing { audio: false, state: said.into(), ..filing })
}
/// Audio goes as WAV files of this many ms each, well under what a host takes as one file.
const PART: u32 = 5 * 60_000;
const BATCH: usize = 200; // records given to a host in one request
/// WAV parts buffered between the tape reader and the city uploader: one part at a time so audio
/// never sits whole in memory (`P1.md` §3.8).
pub const CITY_QUEUE_PARTS: usize = 1;

/// What a host's word for a record means here (record.md § Delivering). A word not known, or
/// none, is `deny`. `want`: it was given the body, and may take it next time.
const WORDS: [(&str, End); 6] = [
    ("ok", End::Done),
    ("want", End::Retry("city.busy")),
    ("busy", End::Retry("city.busy")),
    ("bad", End::Fatal("city.bad")),
    ("big", End::Fatal("city.big")),
    ("full", End::Fatal("city.full")),
];

/// A city's calendar, as its host serves it: the events a recording can be filed to.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
pub struct Calendar {
    pub address: String, // as the person gave it
    pub did: String,     // the one its domain confirms
    pub events: Vec<CityEvent>,
}

/// A city's event at its original path, with the current schedule in Unix milliseconds.
/// Aliases are earlier visible titles from records the city still serves.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
pub struct CityEvent {
    pub path: String,
    pub title: String,
    #[ts(type = "number | null")]
    pub start: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub end: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub place: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub tz: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub aliases: Option<Vec<String>>,
}

/// A physical room or stage served by a city (`space/item`), selectable in Venue Mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct CitySpace {
    pub path: String,
    pub name: String,
    pub place: Option<String>,
}

/// Lifecycle state written on a `tape/reel` record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReelState {
    #[default]
    Recording,
    Sealed,
}

impl ReelState {
    /// Wire string stored in `ReelBody.state`.
    pub const fn as_str(self) -> &'static str {
        match self {
            ReelState::Recording => "recording",
            ReelState::Sealed => "sealed",
        }
    }
}

/// Metadata for one 5-minute `.ogg` audio segment referenced inside a `tape/reel` record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReelPart {
    pub t0: u32,
    pub dur: u32,
    pub lv: String,
    pub file: Blob,
}

/// Unsigned payload specification for one incremental or sealed `tape/reel` record.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReelSpec {
    pub space: String,
    pub space_name: Option<String>,
    pub start: i64,
    pub end: i64,
    pub state: ReelState,
    pub parts: Vec<ReelPart>,
    pub spoken: Vec<String>,
    pub shown: Vec<String>,
    pub terms: Vec<String>,
}

/// Where a recording was filed and how that went, as the person keeps it (`talk/filing`, under
/// the recording's id; a change is one more record). `state` is empty while it goes, then
/// `city.filed`, or the code of what stopped it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(default)]
pub struct Filing {
    pub city: String,  // its address
    pub did: String,   // `to` of all that goes
    pub event: String, // the path of the event's record
    pub title: String, // the event's, as it read then
    pub audio: bool,   // the audio goes with the text
    pub key: String,   // the recording's at the city: random, as path.md asks
    pub state: String,
}

/// The origin of the city at `address`: a domain, over HTTPS; or, to try a city on this
/// machine, `http://localhost` or `http://127.0.0.1` with a port.
pub fn origin(address: &str) -> Result<String, &'static str> {
    let address = address.trim().trim_end_matches('/');
    let local =
        ["http://localhost:", "http://127.0.0.1:"].iter().find_map(|o| address.strip_prefix(o));
    match local {
        Some(port) => port.parse::<u16>().map(|_| address.into()).map_err(|_| "city.address"),
        None => zu::did::origin(address.trim_start_matches("https://"), false)
            .map_err(|_| "city.address"),
    }
}

/// What goes to a city for one filing: the records, signed, and the text files the take names,
/// each with its bytes, made once so that every attempt gives the same.
#[derive(Debug, Clone, Default)]
pub struct Papers {
    pub held: Held,
    pub texts: Vec<TextFile>,
}

/// A file the take names, and its bytes.
pub type TextFile = (Blob, Vec<u8>);

/// What the take says of its text: the transcript's entry, one entry a translation, and the
/// files they name, the transcript's first.
#[derive(Default)]
struct Texts {
    text: Option<Value>,
    translations: Vec<Value>,
    files: Vec<TextFile>,
}

/// One sentence of the transcript file, its fields in pol's order (`transcriptBytes`).
#[derive(Serialize)]
struct Seg<'a> {
    t: u32,
    d: u32,
    sp: String,
    text: &'a str,
}

#[derive(Serialize)]
struct Transcript<'a> {
    segs: Vec<Seg<'a>>,
}

/// One translated sentence, and one language's file, in pol's order (`translationBytes`).
#[derive(Serialize)]
struct Translated<'a> {
    t: u32,
    text: &'a str,
}

#[derive(Serialize)]
struct Translation<'a> {
    lang: &'a str,
    segs: Vec<Translated<'a>>,
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The longest start of `text` that is at most `max` UTF-16 code units, cut between characters.
fn clip(text: &str, max: usize) -> String {
    let mut used = 0;
    text.chars()
        .take_while(|c| {
            used += c.len_utf16();
            used <= max
        })
        .collect()
}

fn fits(fit: bool) -> Result<(), &'static str> {
    if fit { Ok(()) } else { Err("city.big") }
}

/// A body's fields, by name, before they are a map.
type Fields = Vec<(&'static str, Value)>;

fn map(fields: Fields) -> Value {
    Value::Map(fields.into_iter().map(|(name, value)| (name.into(), value)).collect())
}

fn text(text: &str) -> Value {
    Value::Str(text.into())
}

fn size(file: &Blob) -> Value {
    Value::Int(i64::try_from(file.size).unwrap_or(i64::MAX))
}

/// A length of time as mm:ss, the minutes running past 59, as pol's recorder writes it.
fn mmss(ms: u32) -> String {
    let seconds = ms / 1000;
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

/// A text file the take names: JSON as pol writes it, and the entry that names it.
fn json_file(json: &impl Serialize) -> Result<(TextFile, Fields), &'static str> {
    let bytes = serde_json::to_vec(json).map_err(|_| "id.sign")?;
    let file = Blob::of(&bytes, TEXT_TYPE).map_err(|_| "id.sign")?;
    let entry =
        vec![("file", text(&file.cid.to_string())), ("size", size(&file)), ("blob", file.value())];
    Ok(((file, bytes), entry))
}

/// A line's text in `lang`: as spoken when `line.language == lang`, else its translation.
fn line_in<'a>(line: &'a crate::live::lines::Line, lang: &str) -> Option<&'a str> {
    let said = if line.language == lang {
        Some(line.text.as_str())
    } else {
        line.translations.get(lang).map(String::as_str)
    };
    said.filter(|s| !s.trim().is_empty())
}

/// The take's transcript and its translations, one file a language, from the lines of the
/// recording's current take. Lines with no words make no sentence, and no lines no file.
fn transcript(recording: &Recording) -> Result<Texts, &'static str> {
    let spoken: Vec<_> = recording
        .lines
        .iter()
        .map(|(_, said)| &said.line)
        .filter(|line| !line.text.trim().is_empty())
        .collect();
    if spoken.is_empty() {
        return Ok(Texts::default());
    }
    let segs: Vec<Seg> = spoken
        .iter()
        .map(|line| Seg {
            t: line.t0,
            d: line.t1.saturating_sub(line.t0),
            sp: clip(&line.speaker, SPEAKER_LABEL_UNITS),
            text: &line.text,
        })
        .collect();
    let (made, entry) = json_file(&Transcript { segs })?;
    let mut texts = Texts { text: Some(map(entry)), translations: Vec::new(), files: vec![made] };
    let mut langs: BTreeSet<&str> = spoken
        .iter()
        .flat_map(|line| line.translations.iter())
        .filter(|(_, said)| !said.trim().is_empty())
        .map(|(lang, _)| lang.as_str())
        .collect();
    if !langs.is_empty() {
        for shown in &recording.about.shown {
            let code = shown.trim();
            if !code.is_empty() && code != "und" {
                langs.insert(code);
            }
        }
        if recording.about.shown.is_empty() {
            for candidate in spoken.iter().map(|line| line.language.trim()) {
                if !candidate.is_empty()
                    && candidate != "und"
                    && spoken.iter().all(|line| line_in(line, candidate).is_some())
                {
                    langs.insert(candidate);
                }
            }
        }
    }
    fits(langs.len() <= TRANSLATIONS_MAX)?;
    for lang in langs {
        fits(units(lang) <= LANGUAGE_UNITS)?;
        let segs: Vec<Translated> = spoken
            .iter()
            .filter_map(|line| Some(Translated { t: line.t0, text: line_in(line, lang)? }))
            .collect();
        if segs.is_empty() {
            continue;
        }
        let (made, mut entry) = json_file(&Translation { lang, segs })?;
        entry.insert(0, ("lang", text(lang)));
        texts.translations.push(map(entry));
        texts.files.push(made);
    }
    Ok(texts)
}

/// Metadata for one WAV audio segment carried inside a `tape/take` record.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AudioPart {
    t0: u32,
    dur: u32,
    lv: String,
    file: Blob,
}

/// Converts a 16-bit PCM peak amplitude into a `'0'..='9'` waveform level character.
fn level_char(peak: i32) -> char {
    let norm = (peak.clamp(0, i32::from(i16::MAX)) as f32) / f32::from(i16::MAX);
    let digit = (norm.sqrt() * 9.0).round().clamp(0.0, 9.0) as u8;
    char::from(b'0' + digit)
}

/// What goes to the city for `filing`, signed by `me`: the recording as pol's archive reads one,
/// a `tape/take` under the filing's key naming the event it is filed to, its audio's parts
/// (none when no audio goes, so that none filed before stays named), its speakers and its text
/// files; then the `arc/item` note that puts it on the event's page. Records are signed a
/// millisecond apart from `at` on, as one signer's clock must run (record.md § Time). What pol
/// would not take is `city.big`.
pub fn records(
    me: &Me,
    filing: &Filing,
    recording: &Recording,
    audio: &[(u32, Blob)],
    at: i64,
) -> Result<Papers, &'static str> {
    let length = recording.about.length_ms;
    let ends = audio.iter().skip(1).map(|(t0, _)| *t0).chain([length]);
    let parts: Vec<AudioPart> = audio
        .iter()
        .zip(ends)
        .map(|((t0, file), end)| AudioPart {
            t0: *t0,
            dur: end.saturating_sub(*t0),
            lv: String::new(),
            file: file.clone(),
        })
        .collect();
    records_parts(me, filing, recording, &parts, at)
}

fn records_parts(
    me: &Me,
    filing: &Filing,
    recording: &Recording,
    audio: &[AudioPart],
    at: i64,
) -> Result<Papers, &'static str> {
    let event: Path = filing.event.parse().map_err(|_| "city.event.gone")?;
    let event = format!("{}~{}", event.by, event.key);
    fits(units(&event) <= EVENT_REF_UNITS)?;
    let titles = [filing.title.trim(), recording.about.title.trim()];
    let title =
        clip(titles.into_iter().find(|t| !t.is_empty()).unwrap_or(UNTITLED), TAKE_TITLE_UNITS);
    let (start, length) = (recording.about.started, recording.about.length_ms);
    let mut take = vec![
        ("event", text(&event)),
        ("title", text(&title)),
        ("start", Value::Int(start)),
        ("end", Value::Int(start + i64::from(length))),
    ];
    if !audio.is_empty() {
        fits(audio.len() <= PARTS_MAX)?;
        let parts = (0..).zip(audio.iter()).map(|(n, part)| {
            map(vec![
                ("n", Value::Int(n)),
                ("file", text(&part.file.cid.to_string())),
                ("size", size(&part.file)),
                ("t0", Value::Int(i64::from(part.t0))),
                ("dur", Value::Int(i64::from(part.dur))),
                ("mime", text(&part.file.mime)),
                ("lv", text(&clip(&part.lv, LV_MAX_UNITS))),
                ("blob", part.file.value()),
            ])
        });
        let mime = audio.first().map_or(AUDIO_TYPE, |part| part.file.mime.as_str());
        take.push(("mime", text(mime)));
        take.push(("parts", Value::List(parts.collect())));
    }
    if !recording.speakers.is_empty() {
        fits(recording.speakers.len() <= SPEAKERS_MAX)?;
        let speakers = recording.speakers.iter().map(|(label, name)| {
            let sp = text(&clip(label, SPEAKER_LABEL_UNITS));
            map(vec![("sp", sp), ("name", text(&clip(name, SPEAKER_NAME_UNITS)))])
        });
        take.push(("speakers", Value::List(speakers.collect())));
    }
    let texts = transcript(recording)?;
    take.extend(texts.text.map(|entry| ("text", entry)));
    if !texts.translations.is_empty() {
        take.push(("translations", Value::List(texts.translations)));
    }
    let note = map(vec![
        ("kind", text("note")),
        ("title", text(&clip(&format!("{NOTE_TITLE_PREFIX}{title}"), NOTE_TITLE_UNITS))),
        ("text", text(&format!("{NOTE_LENGTH_PREFIX}{}", mmss(length)))),
        ("event", text(&event)),
        ("tags", Value::List(vec![text(NOTE_TAG)])),
    ]);
    let bodies = [
        (ARCHIVE_TYPES.take, filing.key.clone(), map(take)),
        (ARCHIVE_TYPES.note, format!("{NOTE_KEY_PREFIX}{}", filing.key), note),
    ];
    let mut held = Held::default();
    for (n, (ty, key, body)) in (0..).zip(bodies) {
        let path = Path::new(&me.did, ty, &key).map_err(|_| "id.sign")?;
        let cid = Cid::of(Codec::Drisl, &body.encode());
        let record = Record::sign(&me.key, path, Some(cid), [], at + n, Some(&filing.did));
        held.records.push(record.map_err(|_| "id.sign")?);
        held.bodies.insert(cid, body);
    }
    Ok(Papers { held, texts: texts.files })
}

/// Normalizes a `space/item` path (`zu://<by>/space/item/<key>` or `<by>~<key>`) into `<by>~<key>`.
pub fn normalize_space_ref(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    let normalized = if trimmed.starts_with("zu://") {
        let parsed: Path = trimmed.parse().map_err(|_| "city.bad")?;
        if parsed.ty != SPACE_TYPE {
            return Err("city.bad");
        }
        format!("{}~{}", parsed.by, parsed.key)
    } else if let Some((by, key)) = trimmed.split_once('~') {
        if by.is_empty() || key.is_empty() || key.contains('~') {
            return Err("city.bad");
        }
        trimmed.to_owned()
    } else {
        return Err("city.bad");
    };
    fits(units(&normalized) <= EVENT_REF_UNITS)?;
    Ok(normalized)
}

fn clean_reel_strings(items: &[String], max_items: usize, max_units: usize) -> Vec<Value> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in items {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let clipped = clip(trimmed, max_units);
        if clipped.is_empty() || !seen.insert(clipped.clone()) {
            continue;
        }
        out.push(text(&clipped));
        if out.len() >= max_items {
            break;
        }
    }
    out
}

/// Signs an incremental or sealed `tape/reel` record addressed to `city_did` at timestamp `at`.
pub fn sign_reel(
    me: &Me,
    city_did: &str,
    reel_key: &str,
    spec: &ReelSpec,
    at: i64,
) -> Result<Held, &'static str> {
    let space = normalize_space_ref(&spec.space)?;
    fits(spec.parts.len() <= REEL_PARTS_MAX)?;
    let mut fields = vec![("space", text(&space))];
    if let Some(raw_name) = spec.space_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        fields.push(("spaceName", text(&clip(raw_name, TAKE_TITLE_UNITS))));
    }
    let parts = (0..).zip(spec.parts.iter()).map(|(n, part)| {
        map(vec![
            ("n", Value::Int(n)),
            ("file", text(&part.file.cid.to_string())),
            ("size", size(&part.file)),
            ("t0", Value::Int(i64::from(part.t0))),
            ("dur", Value::Int(i64::from(part.dur))),
            ("mime", text(&part.file.mime)),
            ("lv", text(&clip(&part.lv, LV_MAX_UNITS))),
            ("blob", part.file.value()),
        ])
    });
    fields.push(("start", Value::Int(spec.start)));
    fields.push(("end", Value::Int(spec.end.max(spec.start))));
    fields.push(("state", text(spec.state.as_str())));
    fields.push(("mime", text("audio/ogg")));
    fields.push(("parts", Value::List(parts.collect())));
    let spoken = clean_reel_strings(&spec.spoken, REEL_LANGS_MAX, REEL_LANG_UNITS);
    if !spoken.is_empty() {
        fields.push(("spoken", Value::List(spoken)));
    }
    let shown = clean_reel_strings(&spec.shown, REEL_LANGS_MAX, REEL_LANG_UNITS);
    if !shown.is_empty() {
        fields.push(("shown", Value::List(shown)));
    }
    let terms = clean_reel_strings(&spec.terms, REEL_TERMS_MAX, REEL_TERM_UNITS);
    if !terms.is_empty() {
        fields.push(("terms", Value::List(terms)));
    }

    let body = map(fields);
    let path = Path::new(&me.did, REEL_TYPE, reel_key).map_err(|_| "id.sign")?;
    let cid = Cid::of(Codec::Drisl, &body.encode());
    let record =
        Record::sign(&me.key, path, Some(cid), [], at, Some(city_did)).map_err(|_| "id.sign")?;
    let mut held = Held::default();
    held.records.push(record);
    held.bodies.insert(cid, body);
    Ok(held)
}

/// Parses an RFC 9110 IMF-fixdate HTTP `Date` header (e.g. `Wed, 10 Dec 2026 03:44:58 GMT`) into
/// UTC epoch milliseconds so venue laptops with drifted clocks align to the city host's clock.
pub fn parse_http_date_ms(header: &str) -> Option<i64> {
    let mut parts = header.split_whitespace();
    let _weekday = parts.next()?;
    let day: u32 = parts.next()?.parse().ok()?;
    let month: u32 = match parts.next()? {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts.next()?.parse().ok()?;
    let hms = parts.next()?;
    let tz = parts.next()?;
    if !matches!(tz, "GMT" | "UTC" | "+0000") || !(1..=31).contains(&day) {
        return None;
    }
    let mut clock_parts = hms.split(':');
    let hour: i64 = clock_parts.next()?.parse().ok()?;
    let min: i64 = clock_parts.next()?.parse().ok()?;
    let sec: i64 = clock_parts.next()?.parse().ok()?;
    if clock_parts.next().is_some()
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        return None;
    }
    let adj_year = year - i64::from(month <= 2);
    let era = if adj_year >= 0 { adj_year } else { adj_year - 399 } / 400;
    let yoe = (adj_year - era * 400) as u32;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + i64::from(doe) - 719_468;
    let total_secs = days * 86_400 + hour * 3_600 + min * 60 + sec.min(59);
    Some(total_secs * 1_000)
}

/// A host's answer if it is a success, else what its status means here.
fn status(reply: Response) -> Result<Response, End> {
    match reply.status() {
        status if status.is_success() => Ok(reply),
        StatusCode::NOT_FOUND => Err(End::Fatal("city.unknown")), // no Zu host there
        StatusCode::PAYLOAD_TOO_LARGE => Err(End::Fatal("city.big")),
        status if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS => {
            Err(End::Retry("city.busy"))
        }
        _ => Err(End::Fatal("city.deny")),
    }
}

async fn get_with_date(http: &Client, url: &str) -> Result<(Vec<u8>, Option<i64>), End> {
    let reply = status(http.get(url).send().await.map_err(|_| End::Retry("city.unreachable"))?)?;
    let local_ms = wall_ms() as i64;
    let offset_ms = reply
        .headers()
        .get(DATE)
        .and_then(|val| val.to_str().ok())
        .and_then(parse_http_date_ms)
        .map(|server_ms| server_ms - local_ms);
    let bytes = reply.bytes().await.map_err(|_| End::Retry("city.unreachable"))?.to_vec();
    Ok((bytes, offset_ms))
}

async fn get(http: &Client, url: &str) -> Result<Vec<u8>, End> {
    get_with_date(http, url).await.map(|(bytes, _)| bytes)
}

pub(crate) fn check_status(reply: Response) -> Result<Response, End> {
    status(reply)
}

pub(crate) async fn resolve_city_did(
    http: &Client,
    origin: &str,
) -> Result<(String, Option<i64>), End> {
    let (did_bytes, offset) = get_with_date(http, &format!("{origin}/.well-known/zu-did")).await?;
    let did = String::from_utf8_lossy(&did_bytes).trim().to_owned();
    if did.is_empty() {
        return Err(End::Fatal("city.unknown"));
    }
    Ok((did, offset))
}

/// Queries the active spaces (`type=space/item&to=<cityDid>`) served by the city at `address`,
/// returning `(city_did, clock_offset_ms, spaces)` with `clock_offset_ms` computed from the
/// server's HTTP `Date` header when present (`0` when omitted).
pub async fn spaces(http: &Client, address: &str) -> Result<(String, i64, Vec<CitySpace>), End> {
    let origin = origin(address).map_err(End::Fatal)?;
    let (did, mut clock_offset) = resolve_city_did(http, &origin).await?;
    let mut query = Query::across(SPACE_TYPE, Some(&did));
    let mut rows: Vec<(i64, CitySpace)> = Vec::new();
    for _ in 0..20 {
        let url = query.url(&origin).map_err(|_| End::Fatal("city.unknown"))?;
        let (raw, page_offset) = get_with_date(http, &url).await?;
        if let Some(off) = page_offset {
            clock_offset = Some(off);
        }
        let (held, next) = query.read(&raw).map_err(|_| End::Retry("city.busy"))?;
        for record in &held.records {
            let body = record.body.and_then(|cid| held.bodies.get(&cid));
            let Some(Value::Map(body)) = body else { continue };
            if matches!(body.get("off"), Some(Value::Bool(true))) {
                continue;
            }
            let Some(Value::Str(name)) = body.get("name") else { continue };
            let trimmed = name.trim();
            if trimmed.is_empty() {
                continue;
            }
            let place = match body.get("place") {
                Some(Value::Str(p)) if !p.trim().is_empty() => Some(p.trim().to_owned()),
                _ => None,
            };
            let order = match body.get("order") {
                Some(Value::Int(ord)) => *ord,
                _ => i64::MAX,
            };
            rows.push((
                order,
                CitySpace {
                    path: format!("{}~{}", record.path.by, record.path.key),
                    name: trimmed.to_owned(),
                    place,
                },
            ));
        }
        let Some(next) = next else { break };
        query.from = Some(next);
    }
    rows.sort_by(|a, b| {
        a.0.cmp(&b.0).then_with(|| a.1.name.cmp(&b.1.name)).then_with(|| a.1.path.cmp(&b.1.path))
    });
    let spaces = rows.into_iter().map(|(_, space)| space).collect();
    Ok((did, clock_offset.unwrap_or(0), spaces))
}

/// The calendar served by this city's host. The event path is stable across edits.
pub async fn calendar(http: &Client, address: &str) -> Result<Calendar, End> {
    let origin = origin(address).map_err(End::Fatal)?;
    let (did, _) = resolve_city_did(http, &origin).await?;
    let events = events::load(http, &origin, &did).await?;
    Ok(Calendar { address: address.trim().into(), did, events })
}

/// Keep a pending record before sending. A new explicit submission to the same city
/// reuses the archive key. Interrupted submissions require a fresh choice on restart.
pub fn begin(
    shelf: &Shelf,
    id: &str,
    calendar: &Calendar,
    event: &str,
    audio: bool,
) -> Result<Filing, &'static str> {
    let event = calendar.events.iter().find(|e| e.path == event).ok_or("city.event.gone")?;
    let mut before = shelf.kept::<Filing>(FILING).map_err(|_| "shelf")?.into_iter();
    let before = before.find(|(of, before)| of == id && before.did == calendar.did);
    let key = match before {
        Some((_, before)) => before.key,
        None => keys::fresh().map_err(|_| "random")?,
    };
    let (city, did) = (calendar.address.clone(), calendar.did.clone());
    let (path, title, state) = (event.path.clone(), event.title.clone(), String::new());
    let filing = Filing { city, did, event: path, title, audio, key, state };
    let kept = shelf.put("", FILING, &[(id.to_owned(), Some(filing.clone()))], wall_ms() as i64);
    kept.map(|()| filing).map_err(|_| "shelf")
}

/// What a filing needs: the network, who signs, their records, and where audio is kept.
pub struct Filer {
    pub http: Client,
    pub me: Me,
    pub shelf: Arc<Shelf>,
    pub tapes: PathBuf,
}

impl Filer {
    /// Where a recording's audio is, and its key.
    fn tape(&self, id: &str) -> Result<(PathBuf, [u8; 32]), End> {
        Ok((self.tapes.join(id), keys::derive("tape", id)?))
    }
}

/// Background-gate and observability context passed by `Work` when filing on the background lane.
#[derive(Clone, Copy)]
pub(crate) struct FileGate<'a> {
    pub bg: &'a Arc<Semaphore>,
    pub cancel: &'a CancellationToken,
    pub withdrawn: &'a AtomicBool,
    pub hurry: &'a Notify,
    pub seq: u64,
    pub jobs_done: &'a Counter,
    pub jobs_failed: &'a Counter,
}

/// Files recording `id` as `filing` says, until the city holds all of it or refuses it for good;
/// what may pass is tried again, ever more patiently. The records go first, then the audio's
/// files, so a refusal of the audio says that the text is there. How it went is one more
/// record, and is returned as its code. `tell` hears each step.
pub async fn file(
    tree: &Tree,
    filer: &Filer,
    id: &str,
    filing: Filing,
    tell: impl Fn(FilingStep) + Sync,
) -> &'static str {
    let (_, said, filing) = file_inner(tree, filer, id, filing, None, tell).await;
    let kept = filer.shelf.put("", FILING, &[(id.to_owned(), Some(filing))], wall_ms() as i64);
    if kept.is_ok() { said } else { "shelf" }
}

/// Like [`file`], acquiring the shared background semaphore per attempt (never held across retry
/// sleeps), stopping on `gate.cancel`, and returning the updated [`Filing`] for single-writer
/// `desk` commit without touching `filings.jsonl` off-`desk`. A filing the person took back
/// (`gate.withdrawn`) is returned as [`withdrawn`] keeps it; one cancelled otherwise is `None`.
pub(crate) async fn file_job(
    tree: &Tree,
    filer: &Filer,
    id: &str,
    filing: Filing,
    gate: FileGate<'_>,
    tell: impl Fn(FilingStep) + Sync,
) -> Option<(&'static str, Filing)> {
    let (cancelled, said, filing) = file_inner(tree, filer, id, filing, Some(gate), tell).await;
    if cancelled && !gate.withdrawn.load(Relaxed) { None } else { Some((said, filing)) }
}

async fn file_inner(
    tree: &Tree,
    filer: &Filer,
    id: &str,
    mut filing: Filing,
    gate: Option<FileGate<'_>>,
    tell: impl Fn(FilingStep) + Sync,
) -> (bool, &'static str, Filing) {
    let (signed, sent, reached) = (OnceCell::new(), AtomicUsize::new(0), AtomicBool::new(false));
    let step = |step: &str, done: usize, of: usize| {
        tell(FilingStep { step: step.into(), done: done as u32, of: of as u32, wait_ms: 0 })
    };
    let slot: Mutex<Option<OwnedSemaphorePermit>> = Mutex::new(None);
    let never_hurried = Notify::new();
    let hurry = gate.map_or(&never_hurried, |gate| gate.hurry);
    let (signed, sent, step, wanted, slot_ref) = (&signed, &sent, &step, &filing, &slot);
    let (reached_ref, tell_ref) = (&reached, &tell);
    let filed = again_hurried(
        hurry,
        move || async move {
            let held_permit = if let Some(gate) = gate {
                let wait_at = tokio::time::Instant::now();
                let permit = tokio::select! {
                    biased;
                    () = gate.cancel.cancelled() => return Err(End::Done),
                    res = gate.bg.clone().acquire_owned() => match res {
                        Ok(p) => p,
                        Err(_) => return Err(End::Done),
                    },
                };
                let waited_ms = wait_at.elapsed().as_millis() as u64;
                info!("job.start", kind = "file", job = gate.seq, waited_ms = waited_ms);
                Some((permit, std::time::Instant::now()))
            } else {
                None
            };
            let attempt = async {
                let origin = origin(&wanted.city).map_err(End::Fatal)?;
                let (papers, named) = signed
                    .get_or_try_init(|| async {
                        step("filing", 0, 0);
                        present(&filer.http, &origin, &wanted.event).await?;
                        sign(tree, filer, id, wanted).await
                    })
                    .await?;
                reached_ref.store(true, Relaxed);
                deliver(&filer.http, &origin, &papers.held).await?;
                let tell = |n| step("filing", n, papers.texts.len());
                texts(&filer.http, &origin, &papers.texts, &tell).await?;
                if named.is_empty() {
                    return Ok(()); // no audio goes
                }
                let tell = |n| step("audio", n, named.len());
                upload(tree, &filer.http, &origin, filer.tape(id)?, named, sent, &tell).await
            };
            let attempt = if let Some(gate) = gate {
                tokio::select! {
                    biased;
                    () = gate.cancel.cancelled() => Err(End::Done),
                    res = attempt => res,
                }
            } else {
                attempt.await
            };
            if let (Some(gate), Some((permit, started))) = (gate, held_permit) {
                let ms = started.elapsed().as_millis() as u64;
                match &attempt {
                    Ok(()) => {
                        info!("job.done", kind = "file", job = gate.seq, code = "ok", ms = ms);
                        gate.jobs_done.add(1);
                    }
                    Err(End::Done) if gate.cancel.is_cancelled() => {
                        info!(
                            "job.done",
                            kind = "file",
                            job = gate.seq,
                            code = "cancelled",
                            ms = ms
                        );
                    }
                    Err(end) => {
                        let c = match *end {
                            End::Retry(c) | End::Fatal(c) => c,
                            End::Done => "done",
                        };
                        warn!("job.done", kind = "file", job = gate.seq, code = c, ms = ms);
                        gate.jobs_failed.add(1);
                    }
                }
                if matches!(attempt, Err(End::Retry(_))) {
                    *slot_ref.lock().unwrap_or_else(PoisonError::into_inner) = Some(permit);
                }
            }
            attempt
        },
        |why, wait_ms, n| {
            warn!("job.again", kind = "file", why = why, wait_ms = wait_ms, n = n);
            let _ = slot_ref.lock().unwrap_or_else(PoisonError::into_inner).take(); // dropped: release gate before sleeping
            tell_ref(FilingStep { step: why.into(), done: 0, of: 0, wait_ms });
        },
    );
    let (cancelled, said) = if let Some(gate) = gate {
        tokio::select! {
            biased;
            () = gate.cancel.cancelled() => (true, "cancelled"),
            res = filed => match res {
                Ok(()) | Err(End::Done) => (gate.cancel.is_cancelled(), "city.filed"),
                Err(End::Retry(code) | End::Fatal(code)) => (false, code),
            },
        }
    } else {
        match filed.await {
            Ok(()) | Err(End::Done) => (false, "city.filed"),
            Err(End::Retry(code) | End::Fatal(code)) => (false, code),
        }
    };
    if cancelled {
        let (said, filing) = withdrawn(filing, reached.load(Relaxed));
        return (true, said, filing);
    }
    // Audio went only if there was some to go.
    filing.audio &= signed.get().is_none_or(|(_, named)| !named.is_empty());
    filing.state = said.into();
    (false, said, filing)
}

/// Whether the event at `path` is still in the calendar: its record is there, not removed.
async fn present(http: &Client, origin: &str, path: &str) -> Result<(), End> {
    let query = Query::one(&path.parse().map_err(|_| End::Fatal("city.event.gone"))?);
    let url = query.url(origin).map_err(|_| End::Fatal("city.event.gone"))?;
    let (held, _) = query.read(&get(http, &url).await?).map_err(|_| End::Retry("city.busy"))?;
    let there = held.records.iter().any(|record| record.body.is_some());
    if there { Ok(()) } else { Err(End::Fatal("city.event.gone")) }
}

/// The records that go, signed once for all attempts so that each gives the same, and the
/// audio's parts as they are named in them.
async fn sign(
    tree: &Tree,
    filer: &Filer,
    id: &str,
    filing: &Filing,
) -> Result<(Papers, Vec<AudioPart>), End> {
    let recording = filer.shelf.read(id).map_err(|_| End::Fatal("shelf"))?;
    let recording = recording.ok_or(End::Fatal("recording.gone"))?;
    // Audio destroyed since it was asked for, by the person or by their choice of how long it
    // stays, leaves the text to go alone.
    let tape = filer.tape(id)?;
    let named =
        if filing.audio && tape::kept(&tape.0) { named(tree, tape).await? } else { Vec::new() };
    let papers = records_parts(&filer.me, filing, &recording, &named, wall_ms() as i64);
    Ok((papers.map_err(End::Fatal)?, named))
}

pub(crate) async fn deliver_records(http: &Client, origin: &str, held: &Held) -> Result<(), End> {
    deliver(http, origin, held).await
}

/// Gives the records to the host at `origin`, with their bodies, a batch at a time (record.md
/// § Delivering), and says what the host made of them.
async fn deliver(http: &Client, origin: &str, held: &Held) -> Result<(), End> {
    let url = Query::default().url(origin).map_err(|_| End::Fatal("city.address"))?;
    for batch in held.records.chunks(BATCH) {
        let body = |record: &Record| Some((record.body?, held.bodies.get(&record.body?)?.clone()));
        let batch_held =
            Held { records: batch.to_vec(), bodies: batch.iter().filter_map(body).collect() };
        let sent = http.post(&url).header(CONTENT_TYPE, "application/cbor");
        let sent = sent.body(zu::query::answer(&batch_held, None)).send().await;
        let reply = status(sent.map_err(|_| End::Retry("city.unreachable"))?)?;
        let said = reply.bytes().await.map_err(|_| End::Retry("city.unreachable"))?;
        let Ok(Value::Map(mut said)) = Value::decode(&said) else {
            return Err(End::Retry("city.busy"));
        };
        let Some(Value::Map(stat)) = said.remove("stat") else {
            return Err(End::Retry("city.busy"));
        };
        for record in batch {
            let said = stat.get(&record.cid().to_string());
            let word = WORDS.iter().find(|(w, _)| matches!(said, Some(Value::Str(s)) if s == w));
            match word.map_or(End::Fatal("city.deny"), |(_, end)| *end) {
                End::Done => {}
                end => return Err(end),
            }
        }
    }
    Ok(())
}

/// Gives the host the transcript and translation files the take names (blob.md § Uploading),
/// after the take: a host takes a file only once a record names it. A refusal is the filing's,
/// with the host's own word for it: without its text the take is not there to read.
async fn texts(
    http: &Client,
    origin: &str,
    texts: &[TextFile],
    tell: &(dyn Fn(usize) + Sync),
) -> Result<(), End> {
    for (n, (file, bytes)) in texts.iter().enumerate() {
        let url = zu::blob::upload(origin, &file.cid).map_err(|_| End::Fatal("id.sign"))?;
        let put = http.put(url).header(CONTENT_TYPE, "application/octet-stream");
        status(put.body(bytes.clone()).send().await.map_err(|_| End::Retry("city.unreachable"))?)?;
        tell(n + 1);
    }
    Ok(())
}

/// What stops the audio once the text is there says so.
fn audio(end: End) -> End {
    match end {
        End::Fatal("city.big") => End::Fatal("city.audio.big"),
        End::Fatal(_) => End::Fatal("city.audio.deny"),
        end => end,
    }
}

/// A part's loudness, one `'0'..='9'` a second of audio, as pol's archive draws its bars.
pub(crate) struct Levels {
    t0: u32,
    lv: String,
    sec_idx: u32,
    sec_peak: i32,
    has_sec: bool,
}

impl Levels {
    pub(crate) fn new(t0: u32) -> Self {
        Self { t0, lv: String::new(), sec_idx: 0, sec_peak: 0, has_sec: false }
    }

    /// A block at `t_ms` whose loudest sample is `peak` on the 16-bit scale.
    pub(crate) fn push(&mut self, t_ms: u32, peak: i32) {
        let idx = t_ms.saturating_sub(self.t0) / LV_WINDOW_MS;
        if self.has_sec && idx != self.sec_idx {
            self.lv.push(level_char(self.sec_peak));
            let gap = idx.saturating_sub(self.sec_idx + 1);
            for _ in 0..gap {
                self.lv.push('0');
            }
            self.sec_peak = peak;
            self.sec_idx = idx;
        } else {
            self.has_sec = true;
            self.sec_idx = idx;
            self.sec_peak = self.sec_peak.max(peak);
        }
    }

    pub(crate) fn finish(mut self) -> String {
        if self.has_sec {
            self.lv.push(level_char(self.sec_peak));
        }
        self.lv
    }
}

struct PartBuilder {
    t0: u32,
    pcm: Vec<u8>,
    levels: Levels,
}

impl PartBuilder {
    fn new(t0: u32) -> Self {
        Self { t0, pcm: Vec::new(), levels: Levels::new(t0) }
    }

    fn push_block(&mut self, t_ms: u32, samples: &[i16]) {
        let peak = samples.iter().map(|&s| i32::from(s).abs()).max().unwrap_or(0);
        self.levels.push(t_ms, peak);
        self.pcm.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));
    }

    fn finish(self) -> (AudioPart, Vec<u8>) {
        let samples = (self.pcm.len() / 2) as u64;
        let dur = ((samples * 1_000) / u64::from(TAPE_RATE_HZ)) as u32;
        let wav = [wav_header(samples as u32), self.pcm].concat();
        let file = Blob {
            cid: Cid::of(Codec::Raw, &wav),
            mime: AUDIO_TYPE.into(),
            size: wav.len() as u64,
        };
        (AudioPart { t0: self.t0, dur, lv: self.levels.finish(), file }, wav)
    }
}

/// Opus packets a part repeats from the one before it, for its decoder to settle on before the
/// part's own first sample (RFC 7845 §4.6 asks for 80 ms of pre-roll: four 20 ms packets).
const OPUS_PREROLL_PACKETS: usize = 4;

/// A part filed as the tape keeps it: FLAC frames numbered from the part's start, or Opus packets
/// after the pre-roll its head says to skip.
struct KeptPart {
    t0: u32,
    format: &'static Format,
    skip: u32,
    blocks: u32,
    levels: Levels,
    flac: Vec<u8>,
    packets: Vec<Vec<u8>>,
}

impl KeptPart {
    fn new(t0: u32, format: &'static Format, delay: u32, preroll: &VecDeque<Vec<u8>>) -> Self {
        let packet_frames = format.block_frames() as u32 / OPUS_PACKETS_PER_BLOCK as u32;
        Self {
            t0,
            format,
            skip: delay + preroll.len() as u32 * packet_frames,
            blocks: 0,
            levels: Levels::new(t0),
            flac: Vec::new(),
            packets: preroll.iter().cloned().collect(),
        }
    }

    fn push(
        &mut self,
        coded: &Coded,
        samples: &[f32],
        preroll: &mut VecDeque<Vec<u8>>,
    ) -> io::Result<()> {
        let peak = samples.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        self.levels.push(coded.index * tape::BLOCK_MS, (peak * 32_768.0) as i32);
        match self.format.codec {
            AudioCodec::Flac => {
                let frame = codec::renumber_flac_frame(coded.bytes, self.blocks)
                    .ok_or(io::Error::new(io::ErrorKind::InvalidData, "block does not open"))?;
                self.flac.extend(frame);
            }
            AudioCodec::Opus => {
                for packet in audio::opus_packets(coded.bytes)? {
                    self.packets.push(packet.to_vec());
                    preroll.push_back(packet.to_vec());
                    if preroll.len() > OPUS_PREROLL_PACKETS {
                        preroll.pop_front();
                    }
                }
            }
        }
        self.blocks += 1;
        Ok(())
    }

    fn finish(self) -> io::Result<(AudioPart, Vec<u8>)> {
        let bytes = match self.format.codec {
            AudioCodec::Flac => {
                let frames = u64::from(self.blocks) * self.format.block_frames() as u64;
                [audio::flac_head(self.format, frames), self.flac].concat()
            }
            AudioCodec::Opus => {
                let mut stream = audio::OggOpus::new(Vec::new(), self.format, self.skip)?;
                self.packets.iter().try_for_each(|packet| stream.push(packet))?;
                stream.finish()?
            }
        };
        let file = Blob {
            cid: Cid::of(Codec::Raw, &bytes),
            mime: self.format.mime().into(),
            size: bytes.len() as u64,
        };
        let dur = self.blocks * tape::BLOCK_MS;
        Ok((AudioPart { t0: self.t0, dur, lv: self.levels.finish(), file }, bytes))
    }
}

/// The recording's audio as WAV files of `PART` each, read on a supervised blocking task as they
/// are wanted, each with its start offset, duration, waveform levels, and blob descriptor: one
/// part in memory at a time, none on disk in the clear.
fn parts(
    tree: &Tree,
    (dir, key): (PathBuf, [u8; 32]),
) -> queue::Rx<io::Result<(AudioPart, Vec<u8>)>> {
    let (tx, rx) = queue::bounded(tree.stats(), "city.audio", CITY_QUEUE_PARTS, Full::Wait);
    let blocking_tree = tree.clone();
    tree.spawn("city.audio", async move {
        let tx_block = tx.clone();
        let outcome = blocking_tree
            .blocking("city.audio", move || {
                match tape::coded::describe(&dir) {
                    Ok(Some((format, delay))) if format.files_as_kept => {
                        let sent = kept_parts(&dir, &key, format, delay, &tx_block);
                        if let Err(error) = sent {
                            let _ = tx_block.send_blocking(Err(error)); // dropped: send fails only after the filing task stopped listening
                        }
                        return;
                    }
                    Err(error) => {
                        let _ = tx_block.send_blocking(Err(error)); // dropped: send fails only after the filing task stopped listening
                        return;
                    }
                    Ok(_) => {}
                }
                let mut part = PartBuilder::new(0);
                let send = |builder: PartBuilder| {
                    let _ = tx_block.send_blocking(Ok(builder.finish())); // dropped: send fails only after the filing task stopped listening
                };
                let read = tape::read(&dir, &key, &Pass::City, |block| {
                    if block.t_ms / PART != part.t0 / PART {
                        send(std::mem::replace(&mut part, PartBuilder::new(block.t_ms)));
                    }
                    part.push_block(block.t_ms, &block.pcm);
                });
                match read {
                    Ok(0) => {}
                    Ok(_) => send(part),
                    Err(error) => {
                        let _ = tx_block.send_blocking(Err(error)); // dropped: send fails only after the filing task stopped listening
                    }
                }
            })
            .await;
        if outcome.is_err() {
            let _ = tx.send(Err(io::Error::other("tape read broke"))).await; // dropped: send fails only after the filing task stopped listening
        }
    });
    rx
}

/// The parts of a tape filed as it keeps it, sent one at a time as each is whole.
fn kept_parts(
    dir: &std::path::Path,
    key: &[u8; 32],
    format: &'static Format,
    delay: u32,
    tx: &queue::Tx<io::Result<(AudioPart, Vec<u8>)>>,
) -> io::Result<()> {
    let (mut part, mut preroll, mut failed) = (None::<KeptPart>, VecDeque::new(), None);
    let send = |part: KeptPart| {
        let _ = tx.send_blocking(part.finish()); // dropped: send fails only after the filing task stopped listening
    };
    tape::read_heard(dir, key, &Pass::City, |coded, samples| {
        if failed.is_some() {
            return;
        }
        let t_ms = coded.index * tape::BLOCK_MS;
        if part.as_ref().is_some_and(|part: &KeptPart| t_ms / PART != part.t0 / PART)
            && let Some(done) = part.take()
        {
            send(done);
        }
        let current = part.get_or_insert_with(|| KeptPart::new(t_ms, format, delay, &preroll));
        if let Err(error) = current.push(&coded, samples, &mut preroll) {
            failed = Some(error);
        }
    })?;
    if let Some(error) = failed {
        return Err(error);
    }
    if let Some(done) = part {
        send(done);
    }
    Ok(())
}

/// Each part of the audio, read once to name it before anything goes.
async fn named(tree: &Tree, tape: (PathBuf, [u8; 32])) -> Result<Vec<AudioPart>, End> {
    let (mut parts, mut named) = (parts(tree, tape), Vec::new());
    while let Some(part) = parts.recv().await {
        let (meta, _) = part.map_err(|_| End::Fatal("tape"))?;
        named.push(meta);
    }
    Ok(named)
}

/// Gives the host each part it does not have yet (blob.md § Uploading), read again from the
/// tape; `sent` counts the parts it has. `tell` hears how many it has.
async fn upload(
    tree: &Tree,
    http: &Client,
    origin: &str,
    tape: (PathBuf, [u8; 32]),
    named: &[AudioPart],
    sent: &AtomicUsize,
    tell: &(dyn Fn(usize) + Sync),
) -> Result<(), End> {
    let mut parts = parts(tree, tape);
    for (n, expected) in named.iter().enumerate() {
        let part = parts.recv().await.ok_or(End::Fatal("tape"))?;
        let (read, wav) =
            part.ok().filter(|(read, _)| read == expected).ok_or(End::Fatal("tape"))?;
        if n >= sent.load(Relaxed) {
            let url = zu::blob::upload(origin, &read.file.cid).map_err(|_| End::Fatal("tape"))?;
            let put = http.put(url).header(CONTENT_TYPE, "application/octet-stream").body(wav);
            status(put.send().await.map_err(|_| End::Retry("city.unreachable"))?).map_err(audio)?;
            sent.store(n + 1, Relaxed);
        }
        tell(n + 1);
    }
    Ok(())
}
