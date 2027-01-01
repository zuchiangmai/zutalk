use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU8;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wiremock::matchers::{method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};
use zu::SecretKey;
use zutalk_core::ai::write::{
    Answer, Draft, GUARDS, Journal, MODELS, Plan, SEGMENT_MAX_MS, SegmentState, WAV_QUEUE_CHUNKS,
    answers, clear_failure, ends, judge, lines, numbers, numbers_in, plan_segments, record_failure,
    request, status, sweep, tokens, transcription, wav_header, write, write_with,
};
use zutalk_core::capture::clock::{BLOCK, Block};
use zutalk_core::capture::tape::Writer;
use zutalk_core::id::keys::{Keys, Lease, Me, Ours, Secret, Service};
use zutalk_core::live::lines::{Line, Token};
use zutalk_core::record::shelf::{About, RECORDING, Said, Shelf};
use zutalk_core::rt::stats::Stats;
use zutalk_core::rt::supervise::{End, Tree};

const ME: &str = "did:zu:ewvi7nxzyoun6zhxrhs64oiz";
const ID: &str = "kx7q2m5v4tbn3hpw";
const NAME: &str = "zutalk-kx7q2m5v4tbn3hpw.ogg";
const NOW: i64 = 1_800_000_000_000;
const TAPE_KEY: [u8; 32] = [7; 32];

fn owned(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

fn strings(all: &[&str]) -> Vec<String> {
    all.iter().map(|s| s.to_string()).collect()
}

/// A token as the whole-session service sends it: settled, and with its times.
fn token(text: &str, language: &str, start_ms: u32, end_ms: u32) -> Token {
    Token {
        text: text.into(),
        start_ms,
        end_ms,
        is_final: true,
        speaker: "1".into(),
        language: language.into(),
        into: None,
    }
}

/// Pieces said one after another, each `ms` long, from `at`.
fn run(pieces: &[&str], language: &str, at: u32, ms: u32) -> Vec<Token> {
    let at = |i: usize| at + i as u32 * ms;
    pieces.iter().enumerate().map(|(i, p)| token(p, language, at(i), at(i) + ms)).collect()
}

fn line(language: &str, text: &str) -> Line {
    Line {
        t0: 0,
        t1: 3_000,
        speaker: "1".into(),
        language: language.into(),
        text: text.into(),
        ..Line::default()
    }
}

fn plan(soniox: &str, openrouter: &str, into: &[&str]) -> Plan {
    Plan {
        id: ID.into(),
        spoken: strings(&["en", "zh"]),
        into: strings(into),
        terms: vec![("ZuTalk".into(), owned(&[("zh", "ZuTalk"), ("th", "ซูทอล์ก")]))],
        topic: "Shipping schedule".into(),
        model: "stt-async-v6".into(),
        soniox: format!("{soniox}/v1"),
        openrouter: format!("{openrouter}/api/v1"),
        ..Plan::default()
    }
}

fn texts(lines: &[Line]) -> Vec<&str> {
    lines.iter().map(|l| l.text.as_str()).collect()
}

#[test]
fn a_silence_over_two_seconds_ends_a_line_and_a_shorter_one_does_not() {
    let mut tokens = run(&[" We", " ship", " in", " March"], "en", 0, 300);
    tokens.extend(run(&[" Then", " we", " invoice"], "en", 1_200 + 2_100, 300));
    tokens.extend(run(&[" and", " wait"], "en", 4_200 + 1_900, 300));
    let spoken = strings(&["en"]);
    assert_eq!(texts(&lines(&tokens, &spoken)), ["We ship in March", "Then we invoice and wait"]);
}

#[test]
fn a_sentence_end_ends_a_line_only_once_it_has_run_four_seconds() {
    let short = run(&[" Yes", ".", " We", " ship", " in", " March", "."], "en", 0, 400);
    let mut tokens = short.clone();
    tokens.extend(run(&[" Next", " week", " we", " invoice", "."], "en", 2_800, 400));
    let spoken = strings(&["en"]);
    // "Yes." ran 0.8 s; "…March." ran 2.8 s; with the next words it runs past 4 s.
    let got = lines(&tokens, &spoken);
    assert_eq!(texts(&got), ["Yes. We ship in March. Next week we invoice."]);

    let slow = run(&[" We", " ship", " five", " thousand", " units", "."], "en", 0, 800);
    let mut tokens = slow;
    tokens.extend(run(&[" Then", " we", " invoice", "."], "en", 4_800, 300));
    assert_eq!(
        texts(&lines(&tokens, &spoken)),
        ["We ship five thousand units.", "Then we invoice."]
    );
}

#[test]
fn chinese_ends_at_its_own_full_stop() {
    let said = ["我", "们", "下", "个", "月", "发", "货", "五", "千", "件", "。"];
    let mut tokens = run(&said, "zh", 0, 400);
    tokens.extend(run(&["好", "的", "。"], "zh", 4_400, 300));
    tokens.extend(run(&["谢", "谢", "。"], "zh", 5_300, 300));
    let spoken = strings(&["zh", "en"]);
    assert_eq!(texts(&lines(&tokens, &spoken)), ["我们下个月发货五千件。", "好的。谢谢。"]);
    // An English full stop in a Chinese line is not the row's mark.
    let latin = run(&["我", "们", "发", "货", ".", "好", "的"], "zh", 0, 800);
    assert_eq!(lines(&latin, &spoken).len(), 1);
}

#[test]
fn a_line_with_no_end_is_cut_before_twenty_seconds_and_never_inside_a_word() {
    // Thai marks no sentence end. The service sends a word in pieces, and a piece inside a
    // word is no place to cut.
    let words = ["ประชุม", "สินค้า", "ราคา", "ลูกค้า", "โรงงาน", "สัปดาห์"];
    let mut pieces = Vec::new();
    for n in 0..30 {
        let word = words[n % words.len()];
        let split = word.char_indices().nth(1).map(|(at, _)| at).unwrap_or(word.len());
        pieces.extend([&word[..split], &word[split..]]);
    }
    let tokens = run(&pieces, "th", 0, 450);
    let got = lines(&tokens, &strings(&["th", "en"]));
    assert!(got.len() >= 2, "{:?}", texts(&got));
    for line in &got {
        assert!(line.t1 - line.t0 <= 20_000, "{line:?}");
        assert!(words.iter().any(|w| line.text.starts_with(w)), "{}", line.text);
        assert!(words.iter().any(|w| line.text.ends_with(w)), "{}", line.text);
    }
    assert_eq!(got.iter().map(|l| l.text.clone()).collect::<String>(), pieces.concat());
}

#[test]
fn a_line_is_cut_before_two_hundred_and_forty_characters() {
    let pieces: Vec<String> = (0..60).map(|n| format!(" word{n:02}")).collect();
    let pieces: Vec<&str> = pieces.iter().map(String::as_str).collect();
    let got = lines(&run(&pieces, "en", 0, 100), &strings(&["en"]));
    assert_eq!(got.len(), 2);
    assert!(got.iter().all(|l| l.text.chars().count() <= 240));
    assert!(got[1].text.starts_with("word"));
}

#[test]
fn ends_is_a_rule_of_the_open_line_and_the_next_token() {
    let open = Line { t0: 0, t1: 4_500, text: "We ship.\u{201d}".into(), ..line("en", "") };
    assert!(ends(&open, &token(" Then", "en", 4_600, 4_900)), "a mark behind a closer");
    let early = Line { t1: 3_900, ..open.clone() };
    assert!(!ends(&early, &token(" Then", "en", 4_000, 4_300)));
    assert!(ends(&early, &token(" Then", "en", 6_000, 6_300)), "a silence ends it anyway");
    let long = Line { t0: 0, t1: 19_900, text: "and the hotsp".into(), ..line("en", "") };
    assert!(!ends(&long, &token("ot", "en", 19_900, 20_200)), "not inside a word");
    assert!(ends(&long, &token(" then", "en", 19_900, 20_200)));
    // Times that run backwards are not a reason to panic.
    let odd = Line { t0: 9_000, t1: 100, ..open };
    let _ = ends(&odd, &token(" x", "en", 0, 0));
}

// ---- 2. the upload ----

#[test]
fn the_wav_header_says_16_khz_mono_16_bit_and_the_length() {
    let header = wav_header(16_000);
    let word = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap());
    let half = |at: usize| u16::from_le_bytes(header[at..at + 2].try_into().unwrap());
    assert_eq!(header.len(), 44);
    assert_eq!(
        (&header[0..4], &header[8..16], &header[36..40]),
        (&b"RIFF"[..], &b"WAVEfmt "[..], &b"data"[..])
    );
    assert_eq!((word(4), word(16), half(20), half(22)), (36 + 32_000, 16, 1, 1));
    assert_eq!((word(24), word(28), half(32), half(34), word(40)), (16_000, 32_000, 2, 16, 32_000));
}

#[test]
fn the_transcription_is_asked_with_the_glossary_and_the_topic() {
    let plan = plan("https://s", "https://o", &["zh", "th"]);
    let body = transcription(&plan, NAME, "file-1");
    assert_eq!(body["model"], "stt-async-v6");
    assert_eq!(body["file_id"], "file-1");
    assert_eq!(body["client_reference_id"], NAME);
    assert_eq!(body["language_hints"], json!(["en", "zh"]));
    assert_eq!(body["language_hints_strict"], true);
    assert_eq!(body["enable_language_identification"], true);
    assert_eq!(body["enable_speaker_diarization"], true);
    assert_eq!(body["context"]["terms"], json!(["ZuTalk", "ซูทอล์ก"]));
    assert_eq!(
        body["context"]["general"],
        json!([{ "key": "topic", "value": "Shipping schedule" }])
    );
    let bare = Plan { spoken: Vec::new(), terms: Vec::new(), topic: String::new(), ..plan };
    let bare_body = transcription(&bare, NAME, "file-1");
    assert!(bare_body["context"].is_null());
    assert!(bare_body["language_hints_strict"].is_null());
}

