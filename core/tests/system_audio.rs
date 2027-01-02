//! Computer sound is offered only where the system can capture it: the version rule as a table
//! of values, and the hub that publishes the answer, refuses the choice and falls back aloud.

use crate::hub::{App, STORE, config, store};
use std::fs;
use zutalk_core::app::hub::Config;
use zutalk_core::app::proto::{Command, Sound};
use zutalk_core::capture::audio::{
    HOST_OS, Os, OsVersion, SYSTEM_AUDIO_UNSUPPORTED, os_version, parse_os_version,
    system_audio_supported,
};

fn at(major: u32, minor: u32) -> Option<OsVersion> {
    Some(OsVersion { major, minor })
}

#[test]
fn system_audio_rule_is_a_function_of_system_and_version() {
    let cases = [
        (Os::Macos, at(12, 5), false),
        (Os::Macos, at(13, 7), false),
        (Os::Macos, at(14, 5), false),
        (Os::Macos, at(14, 6), true),
        (Os::Macos, at(14, 7), true),
        (Os::Macos, at(15, 0), true),
        (Os::Macos, at(26, 0), true),
        (Os::Macos, None, true),
        (Os::Windows, None, true),
        (Os::Windows, at(10, 0), true),
        (Os::Linux, None, true),
        (Os::Other, None, false),
        (Os::Other, at(99, 0), false),
    ];
    for (os, version, expected) in cases {
        assert_eq!(system_audio_supported(os, version), expected, "{os:?} {version:?}");
    }
}

#[test]
fn os_version_text_parses_to_major_and_minor_or_nothing() {
    let cases = [
        ("14.6.1", at(14, 6)),
        ("14.6", at(14, 6)),
        ("12.5", at(12, 5)),
        ("26", at(26, 0)),
        (" 15.0.1\n", at(15, 0)),
        ("", None),
        ("fourteen", None),
        ("14.x", None),
        ("-1.2", None),
    ];
    for (text, expected) in cases {
        assert_eq!(parse_os_version(text), expected, "{text:?}");
    }
}

#[test]
fn the_running_system_answers_through_the_port() {
    let version = os_version();
    if HOST_OS == Os::Macos {
        assert!(version.is_some_and(|v| v.major >= 10), "{version:?}");
    }
    assert_eq!(
        Config::new(std::env::temp_dir(), "https://127.0.0.1:9").system_audio,
        system_audio_supported(HOST_OS, version)
    );
}

const SAVED_SYSTEM: &str = r#"{"spoken":["en"],"shown":["en"],"sound":"System","device":null,"mode":"Audience","language":null,"keep":null}"#;
const SAVED_BOTH: &str = r#"{"spoken":["en"],"shown":["en"],"sound":"Both","device":"usb-mic","mode":"Audience","language":null,"keep":null}"#;

#[tokio::test(flavor = "multi_thread")]
async fn unsupported_system_falls_back_to_the_microphone_and_says_why() {
    let _store = STORE.lock().await;
    store(false);
    for (saved, device) in [(SAVED_SYSTEM, None), (SAVED_BOTH, Some("usb-mic"))] {
        let dir = tempfile::tempdir().expect("a folder");
        fs::write(dir.path().join("settings.json"), saved).expect("saved settings");
        let mut app = App::with(Config { system_audio: false, ..config(dir.path()) });
        let booted = app.until(|s| !s.setup.spoken.is_empty()).await;
        assert!(!booted.system_audio);
        assert_eq!(booted.setup.sound, Sound::Mic);
        assert_eq!(booted.setup.device.as_deref(), device);
        app.notice(SYSTEM_AUDIO_UNSUPPORTED).await;

        for sound in [Sound::System, Sound::Both] {
            app.send(Command::Setup {
                setup: zutalk_core::app::proto::Setup { sound, ..booted.setup.clone() },
            });
            app.notice(SYSTEM_AUDIO_UNSUPPORTED).await;
            assert_eq!(app.outlet.state.now().1.setup.sound, Sound::Mic);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn supported_system_keeps_the_saved_choice_and_accepts_a_new_one() {
    let _store = STORE.lock().await;
    store(false);
    let dir = tempfile::tempdir().expect("a folder");
    fs::write(dir.path().join("settings.json"), SAVED_SYSTEM).expect("saved settings");
    let mut app = App::with(Config { system_audio: true, ..config(dir.path()) });
    let booted = app.until(|s| !s.setup.spoken.is_empty()).await;
    assert!(booted.system_audio);
    assert_eq!(booted.setup.sound, Sound::System);

    app.send(Command::Setup {
        setup: zutalk_core::app::proto::Setup { sound: Sound::Both, ..booted.setup.clone() },
    });
    let after = app.until(|s| s.setup.sound == Sound::Both).await;
    assert_eq!(after.setup.sound, Sound::Both);
    assert!(!app.outlet.said.now().1.codes.iter().any(|c| c == SYSTEM_AUDIO_UNSUPPORTED));
}
