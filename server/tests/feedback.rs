//! What a person chose to send: a note and maybe their diagnostics ZIP, for a receipt. Only
//! what the app's own dialog can produce is taken; the note reaches no log.

use crate::common::*;
use crate::telemetry::{T0, edged, install, send_from};
use axum::http::StatusCode;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value as Json, json};
use std::io::Write;
use zutalk_log::{Level, capture};
use zutalk_server::feedback::{
    BODY_MAX_BYTES, BUNDLE_MAX_BYTES, NOTE_MAX_CHARS, RECEIPT_ALPHABET, SOURCE_DAY_MAX_FILES,
    bundle_ok, is_receipt, note_ok,
};
use zutalk_server::telemetry::store::{DAY_MS, FEEDBACK_KEPT_MS};

/// A ZIP with these files in it, stored as they are.
pub fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, bytes) in files {
        zip.start_file(*name, stored).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

pub fn diagnostics() -> Vec<u8> {
    zip_of(&[
        ("about.json", br#"{"version":"0.9.41"}"#),
        ("report.json", b"{}"),
        ("logs/zutalk.jsonl", b"{\"t_ms\":1,\"seq\":1,\"event\":\"app.start\"}\n"),
    ])
}

pub fn sent(note: &str, install_n: Option<u32>, bundle: Option<&[u8]>) -> Json {
    let mut sent =
        json!({"v": 1, "version": "0.9.41", "os": "macos", "arch": "aarch64", "note": note});
    if let Some(n) = install_n {
        sent["install"] = json!(install(n));
    }
    if let Some(bytes) = bundle {
        sent["bundle"] = json!(STANDARD.encode(bytes));
    }
    sent
}

fn bytes(sent: &Json) -> Vec<u8> {
    sent.to_string().into_bytes()
}

#[tokio::test]
async fn feedback_gets_a_receipt_and_its_note_is_in_no_log() {
    let bench = edged();
    let seen = capture(Level::Debug);
    let note = "字幕停了，我在讲预算的时候。\nThe second line has <b>marks</b>.";
    let zip = diagnostics();
    let (status, answer) =
        send_from(&bench, "10.0.0.1", "/v1/feedback", bytes(&sent(note, Some(3), Some(&zip))))
            .await;
    assert_eq!(status, StatusCode::OK);
    let receipt = answer["receipt"].as_str().unwrap().to_owned();
    assert!(is_receipt(&receipt), "{receipt}");
    assert!(receipt.bytes().all(|byte| RECEIPT_ALPHABET.contains(&byte)));
    let kept = bench.server.telemetry_store().feedback(Some(&receipt), 5, 0).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].note, note);
    assert_eq!(kept[0].install.as_deref(), Some(install(3).as_str()));
    assert_eq!(kept[0].bundle_bytes, zip.len() as i64);
    let file = bench.dir.path().join("feedback").join(format!("{receipt}.zip"));
    assert_eq!(std::fs::read(&file).unwrap(), zip);

    let (status, answer) =
        send_from(&bench, "10.0.0.1", "/v1/feedback", bytes(&sent("只有一句话", None, None))).await;
    assert_eq!(status, StatusCode::OK);
    let bare = answer["receipt"].as_str().unwrap().to_owned();
    assert_ne!(bare, receipt);
    let kept = bench.server.telemetry_store().feedback(Some(&bare), 5, 0).unwrap();
    assert_eq!((kept[0].install.clone(), kept[0].bundle_bytes), (None, 0));

    let said = seen.of("feedback.kept");
    assert_eq!(said.len(), 2);
    assert_eq!(said[0].names(), ["note_bytes", "bundle_bytes", "numbered"]);
    assert_eq!((said[0].bool("numbered"), said[1].bool("numbered")), (Some(true), Some(false)));
    let logged = format!("{:?}", seen.all());
    for private in ["预算", "second line", "一句话", receipt.as_str(), install(3).as_str()] {
        assert!(!logged.contains(private), "{private} is in the log: {logged}");
    }
    assert_eq!(seen.refused(), 0);
}