#[test]
fn live_and_refine_requests_carry_general_text_terms_and_translation_terms() {
    use zutalk_core::knowledge::glossary::Term;
    use zutalk_core::knowledge::topic::{
        self, ALWAYS_TOPIC_ID, CONTEXT_PROMPT_BACKGROUND_CHARS, Topic, TopicFact, TranslationPair,
    };
    use zutalk_core::live::lane::{self, Setup as LaneSetup, Stream};

    let topic_doc = Topic {
        id: ALWAYS_TOPIC_ID.into(),
        pinned: true,
        domain: "Philosophy".into(),
        facts: vec![TopicFact { key: "Book".into(), value: "Republic".into() }],
        background: "Third night cave allegory notes. ".repeat(150),
        terms: vec![Term { said: "Polis".into(), written: owned(&[("zh", "城邦")]) }],
        translation_terms: vec![TranslationPair {
            source: "Agora".into(), target: "广场".into()
        }],
        ..Topic::default()
    };
    let ctx = topic::assemble_context(&[topic_doc], &[], "Night Three");

    // 1. Live `lane::config` carries general, text, terms, translation_terms on TwoWay.
    let base = LaneSetup { model: "stt-rt-v6".into(), ..LaneSetup::default() };
    let two_way = lane::config(
        "k",
        &Stream::TwoWay("en".into(), "zh".into()),
        &topic::apply_live(&ctx, &Stream::TwoWay("en".into(), "zh".into()), base.clone()),
    );
    assert!(two_way["context"]["general"].as_array().unwrap().len() >= 3);
    assert!(two_way["context"]["text"].as_str().unwrap().contains("cave allegory"));
    assert!(two_way["context"]["terms"].as_array().unwrap().iter().any(|v| v == "Polis"));
    assert!(two_way["context"]["terms"].as_array().unwrap().iter().any(|v| v == "Agora"));
    let pairs = two_way["context"]["translation_terms"].as_array().unwrap();
    assert!(pairs.iter().any(|p| p["source"] == "Agora" && p["target"] == "广场"));
    assert!(pairs.iter().any(|p| p["source"] == "Polis" && p["target"] == "城邦"));

    // Transcribe stream still carries general/text/terms, omits translation_terms.
    let transcribe = lane::config(
        "k",
        &Stream::Transcribe,
        &topic::apply_live(&ctx, &Stream::Transcribe, base.clone()),
    );
    assert!(transcribe["context"]["general"].is_array());
    assert!(transcribe["context"]["text"].is_string());
    assert!(transcribe["context"]["translation_terms"].is_null());

    // Empty context omits `context` entirely.
    let empty_cfg = lane::config("k", &Stream::TwoWay("en".into(), "zh".into()), &base);
    assert!(empty_cfg["context"].is_null());

    // 2. Refine Soniox `transcription()` carries general, text, terms, translation_terms.
    let refine_plan = Plan {
        general: ctx.general.clone(),
        background: ctx.text.clone(),
        terms: ctx.terms.iter().map(|t| (t.said.clone(), t.written.clone())).collect(),
        translation_pairs: ctx
            .translation_pairs
            .iter()
            .map(|p| (p.source.clone(), p.target.clone()))
            .collect(),
        topic: "Night Three".into(),
        ..plan("https://s", "https://o", &["zh"])
    };
    let tr = transcription(&refine_plan, NAME, "file-1");
    assert!(tr["context"]["general"].as_array().unwrap().len() >= 3);
    assert!(tr["context"]["text"].as_str().unwrap().contains("cave allegory"));
    assert!(tr["context"]["terms"].as_array().unwrap().iter().any(|v| v == "Agora"));
    assert_eq!(
        tr["context"]["translation_terms"],
        json!([{ "source": "Agora", "target": "广场" }])
    );

    // 3. Refine OpenRouter `request()` injects bounded Facts, Background, Glossary, Pairs while
    // preserving ZDR and strict JSON schema.
    let l0 = line("en", "We talked about the Agora.");
    let req = request(&MODELS[0], &refine_plan, &[], &[(0, &l0)]);
    let system = req["messages"][0]["content"].as_str().expect("system prompt");
    assert!(system.contains("Facts:"));
    assert!(system.contains("Background:"));
    assert!(system.contains("Glossary:"));
    assert!(system.contains("Pairs:"));
    assert!(system.contains("Agora"));
    let bg_section = system.split("Background: ").nth(1).unwrap().split("\nPairs:").next().unwrap();
    assert!(bg_section.chars().count() <= CONTEXT_PROMPT_BACKGROUND_CHARS);
    assert_eq!(req["provider"]["zdr"], true);
    assert_eq!(req["provider"]["data_collection"], "deny");
    assert_eq!(req["response_format"]["json_schema"]["strict"], true);
}

#[test]
fn a_transcript_becomes_settled_tokens_and_anything_else_is_no_transcript() {
    let transcript = json!({ "tokens": [
        { "text": "你好", "start_ms": 10, "end_ms": 250, "confidence": 0.9, "language": "zh", "speaker": 2 },
        { "text": " hi", "speaker": "3" },
    ]});
    let got = tokens(&transcript).unwrap();
    assert_eq!(got[0], Token { speaker: "2".into(), ..token("你好", "zh", 10, 250) });
    assert_eq!(got[1], Token { speaker: "3".into(), ..token(" hi", "", 0, 0) });
    assert_eq!(tokens(&json!({ "tokens": [] })), Some(Vec::new()));
    assert_eq!(tokens(&json!({ "error_type": "x" })), None);
}

#[test]
fn a_status_is_a_code_from_one_table() {
    assert_eq!(status(200), Ok(()));
    assert_eq!(status(201), Ok(()));
    assert_eq!(status(401), Err(End::Fatal("key-refused")));
    assert_eq!(status(403), Err(End::Fatal("key-refused")));
    assert_eq!(status(402), Err(End::Fatal("out-of-credit")));
    for busy in [408, 429, 500, 503] {
        assert_eq!(status(busy), Err(End::Retry("service-busy")));
    }
    assert_eq!(status(400), Err(End::Fatal("request-refused")));
}

#[test]
fn the_journal_is_whole_on_disk_or_not_there() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(Journal::load(dir.path()), Ok(Journal::default()));
    let journal = Journal {
        name: Some(NAME.into()),
        owed: strings(&["files/f1", "transcriptions/t1"]),
        take: 2,
        failed: None,
        ..Journal::default()
    };
    journal.save(dir.path()).unwrap();
    assert_eq!(Journal::load(dir.path()), Ok(journal));
    assert!(!dir.path().join("write.json.new").exists());
    std::fs::write(dir.path().join(Journal::FILE), b"{ torn").unwrap();
    assert_eq!(Journal::load(dir.path()), Err(End::Fatal("journal")));
    assert_eq!(record_failure(dir.path(), "journal", NOW), Err(End::Fatal("journal")));
    assert_eq!(std::fs::read(dir.path().join(Journal::FILE)).unwrap(), b"{ torn");
}

// ---- 3. the translator ----

