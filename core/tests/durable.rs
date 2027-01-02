//! Integration tests for crash-safe atomic writes, corrupt settings preservation, and bounded
//! tape recovery attempts.

use crate::hub::{self, STORE};
use std::fs;
use std::time::Duration;
use zutalk_core::app::core::{Config, Core};
use zutalk_core::app::proto::{Command, Setup};
use zutalk_core::capture::tape;
use zutalk_core::rt::durable;

/// Durable writes replace existing files cleanly without leaving staging artifacts behind.
#[test]
fn durable_write_replaces_atomically_without_staging_leftovers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("settings.json");

    durable::write(&path, br#"{"a":1}"#).expect("first write");
    assert_eq!(fs::read(&path).expect("read first"), br#"{"a":1}"#);

    durable::write(&path, br#"{"a":2}"#).expect("second write");
    assert_eq!(fs::read(&path).expect("read second"), br#"{"a":2}"#);
    assert_eq!(fs::read_dir(dir.path()).expect("read_dir").count(), 1);
}

/// Private durable writes create owner-only (`0600`) files on Unix.
#[cfg(unix)]
#[test]
fn durable_write_private_creates_owner_only_file() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("secrets.json");

    durable::write_private(&path, b"[]").expect("private write");
    let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

/// Writing through a symlink updates the symlink target while keeping the symlink intact.
#[cfg(unix)]
#[test]
fn durable_write_preserves_symlink_target() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("real.json");
    let link = dir.path().join("settings.json");
    fs::write(&target, b"old").expect("seed target");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");

    durable::write(&link, b"new").expect("write through symlink");
    assert!(fs::symlink_metadata(&link).expect("lstat").file_type().is_symlink());
    assert_eq!(fs::read(&target).expect("read target"), b"new");
}

/// Corrupt backups preserve raw bytes with deterministic SHA-256 suffix and owner-only mode.
#[test]
fn backup_corrupt_preserves_original_bytes_idempotently() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("settings.json");
    let raw = b"{broken json";

    let first = durable::backup_corrupt(&path, raw).expect("backup");
    let second = durable::backup_corrupt(&path, raw).expect("idempotent backup");
    assert_eq!(first, second);
    assert_eq!(fs::read(&first).expect("read backup"), raw);
    let name = first.file_name().and_then(|s| s.to_str()).expect("utf-8 filename");
    assert!(name.starts_with("settings.json.corrupt-"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&first).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

/// Unknown top-level JSON keys from newer versions survive serialization by older builds.
#[test]
fn preserve_unknown_json_keys_keeps_future_fields() {
    let original = br#"{"spoken":["en"],"future_flag":true,"future_obj":{"k":42}}"#;
    let next = br#"{"spoken":["zh"],"shown":["en"]}"#;

    let merged = durable::preserve_unknown_json_keys(next, original);
    let value: serde_json::Value = serde_json::from_slice(&merged).expect("valid JSON");
    assert_eq!(value["spoken"], serde_json::json!(["zh"]));
    assert_eq!(value["shown"], serde_json::json!(["en"]));
    assert_eq!(value["future_flag"], serde_json::json!(true));
    assert_eq!(value["future_obj"], serde_json::json!({"k": 42}));
}

/// Recovery attempt tracking enforces the cap, clears cleanly, and does not block tape destruction.
#[test]
fn tape_recovery_attempts_cap_and_cleanup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let tape_dir = dir.path().join("rec1");
    fs::create_dir_all(&tape_dir).expect("tape dir");

    for expected in 1..=tape::RECOVERY_MAX_TIMES {
        let count = tape::note_recovery_attempt(&tape_dir).expect("note attempt");
        assert_eq!(count, expected);
        assert!(!tape::recovery_exhausted(count));
    }

    let over = tape::note_recovery_attempt(&tape_dir).expect("note over cap");
    assert_eq!(over, tape::RECOVERY_MAX_TIMES + 1);
    assert!(tape::recovery_exhausted(over));

    tape::clear_recovery_attempts(&tape_dir).expect("clear attempts");
    assert_eq!(tape::note_recovery_attempt(&tape_dir).expect("fresh count"), 1);

    tape::destroy(&tape_dir).expect("destroy removes marker and folder");
    assert!(!tape_dir.exists());
}

/// Booting with corrupt `settings.json` backs it up and refuses to clobber it on later saves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn corrupt_settings_are_backed_up_and_protected_from_overwrite() {
    let _store = STORE.lock().await;
    hub::nobody();
    let dir = tempfile::tempdir().expect("tempdir");
    let settings_path = dir.path().join("settings.json");
    let broken = b"{not valid json at all";
    fs::write(&settings_path, broken).expect("seed broken settings");

    let (core, mut outlet) =
        Core::start(Config::new(dir.path().to_path_buf(), "http://127.0.0.1:1")).expect("start");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if !outlet.state.now().1.version.is_empty() {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "boot timed out");
        let _ = tokio::time::timeout(Duration::from_millis(50), outlet.state.next()).await;
    }

    let backups: Vec<_> = fs::read_dir(dir.path())
        .expect("read_dir")
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("settings.json.corrupt-"))
        })
        .collect();
    assert_eq!(backups.len(), 1, "expected one corrupt settings backup");
    assert_eq!(fs::read(backups[0].path()).expect("read backup"), broken);

    let updated = Setup { spoken: vec!["en".into()], shown: vec!["zh".into()], ..Setup::default() };
    core.send(Command::Setup { setup: updated }).expect("send setup");
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        fs::read(&settings_path).expect("original broken file kept"),
        broken,
        "corrupt settings.json must not be overwritten by fallback defaults"
    );
    drop(core);
}
