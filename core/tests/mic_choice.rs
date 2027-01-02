//! A recording under way follows the setup's microphone for as long as the setup's sound is
//! the one it started with. A setup with another sound is for the next recording.

use crate::hub::{self, App, STORE};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use zutalk_core::app::proto::{Command, Device, Setup, Sound};
use zutalk_core::capture::audio::{
    Capture, Chosen, Feed, Hear, Hearing, Keep, Open, Sink, Source, Tell, offer,
};
use zutalk_core::capture::clock::{Gap, wall_ms};
use zutalk_core::capture::codec::Format;
use zutalk_core::rt::stats::Stats;
use zutalk_core::rt::supervise::End;

/// Long enough for the hub and the recording to have passed on a choice they must not pass.
const SETTLE_MS: u64 = 300;

/// The microphones the hub is shown: the default one, and one plugged in besides.
fn plugged() -> Vec<Device> {
    vec![
        Device { id: "built-in".into(), name: "Built-in Microphone".into(), default: true },
        Device { id: "usb".into(), name: "USB Microphone".into(), default: false },
    ]
}

/// A capture that hums as the hub's own does, and writes down every microphone it is told
/// to change to.
struct Following {
    humming: Box<dyn Hearing>,
    told: Arc<Mutex<Vec<Option<String>>>>,
}

impl Hearing for Following {
    fn pause(&self) {
        self.humming.pause();
    }

    fn resume(&self) {
        self.humming.resume();
    }

    fn choose_mic(&self, device: Option<String>) -> bool {
        self.told.lock().expect("told").push(device);
        true
    }
}