#[test]
fn every_request_says_nothing_may_be_kept_and_holds_the_translator_to_the_schema() {
    let plan = plan("https://s", "https://o", &["zh", "th"]);
    let (before, said) = (line("en", "Good morning."), line("en", "We ship 5,000 units."));
    for model in MODELS {
        let body = request(model, &plan, &[&before], &[(7, &said)]);
        let provider = &body["provider"];
        assert_eq!(provider["zdr"], true);
        assert_eq!(provider["data_collection"], "deny");
        assert_eq!(provider["require_parameters"], true);
        assert_eq!(provider["allow_fallbacks"], false);
        assert_eq!(provider["only"], json!(["amazon-bedrock"]));
        assert_eq!(provider["only"], json!(model.only));
        assert!(!model.only.is_empty());
        assert_eq!(body["model"], model.id);
        assert_eq!(body["reasoning"]["effort"], model.reasoning);
        let format = &body["response_format"];
        assert_eq!(
            (&format["type"], &format["json_schema"]["strict"]),
            (&json!("json_schema"), &json!(true))
        );
        let answer = &format["json_schema"]["schema"]["properties"]["lines"]["items"];
        assert_eq!(answer["additionalProperties"], false);
        assert_eq!(answer["properties"]["to"]["required"], json!(["zh", "th"]));
        let system = body["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("Shipping schedule") && system.contains("ซูทอล์ก"));
        assert!(system.contains("never use ผม"), "the Thai row's register");
        let user: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(user["before"][0]["text"], "Good morning.");
        assert_eq!(user["lines"][0]["id"], 7);
        assert_eq!(user["lines"][0]["line"]["text"], "We ship 5,000 units.");
    }
    let ids: Vec<&str> = MODELS.iter().map(|m| m.id).collect();
    assert_eq!(ids, ["anthropic/claude-sonnet-4.6", "x-ai/grok-4.7", "z-ai/glm-5.3"]);
    assert_eq!(MODELS[0].reasoning, "low");
    assert_eq!(MODELS[1].reasoning, "low");
    assert_eq!(MODELS[2].reasoning, "low");
}

fn reply(content: &str) -> Value {
    json!({ "choices": [{ "message": { "content": content }, "finish_reason": "stop" }] })
}

const ONE: &str =
    r#"{"lines":[{"id":3,"unclear":false,"facts":["5000"],"to":{"zh":"我们发货5,000件。"}}]}"#;

#[test]
fn a_reply_is_answers_or_a_failure_however_it_is_dressed() {
    let answer = Answer {
        id: 3,
        unclear: false,
        facts: strings(&["5000"]),
        to: owned(&[("zh", "我们发货5,000件。")]),
    };
    assert_eq!(answers(&reply(ONE)), Ok(vec![answer]));
    let failed = End::Retry("translator-failed");
    // HTTP 200, and the failure in the body.
    assert_eq!(answers(&json!({ "error": { "code": 502, "message": "upstream" } })), Err(failed));
    let mut choice = reply(ONE);
    choice["choices"][0]["finish_reason"] = json!("error");
    assert_eq!(answers(&choice), Err(failed));
    choice["choices"][0]["finish_reason"] = json!("stop");
    choice["choices"][0]["error"] = json!({ "code": 500 });
    assert_eq!(answers(&choice), Err(failed));
    // Out of form: not JSON, a field the schema does not have, a field missing.
    let off = End::Retry("off-form");
    assert_eq!(answers(&reply("Sure! Here is")), Err(off));
    assert_eq!(answers(&reply(&ONE.replace("\"unclear\"", "\"maybe\""))), Err(off));
    assert_eq!(answers(&reply(r#"{"lines":[{"id":3}]}"#)), Err(off));
    assert_eq!(answers(&json!({})), Err(off));
}

fn draft<'a>(
    line: &'a Line,
    into: &'a str,
    text: &'a str,
    facts: &'a [String],
    plan: &'a Plan,
) -> Draft<'a> {
    Draft { line, into, text, facts, terms: &plan.terms }
}

fn guard(name: &str) -> zutalk_core::ai::write::Guard {
    GUARDS.iter().find(|(n, _)| *n == name).unwrap().1
}

#[test]
fn numbers_are_read_by_value_however_they_are_written() {
    assert_eq!(numbers("5,000 baht", false), [5_000.0]);
    assert_eq!(numbers("5k", false), [5_000.0]);
    assert_eq!(numbers("五千", true), [5_000.0]);
    assert_eq!(numbers("五千", false), Vec::<f64>::new());
    assert_eq!(numbers("5千万元", true), [50_000_000.0]);
    assert_eq!(numbers("三千四百五十万", true), [34_500_000.0]);
    assert_eq!(numbers("二〇二六年", true), [2_026.0]);
    assert_eq!(numbers("两千", true), [2_000.0]);
    assert_eq!(numbers("5.000 Stück", false), [5_000.0]);
    assert_eq!(numbers("0,5 %", false), [0.5]);
    assert_eq!(numbers("1.234,5", false), [1_234.5]);
    assert_eq!(numbers("5\u{202f}000 €", false), [5_000.0]);
    assert_eq!(numbers("5 millions d'euros", false), [5_000_000.0]);
    assert_eq!(numbers("5 Millionen", false), [5_000_000.0]);
    assert_eq!(numbers("5 ล้านบาท", false), [5_000_000.0]);
    assert_eq!(numbers("5 km, at 0.5%.", false), [5.0, 0.5]);
    // A month is named in other languages, so it is no number to find there.
    assert_eq!(numbers("3月15日", true), [15.0]);
    assert_eq!(numbers("3월", false), Vec::<f64>::new());
    assert_eq!(numbers("一起去", true), [1.0], "read only where a number is looked for");
}

#[test]
fn numbers_enforce_unicode_word_boundaries_and_language_scoping() {
    assert_eq!(numbers("3 bin bags", false), [3.0]);
    assert_eq!(numbers_in("3 bin bags", false, "en"), [3.0]);
    assert_eq!(numbers_in("3 bin lira", false, "tr"), [3_000.0]);
    assert_eq!(numbers("5 tỷ lệ", false), [5.0]);
    assert_eq!(numbers_in("5 tỷ lệ", false, "vi"), [5.0]);
    assert_eq!(numbers_in("5 tỷ đồng", false, "vi"), [5_000_000_000.0]);
    assert_eq!(numbers_in("5 tỷs", false, "vi"), [5.0]);
    assert_eq!(numbers("2 ألفاظ", false), [2.0]);
    assert_eq!(numbers_in("2 ألفاظ", false, "ar"), [2.0]);
    assert_eq!(numbers_in("2 ألف دولار", false, "ar"), [2_000.0]);
    assert_eq!(numbers_in("5 миллионный", false, "ru"), [5.0]);
    assert_eq!(numbers_in("5 миллионов", false, "ru"), [5_000_000.0]);
}

#[test]
fn the_facts_guard_compares_values_not_digit_strings() {
    let plan = plan("", "", &["zh", "th", "en"]);
    let facts = guard("facts");
    let said = line("en", "We ship 5,000 units in March.");
    let five = strings(&["5000"]);
    for good in ["我们三月发货5,000件。", "我们三月发货五千件。", "我们三月发货5千件。"]
    {
        assert!(facts(&draft(&said, "zh", good, &five, &plan)), "{good}");
    }
    assert!(!facts(&draft(&said, "zh", "我们三月发货500件。", &five, &plan)));
    assert!(!facts(&draft(&said, "zh", "我们三月发货。", &[], &plan)), "the line's own digits");
    let spelled = line("en", "We ship five thousand units.");
    assert!(facts(&draft(&spelled, "th", "เราส่งสินค้า 5k ชิ้น", &five, &plan)));
    assert!(!facts(&draft(&spelled, "th", "เราส่งสินค้า 50 ชิ้น", &five, &plan)));
    let chinese = line("zh", "我们发货五千件。");
    assert!(facts(&draft(&chinese, "en", "We ship 5,000 units.", &five, &plan)));
    assert!(!facts(&draft(&chinese, "en", "We ship some units.", &five, &plan)));
}

#[test]
fn the_glossary_guard_wants_a_term_said_written_the_glossarys_way() {
    let plan = plan("", "", &["zh", "th"]);
    let glossary = guard("glossary");
    let said = line("en", "Open zutalk on the laptop.");
    assert!(glossary(&draft(&said, "th", "เปิด ซูทอล์ก บนแล็ปท็อป", &[], &plan)));
    assert!(!glossary(&draft(&said, "th", "เปิดแอปบนแล็ปท็อป", &[], &plan)), "dropped");
    assert!(!glossary(&draft(&said, "th", "เปิด ZuTalk บนแล็ปท็อป", &[], &plan)), "not its way");
    let other = line("en", "Open the laptop.");
    assert!(glossary(&draft(&other, "th", "เปิดแล็ปท็อป", &[], &plan)), "not said, not wanted");
    let thai = line("th", "เปิด ซูทอล์ก ก่อน");
    assert!(glossary(&draft(&thai, "zh", "先打开ZuTalk", &[], &plan)), "said in its written form");
}

#[test]
fn the_script_guard_turns_down_an_answer_in_another_language() {
    let plan = plan("", "", &["zh", "th", "en"]);
    let script = guard("script");
    let said = line("en", "What is the difference between SKU and MOQ?");
    assert!(script(&draft(&said, "zh", "SKU 和 MOQ 有什么区别？", &[], &plan)));
    assert!(!script(&draft(&said, "th", "What is the difference?", &[], &plan)));
    assert!(script(&draft(&said, "th", "SKU กับ MOQ ต่างกันอย่างไร", &[], &plan)));
    assert!(!script(&draft(&said, "zh", "SKUとMOQの違いは何ですか", &[], &plan)), "Japanese");
    assert!(script(&draft(&line("en", "5,000."), "zh", "5,000。", &[], &plan)), "no letters");
    let products = line("en", "Use AWS Bedrock with Claude Opus and ZuTalk.");
    assert!(script(&draft(&products, "zh", "使用 AWS Bedrock 和 Claude Opus。", &[], &plan)));
    assert!(script(&draft(&products, "th", "ใช้ AWS Bedrock กับ ZuTalk", &[], &plan)));
    assert!(!script(&draft(&products, "zh", "Use AWS Bedrock with Claude Opus.", &[], &plan)));
}

#[test]
fn the_length_guard_turns_down_nothing_and_wild_lengths() {
    let plan = plan("", "", &["zh", "en"]);
    let length = guard("length");
    let said = line("en", "We ship in March.");
    assert!(length(&draft(&said, "zh", "我们三月发货。", &[], &plan)));
    assert!(!length(&draft(&said, "zh", " ", &[], &plan)));
    let long = "我们三月发货。".repeat(12);
    assert!(!length(&draft(&said, "zh", &long, &[], &plan)));
    let chinese = line("zh", "好的，我们三月发货，四月开票，五月收款。");
    assert!(!length(&draft(&chinese, "en", "OK.", &[], &plan)));
}

#[test]
fn the_forbidden_guard_keeps_a_gendered_thai_particle_out() {
    let plan = plan("", "", &["th"]);
    let forbidden = guard("forbidden");
    let said = line("en", "Thank you.");
    assert!(!forbidden(&draft(&said, "th", "ขอบคุณครับ", &[], &plan)));
    assert!(!forbidden(&draft(&said, "th", "ผมขอบคุณ", &[], &plan)));
    assert!(forbidden(&draft(&said, "th", "ขอบคุณ", &[], &plan)));
    assert!(forbidden(&draft(&said, "zh", "谢谢", &[], &plan)), "only a language's own words");
}

fn unsaid(language: &str, text: &str) -> Said {
    Said { line: line(language, text), via: owned(&[("text", "stt-async-v6")]) }
}

#[test]
fn judging_keeps_what_passes_and_marks_the_rest_unclear_never_a_guess() {
    let plan = plan("", "", &["zh", "th", "en"]);
    let mut said = unsaid("en", "Thank you.");
    let answer = Answer {
        id: 0,
        unclear: false,
        facts: Vec::new(),
        to: owned(&[("zh", " 谢谢。"), ("th", "ขอบคุณครับ"), ("en", "")]),
    };
    assert!(!judge(&mut said, Some(&answer), "model-a", &plan));
    assert_eq!(said.line.translations, owned(&[("zh", "谢谢。"), ("th", "")]));
    assert_eq!(said.via, owned(&[("text", "stt-async-v6"), ("zh", "model-a"), ("th", "unclear")]));
    // Asked again: a passing answer replaces the mark, and a failing one keeps what passed.
    let again =
        Answer { to: owned(&[("zh", "OK"), ("th", "ขอบคุณ")]), ..answer.clone() };
    assert!(judge(&mut said, Some(&again), "model-b", &plan));
    assert_eq!(said.line.translations, owned(&[("zh", "谢谢。"), ("th", "ขอบคุณ")]));
    assert_eq!(said.via, owned(&[("text", "stt-async-v6"), ("zh", "model-a"), ("th", "model-b")]));
    // A line the translator itself could not make out is unclear in every language.
    let mut unclear = unsaid("en", "Shots ten mesh.");
    let doubt =
        Answer {
            unclear: true, to: owned(&[("zh", "十张网"), ("th", "สิบตาข่าย")]), ..answer
        };
    assert!(!judge(&mut unclear, Some(&doubt), "model-a", &plan));
    assert_eq!(unclear.line.translations, owned(&[("zh", ""), ("th", "")]));
    assert!(!judge(&mut unsaid("en", "Hello."), None, "model-a", &plan), "no answer at all");
}

// ---- 4. the services, stood in for ----

struct Keyring {
    soniox: Option<&'static str>,
    openrouter: Option<&'static str>,
    refused: Mutex<Vec<Service>>,
}

impl Keyring {
    fn both() -> Self {
        Keyring {
            soniox: Some("soniox-key"),
            openrouter: Some("openrouter-key"),
            refused: Mutex::default(),
        }
    }
}

impl Keys for Keyring {
    async fn lease(&self, service: Service) -> Result<Lease, End> {
        let key = match service {
            Service::Soniox => self.soniox,
            Service::OpenRouter => self.openrouter,
        };
        let key = key.ok_or(End::Fatal("no-key"))?;
        Ok(Lease { meter: None, key: Secret::new(key), session_cap: None })
    }

    fn refused(&self, service: Service) {
        self.refused.lock().unwrap().push(service);
    }
}

/// A recording: two seconds of tape, and its live draft as the recording's text.
struct Recording {
    _dir: tempfile::TempDir,
    root: PathBuf,
    tape: PathBuf,
    shelf: Shelf,
}

fn recording(seconds: u32) -> Recording {
    let dir = tempfile::tempdir().unwrap();
    let (root, shelf) = (
        dir.path().join("tapes"),
        Shelf::new(dir.path().join("shelf"), ME, Arc::new(SecretKey::from_seed(&[5; 32]))),
    );
    let tape = root.join(ID);
    let mut writer = Writer::create(&tape, &TAPE_KEY).unwrap();
    for n in 0..seconds * 10 {
        let pcm = (0..BLOCK).map(|i| ((i as i32 * 37 + n as i32) % 2_000 - 1_000) as i16).collect();
        writer.append(&Block { wide: None, t_ms: n * 100, pcm }).unwrap();
    }
    drop(writer);
    let about = About {
        started: NOW,
        length_ms: 1_900,
        preview: "We ship".into(),
        spoken: strings(&["en", "zh"]),
        ..About::default()
    };
    shelf.put(ID, RECORDING, &[(ID.to_string(), Some(about))], NOW).unwrap();
    Recording { _dir: dir, root, tape, shelf }
}

/// What the service was asked, in order, as `METHOD /path`.
type Log = Arc<Mutex<Vec<String>>>;

fn logged(log: &Log, answer: ResponseTemplate) -> impl Fn(&Request) -> ResponseTemplate + use<> {
    let log = log.clone();
    move |request: &Request| {
        log.lock().unwrap().push(format!("{} {}", request.method, request.url.path()));
        answer.clone()
    }
}

/// What the transcription service says this recording held.
fn transcript() -> Value {
    let mut said = run(&[" We", " ship", " 5,000", " units", " in", " March", "."], "en", 0, 300);
    said.extend(run(&[" Thank", " you", "."], "en", 4_600, 300));
    let wire = |t: &Token| json!({ "text": t.text, "start_ms": t.start_ms, "end_ms": t.end_ms, "language": "en", "speaker": 1 });
    json!({ "id": "tr-1", "tokens": said.iter().map(wire).collect::<Vec<_>>() })
}

/// A transcription service that keeps what it is sent until it is deleted.
async fn soniox(log: &Log) -> MockServer {
    let server = MockServer::start().await;
    let created = |id: &str| ResponseTemplate::new(201).set_body_json(json!({ "id": id }));
    let upload = {
        let log = log.clone();
        move |request: &Request| {
            log.lock().unwrap().push("POST /v1/files".into());
            let body = String::from_utf8_lossy(&request.body);
            assert!(request.body.windows(4).any(|w| w == b"OggS"), "uploaded Ogg Opus stream");
            assert!(body.contains(&format!("filename=\"{NAME}\"")));
            assert_eq!(request.headers["authorization"], "Bearer soniox-key");
            ResponseTemplate::new(201).set_body_json(json!({ "id": "file-1" }))
        }
    };
    Mock::given(method("POST")).and(path("/v1/files")).respond_with(upload).mount(&server).await;
    let job = logged(log, created("tr-1"));
    Mock::given(method("POST"))
        .and(path("/v1/transcriptions"))
        .respond_with(job)
        .mount(&server)
        .await;
    let queued = ResponseTemplate::new(200).set_body_json(json!({ "status": "queued" }));
    Mock::given(method("GET"))
        .and(path("/v1/transcriptions/tr-1"))
        .respond_with(queued)
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    let done = ResponseTemplate::new(200).set_body_json(json!({ "status": "completed" }));
    Mock::given(method("GET"))
        .and(path("/v1/transcriptions/tr-1"))
        .respond_with(done)
        .mount(&server)
        .await;
    let text = ResponseTemplate::new(200).set_body_json(transcript());
    Mock::given(method("GET"))
        .and(path("/v1/transcriptions/tr-1/transcript"))
        .respond_with(text)
        .mount(&server)
        .await;
    for kind in ["files", "transcriptions"] {
        let empty =
            ResponseTemplate::new(200).set_body_json(json!({ kind: [], "next_page_cursor": null }));
        Mock::given(method("GET"))
            .and(path(format!("/v1/{kind}")))
            .respond_with(logged(log, empty))
            .mount(&server)
            .await;
    }
    let gone = logged(log, ResponseTemplate::new(204));
    Mock::given(method("DELETE"))
        .and(path_regex("^/v1/(files|transcriptions)/"))
        .respond_with(gone)
        .mount(&server)
        .await;
    server
}

/// What a faithful translator would say of the lines in the transcript.
fn translated(text: &str) -> &'static str {
    match text {
        "We ship 5,000 units in March." => "我们三月发货5,000件。",
        "Thank you." => "谢谢。",
        _ => "",
    }
}

/// A translator: each model row answers as `answer` says, given the lines it was asked about.
async fn openrouter(
    answer: impl Fn(&str, &[(u64, String)]) -> ResponseTemplate + Send + Sync + 'static,
) -> MockServer {
    let server = MockServer::start().await;
    let respond = move |request: &Request| {
        let body: Value = request.body_json().unwrap();
        let user: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        let lines = user["lines"].as_array().unwrap().iter();
        let lines: Vec<(u64, String)> = lines
            .map(|l| (l["id"].as_u64().unwrap(), l["line"]["text"].as_str().unwrap().into()))
            .collect();
        answer(body["model"].as_str().unwrap(), &lines)
    };
    Mock::given(method("POST"))
        .and(path("/api/v1/chat/completions"))
        .respond_with(respond)
        .mount(&server)
        .await;
    server
}

fn faithful(lines: &[(u64, String)], unclear: &str) -> ResponseTemplate {
    let answer = |(id, text): &(u64, String)| {
        let facts: Vec<String> = numbers(text, false).iter().map(|n| n.to_string()).collect();
        json!({ "id": id, "unclear": text == unclear, "facts": facts, "to": { "zh": translated(text) } })
    };
    let lines: Vec<Value> = lines.iter().map(answer).collect();
    ResponseTemplate::new(200).set_body_json(reply(&json!({ "lines": lines }).to_string()))
}

async fn asked(server: &MockServer) -> Vec<Value> {
    let requests = server.received_requests().await.unwrap();
    requests.iter().map(|r| r.body_json().unwrap()).collect()
}

fn read(recording: &Recording) -> zutalk_core::record::shelf::Recording {
    recording.shelf.read(ID).unwrap().unwrap()
}

fn test_tree() -> Tree {
    Tree::root("test", Stats::new())
}

struct City(Ours);

impl Keys for City {
    async fn lease(&self, _: Service) -> Result<Lease, End> {
        panic!("a city job must not silently switch to direct transcription")
    }

    fn refused(&self, _: Service) {}

    fn city_svc(&self, _: Service) -> Option<(Ours, Arc<AtomicU8>)> {
        Some((self.0.clone(), Arc::default()))
    }
}

async fn city_attempt(server: &MockServer, recording: &Recording, segment_ms: u32) -> End {
    let me = Me { did: ME.into(), key: Arc::new(SecretKey::from_seed(&[5; 32])) };
    city_attempt_as(server.uri(), me, recording, segment_ms).await
}

async fn city_attempt_as(origin: String, me: Me, recording: &Recording, segment_ms: u32) -> End {
    let http = zutalk_core::rt::http::client().unwrap();
    let keys = City(Ours::new(origin, me, http.clone()));
    let mut plan = plan("", "", &[]);
    plan.segment_max_ms = Some(segment_ms);
    write_with(
        &http,
        0,
        &test_tree(),
        &recording.shelf,
        (&recording.tape, &TAPE_KEY),
        &plan,
        &keys,
        || NOW + 1,
        |_, _, _| {},
    )
    .await
}

async fn city_reply(server: &MockServer, call: &str, status: u16, body: Value) {
    let reply = zu::Value::from_json(&body.to_string()).unwrap();
    Mock::given(method("POST"))
        .and(path(format!("/.well-known/zu-svc/zutalk/{call}")))
        .respond_with(
            ResponseTemplate::new(status)
                .insert_header("content-type", "application/vnd.ipld.drisl")
                .set_body_bytes(reply.encode()),
        )
        .up_to_n_times(1)
        .mount(server)
        .await;
}

async fn city_requests(server: &MockServer) -> Vec<(String, BTreeMap<String, zu::Value>)> {
    let requests = server.received_requests().await.unwrap();
    requests
        .iter()
        .map(|r| {
            let zu::Value::Map(args) = zu::Value::decode(&r.body).unwrap() else {
                panic!("missing arguments")
            };
            (r.url.path().rsplit('/').next().unwrap().to_string(), args)
        })
        .collect()
}

#[tokio::test]
async fn city_retries_reuse_one_secret_per_segment_even_after_lost_responses() {
    let recording = recording(2);
    let server = MockServer::start().await;
    city_reply(&server, "upload", 503, json!({"err": "server"})).await;
    assert_eq!(city_attempt(&server, &recording, 1_000).await, End::Retry("server"));
    let calls = city_requests(&server).await;
    let Some(zu::Value::Str(key)) = calls[0].1.get("key") else { panic!("missing retry key") };
    assert_eq!(key.len(), 64);
    assert!(key.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    let saved = std::fs::read_to_string(recording.tape.join(Journal::FILE)).unwrap();
    assert!(!saved.contains(key));
    assert!(!format!("{:?}", Journal::load(&recording.tape).unwrap()).contains(key));

    city_reply(&server, "upload", 200, json!({"job": "first", "reused": true})).await;
    city_reply(&server, "job", 503, json!({"err": "server"})).await;
    assert_eq!(city_attempt(&server, &recording, 1_000).await, End::Retry("server"));
    let elsewhere = MockServer::start().await;
    assert_eq!(
        city_attempt(&elsewhere, &recording, 1_000).await,
        End::Fatal("city.transcription.failed")
    );
    assert!(elsewhere.received_requests().await.unwrap().is_empty());
    city_reply(&server, "job", 200, json!({"done": true, "tokens": []})).await;
    city_reply(&server, "upload", 200, json!({"job": "second"})).await;
    city_reply(&server, "job", 200, json!({"done": true, "tokens": []})).await;
    assert_eq!(city_attempt(&server, &recording, 1_000).await, End::Done);
    assert!(!recording.tape.join(Journal::FILE).exists());
    city_reply(&server, "upload", 200, json!({"job": "fresh"})).await;
    city_reply(&server, "job", 200, json!({"done": true, "tokens": []})).await;
    assert_eq!(city_attempt(&server, &recording, 2_000).await, End::Done);
    let sent = city_requests(&server).await;
    assert_eq!(
        sent.iter().map(|(call, _)| call.as_str()).collect::<Vec<_>>(),
        ["upload", "upload", "job", "job", "upload", "job", "upload", "job"]
    );
    let same_key = |a: usize, b: usize| sent[a].1["key"] == sent[b].1["key"];
    assert!(same_key(0, 1) && same_key(0, 2) && same_key(0, 3));
    assert!(same_key(4, 5) && same_key(6, 7));
    assert!(!same_key(0, 4) && !same_key(0, 6) && !same_key(4, 6));
    assert_eq!(sent[3].1["job"], zu::Value::Str("first".into()));
}

#[tokio::test]
async fn city_legacy_gone_job_never_begins_another_paid_upload() {
    let recording = recording(2);
    let server = MockServer::start().await;
    let legacy = json!({"segments": [{"index": 0, "t0": 0, "t1": 2000, "city_job": "old"}]});
    std::fs::write(recording.tape.join(Journal::FILE), legacy.to_string()).unwrap();
    city_reply(&server, "job", 404, json!({"err": "gone"})).await;
    let result = city_attempt(&server, &recording, 2_000).await;
    let calls = city_requests(&server).await;
    assert_eq!(calls.len(), 1, "an unknown job must not trigger a fresh upload");
    assert_eq!(calls[0].0, "job");
    assert_eq!(calls[0].1, BTreeMap::from([("job".into(), zu::Value::Str("old".into()))]));
    assert_eq!(result, End::Fatal("city.transcription.failed"));
    assert_eq!(read(&recording).about.take, 0);
}

#[tokio::test]
async fn city_chunk_replay_polls_the_reused_job_without_sending_the_tail() {
    use zutalk_core::capture::codec::{FORMATS, Format};
    use zutalk_core::capture::tape::coded::CodedWriter;

    static HIGH_RATE: Format = Format { bitrate_bps: 256_000, voice: false, ..FORMATS[0] };
    let mut recording = recording(0);
    recording.tape = recording.root.join("coded");
    let mut writer = CodedWriter::create(&recording.tape, &TAPE_KEY, &HIGH_RATE).unwrap();
    let mut sample = 1u32;
    for n in 0..1_600 {
        let pcm = (0..BLOCK)
            .map(|_| {
                sample = sample.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (sample >> 16) as i16
            })
            .collect();
        writer.append(&Block { wide: None, t_ms: n * 100, pcm }).unwrap();
    }
    writer.sync().unwrap();
    drop(writer);

    let server = MockServer::start().await;
    city_reply(&server, "upload", 200, json!({"job":"partial"})).await;
    city_reply(&server, "upload", 503, json!({"err":"server"})).await;
    assert_eq!(city_attempt(&server, &recording, SEGMENT_MAX_MS).await, End::Retry("server"));
    city_reply(&server, "upload", 200, json!({"job":"accepted","reused":true})).await;
    city_reply(&server, "job", 200, json!({"done":true,"tokens":[]})).await;
    assert_eq!(city_attempt(&server, &recording, SEGMENT_MAX_MS).await, End::Done);
    let sent = city_requests(&server).await;
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[0].1["done"], zu::Value::Bool(false));
    assert!(!sent[0].1.contains_key("model"));
    assert_eq!(sent[1].1["job"], zu::Value::Str("partial".into()));
    assert_eq!(sent[1].1["done"], zu::Value::Bool(true));
    assert!(sent[1].1.contains_key("model"));
    assert_eq!(sent[2].1["done"], zu::Value::Bool(false));
    assert_eq!(sent[3].0, "job");
    assert_eq!(sent[3].1["job"], zu::Value::Str("accepted".into()));
    assert!(sent.iter().all(|(_, args)| args["key"] == sent[0].1["key"]));
}

#[tokio::test]
async fn city_uncertain_upload_does_not_switch_provider_or_replace_the_segment_plan() {
    let recording = recording(2);
    let server = MockServer::start().await;
    city_reply(&server, "upload", 503, json!({"err":"server"})).await;
    assert_eq!(city_attempt(&server, &recording, 2_000).await, End::Retry("server"));
    let first = Journal::load(&recording.tape).unwrap();
    let result = write(
        &test_tree(),
        &recording.shelf,
        (&recording.tape, &TAPE_KEY),
        &plan(&server.uri(), "", &[]),
        &Keyring::both(),
        || NOW + 1,
        |_, _, _| {},
    )
    .await;
    assert_eq!(result, End::Fatal("city.transcription.failed"));
    assert_eq!(
        city_attempt(&server, &recording, 1_000).await,
        End::Fatal("city.transcription.failed")
    );
    assert_eq!(
        city_attempt(&server, &recording, 2_000).await,
        End::Fatal("city.transcription.failed")
    );
    assert_eq!(Journal::load(&recording.tape).unwrap(), first);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn city_uncertain_upload_stays_with_the_original_host_and_account_until_explicit_retry() {
    let recording = recording(2);
    let original = MockServer::start().await;
    let other = MockServer::start().await;
    let alternate = Me {
        did: "did:zu:abcdefghijklmnopqrstuvwx".into(),
        key: Arc::new(SecretKey::from_seed(&[6; 32])),
    };
    for server in [&original, &other, &original] {
        city_reply(server, "upload", 503, json!({"err":"server"})).await;
    }
    assert_eq!(city_attempt(&original, &recording, 2_000).await, End::Retry("server"));
    let saved = std::fs::read_to_string(recording.tape.join(Journal::FILE)).unwrap();
    assert!(!saved.contains(ME) && !saved.contains(&original.uri()));

    let changed_host = city_attempt(&other, &recording, 2_000).await;
    let changed_account =
        city_attempt_as(original.uri(), alternate.clone(), &recording, 2_000).await;
    let first = city_requests(&original).await;
    let second = city_requests(&other).await;
    let replays = first
        .iter()
        .skip(1)
        .chain(&second)
        .filter(|(_, args)| args.contains_key("chunk") && args["key"] == first[0].1["key"])
        .count();
    assert_eq!((first.len(), second.len(), replays), (1, 0, 0));
    assert_eq!(changed_host, End::Fatal("city.transcription.failed"));
    assert_eq!(changed_account, End::Fatal("city.transcription.failed"));
    assert_eq!(std::fs::read_to_string(recording.tape.join(Journal::FILE)).unwrap(), saved);

    let me = Me { did: ME.into(), key: Arc::new(SecretKey::from_seed(&[5; 32])) };
    let same = city_attempt_as(format!("{}/", original.uri()), me, &recording, 2_000).await;
    assert_eq!(same, End::Retry("server"));
    assert!(city_requests(&original).await[1].1["key"] == first[0].1["key"]);

    assert_eq!(
        city_attempt(&other, &recording, 2_000).await,
        End::Fatal("city.transcription.failed")
    );
    record_failure(&recording.tape, "city.transcription.failed", NOW).unwrap();
    clear_failure(&recording.tape).unwrap();
    other.reset().await;
    city_reply(&other, "upload", 200, json!({"job":"new"})).await;
    city_reply(&other, "job", 200, json!({"done":true,"tokens":[]})).await;
    assert_eq!(city_attempt_as(other.uri(), alternate, &recording, 2_000).await, End::Done);
    assert!(city_requests(&other).await[0].1["key"] != first[0].1["key"]);
}

#[tokio::test]
async fn city_failed_job_waits_for_explicit_retry_of_the_unfinished_segment() {
    let recording = recording(2);
    let server = MockServer::start().await;
    city_reply(&server, "upload", 200, json!({"job":"ok"})).await;
    city_reply(&server, "job", 200, json!({"done":true,"tokens":[]})).await;
    city_reply(&server, "upload", 200, json!({"job":"lost"})).await;
    city_reply(&server, "job", 200, json!({"done":true,"failed":"expired"})).await;
    assert_eq!(
        city_attempt(&server, &recording, 1_000).await,
        End::Fatal("city.transcription.failed")
    );
    record_failure(&recording.tape, "city.transcription.failed", NOW).unwrap();
    let stopped = Journal::load(&recording.tape).unwrap();
    assert!(stopped.segments[0].done);
    assert_eq!(stopped.segments[1].city_job.as_deref(), Some("lost"));
    assert_eq!(read(&recording).about.take, 0);
    clear_failure(&recording.tape).unwrap();
    city_reply(&server, "upload", 200, json!({"job":"new"})).await;
    city_reply(&server, "job", 200, json!({"done":true,"tokens":[]})).await;
    assert_eq!(city_attempt(&server, &recording, 1_000).await, End::Done);
    let sent = city_requests(&server).await;
    assert_eq!(sent.len(), 6);
    assert!(sent[2].1["key"] != sent[4].1["key"]);
    assert_eq!(sent[5].1["job"], zu::Value::Str("new".into()));
}

#[tokio::test]
async fn city_poll_timeout_pauses_instead_of_starting_another_job() {
    let recording = recording(2);
    let server = MockServer::start().await;
    city_reply(&server, "upload", 200, json!({"job":"slow"})).await;
    city_reply(&server, "job", 200, json!({"done":false})).await;
    assert_eq!(
        city_attempt(&server, &recording, 2_000).await,
        End::Fatal("city.transcription.timeout")
    );
    record_failure(&recording.tape, "city.transcription.timeout", NOW).unwrap();
    clear_failure(&recording.tape).unwrap();
    city_reply(&server, "job", 200, json!({"done":true,"tokens":[]})).await;
    assert_eq!(city_attempt(&server, &recording, 2_000).await, End::Done);
    let sent = city_requests(&server).await;
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[2].1["job"], zu::Value::Str("slow".into()));
    assert!(sent[0].1["key"] == sent[2].1["key"]);
}

#[tokio::test]
async fn a_written_take_replaces_the_draft_only_once_nothing_is_left_at_the_service() {
    let (log, recording) = (Log::default(), recording(2));
    let (stt, mt) = (soniox(&log).await, openrouter(|_, lines| faithful(lines, "")).await);
    let plan = plan(&stt.uri(), &mt.uri(), &["zh"]);
    let steps = log.clone();
    let progress = move |step: &'static str, _, _| steps.lock().unwrap().push(step.into());
    let tree = test_tree();
    let end = write(
        &tree,
        &recording.shelf,
        (&recording.tape, &TAPE_KEY),
        &plan,
        &Keyring::both(),
        || NOW + 1,
        progress,
    )
    .await;
    assert_eq!(end, End::Done);

    let written = read(&recording);
    assert_eq!(written.about.take, 1);
    assert_eq!(
        (written.about.length_ms, written.about.preview.as_str()),
        (2_000, "We ship 5,000 units in March. Thank you.")
    );
    let said: Vec<&Said> = written.lines.iter().map(|(_, said)| said).collect();
    assert_eq!(said.len(), 2);
    assert_eq!(said[0].line.translations, owned(&[("zh", "我们三月发货5,000件。")]));
    assert_eq!(said[0].via, owned(&[("text", "stt-async-v6"), ("zh", MODELS[0].id)]));
    assert_eq!(written.lines[0].0, format!("{ID}.1.00000"));

    let log = log.lock().unwrap().clone();
    let at = |entry: &str| {
        log.iter().position(|e| e == entry).unwrap_or_else(|| panic!("{entry} in {log:?}"))
    };
    assert!(at("POST /v1/files") < at("POST /v1/transcriptions"));
    assert!(at("DELETE /v1/transcriptions/tr-1") < at("DELETE /v1/files/file-1"));
    assert!(at("DELETE /v1/files/file-1") < at("translating"), "gone before anything else is done");
    assert!(at("translating") < at("signing"));
    assert!(!recording.tape.join(Journal::FILE).exists());
    for body in asked(&mt).await {
        assert_eq!(body["provider"]["zdr"], true);
        assert_eq!(body["provider"]["data_collection"], "deny");
    }
}

#[tokio::test]
async fn a_remote_file_left_by_an_interrupted_write_is_deleted_by_the_next_sweep() {
    let (log, recording) = (Log::default(), recording(2));
    let stt = MockServer::start().await;
    let file = ResponseTemplate::new(201).set_body_json(json!({ "id": "file-1" }));
    Mock::given(method("POST")).and(path("/v1/files")).respond_with(file).mount(&stt).await;
    // The app quits while the service is still making the transcription.
    let slow = ResponseTemplate::new(201)
        .set_body_json(json!({ "id": "tr-9" }))
        .set_delay(Duration::from_secs(30));
    Mock::given(method("POST"))
        .and(path("/v1/transcriptions"))
        .respond_with(slow)
        .mount(&stt)
        .await;
    let (plan, keys) = (plan(&stt.uri(), "http://127.0.0.1:9", &[]), Keyring::both());
    let tree = test_tree();
    let attempt = write(
        &tree,
        &recording.shelf,
        (&recording.tape, &TAPE_KEY),
        &plan,
        &keys,
        || NOW,
        |_, _, _| {},
    );
    assert!(tokio::time::timeout(Duration::from_millis(1_500), attempt).await.is_err());
    let left = Journal::load(&recording.tape).unwrap();
    assert_eq!(
        left,
        Journal {
            name: Some(NAME.into()),
            owed: strings(&["files/file-1"]),
            take: 0,
            failed: None,
            segments: vec![SegmentState {
                index: 0,
                t0: 0,
                t1: 2_000,
                city_job: None,
                city_nonce: None,
                city_scope: None,
                soniox_file: Some("file-1".into()),
                soniox_job: None,
                model: None,
                done: false,
            }],
            said_ready: false,
        }
    );

    // At the next start, the file is deleted by its id, and the transcription found by name.
    stt.reset().await;
    let listed = |kind: &str, entries: Value| {
        ResponseTemplate::new(200).set_body_json(json!({ kind: entries }))
    };
    let files = listed(
        "files",
        json!([{ "id": "file-1", "filename": NAME }, { "id": "other", "filename": "zutalk-another.wav" }]),
    );
    Mock::given(method("GET"))
        .and(path("/v1/files"))
        .respond_with(logged(&log, files))
        .mount(&stt)
        .await;
    let jobs = listed("transcriptions", json!([{ "id": "tr-9", "client_reference_id": NAME }]));
    Mock::given(method("GET"))
        .and(path("/v1/transcriptions"))
        .respond_with(logged(&log, jobs))
        .mount(&stt)
        .await;
    let gone = logged(&log, ResponseTemplate::new(204));
    Mock::given(method("DELETE")).respond_with(gone).mount(&stt).await;
    assert_eq!(sweep(&recording.root, &plan.soniox, &Keyring::both()).await, End::Done);
    let deleted: Vec<String> =
        log.lock().unwrap().iter().filter(|e| e.starts_with("DELETE")).cloned().collect();
    assert_eq!(deleted, ["DELETE /v1/transcriptions/tr-9", "DELETE /v1/files/file-1"]);
    assert_eq!(Journal::load(&recording.tape).unwrap().name, None);
    assert_eq!(read(&recording).about.take, 0, "nothing was written");

    // Nothing owed: the next sweep asks the service nothing.
    stt.reset().await;
    assert_eq!(sweep(&recording.root, &plan.soniox, &Keyring::both()).await, End::Done);
    assert!(stt.received_requests().await.unwrap().is_empty());
    assert_eq!(direct_attempt(&stt, &recording).await, End::Fatal("transcription.failed"));
    assert_eq!(creations(&stt).await, 0);
}

#[tokio::test]
async fn nothing_is_written_while_the_audio_is_still_at_the_service() {
    let (log, recording) = (Log::default(), recording(2));
    let stt = soniox(&log).await;
    let refused = ResponseTemplate::new(500);
    Mock::given(method("DELETE")).respond_with(refused).with_priority(1).mount(&stt).await;
    let plan = plan(&stt.uri(), "http://127.0.0.1:9", &[]);
    let tree = test_tree();
    let end = write(
        &tree,
        &recording.shelf,
        (&recording.tape, &TAPE_KEY),
        &plan,
        &Keyring::both(),
        || NOW,
        |_, _, _| {},
    )
    .await;
    assert_eq!(end, End::Retry("not-deleted"));
    assert_eq!(read(&recording).about.take, 0, "the transcript came back, and is not the text");
    let owed = Journal::load(&recording.tape).unwrap().owed;
    assert_eq!(owed, ["files/file-1", "transcriptions/tr-1"]);
}

#[tokio::test]
async fn when_the_first_translator_fails_the_next_row_writes_and_is_named() {
    let (log, recording) = (Log::default(), recording(2));
    let stt = soniox(&log).await;
    let mt = openrouter(|model, lines| match model == MODELS[0].id {
        // The service took the request, and the provider failed after.
        true => ResponseTemplate::new(200)
            .set_body_json(json!({ "error": { "code": 502, "message": "upstream" } })),
        false => faithful(lines, ""),
    })
    .await;
    let plan = plan(&stt.uri(), &mt.uri(), &["zh"]);
    let tree = test_tree();
    let end = write(
        &tree,
        &recording.shelf,
        (&recording.tape, &TAPE_KEY),
        &plan,
        &Keyring::both(),
        || NOW,
        |_, _, _| {},
    )
    .await;
    assert_eq!(end, End::Done);
    let models: Vec<Value> = asked(&mt).await.iter().map(|body| body["model"].clone()).collect();
    assert_eq!(models, [MODELS[0].id, MODELS[1].id]);
    for (_, said) in read(&recording).lines {
        assert_eq!(said.via["zh"], MODELS[1].id);
    }
}

#[tokio::test]
async fn a_line_no_translator_can_make_out_is_asked_again_alone_then_stored_empty_and_unclear() {
    let (log, recording) = (Log::default(), recording(2));
    let stt = soniox(&log).await;
    let mt = openrouter(|_, lines| faithful(lines, "Thank you.")).await;
    let plan = plan(&stt.uri(), &mt.uri(), &["zh"]);
    let tree = test_tree();
    let end = write(
        &tree,
        &recording.shelf,
        (&recording.tape, &TAPE_KEY),
        &plan,
        &Keyring::both(),
        || NOW,
        |_, _, _| {},
    )
    .await;
    assert_eq!(end, End::Done);
    let batches: Vec<usize> = asked(&mt)
        .await
        .iter()
        .map(|body| {
            let user: Value =
                serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
            user["lines"].as_array().unwrap().len()
        })
        .collect();
    assert_eq!(batches, [2, 1], "the batch, then the unclear line alone");
    let lines = read(&recording).lines;
    assert_eq!(lines[0].1.line.translations["zh"], "我们三月发货5,000件。");
    assert_eq!(lines[1].1.line.translations["zh"], "");
    assert_eq!(lines[1].1.via["zh"], "unclear");
}

#[tokio::test]
async fn translators_that_answer_out_of_form_leave_lines_unclear_and_ones_that_cannot_be_reached_fail_the_write()
 {
    let (log, recording) = (Log::default(), recording(2));
    let stt = soniox(&log).await;
    let mt = openrouter(|_, _| {
        ResponseTemplate::new(200).set_body_json(reply("I cannot help with that."))
    })
    .await;
    let plan = plan(&stt.uri(), &mt.uri(), &["zh"]);
    let tree = test_tree();
    let end = write(
        &tree,
        &recording.shelf,
        (&recording.tape, &TAPE_KEY),
        &plan,
        &Keyring::both(),
        || NOW,
        |_, _, _| {},
    )
    .await;
    assert_eq!(end, End::Done);
    assert!(read(&recording).lines.iter().all(|(_, said)| said.via["zh"] == "unclear"));
    assert_eq!(asked(&mt).await.len(), 3 * MODELS.len(), "a batch, then each line alone");

    let busy = openrouter(|_, _| ResponseTemplate::new(503)).await;
    let plan = Plan { openrouter: format!("{}/api/v1", busy.uri()), ..plan };
    let end = write(
        &tree,
        &recording.shelf,
        (&recording.tape, &TAPE_KEY),
        &plan,
        &Keyring::both(),
        || NOW,
        |_, _, _| {},
    )
    .await;
    assert_eq!(end, End::Retry("service-busy"));
    assert_eq!(read(&recording).about.take, 1, "the take before stays the text");
}

#[tokio::test]
async fn without_a_key_nothing_is_sent_and_nothing_changes() {
    let (log, recording) = (Log::default(), recording(2));
    let stt = soniox(&log).await;
    let plan = plan(&stt.uri(), "http://127.0.0.1:9", &["zh"]);
    let keys = Keyring { openrouter: None, ..Keyring::both() };
    let tree = test_tree();
    let end = write(
        &tree,
        &recording.shelf,
        (&recording.tape, &TAPE_KEY),
        &plan,
        &keys,
        || NOW,
        |_, _, _| {},
    )
    .await;
    assert_eq!(end, End::Fatal("no-key"));
    assert!(stt.received_requests().await.unwrap().is_empty());
    assert_eq!(read(&recording).about.take, 0);
    assert!(!recording.tape.join(Journal::FILE).exists());
}

#[tokio::test]
async fn a_refused_key_is_said_and_handed_back() {
    let recording = recording(2);
    let stt = MockServer::start().await;
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(401)).mount(&stt).await;
    let plan = plan(&stt.uri(), "http://127.0.0.1:9", &[]);
    let keys = Keyring::both();
    let tree = test_tree();
    let end = write(
        &tree,
        &recording.shelf,
        (&recording.tape, &TAPE_KEY),
        &plan,
        &keys,
        || NOW,
        |_, _, _| {},
    )
    .await;
    assert_eq!(end, End::Fatal("key-refused"));
    assert_eq!(*keys.refused.lock().unwrap(), [Service::Soniox]);
}