#[tokio::test]
async fn only_what_the_dialog_can_send_is_taken() {
    let bench = edged();
    let zip = diagnostics();
    let with = |change: &dyn Fn(&mut Json)| {
        let mut sent = sent("it stopped", Some(1), Some(&zip));
        change(&mut sent);
        bytes(&sent)
    };
    let stray = zip_of(&[("about.json", b"{}"), ("tape/audio.opus", b"sound")]);
    let twice = [b"PK\x03\x04".as_slice(), b"not really a zip"].concat();
    let wrong: Vec<(&str, Vec<u8>)> = vec![
        ("not json", b"[".to_vec()),
        ("a field the dialog has not", with(&|s| s["email"] = json!("a@b.example"))),
        ("another version", with(&|s| s["v"] = json!(2))),
        ("an install that is no number", with(&|s| s["install"] = json!("me"))),
        ("a version that is words", with(&|s| s["version"] = json!("the new one"))),
        ("a system not known", with(&|s| s["os"] = json!("beos"))),
        ("a note too long", with(&|s| s["note"] = json!("字".repeat(NOTE_MAX_CHARS + 1)))),
        ("a note with a control character", with(&|s| s["note"] = json!("a\u{0}b"))),
        ("a note that is no text", with(&|s| s["note"] = json!(["a"]))),
        ("nothing at all", bytes(&sent("  \n", Some(1), None))),
        ("a bundle that is no base64", with(&|s| s["bundle"] = json!("***"))),
        ("a bundle that is no ZIP", with(&|s| s["bundle"] = json!(STANDARD.encode(b"hello")))),
        ("a ZIP in name only", with(&|s| s["bundle"] = json!(STANDARD.encode(&twice)))),
        (
            "a ZIP with a file the app never writes",
            with(&|s| s["bundle"] = json!(STANDARD.encode(&stray))),
        ),
    ];
    for (what, body) in wrong {
        let (status, answer) = send_from(&bench, "10.0.0.1", "/v1/feedback", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{what}");
        assert_eq!(answer["error"], "feedback.invalid", "{what}");
    }
    let large = vec![b'A'; BUNDLE_MAX_BYTES / 3 * 4 + 8];
    let (status, answer) = send_from(
        &bench,
        "10.0.0.1",
        "/v1/feedback",
        with(&|s| s["bundle"] = json!(String::from_utf8(large.clone()).unwrap())),
    )
    .await;
    assert_eq!(
        (status, answer["error"].as_str()),
        (StatusCode::PAYLOAD_TOO_LARGE, Some("feedback.large"))
    );
    let (status, _) =
        send_from(&bench, "10.0.0.1", "/v1/feedback", vec![b' '; BODY_MAX_BYTES + 1]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(bench.server.telemetry_store().feedback(None, 5, 0).unwrap().is_empty());
    assert!(!bench.dir.path().join("feedback").exists(), "nothing refused reaches the disk");
    assert!(note_ok(&"字".repeat(NOTE_MAX_CHARS)) && note_ok("a\tb\r\nc"));
    assert!(bundle_ok(&zip) && !bundle_ok(&zip_of(&[])));
}

#[test]
fn a_source_may_send_a_few_a_day_and_time_removes_them() {
    let bench = bench();
    let zip = diagnostics();
    let body = bytes(&sent("again", None, Some(&zip)));
    let mut receipts = Vec::new();
    for n in 0..SOURCE_DAY_MAX_FILES as i64 {
        receipts.push(bench.server.feedback(&body, "a", T0 + n).unwrap());
    }
    let refused = bench.server.feedback(&body, "a", T0 + DAY_MS - 1).unwrap_err();
    assert_eq!((refused.0, refused.1), (StatusCode::TOO_MANY_REQUESTS, "feedback.busy"));
    assert!(bench.server.feedback(&body, "b", T0 + 10).is_ok(), "someone else");
    let late = bench.server.feedback(&body, "a", T0 + DAY_MS).unwrap();
    let file = |receipt: &str| bench.dir.path().join("feedback").join(format!("{receipt}.zip"));
    assert!(file(&receipts[0]).exists() && file(&late).exists());

    bench.server.watch(T0 + FEEDBACK_KEPT_MS - 1);
    assert!(file(&receipts[0]).exists(), "a moment before its 30 days are over");
    bench.server.watch(T0 + FEEDBACK_KEPT_MS + 3_600_000);
    assert!(receipts.iter().all(|receipt| !file(receipt).exists()));
    assert!(file(&late).exists(), "a day younger");
    let left = bench.server.telemetry_store().feedback(None, 50, 0).unwrap();
    assert_eq!(left.iter().map(|row| row.receipt.as_str()).collect::<Vec<_>>(), [late.as_str()]);
}