/// A capture as it was opened: its source's code, and its microphone.
type Opened = (&'static str, Option<String>);

/// What each capture was opened for, and what it was told.
#[derive(Clone, Default)]
struct Heard {
    opened: Arc<Mutex<Vec<Opened>>>,
    told: Arc<Mutex<Vec<Option<String>>>>,
}

impl Heard {
    fn hear(&self, humming: Hear) -> Hear {
        let heard = self.clone();
        Arc::new(
            move |source: Source,
                  format: &'static Format,
                  sink: Sink,
                  tell: Tell,
                  stats: &Stats| {
                let device = match &source {
                    Source::Mic { device } | Source::Both { device } => device.clone(),
                    Source::System | Source::File(_) => None,
                };
                heard.opened.lock().expect("opened").push((source.code(), device));
                let humming = humming(Source::Mic { device: None }, format, sink, tell, stats)?;
                Ok(Box::new(Following { humming, told: heard.told.clone() }) as Box<dyn Hearing>)
            },
        )
    }

    /// Waits until a capture has been opened `n` times in all, and says what for.
    async fn opened(&self, n: usize) -> Vec<Opened> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let opened = self.opened.lock().expect("opened").clone();
            if opened.len() >= n {
                return opened;
            }
            assert!(tokio::time::Instant::now() < deadline, "opened {opened:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn told(&self) -> Vec<Option<String>> {
        self.told.lock().expect("told").clone()
    }

    async fn told_is(&self, want: &[Option<&str>]) {
        let want: Vec<Option<String>> = want.iter().map(|id| id.map(String::from)).collect();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while self.told() != want {
            assert!(tokio::time::Instant::now() < deadline, "told {:?}", self.told());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

fn setup(sound: Sound, device: Option<&str>) -> Setup {
    Setup { sound, device: device.map(String::from), shown: Vec::new(), ..Setup::default() }
}

async fn save(app: &mut App, next: Setup) {
    app.send(Command::Setup { setup: next.clone() });
    app.until(|s| {
        s.setup.sound == next.sound && s.setup.device == next.device && s.setup.keep == next.keep
    })
    .await;
}

/// In turn: another microphone with the same sound is told to the capture, once; a setup
/// that changes something else tells nothing; another sound is for the next recording,
/// whatever microphone comes with it; back on the sound it started with the recording
/// follows again, also while paused; and with no recording under way a setup is only a setup.
#[tokio::test]
async fn a_recording_follows_the_microphone_of_a_setup_with_the_sound_it_started_with() {
    let _guard = STORE.lock().await;
    hub::signed_in();
    let dir = tempfile::tempdir().expect("tempdir");
    let heard = Heard::default();
    let mut config = hub::config(dir.path());
    config.hear = heard.hear(config.hear.clone());
    config.devices = Arc::new(plugged);
    config.system_audio = true;
    let mut app = App::with(config);
    app.until(|s| s.me.is_some() && s.devices.len() == 2).await;

    save(&mut app, setup(Sound::Mic, None)).await;
    app.send(Command::Start);
    app.session(|s| s.is_some()).await;
    assert_eq!(heard.opened(1).await, [("mic", None)]);

    save(&mut app, setup(Sound::Mic, Some("usb"))).await;
    heard.told_is(&[Some("usb")]).await;

    save(&mut app, Setup { keep: Some(7), ..setup(Sound::Mic, Some("usb")) }).await;
    tokio::time::sleep(Duration::from_millis(SETTLE_MS)).await;
    assert_eq!(heard.told(), [Some("usb".to_string())]);

    save(&mut app, setup(Sound::Both, Some("built-in"))).await;
    save(&mut app, setup(Sound::System, None)).await;
    tokio::time::sleep(Duration::from_millis(SETTLE_MS)).await;
    assert_eq!(heard.told(), [Some("usb".to_string())]);

    app.send(Command::Pause);
    save(&mut app, setup(Sound::Mic, None)).await;
    heard.told_is(&[Some("usb"), None]).await;
    app.send(Command::Resume);

    let said = app.seen.of("recording.mic");
    assert_eq!(said.len(), 2, "{said:?}");
    assert_eq!((said[0].bool("named"), said[0].bool("taken")), (Some(true), Some(true)));
    assert_eq!((said[1].bool("named"), said[1].bool("taken")), (Some(false), Some(true)));

    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;
    save(&mut app, setup(Sound::Mic, Some("usb"))).await;
    tokio::time::sleep(Duration::from_millis(SETTLE_MS)).await;
    assert_eq!(heard.told(), [Some("usb".to_string()), None]);
    assert_eq!(app.seen.of("recording.mic").len(), 2);
    assert_eq!(app.seen.refused(), 0);
}

#[tokio::test]
async fn a_recording_of_both_follows_the_microphone_and_one_of_computer_sound_has_none() {
    let _guard = STORE.lock().await;
    hub::signed_in();
    let dir = tempfile::tempdir().expect("tempdir");
    let heard = Heard::default();
    let mut config = hub::config(dir.path());
    config.hear = heard.hear(config.hear.clone());
    config.devices = Arc::new(plugged);
    config.system_audio = true;
    let mut app = App::with(config);
    app.until(|s| s.me.is_some() && s.devices.len() == 2).await;

    save(&mut app, setup(Sound::Both, None)).await;
    app.send(Command::Start);
    app.session(|s| s.is_some()).await;
    heard.opened(1).await;
    save(&mut app, setup(Sound::Mic, Some("usb"))).await;
    tokio::time::sleep(Duration::from_millis(SETTLE_MS)).await;
    assert!(heard.told().is_empty(), "{:?}", heard.told());
    save(&mut app, setup(Sound::Both, Some("usb"))).await;
    heard.told_is(&[Some("usb")]).await;
    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;

    save(&mut app, setup(Sound::System, None)).await;
    app.send(Command::Start);
    app.session(|s| s.is_some()).await;
    heard.opened(2).await;
    save(&mut app, setup(Sound::Mic, Some("built-in"))).await;
    save(&mut app, setup(Sound::System, None)).await;
    tokio::time::sleep(Duration::from_millis(SETTLE_MS)).await;
    assert_eq!(heard.told(), [Some("usb".to_string())]);
    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;
    assert_eq!(
        heard.opened(2).await,
        [("both", None), ("system", None)],
        "a choice must never open a second capture"
    );
}

/// One 320-sample microphone callback at 16 kHz.
const CALLBACK_MS: u64 = 20;

/// The real capture over a microphone that hums as whichever device is chosen: each open
/// writes down the device it was opened for.
fn humming_as_chosen(opened_for: Arc<Mutex<Vec<Option<String>>>>) -> Hear {
    Arc::new(move |source: Source, _: &'static Format, sink: Sink, tell: Tell, stats: &Stats| {
        let Source::Mic { device } = source else { return Err(End::Fatal("test.source")) };
        let chosen = Chosen::new(device);
        let (theirs, names) = (chosen.clone(), opened_for.clone());
        let open: Open = Box::new(move |_, lost| {
            let (mut ring, feed) = Feed::new(16_000, 1, lost.clone())?;
            names.lock().expect("names").push(theirs.device());
            std::thread::spawn(move || {
                while !ring.is_abandoned() {
                    offer(&mut ring, (0..320).map(|i| (i as f32 * 0.17).sin() * 0.3));
                    std::thread::sleep(Duration::from_millis(CALLBACK_MS));
                }
            });
            Ok((feed, Box::new(|| None) as Keep))
        });
        let mut capture = Capture::with(vec![open], |_| Gap::Keep, stats, wall_ms, sink, tell);
        capture.mic_at(0, chosen);
        Ok(Box::new(capture) as Box<dyn Hearing>)
    })
}

#[tokio::test]
async fn a_setup_with_another_microphone_reopens_the_running_capture_and_says_nothing() {
    let _guard = STORE.lock().await;
    hub::signed_in();
    let dir = tempfile::tempdir().expect("tempdir");
    let opened_for = Arc::new(Mutex::new(Vec::new()));
    let mut config = hub::config(dir.path());
    config.hear = humming_as_chosen(opened_for.clone());
    config.devices = Arc::new(plugged);
    let mut app = App::with(config);
    app.until(|s| s.me.is_some() && s.devices.len() == 2).await;
    let opened = |n: usize| {
        let opened_for = opened_for.clone();
        async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            while opened_for.lock().expect("names").len() < n {
                assert!(tokio::time::Instant::now() < deadline, "opened fewer than {n} times");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            opened_for.lock().expect("names").clone()
        }
    };

    save(&mut app, setup(Sound::Mic, None)).await;
    app.send(Command::Start);
    app.session(|s| s.is_some()).await;
    assert_eq!(opened(1).await, [None]);
    save(&mut app, setup(Sound::Mic, Some("usb"))).await;
    assert_eq!(opened(2).await, [None, Some("usb".to_string())]);
    tokio::time::sleep(Duration::from_millis(SETTLE_MS)).await;
    assert!(app.outlet.session.now().1.is_some(), "the recording ended on a choice");
    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;

    assert_eq!(app.seen.of("capture.source.chosen").len(), 1);
    assert_eq!(app.seen.of("capture.source.open").len(), 2);
    assert!(app.seen.of("capture.source.broke").is_empty());
    let said = app.seen.of("notice.said");
    assert!(
        said.iter().all(|l| !l.text("code").is_some_and(|c| c.starts_with("audio."))),
        "{said:?}"
    );
    assert_eq!(opened(2).await.len(), 2, "a choice already taken was opened again");
}