#[tokio::test]
async fn offline_is_said_and_nothing_changes() {
    let recording = recording(2);
    let plan = plan("http://127.0.0.1:9", "http://127.0.0.1:9", &[]);
    let tree = test_tree();
    let end = write(
        &tree,
        &recording.shelf,
        (&recording.tape, &TAPE_KEY),
        &plan,
        &Keyring::both(),
        || NOW,
        |_, _, _| {},
    )
    .await;
    assert_eq!(end, End::Retry("offline"));
    assert_eq!(read(&recording).about.take, 0);
}

#[tokio::test]
async fn reading_the_tape_is_a_named_task_and_its_queue_is_counted() {
    let seen = zutalk_log::capture(zutalk_log::Level::Info);
    let (log, recording) = (Log::default(), recording(2));
    let stt = soniox(&log).await;
    let plan = plan(&stt.uri(), "http://127.0.0.1:9", &[]);
    let stats = Stats::new();
    let tree = Tree::root("test", stats.clone());
    let end = write(
        &tree,
        &recording.shelf,
        (&recording.tape, &TAPE_KEY),
        &plan,
        &Keyring::both(),
        || NOW + 1,
        |_, _, _| {},
    )
    .await;
    assert_eq!(end, End::Done);
    tree.wait().await;

    let starts = seen.of("task.start");
    assert!(
        starts.iter().any(|l| l.text("task") == Some("write.wav")),
        "expected task.start(write.wav), got {starts:?}"
    );
    let ends = seen.of("task.end");
    assert!(
        ends.iter().any(|l| l.text("task") == Some("write.wav") && l.text("code") == Some("done")),
        "expected task.end(write.wav, done), got {ends:?}"
    );
    let tally = stats.tally();
    let q = tally
        .queues
        .iter()
        .find(|q| q.name == "write.wav")
        .unwrap_or_else(|| panic!("expected write.wav queue in {:?}", tally.queues));
    assert!(q.sent > 0, "expected sent > 0, got {q:?}");
    assert!(
        q.deepest <= WAV_QUEUE_CHUNKS as u64,
        "expected deepest <= {WAV_QUEUE_CHUNKS}, got {q:?}"
    );
    assert_eq!(seen.refused(), 0);
}

#[tokio::test]
async fn a_corrupted_tape_fails_write_with_tape_code() {
    let recording = recording(2);
    let tape_file = std::fs::read_dir(&recording.tape)
        .expect("read tape dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().and_then(|e| e.to_str()) == Some("tape"))
        .expect("at least one .tape file");
    let mut bytes = std::fs::read(&tape_file).expect("read tape");
    bytes[0] ^= 0xff;
    std::fs::write(&tape_file, &bytes).expect("corrupt tape");

    let plan = plan("http://127.0.0.1:9", "http://127.0.0.1:9", &[]);
    let tree = test_tree();
    let end = write(
        &tree,
        &recording.shelf,
        (&recording.tape, &TAPE_KEY),
        &plan,
        &Keyring::both(),
        || NOW,
        |_, _, _| {},
    )
    .await;
    assert_eq!(end, End::Fatal("tape"));
}

#[tokio::test]
async fn write_with_times_out_hung_upload_and_stalled_transcription_poll() {
    use zutalk_core::ai::write::write_with;
    use zutalk_core::rt::http::client_with_timeouts;

    // 1. A server that accepts TCP and stalls response headers past read_timeout must return
    //    End::Retry("offline") promptly instead of hanging forever (K1).
    let rec1 = recording(2);
    let hung_stt = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "files": [],
            "transcriptions": [],
            "next_page_cursor": null
        })))
        .mount(&hung_stt)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/files"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(5_000))
                .set_body_json(json!({ "id": "file-1" })),
        )
        .mount(&hung_stt)
        .await;
    let fast_http = client_with_timeouts(500, 150).expect("bounded client");
    let plan1 = plan(&hung_stt.uri(), "http://127.0.0.1:9", &[]);
    let tree1 = test_tree();
    let timed = tokio::time::timeout(
        Duration::from_millis(900),
        write_with(
            &fast_http,
            5_000,
            &tree1,
            &rec1.shelf,
            (&rec1.tape, &TAPE_KEY),
            &plan1,
            &Keyring::both(),
            || NOW,
            |_, _, _| {},
        ),
    )
    .await
    .expect("write_with must not hang past client read_timeout");
    assert_eq!(timed, End::Retry("offline"));

    let rec2 = recording(2);
    let stuck_stt = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "file-1" })))
        .mount(&stuck_stt)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/transcriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "tr-stuck" })))
        .mount(&stuck_stt)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/transcriptions/tr-stuck"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "status": "queued" })))
        .mount(&stuck_stt)
        .await;
    for kind in ["files", "transcriptions"] {
        Mock::given(method("GET"))
            .and(path(format!("/v1/{kind}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ kind: [], "next_page_cursor": null })),
            )
            .mount(&stuck_stt)
            .await;
    }
    Mock::given(method("DELETE"))
        .and(path_regex("^/v1/"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&stuck_stt)
        .await;

    let normal_http = client_with_timeouts(1_000, 1_000).expect("client");
    let plan2 = plan(&stuck_stt.uri(), "http://127.0.0.1:9", &[]);
    let tree2 = test_tree();
    let polled = tokio::time::timeout(
        Duration::from_millis(2_500),
        write_with(
            &normal_http,
            150,
            &tree2,
            &rec2.shelf,
            (&rec2.tape, &TAPE_KEY),
            &plan2,
            &Keyring::both(),
            || NOW,
            |_, _, _| {},
        ),
    )
    .await
    .expect("stuck transcription poll must stop at max_poll_ms");
    assert_eq!(polled, End::Retry("transcription-timeout"));
    let saved = Journal::load(&rec2.tape).unwrap();
    assert_eq!(saved.segments[0].soniox_job.as_deref(), Some("tr-stuck"));
    assert_eq!(direct_attempt_with_budget(&stuck_stt, &rec2, 0).await, polled);
    assert_eq!(creations(&stuck_stt).await, 1);
}

#[tokio::test]
async fn translate_preserves_retry_when_fallback_model_returns_fatal() {
    let rec = recording(2);
    let soniox = MockServer::start().await;
    let openrouter = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path_regex("^/v1/(files|transcriptions)$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "files": [],
            "transcriptions": [],
            "next_page_cursor": null
        })))
        .mount(&soniox)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "f1" })))
        .mount(&soniox)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/transcriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "t1" })))
        .mount(&soniox)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/transcriptions/t1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "status": "completed" })))
        .mount(&soniox)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/transcriptions/t1/transcript"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tokens": [
                { "text": "Hello", "start_ms": 0, "end_ms": 500, "speaker": "1", "language": "en" },
                { "text": " world.", "start_ms": 500, "end_ms": 1000, "speaker": "1", "language": "en" }
            ]
        })))
        .mount(&soniox)
        .await;
    Mock::given(method("DELETE")).respond_with(ResponseTemplate::new(204)).mount(&soniox).await;

    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let attempts_ref = attempts.clone();
    Mock::given(method("POST"))
        .and(path("/api/v1/chat/completions"))
        .respond_with(move |_req: &Request| {
            let n = attempts_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 { ResponseTemplate::new(429) } else { ResponseTemplate::new(404) }
        })
        .mount(&openrouter)
        .await;

    let plan = plan(&soniox.uri(), &openrouter.uri(), &["zh"]);
    let tree = test_tree();
    let end = write(
        &tree,
        &rec.shelf,
        (&rec.tape, &TAPE_KEY),
        &plan,
        &Keyring::both(),
        || NOW + 1,
        |_, _, _| {},
    )
    .await;
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), MODELS.len());
    assert_eq!(end, End::Retry("service-busy"));
}

// ---- 5. the real service ----

/// Speech made on this machine, as 16 kHz mono samples.
fn speak(voice: &str, text: &str, dir: &Path) -> Vec<i16> {
    let (aiff, wav) = (dir.join(format!("{voice}.aiff")), dir.join(format!("{voice}.wav")));
    let said =
        std::process::Command::new("say").args(["-v", voice, "-o"]).arg(&aiff).arg(text).status();
    assert!(said.unwrap().success());
    let to = ["-f", "WAVE", "-d", "LEI16@16000", "-c", "1"];
    let made = std::process::Command::new("afconvert").args(to).arg(&aiff).arg(&wav).status();
    assert!(made.unwrap().success());
    let bytes = std::fs::read(&wav).unwrap();
    let mut at = 12;
    while &bytes[at..at + 4] != b"data" {
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        at += 8 + size.next_multiple_of(2);
    }
    bytes[at + 8..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect()
}

#[tokio::test]
#[ignore = "sends synthetic speech to the real Soniox; needs SONIOX_TEST_KEY"]
async fn real_soniox_async_writes_a_take_and_leaves_nothing_behind() {
    let key = std::env::var("SONIOX_TEST_KEY").expect("SONIOX_TEST_KEY");
    let (dir, silence) = (tempfile::tempdir().unwrap(), vec![0i16; 40_000]);
    let mut pcm = speak(
        "Samantha",
        "Good morning. We will ship five thousand units of ZuTalk in March.",
        dir.path(),
    );
    pcm.extend(&silence);
    pcm.extend(speak("Tingting", "好的，我们下个月发货。价格是每件十二块。", dir.path()));
    pcm.extend(&silence);
    pcm.extend(speak("Kanya", "ขอบคุณมาก แล้วพบกันสัปดาห์หน้า", dir.path()));
    pcm.resize(pcm.len().div_ceil(BLOCK) * BLOCK, 0);

    let id = format!("realsoniox{}", std::process::id());
    let (tapes, shelf) = (
        dir.path().join("tapes"),
        Shelf::new(dir.path().join("shelf"), ME, Arc::new(SecretKey::from_seed(&[5; 32]))),
    );
    let mut writer = Writer::create(&tapes.join(&id), &TAPE_KEY).unwrap();
    for (n, block) in pcm.chunks(BLOCK).enumerate() {
        writer.append(&Block { wide: None, t_ms: n as u32 * 100, pcm: block.to_vec() }).unwrap();
    }
    drop(writer);
    let about = About { started: NOW, spoken: strings(&["en", "zh", "th"]), ..About::default() };
    shelf.put(&id, RECORDING, &[(id.clone(), Some(about))], NOW).unwrap();

    let plan = Plan {
        id: id.clone(),
        spoken: strings(&["en", "zh", "th"]),
        into: Vec::new(),
        model: "stt-async-v6".into(),
        soniox: "https://api.soniox.com/v1".into(),
        ..plan("", "", &[])
    };
    let keys = Keyring {
        soniox: Some(Box::leak(key.clone().into_boxed_str())),
        openrouter: None,
        refused: Mutex::default(),
    };
    let tree = test_tree();
    let end =
        write(&tree, &shelf, (&tapes.join(&id), &TAPE_KEY), &plan, &keys, || NOW + 1, |_, _, _| {})
            .await;
    assert_eq!(end, End::Done);
    let written = shelf.read(&id).unwrap().unwrap();
    let languages: Vec<&str> =
        written.lines.iter().map(|(_, s)| s.line.language.as_str()).collect();
    println!(
        "seconds={} lines={} languages={languages:?}",
        pcm.len() / 16_000,
        written.lines.len()
    );
    assert_eq!(written.about.take, 1);
    assert!(written.lines.len() >= 3, "three sentences apart");
    assert!(written.lines.iter().all(|(_, s)| s.via["text"] == "stt-async-v6"));
    for language in ["en", "zh", "th"] {
        assert!(languages.contains(&language), "{language}");
    }
    assert!(!tapes.join(&id).join(Journal::FILE).exists());

    // Nothing of it is left at the service.
    let http = reqwest::Client::new();
    let name = format!("zutalk-{id}.ogg");
    for kind in ["files", "transcriptions"] {
        let url = format!("https://api.soniox.com/v1/{kind}?limit=1000");
        let listed: Value =
            http.get(url).bearer_auth(&key).send().await.unwrap().json().await.unwrap();
        let left = listed[kind].as_array().unwrap().iter();
        let left = left.filter(|e| {
            e["filename"] == name.as_str() || e["client_reference_id"] == name.as_str()
        });
        assert_eq!(left.count(), 0, "{kind} left behind");
    }
}

#[tokio::test]
async fn resumes_from_saved_segments_and_translated_batches_without_reuploading() {
    let recording = recording(2);
    let stt = MockServer::start().await;
    let file_posts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let job_posts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let file_posts = file_posts.clone();
        Mock::given(method("POST"))
            .and(path("/v1/files"))
            .respond_with(move |_req: &Request| {
                file_posts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                ResponseTemplate::new(201).set_body_json(json!({ "id": "file-1" }))
            })
            .mount(&stt)
            .await;
    }
    {
        let job_posts = job_posts.clone();
        Mock::given(method("POST"))
            .and(path("/v1/transcriptions"))
            .respond_with(move |_req: &Request| {
                job_posts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                ResponseTemplate::new(201).set_body_json(json!({ "id": "tr-1" }))
            })
            .mount(&stt)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/v1/transcriptions/tr-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "status": "completed" })))
        .mount(&stt)
        .await;
    let mut long_tokens = Vec::new();
    for i in 0..45u32 {
        let at = i * 5_000;
        long_tokens.push(json!({
            "text": format!(" Sentence {i}."),
            "start_ms": at,
            "end_ms": at + 400,
            "language": "en",
            "speaker": 1,
        }));
    }
    Mock::given(method("GET"))
        .and(path("/v1/transcriptions/tr-1/transcript"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "tr-1",
            "tokens": long_tokens,
        })))
        .mount(&stt)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/v1/(files|transcriptions)$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "files": [], "transcriptions": [], "next_page_cursor": null
        })))
        .mount(&stt)
        .await;
    Mock::given(method("DELETE")).respond_with(ResponseTemplate::new(204)).mount(&stt).await;

    let fail_second_batch = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let seen_batches = Arc::new(Mutex::new(Vec::<Vec<usize>>::new()));
    let mt = {
        let fail_second_batch = fail_second_batch.clone();
        let seen_batches = seen_batches.clone();
        openrouter(move |_model, asked| {
            let ids: Vec<usize> = asked.iter().map(|(id, _)| *id as usize).collect();
            seen_batches.lock().unwrap().push(ids.clone());
            if ids.contains(&40) && fail_second_batch.load(std::sync::atomic::Ordering::Acquire) {
                return ResponseTemplate::new(429);
            }
            let out: Vec<Value> = ids
                .into_iter()
                .map(|id| json!({ "id": id, "unclear": false, "facts": [], "to": { "zh": format!("第{id}句。") } }))
                .collect();
            ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{ "message": { "content": json!({ "lines": out }).to_string() } }]
            }))
        })
        .await
    };

    let plan = plan(&stt.uri(), &mt.uri(), &["zh"]);
    let tree = test_tree();
    let end1 = write(
        &tree,
        &recording.shelf,
        (&recording.tape, &TAPE_KEY),
        &plan,
        &Keyring::both(),
        || NOW,
        |_, _, _| {},
    )
    .await;
    assert_eq!(end1, End::Retry("service-busy"));
    assert!(recording.tape.join("write.said.json").exists());
    assert_eq!(file_posts.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(job_posts.load(std::sync::atomic::Ordering::SeqCst), 1);

    fail_second_batch.store(false, std::sync::atomic::Ordering::Release);
    seen_batches.lock().unwrap().clear();
    let end2 = write(
        &tree,
        &recording.shelf,
        (&recording.tape, &TAPE_KEY),
        &plan,
        &Keyring::both(),
        || NOW + 1,
        |_, _, _| {},
    )
    .await;
    assert_eq!(end2, End::Done);
    assert_eq!(
        file_posts.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "retry must not re-upload audio once segment checkpoint completed"
    );
    assert_eq!(
        job_posts.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "retry must not re-create Soniox transcription once segment checkpoint completed"
    );
    let retried_ids = seen_batches.lock().unwrap().clone();
    assert_eq!(retried_ids, vec![vec![40, 41, 42, 43, 44]]);
    let done = read(&recording);
    assert_eq!(done.about.take, 1);
    assert_eq!(done.lines.len(), 45);
    assert!(!recording.tape.join(Journal::FILE).exists());
    assert!(!recording.tape.join("write.said.json").exists());
    assert!(!recording.tape.join("write.seg.0.json").exists());
}

#[tokio::test]
async fn twelve_hour_tape_segments_uploads_merges_and_archives_144_city_parts() {
    use zutalk_core::capture::codec::FORMATS;
    use zutalk_core::capture::tape::coded::CodedWriter;
    use zutalk_core::out::city;

    let twelve_hours_ms = 12 * 3_600_000;
    let segments = plan_segments(twelve_hours_ms, SEGMENT_MAX_MS);
    assert_eq!(segments.len(), 3);
    assert_eq!((segments[0].t0, segments[0].t1), (0, 14_400_000));
    assert_eq!((segments[1].t0, segments[1].t1), (14_400_000, 28_800_000));
    assert_eq!((segments[2].t0, segments[2].t1), (28_800_000, 43_200_000));

    let root = tempfile::tempdir().unwrap();
    let id = "twelvehour000001";
    let tape = root.path().join("tape").join(id);
    let mut writer = CodedWriter::create(&tape, &TAPE_KEY, &FORMATS[0]).unwrap();
    for i in 0..60u32 {
        writer.append(&Block { wide: None, t_ms: i * 100, pcm: vec![0; BLOCK] }).unwrap();
    }
    writer.sync().unwrap();
    drop(writer);

    let shelf = Shelf::new(root.path().join("shelf"), ME, Arc::new(SecretKey::from_seed(&[5; 32])));
    let about = About { started: NOW, spoken: strings(&["en"]), ..About::default() };
    shelf.put(id, RECORDING, &[(id.to_owned(), Some(about))], NOW).unwrap();

    let stt = MockServer::start().await;
    let uploads = Arc::new(Mutex::new(Vec::<(String, usize)>::new()));
    let next_idx = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let uploads = uploads.clone();
        let next_idx = next_idx.clone();
        Mock::given(method("POST"))
            .and(path("/v1/files"))
            .respond_with(move |req: &Request| {
                assert!(req.body.windows(4).any(|w| w == b"OggS"), "segment must be Ogg Opus");
                let k = next_idx.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let marker = format!("filename=\"zutalk-{id}-seg{k}.ogg\"");
                let text = String::from_utf8_lossy(&req.body);
                assert!(text.contains(&marker), "expected segment filename {marker}");
                uploads.lock().unwrap().push((marker, req.body.len()));
                ResponseTemplate::new(201).set_body_json(json!({ "id": format!("file-{k}") }))
            })
            .mount(&stt)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/v1/transcriptions"))
        .respond_with(move |req: &Request| {
            let v: Value = serde_json::from_slice(&req.body).unwrap();
            assert_eq!(v["language_hints_strict"], true);
            let file_id = v["file_id"].as_str().unwrap();
            let tr_id = file_id.replace("file-", "tr-");
            ResponseTemplate::new(201).set_body_json(json!({ "id": tr_id }))
        })
        .mount(&stt)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/v1/transcriptions/tr-[0-2]$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "status": "completed" })))
        .mount(&stt)
        .await;
    for k in 0..3 {
        let spoken = match k {
            0 => ("Morning.", "1"),
            1 => ("Afternoon.", "1"),
            _ => ("Evening.", "2"),
        };
        Mock::given(method("GET"))
            .and(path(format!("/v1/transcriptions/tr-{k}/transcript")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": format!("tr-{k}"),
                "tokens": [{
                    "text": spoken.0,
                    "start_ms": 200,
                    "end_ms": 500,
                    "language": "en",
                    "speaker": spoken.1,
                }]
            })))
            .mount(&stt)
            .await;
    }
    Mock::given(method("GET"))
        .and(path_regex("^/v1/(files|transcriptions)$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "files": [], "transcriptions": [], "next_page_cursor": null
        })))
        .mount(&stt)
        .await;
    Mock::given(method("DELETE")).respond_with(ResponseTemplate::new(204)).mount(&stt).await;

    let plan = Plan {
        id: id.into(),
        segment_max_ms: Some(2_000),
        ..plan(&stt.uri(), "http://127.0.0.1:9", &[])
    };
    let tree = test_tree();
    let end =
        write(&tree, &shelf, (&tape, &TAPE_KEY), &plan, &Keyring::both(), || NOW + 1, |_, _, _| {})
            .await;
    assert_eq!(end, End::Done);
    assert_eq!(uploads.lock().unwrap().len(), 3);

    let read = shelf.read(id).unwrap().unwrap();
    assert_eq!(read.about.take, 1);
    assert_eq!(read.about.length_ms, 6_000);
    assert_eq!(read.lines.len(), 3);
    assert_eq!(read.lines[0].1.line.t0, 200);
    assert_eq!(read.lines[0].1.line.speaker, "s1-1");
    assert_eq!(read.lines[1].1.line.t0, 2_200);
    assert_eq!(read.lines[1].1.line.speaker, "s2-1");
    assert_eq!(read.lines[2].1.line.t0, 4_200);
    assert_eq!(read.lines[2].1.line.speaker, "s3-2");

    let mut read_12h = read.clone();
    read_12h.about.length_ms = twelve_hours_ms;
    let filing = zutalk_core::out::city::Filing {
        city: "did:zu:city".into(),
        did: "did:zu:city".into(),
        event: format!("zu://{ME}/arc/event/e1"),
        title: "12h Event".into(),
        audio: true,
        key: "b".repeat(32),
        state: String::new(),
    };
    let audio_refs: Vec<(u32, zu::Blob)> = (0..144u32)
        .map(|k| {
            (
                k * 300_000,
                zu::Blob {
                    cid: zu::Cid::of(zu::Codec::Raw, &k.to_be_bytes()),
                    mime: "audio/ogg".into(),
                    size: 1_200_000,
                },
            )
        })
        .collect();
    let me =
        zutalk_core::id::keys::Me { did: ME.into(), key: Arc::new(SecretKey::from_seed(&[5; 32])) };
    let papers = city::records(&me, &filing, &read_12h, &audio_refs, NOW + 2).unwrap();
    assert!(!papers.held.records.is_empty());
}

#[test]
fn write_lines_drops_massive_yeah_hallucination_before_translation() {
    let mut toks = run(&[" Good", " morning."], "en", 0, 250);
    for k in 0..32u32 {
        let at = 1_000 + k * 250;
        toks.push(token(" Ye", "en", at, at + 80));
        toks.push(token("ah,", "en", at + 80, at + 150));
        toks.push(token(" yeah.", "en", at + 150, at + 240));
    }
    toks.extend(run(&[" Next", " topic."], "en", 15_000, 250));
    let out = lines(&toks, &[String::from("en")]);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].text, "Good morning.");
    assert_eq!(out[1].text, "Next topic.");
}

async fn direct_attempt(server: &MockServer, rec: &Recording) -> End {
    direct_attempt_with_budget(server, rec, 5_000).await
}

async fn direct_attempt_with_budget(server: &MockServer, rec: &Recording, budget: u64) -> End {
    write_with(
        &zutalk_core::rt::http::client().unwrap(),
        budget,
        &test_tree(),
        &rec.shelf,
        (&rec.tape, &TAPE_KEY),
        &plan(&server.uri(), "http://127.0.0.1:9", &[]),
        &Keyring::both(),
        || NOW,
        |_, _, _| {},
    )
    .await
}

async fn lost_create(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/v1/transcriptions"))
        .respond_with(ResponseTemplate::new(201).set_body_raw("{", "application/json"))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(server)
        .await;
}

async fn creations(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == "POST" && r.url.path() == "/v1/transcriptions")
        .count()
}

#[tokio::test]
async fn direct_uncertain_creation_never_reposts_when_checked_or_switching_provider() {
    let rec = recording(2);
    let server = soniox(&Log::default()).await;
    lost_create(&server).await;
    let first = direct_attempt(&server, &rec).await;
    let second = direct_attempt(&server, &rec).await;
    assert_eq!(creations(&server).await, 1);
    assert_eq!(first, End::Fatal("transcription.uncertain"));
    assert_eq!(second, first);
    assert_eq!(read(&rec).about.take, 0);
    let me = Me { did: ME.into(), key: Arc::new(SecretKey::from_seed(&[5; 32])) };
    let city = City(Ours::new(server.uri(), me, zutalk_core::rt::http::client().unwrap()));
    let before = Journal::load(&rec.tape).unwrap();
    assert_eq!(sweep(&rec.root, &format!("{}/v1", server.uri()), &city).await, End::Done);
    assert_eq!(Journal::load(&rec.tape).unwrap(), before);
    assert_eq!(city_attempt(&server, &rec, 2000).await, first);
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| !r.url.path().ends_with("/upload"))
    );
}

#[tokio::test]
async fn direct_lost_reply_finds_only_the_original_job() {
    let rec = recording(2);
    let server = soniox(&Log::default()).await;
    lost_create(&server).await;
    Mock::given(method("GET"))
        .and(path("/v1/transcriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "transcriptions":[
                {"id":"wrong","file_id":"unrelated","client_reference_id":NAME},
                {"id":"tr-1","file_id":"file-1","client_reference_id":NAME}
            ]
        })))
        .with_priority(1)
        .mount(&server)
        .await;
    assert_eq!(direct_attempt(&server, &rec).await, End::Done);
    assert_eq!(creations(&server).await, 1);
    assert_eq!(read(&rec).about.take, 1);
    assert!(
        server.received_requests().await.unwrap().iter().all(|r| !r.url.path().ends_with("/wrong"))
    );
}

#[tokio::test]
async fn direct_missing_and_failed_jobs_require_explicit_retry() {
    for response in [
        ResponseTemplate::new(404),
        ResponseTemplate::new(200).set_body_json(json!({"status":"error"})),
    ] {
        let rec = recording(2);
        let server = soniox(&Log::default()).await;
        Mock::given(method("GET"))
            .and(path("/v1/transcriptions/tr-1"))
            .respond_with(response)
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        assert_eq!(direct_attempt(&server, &rec).await, End::Fatal("transcription.failed"));
        assert_eq!(creations(&server).await, 1);
        record_failure(&rec.tape, "transcription.failed", NOW).unwrap();
        clear_failure(&rec.tape).unwrap();
        assert_eq!(direct_attempt(&server, &rec).await, End::Done);
        assert_eq!(creations(&server).await, 2);
    }
}

#[tokio::test]
async fn direct_recovered_result_survives_startup_cleanup_and_waits_for_manual_commit() {
    let rec = recording(2);
    let server = soniox(&Log::default()).await;
    lost_create(&server).await;
    assert_eq!(direct_attempt(&server, &rec).await, End::Fatal("transcription.uncertain"));
    record_failure(&rec.tape, "transcription.uncertain", NOW).unwrap();
    let jobs =
        json!({"transcriptions":[{"id":"tr-1","file_id":"file-1","client_reference_id":NAME}]});
    Mock::given(method("GET"))
        .and(path("/v1/transcriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(jobs))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/transcriptions/tr-1/transcript"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    assert_eq!(
        sweep(&rec.root, &format!("{}/v1", server.uri()), &Keyring::both()).await,
        End::Done
    );
    assert_eq!(read(&rec).about.take, 0);
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .any(|r| r.method.as_str() == "DELETE" && r.url.path() == "/v1/transcriptions/tr-1")
    );
    clear_failure(&rec.tape).unwrap();
    assert_eq!(direct_attempt(&server, &rec).await, End::Done);
    assert_eq!(creations(&server).await, 1);
    assert_eq!(read(&rec).about.take, 1);
}

#[tokio::test]
async fn direct_lookup_refuses_ambiguous_jobs_across_pages() {
    let rec = recording(2);
    let server = soniox(&Log::default()).await;
    lost_create(&server).await;
    for (id, next) in [("tr-1", Some("a+b/=")), ("tr-2", None)] {
        let jobs = json!({"transcriptions":[{"id":id,"file_id":"file-1","client_reference_id":NAME}], "next_page_cursor":next});
        let builder = Mock::given(method("GET")).and(path("/v1/transcriptions"));
        let builder =
            if next.is_none() { builder.and(query_param("cursor", "a+b/=")) } else { builder };
        builder
            .respond_with(ResponseTemplate::new(200).set_body_json(jobs))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
    }
    assert_eq!(direct_attempt(&server, &rec).await, End::Fatal("transcription.uncertain"));
    assert_eq!(creations(&server).await, 1);
    assert_eq!(read(&rec).about.take, 0);
}

#[tokio::test]
async fn direct_sweep_and_another_click_cannot_interfere_with_a_pending_submission() {
    let rec = recording(2);
    let server = soniox(&Log::default()).await;
    Mock::given(method("POST"))
        .and(path("/v1/transcriptions"))
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(json!({"id":"tr-1"}))
                .set_delay(Duration::from_secs(5)),
        )
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    let first = direct_attempt(&server, &rec);
    tokio::pin!(first);
    tokio::select! {
        result = &mut first => panic!("submission ended early: {result:?}"),
        () = async {while creations(&server).await == 0 {tokio::time::sleep(Duration::from_millis(10)).await;}} => {}
    }
    let original = Journal::load(&rec.tape).unwrap();
    assert_eq!(
        sweep(&rec.root, &format!("{}/v1", server.uri()), &Keyring::both()).await,
        End::Done
    );
    assert_eq!(Journal::load(&rec.tape).unwrap(), original);
    assert_eq!(direct_attempt(&server, &rec).await, End::Fatal("recording.writing"));
    assert!(
        server.received_requests().await.unwrap().iter().all(|r| r.method.as_str() != "DELETE")
    );
    assert_eq!(creations(&server).await, 1);
}

#[tokio::test]
async fn direct_ambiguous_http_responses_do_not_trigger_a_second_submission() {
    for response in [
        ResponseTemplate::new(408),
        ResponseTemplate::new(503),
        ResponseTemplate::new(201).set_body_json(json!({"id":""})),
        ResponseTemplate::new(200).set_body_json(json!({})),
    ] {
        let rec = recording(2);
        let server = soniox(&Log::default()).await;
        Mock::given(method("POST"))
            .and(path("/v1/transcriptions"))
            .respond_with(response)
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        for _ in 0..2 {
            assert_eq!(direct_attempt(&server, &rec).await, End::Fatal("transcription.uncertain"));
        }
        assert_eq!(creations(&server).await, 1);
        assert_eq!(
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|r| r.method.as_str() == "POST" && r.url.path() == "/v1/files")
                .count(),
            1
        );
    }
}
