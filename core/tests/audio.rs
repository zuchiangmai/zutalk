//! The audio module, without hardware: every rule that decides is driven here with values,
//! a scripted source and a scripted clock. Nothing in the automatic tests opens a device,
//! because that would raise a permission prompt nobody is there to answer.
//!
//! # By hand, on real hardware, before anyone relies on it
//!
//! Run one of the `manual_` tests and watch what it prints, second by second:
//! `cargo test -p zutalk-core --test core_it audio::manual_both -- --ignored --nocapture`
//! (`ZUTALK_AUDIO_SECONDS=7200` for a long run, `ZUTALK_AUDIO_DEVICE=<id>` for a named
//! microphone; `manual_devices` lists the ids). Play a 1 kHz tone while recording system
//! audio: the printed pitch must stay at 1000 Hz, or the tap runs at the wrong speed.
//! On each of macOS, Windows and Linux:
//!
//! 1. **Device switch.** Start on the built-in microphone and speakers. Plug in a USB
//!    headset, unplug it, change the default input and the default output in the system
//!    settings. Each change: one `Restarted`, under a second of silence, sound again.
//! 2. **Another app takes the microphone.** Start a call in a meeting app while recording,
//!    then end it. The old app lost 45 minutes this way: here the level must come back.
//! 3. **AirPods going hands-free.** Record system audio through AirPods playing music, then
//!    open the microphone in any app, so that they switch from music to call quality.
//!    Expect `Restarted("audio.system.output")` or `("audio.system.lost")` from cpal, and
//!    the pitch of a test tone unchanged. If nothing is reported, `Restarted("audio.silent")`
//!    must follow within ten seconds while zeros arrive.
//! 4. **Ten minutes of silence.** Nothing playing, microphone in a quiet room: the block
//!    count keeps up with the clock, system audio reports nothing or, where the
//!    loopback delivers exact zeros, `Restarted("audio.silent")` at 10, 30, 70… s; then play
//!    something and see it arrive.
//! 5. **Sleep and wake.** Close the lid for a minute, then for ten. The gap policy decides:
//!    either silence for the time asleep, or `Ended`. Never a timeline that skips.
//! 6. **Permission denied.** Refuse the microphone, then system audio recording, in the
//!    system's privacy settings; also leave the first dialog unanswered for a minute.
//!    Expect `Fatal("audio.mic.denied")`, or `Restarted("audio.silent")` where the system
//!    hands out silence instead (macOS does, for the microphone and for a tap).
//! 7. **Two hours.** `manual_both` for 7200 s with a meeting running. The block count must
//!    equal the seconds times ten, and every `Restarted` must have a cause you can name.
//! 8. **Another microphone, chosen while recording.** `ZUTALK_AUDIO_SWITCH=<id>` (empty for
//!    the default one) chooses that microphone half way through `manual_microphone` or
//!    `manual_both`. Speak across the switch: no `Restarted`, the timeline keeps its count,
//!    the peak never falls to zero for a whole second, and the level is the new device's
//!    from the second after. Try built-in to USB, to a Bluetooth headset and back, an id
//!    that is not plugged in (the default one must be heard), and `manual_both` with a tone
//!    playing, whose pitch must not move.

use std::f32::consts::TAU;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use zutalk_core::capture::audio::{
    Capture, Chosen, Downmix, Feed, Keep, MicAccess, Notice, Open, PUMP_MAIL_MSGS, Pump, Resampler,
    Ring, STALL_MS, Source, Turner, ZERO_RUN_MS, check_mic_access, devices, mix, offer, pick_mic,
    zero_run,
};
use zutalk_core::capture::clock::{BLOCK, Block, Gap, GapPolicy, wall_clock_policy};
use zutalk_core::capture::codec::{FORMATS, Format};
use zutalk_core::rt::queue::ThreadTx;
use zutalk_core::rt::stats::{Counter, Stats};
use zutalk_core::rt::supervise::End;
use zutalk_log::{Level, Seen};

const MEETING: &Format = &FORMATS[0];

/// Round numbers: a tenth of a second of lag is jitter, more is a hole to fill, and a
/// minute means the computer was asleep.
fn policy(behind_ms: u64) -> Gap {
    match behind_ms {
        0..100 => Gap::Keep,
        100..60_000 => Gap::Pad(behind_ms as u32),
        _ => Gap::End,
    }
}

/// A source the test plays by hand: a 1 kHz tone (or a constant) at any format.
struct Tone {
    ring: Ring,
    rate: u32,
    channels: u16,
    played: u64,
    constant: Option<f32>,
}

fn detached_lost() -> Counter {
    Stats::new().counter("capture.ring.lost_samples")
}

impl Tone {
    fn open(rate: u32, channels: u16) -> (Tone, Feed) {
        let (ring, feed) = Feed::new(rate, channels, detached_lost()).unwrap();
        (Tone { ring, rate, channels, played: 0, constant: None }, feed)
    }

    /// Delivers the next `ms` of sound in one burst.
    fn play(&mut self, ms: u64) {
        let frames = self.rate as u64 * ms / 1000;
        let mut samples = Vec::new();
        for n in self.played..self.played + frames {
            let tone = 0.5 * (TAU * 1000.0 * n as f32 / self.rate as f32).sin();
            samples.extend((0..self.channels).map(|_| self.constant.unwrap_or(tone)));
        }
        self.played += frames;
        offer(&mut self.ring, samples.into_iter());
    }
}

/// The pump under a scripted clock that advances 20 ms a step, like the real thread. `at`
/// holds the time each block in `out` was delivered.
struct Script {
    pump: Pump,
    now: u64,
    out: Vec<Block>,
    at: Vec<u64>,
    rebuild: Vec<(usize, &'static str)>,
}

impl Script {
    fn new(inputs: usize) -> Self {
        Script::with(inputs, policy)
    }

    fn with(inputs: usize, policy: GapPolicy) -> Self {
        let pump = Pump::new(inputs, policy);
        Script { pump, now: 50_000, out: vec![], at: vec![], rebuild: vec![] }
    }

    /// Lets `ms` pass. `each` runs before every step: that is where sources deliver.
    fn run(&mut self, ms: u64, mut each: impl FnMut(u64)) {
        for step in 0..ms / 20 {
            self.now += 20;
            each(step);
            assert!(self.pump.step(self.now, &mut self.out, &mut self.rebuild));
            self.at.resize(self.out.len(), self.now);
        }
    }
}

/// One timeline: every block 100 ms after the one before, from zero, all of them whole.
fn unbroken(blocks: &[Block]) {
    for (n, block) in blocks.iter().enumerate() {
        assert_eq!(block.t_ms, n as u32 * 100, "block {n} is out of place");
        assert_eq!(block.pcm.len(), BLOCK);
    }
}

fn silent(block: &Block) -> bool {
    block.pcm.iter().all(|&s| s == 0)
}

/// The pitch of a block that holds a pure tone, from its zero crossings.
fn pitch(pcm: &[i16]) -> u32 {
    let crossings = pcm.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
    (crossings as f32 * 16_000.0 / pcm.len() as f32 / 2.0).round() as u32
}

fn tuned(block: &Block) -> bool {
    (990..=1010).contains(&pitch(&block.pcm))
}

// ---- The pump ----

#[test]
fn bursts_become_one_unbroken_timeline() {
    let mut script = Script::new(1);
    let (mut mic, feed) = Tone::open(48_000, 2);
    script.pump.attach(0, feed, script.now);
    // A headset that delivers 60 ms at a time, and a little late now and then.
    script.run(3_000, |step| {
        if step % 3 == 0 {
            mic.play(60);
        }
    });
    unbroken(&script.out);
    assert!((28..=30).contains(&script.out.len()), "{} blocks in 3 s", script.out.len());
    // Nothing was padded in: every block after the resampler's first is the tone.
    assert!(script.out[1..].iter().all(tuned));
    assert!(script.rebuild.is_empty());
}

#[test]
fn a_stalled_source_is_padded_then_rebuilt_once_and_comes_back() {
    let mut script = Script::new(1);
    let (mut mic, feed) = Tone::open(48_000, 1);
    script.pump.attach(0, feed, script.now);
    script.run(1_000, |_| mic.play(20));
    let before = script.out.len();
    // The stream is still open but nothing arrives any more.
    script.run(STALL_MS - 20, |_| {});
    assert!(script.rebuild.is_empty(), "rebuilt too early");
    script.run(2_000, |_| {});
    assert_eq!(script.rebuild, [(0, "audio.stalled")]);
    // The recording went on all the while, in silence.
    unbroken(&script.out);
    assert!(script.out.len() >= before + 68);
    assert!(script.out[before + 2..].iter().all(silent));
    // It is opened again and the sound is back, at its place on the clock.
    let (mut mic, feed) = Tone::open(48_000, 1);
    script.pump.attach(0, feed, script.now);
    script.run(1_000, |_| mic.play(20));
    unbroken(&script.out);
    assert!(script.out[script.out.len() - 5..].iter().all(tuned));
    assert!((88..=90).contains(&script.out.len()), "{} blocks in 9 s", script.out.len());
}

#[test]
fn a_loopback_that_goes_quiet_when_nothing_plays_is_not_a_stall() {
    // Windows loopback sends nothing during silence. The old app played a silent stream
    // to keep it awake; here the clock fills the time and nothing is rebuilt.
    let mut script = Script::new(1);
    let (mut system, mut feed) = Tone::open(48_000, 2);
    feed.steady = false;
    script.pump.attach(0, feed, script.now);
    script.run(1_000, |_| system.play(20));
    script.run(20_000, |_| {});
    script.run(1_000, |_| system.play(20));
    assert!(script.rebuild.is_empty());
    unbroken(&script.out);
    assert!((218..=220).contains(&script.out.len()));
    assert!(script.out[12..205].iter().all(silent));
    assert!(script.out[script.out.len() - 5..].iter().all(tuned));
}

#[test]
fn a_source_that_changes_rate_is_rebuilt_and_the_hole_is_silence() {
    let mut script = Script::new(1);
    let (mut mic, feed) = Tone::open(48_000, 1);
    script.pump.attach(0, feed, script.now);
    script.run(1_000, |_| mic.play(20));
    // Another app took the microphone and the device changed rate: the part ended, its
    // stream was dropped, and 400 ms later it is open again at 44.1 kHz.
    drop(mic);
    script.run(400, |_| {});
    let (mut mic, feed) = Tone::open(44_100, 1);
    script.pump.attach(0, feed, script.now);
    script.run(1_000, |_| mic.play(20));
    assert!(script.rebuild.is_empty(), "a closed device is not a verdict of the pump");
    unbroken(&script.out);
    assert!((23..=24).contains(&script.out.len()));
    assert!(script.out[11..13].iter().all(silent), "the hole must be silence");
    // Had the old resampler been kept, the tone would be 1088 Hz.
    assert!(script.out[script.out.len() - 5..].iter().all(tuned));
}

#[test]
fn paused_nothing_is_delivered_and_the_clock_stands_still() {
    let mut script = Script::new(1);
    let (mut mic, feed) = Tone::open(48_000, 1);
    script.pump.attach(0, feed, script.now);
    script.run(1_000, |_| mic.play(20));
    script.pump.pause(true, script.now);
    let before = script.out.len();
    script.run(3_000, |_| mic.play(20));
    assert_eq!(script.out.len(), before, "blocks were delivered while paused");
    script.pump.pause(false, script.now);
    script.run(1_000, |_| mic.play(20));
    // Two seconds were recorded; the three in between left no hole and no silence.
    unbroken(&script.out);
    assert!((19..=20).contains(&script.out.len()));
    assert!(script.out[1..].iter().all(tuned));
    assert!(script.rebuild.is_empty());
}

#[test]
fn two_sources_are_mixed_and_one_that_stalls_becomes_silence_in_the_mix() {
    let mut script = Script::new(2);
    let (mut mic, feed) = Tone::open(16_000, 1);
    script.pump.attach(0, feed, script.now);
    let (mut system, mut feed) = Tone::open(16_000, 2);
    feed.steady = false;
    script.pump.attach(1, feed, script.now);
    (mic.constant, system.constant) = (Some(0.25), Some(0.125));
    script.run(1_000, |_| (mic.play(20), system.play(20)).0);
    // The far side goes quiet; the microphone carries on.
    script.run(2_000, |_| mic.play(20));
    unbroken(&script.out);
    assert!((29..=30).contains(&script.out.len()), "the mix fell behind the clock");
    let level = |n: usize| script.out[n].pcm[BLOCK / 2];
    assert_eq!(level(5), 8_192 + 4_096);
    assert_eq!(level(25), 8_192);
    assert!(script.rebuild.is_empty());
}

#[test]
fn a_wide_tier_keeps_each_source_at_48_khz_in_step_with_the_live_blocks() {
    let mut script = Script::new(2);
    script.pump = Pump::at(2, policy, Some(48_000));
    let (mut mic, feed) = Tone::open(48_000, 1);
    script.pump.attach(0, feed, script.now);
    let (mut system, feed) = Tone::open(44_100, 2);
    script.pump.attach(1, feed, script.now);
    (mic.constant, system.constant) = (Some(0.0), Some(0.125));
    script.run(1_000, |_| (mic.play(20), system.play(20)).0);
    mic.constant = Some(0.25);
    script.run(2_000, |_| (mic.play(20), system.play(20)).0);
    unbroken(&script.out);
    for block in &script.out {
        let wide = block.wide.as_ref().expect("every block carries its wide samples");
        assert_eq!((wide.rate_hz, wide.sources, wide.samples.len()), (48_000, 2, 9_600));
    }
    let settled = &script.out[script.out.len() - 3];
    let wide = &settled.wide.as_ref().unwrap().samples;
    let frame = [wide[4_800], wide[4_801]];
    assert!((frame[0] - 0.25).abs() < 0.01 && (frame[1] - 0.125).abs() < 0.01, "{frame:?}");
    let live = f32::from(settled.pcm[BLOCK / 2]) / 32_768.0;
    assert!((live - 0.375).abs() < 0.01, "the live block mixes both: {live}");
    let wide_onset = script
        .out
        .iter()
        .flat_map(|block| block.wide.as_ref().unwrap().samples.chunks_exact(2).map(|f| f[0]))
        .position(|s| s > 0.125)
        .unwrap();
    let live_onset =
        script.out.iter().flat_map(|block| block.pcm.iter()).position(|&s| s > 8_192).unwrap();
    let late = Resampler::between(48_000, 16_000, 4_800).unwrap().delay();
    assert_eq!(late, 800, "the live path is 50 ms behind the kept one, as the plan says");
    let millisecond = 16;
    assert!(
        (wide_onset / 3 + late).abs_diff(live_onset) <= 2 * millisecond,
        "the microphone starts at {wide_onset} of 48 kHz and {live_onset} of 16 kHz"
    );
}

#[test]
fn with_the_app_policy_a_quiet_source_holds_the_mix_back_under_half_a_second() {
    // The microphone speaks; the computer plays nothing, and its loopback sends nothing. Lag
    // up to 300 ms is jitter and is not padded, so the mix waits for the quiet source until
    // its clock pads it. This is what that costs, for the owner to see.
    let mut script = Script::with(2, wall_clock_policy);
    let (mut mic, feed) = Tone::open(16_000, 1);
    script.pump.attach(0, feed, script.now);
    let (_system, mut feed) = Tone::open(16_000, 2);
    feed.steady = false;
    script.pump.attach(1, feed, script.now);
    let origin = script.now; // the first 20 ms of sound end at the first step
    script.run(10_000, |_| mic.play(20));
    unbroken(&script.out);
    assert!(script.out.len() >= 95, "{} blocks in 10 s", script.out.len());
    let late = |(block, at): (&Block, &u64)| at - (origin + block.t_ms as u64 + 100);
    let latest = script.out.iter().zip(&script.at).map(late).max().unwrap_or(0);
    assert!(latest <= 450, "a block came {latest} ms after it ended");
    assert!(script.out[1..].iter().all(tuned));
    assert!(script.rebuild.is_empty());
}

#[test]
fn every_source_starts_with_the_first_sound_whichever_made_it() {
    // The pump was held up before its first step: the microphone's 700 ms come at once, and
    // the other source has nothing yet. The other is silence from the same moment, so the mix
    // is not held back, and nothing is lost at the end.
    let mut script = Script::new(2);
    let (mut mic, feed) = Tone::open(16_000, 1);
    script.pump.attach(0, feed, script.now);
    mic.play(700);
    script.run(20, |_| {});
    unbroken(&script.out);
    assert_eq!(script.out.len(), 7);
    assert!(script.out[1..].iter().all(tuned));
}

#[test]
fn the_gap_policy_can_end_the_recording() {
    let mut script = Script::new(1);
    let (mut mic, feed) = Tone::open(16_000, 1);
    script.pump.attach(0, feed, script.now);
    script.run(1_000, |_| mic.play(20));
    // The lid was closed for two minutes.
    let (mut out, mut rebuild) = (Vec::new(), Vec::new());
    assert!(!script.pump.step(script.now + 120_000, &mut out, &mut rebuild));
    assert!(out.is_empty());
}

#[test]
fn nothing_is_timed_before_the_first_sound() {
    let mut script = Script::new(1);
    // The permission dialog was up for half a minute: no source is open yet.
    script.run(30_000, |_| {});
    assert!(script.out.is_empty() && script.rebuild.is_empty());
    let (mut mic, feed) = Tone::open(16_000, 1);
    script.pump.attach(0, feed, script.now);
    script.run(1_000, |_| mic.play(20));
    unbroken(&script.out);
    assert!(!silent(&script.out[0]));
}

#[test]
fn a_callback_that_does_not_fit_is_dropped_whole() {
    let mut script = Script::new(1);
    let (mut ring, feed) = Feed::new(16_000, 2, detached_lost()).unwrap();
    script.pump.attach(0, feed, script.now);
    // The pump was held up for two seconds: the ring is full but for one frame.
    offer(&mut ring, vec![0.25f32; 63_998].into_iter());
    offer(&mut ring, vec![0.9f32; 4].into_iter());
    script.run(100, |_| {});
    offer(&mut ring, vec![0.25f32; 3_200].into_iter());
    script.run(100, |_| {});
    // Half a frame would have swapped left and right from here on; a whole one is a click.
    let heard: Vec<i16> = script.out.iter().flat_map(|b| b.pcm.clone()).collect();
    assert!(heard.len() >= 32_000);
    assert!(heard.iter().all(|&s| s == 8_192), "a refused callback got in");
}

// ---- The zero-run watchdog ----

#[test]
fn the_zero_run_rule() {
    // Ten seconds of exact zeros arriving: rebuild.
    assert!(!zero_run(ZERO_RUN_MS - 1, 0));
    assert!(zero_run(ZERO_RUN_MS, 0));
    // Each rebuild that did not help doubles the wait, up to 320 s.
    assert!(!zero_run(19_999, 1));
    assert!(zero_run(20_000, 1));
    assert!(!zero_run(319_999, 5));
    assert!(zero_run(320_000, 5));
    assert!(zero_run(320_000, 40));
}

#[test]
fn a_source_that_hears_only_zeros_is_rebuilt_ever_more_patiently() {
    let mut script = Script::new(1);
    let open = |script: &mut Script| {
        let (mut tap, mut feed) = Tone::open(48_000, 1);
        feed.steady = false;
        script.pump.attach(0, feed, script.now);
        tap.constant = Some(0.0);
        tap
    };
    // Zeros arrive, steadily: the stream is alive and deaf.
    let mut tap = open(&mut script);
    script.run(ZERO_RUN_MS - 20, |_| tap.play(20));
    assert!(script.rebuild.is_empty());
    script.run(40, |_| tap.play(20));
    assert_eq!(script.rebuild, [(0, "audio.silent")]);
    // Rebuilt, still deaf: the next rebuild is twenty seconds away, not ten.
    let mut tap = open(&mut script);
    script.run(19_000, |_| tap.play(20));
    assert_eq!(script.rebuild.len(), 1);
    script.run(1_100, |_| tap.play(20));
    assert_eq!(script.rebuild.len(), 2);
    // Sound came back: the patience starts over.
    let mut tap = open(&mut script);
    tap.constant = Some(0.3);
    script.run(1_000, |_| tap.play(20));
    tap.constant = Some(0.0);
    script.run(ZERO_RUN_MS + 40, |_| tap.play(20));
    assert_eq!(script.rebuild.len(), 3);
    // A loopback that sends nothing at all while nothing plays is not deaf, only quiet.
    let _tap = open(&mut script);
    script.run(60_000, |_| {});
    assert_eq!(script.rebuild.len(), 3);
    unbroken(&script.out);
}

// ---- The resampler and the mixer ----

#[test]
fn resampling_keeps_the_length_and_the_pitch() {
    for rate in [8_000u32, 11_025, 22_050, 32_000, 44_100, 48_000, 96_000] {
        let mut resampler = Resampler::new(rate).unwrap();
        let tone: Vec<f32> =
            (0..rate * 3).map(|n| 0.5 * (TAU * 1000.0 * n as f32 / rate as f32).sin()).collect();
        // Fed in uneven pieces, as devices do.
        let (mut out, mut at) = (Vec::new(), 0);
        for size in [1, 7, 479, 480, 1_023, 4_096, 333].into_iter().cycle() {
            let end = (at + size).min(tone.len());
            resampler.push(&tone[at..end], &mut out);
            at = end;
            if at == tone.len() {
                break;
            }
        }
        // Three seconds in, three seconds out, less what still waits for a full chunk.
        let missing = 48_000 - out.len() as i64;
        assert!((0..=2_048).contains(&missing), "{rate} Hz: {missing} samples short");
        assert!((995..=1005).contains(&pitch(&out[8_000..40_000])), "{rate} Hz: wrong pitch");
        // Half a minute more, and it is still short by less than a chunk: the error is
        // what waits in the resampler, and it does not grow.
        (0..10).for_each(|_| resampler.push(&tone, &mut out));
        let missing = 48_000 * 11 - out.len() as i64;
        assert!((0..=2_048).contains(&missing), "{rate} Hz drifts: {missing} samples short");
    }
}

#[test]
fn sixteen_kilohertz_passes_untouched_and_absurd_rates_are_refused() {
    let mut out = Vec::new();
    Resampler::new(16_000).unwrap().push(&[0.0, 0.5, -0.5, 1.0, -1.0, 7.0], &mut out);
    assert_eq!(out, [0, 16_384, -16_384, 32_767, -32_768, 32_767]);
    assert!(Resampler::new(0).is_none());
    assert!(Resampler::new(1_000_000).is_none());
    assert_eq!(Feed::new(0, 2, detached_lost()).err(), Some(End::Retry("audio.format")));
    assert_eq!(Feed::new(48_000, 0, detached_lost()).err(), Some(End::Retry("audio.format")));
}

#[test]
fn mixing_adds_and_bends_instead_of_clipping() {
    // One source alone is not touched, even at full scale.
    assert_eq!(mix(&[&[32_767, -32_768, 5]]), [32_767, -32_768, 5]);
    // Under the knee the sum is exact.
    assert_eq!(mix(&[&[1_000, -1_000, 12_000], &[2_000, -3_000, 12_000]]), [3_000, -4_000, 24_000]);
    // Above it the sum bends: louder stays louder, and nothing wraps around.
    let loud = mix(&[&[13_000, 20_000, 32_767, -32_768], &[13_000, 20_000, 32_767, -32_768]]);
    assert!(24_000 < loud[0] && loud[0] < loud[1] && loud[1] < loud[2]);
    assert!((-32_767..-32_000).contains(&loud[3]));
    // The shorter part decides the length.
    assert_eq!(mix(&[&[1, 2, 3], &[1]]), [2]);
}

// ---- Files ----

/// A 16-bit WAV file whose sample `n` of channel `c` is `sample(n, c)`.
fn wav(
    dir: &Path,
    rate: u32,
    channels: u16,
    frames: u32,
    sample: impl Fn(u32, u16) -> i16,
) -> PathBuf {
    let data: Vec<u8> = (0..frames)
        .flat_map(|n| (0..channels).map(move |c| (n, c)))
        .flat_map(|(n, c)| sample(n, c).to_le_bytes())
        .collect();
    let mut file = b"RIFF".to_vec();
    file.extend((36 + data.len() as u32).to_le_bytes());
    file.extend(b"WAVEfmt ");
    file.extend(16u32.to_le_bytes());
    file.extend(1u16.to_le_bytes());
    file.extend(channels.to_le_bytes());
    file.extend(rate.to_le_bytes());
    file.extend((rate * channels as u32 * 2).to_le_bytes());
    file.extend((channels * 2).to_le_bytes());
    file.extend(16u16.to_le_bytes());
    file.extend(b"data");
    file.extend((data.len() as u32).to_le_bytes());
    file.extend(data);
    let path = dir.join(format!("{rate}-{channels}.wav"));
    std::fs::write(&path, file).unwrap();
    path
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio").join(name)
}

/// Imports a file to its end. Returns the blocks and how it ended.
fn import(path: PathBuf) -> Result<(Vec<Block>, Notice), End> {
    let ((blocks, heard), (notices, told)) = (mpsc::sync_channel(ROOM), mpsc::sync_channel(ROOM));
    let capture = Capture::start(
        Source::File(path),
        MEETING,
        policy,
        &Stats::new(),
        move |block| blocks.try_send(block).expect("no room for an imported block"),
        move |notice| notices.try_send(notice).expect("no room for an import notice"),
    )?;
    let last = told.recv_timeout(Duration::from_secs(20)).expect("the import never ended");
    capture.stop();
    Ok((heard.try_iter().collect(), last))
}

#[test]
fn a_file_becomes_the_same_blocks_as_a_recording() {
    let dir = tempfile::tempdir().unwrap();
    // 1.25 s at 16 kHz: the samples come through exactly, and the last block is filled up.
    let path = wav(dir.path(), 16_000, 1, 20_000, |n, _| (n % 1_000) as i16);
    let (blocks, last) = import(path).unwrap();
    assert_eq!(last, Notice::Ended);
    unbroken(&blocks);
    assert_eq!(blocks.len(), 13);
    let heard: Vec<i16> = blocks.iter().flat_map(|b| b.pcm.clone()).collect();
    assert!(heard[..20_000].iter().enumerate().all(|(n, &s)| s == (n % 1_000) as i16));
    assert!(heard[20_000..].iter().all(|&s| s == 0));
    // Ten seconds at 44.1 kHz: resampled, the right length, the right pitch.
    let tone = |n: u32, _| (12_000.0 * (TAU * 1000.0 * n as f32 / 44_100.0).sin()) as i16;
    let (blocks, _) = import(wav(dir.path(), 44_100, 1, 441_000, tone)).unwrap();
    unbroken(&blocks);
    assert_eq!(blocks.len(), 100);
    assert!(blocks[1..99].iter().all(tuned));
}

#[test]
fn stereo_is_not_read_as_mono() {
    let dir = tempfile::tempdir().unwrap();
    // Left and right cancel out. Read as mono this would be two seconds of a square wave.
    let path = wav(dir.path(), 16_000, 2, 16_000, |_, c| if c == 0 { 9_000 } else { -9_000 });
    let (blocks, _) = import(path).unwrap();
    assert_eq!(blocks.len(), 10);
    assert!(blocks.iter().all(silent));
    // Stereo AAC, a tone on the left only, one second: the case the old app got wrong.
    let (blocks, last) = import(fixture("stereo-aac-lc.m4a")).unwrap();
    assert_eq!(last, Notice::Ended);
    unbroken(&blocks);
    assert!((10..=12).contains(&blocks.len()), "{} blocks from one second", blocks.len());
    assert!((435..=445).contains(&pitch(&blocks[5].pcm)), "the tone is at the wrong speed");
}

#[test]
fn what_cannot_be_decoded_is_refused_with_its_reason() {
    let dir = tempfile::tempdir().unwrap();
    let refused = |path: PathBuf| import(path).err();
    assert_eq!(refused(dir.path().join("missing.wav")), Some(End::Fatal("audio.file.open")));
    let notes = dir.path().join("notes.m4a");
    std::fs::write(&notes, "this is not audio at all, only a file with a hopeful name").unwrap();
    assert_eq!(refused(notes), Some(End::Fatal("audio.file.format")));
    // HE-AAC that says so up front: the decoder cannot do it, and the import says why.
    let declared = fixture("stereo-he-aac-declared.m4a");
    assert_eq!(refused(declared), Some(End::Fatal("audio.file.codec")));
}

#[test]
fn he_aac_behind_a_plain_configuration_keeps_its_speed() {
    // What Apple's encoder writes: a plain AAC configuration at half the rate, with the upper
    // band in an extension the decoder skips. The old app took the rate from the container
    // and got the speed wrong. Taken from the decoded buffer, the lower band (all that 16 kHz
    // needs here) comes out at the right pitch and length.
    let (blocks, last) = import(fixture("stereo-he-aac.m4a")).unwrap();
    assert_eq!(last, Notice::Ended);
    unbroken(&blocks);
    assert!((10..=13).contains(&blocks.len()), "{} blocks from one second", blocks.len());
    assert!((435..=445).contains(&pitch(&blocks[5].pcm)), "the tone is at the wrong speed");
}

// ---- The capture: threads and notices, on a clock the test moves and a pump it turns ----
//
// Time is the capture's clock port, moved by the test; a device is a ring the test fills; and
// the test turns the pump itself, so the clock and the pump take turns and never race. What a
// test checks does not depend on how threads are scheduled: real time only bounds how long a
// test waits for a source's thread to answer, and while it waits the clock stands still.

/// How long a thread may take to answer before the test says it never did.
const WAIT: Duration = Duration::from_secs(5);
const START: u64 = 50_000;
/// Room in the test's channels for anything a test here delivers: a sink never blocks.
const ROOM: usize = 4_096;

/// A device as the test holds it: the ring it fills, and how it says it broke.
struct Played {
    ring: Ring,
    ender: ThreadTx<End>,
}

/// A microphone at 16 kHz the test plays: each time it is opened, it is handed over.
fn device(opened: &mpsc::SyncSender<Played>) -> Open {
    let opened = opened.clone();
    Box::new(move |ender, lost| {
        let (ring, feed) = Feed::new(16_000, 1, lost.clone())?;
        opened.try_send(Played { ring, ender: ender.clone() }).expect("no room for a device");
        Ok((feed, Box::new(|| None) as Keep))
    })
}

/// Everything a stopped test run leaves to check: blocks, notices, stats and events.
struct Stopped {
    heard: Vec<(Block, u64)>,
    notices: Vec<Notice>,
    stats: Stats,
    seen: Seen,
}

fn stat_count(stats: &Stats, name: &str) -> u64 {
    stats.tally().counts.into_iter().find(|r| r.name == name).map_or(0, |r| r.n)
}

/// A capture under test with its pump in the test's hand, and what it delivered: each block
/// with the time it came at.
struct Run {
    capture: Capture,
    turner: Turner,
    clock: Arc<AtomicU64>,
    blocks: mpsc::Receiver<(Block, u64)>,
    heard: Vec<(Block, u64)>,
    notices: mpsc::Receiver<Notice>,
    stats: Stats,
    seen: Seen,
    devices: usize, // handed over to the test so far
}

impl Run {
    fn start(opens: Vec<Open>) -> Run {
        let seen = zutalk_log::capture(Level::Info);
        let stats = Stats::new();
        let ((blocks, heard), (notices, told)) =
            (mpsc::sync_channel(ROOM), mpsc::sync_channel(ROOM));
        let clock = Arc::new(AtomicU64::new(START));
        let (theirs, stamp) = (clock.clone(), clock.clone());
        let (capture, turner) = Capture::by_hand(
            opens,
            policy,
            &stats,
            move || theirs.load(SeqCst),
            move |block| blocks.try_send((block, stamp.load(SeqCst))).expect("no room for a block"),
            move |notice| notices.try_send(notice).expect("no room for a notice"),
        );
        Run {
            capture,
            turner,
            clock,
            blocks: heard,
            heard: Vec::new(),
            notices: told,
            stats,
            seen,
            devices: 0,
        }
    }

    /// One turn of the pump, waiting up to `wait` for news; what it delivered is kept.
    fn turn(&mut self, wait: Duration) -> bool {
        let going = self.turner.turn(wait);
        self.heard.extend(self.blocks.try_iter());
        going
    }

    /// Lets `ms` pass, 20 ms a step: the device (if one is given) plays `level`, the clock
    /// moves, the pump turns.
    fn play(&mut self, mut device: Option<&mut Played>, ms: u64, level: f32) {
        for _ in 0..ms / 20 {
            if let Some(device) = device.as_deref_mut() {
                offer(&mut device.ring, vec![level; 320].into_iter());
            }
            self.clock.fetch_add(20, SeqCst);
            assert!(self.turn(Duration::ZERO), "the capture ended");
        }
    }

    /// Turns the pump, the clock standing still, until `done` has something.
    fn wait<T>(&mut self, what: &str, mut done: impl FnMut(&mut Run) -> Option<T>) -> T {
        let waited = Instant::now();
        loop {
            if let Some(found) = done(self) {
                return found;
            }
            assert!(waited.elapsed() < WAIT, "{what}");
            self.turn(Duration::from_millis(1));
        }
    }

    fn notice(&mut self) -> Notice {
        self.wait("no notice came", |run| run.notices.try_recv().ok())
    }

    /// The device once it is opened again, and its feed is in the pump's hands.
    fn opened(&mut self, rx: &mpsc::Receiver<Played>) -> Played {
        let played = self.wait("the device was never opened", |_| rx.try_recv().ok());
        self.devices += 1;
        self.attached(self.devices);
        played
    }

    /// Waits until `n` devices have reached the pump in all.
    fn attached(&mut self, n: usize) {
        self.wait("the device never reached the pump", |run| {
            (run.turner.attached() >= n).then_some(())
        });
    }

    /// Stops it: the capture goes, and the next turn is the last. Returns every block it
    /// delivered, the notices not waited for, and its stats and captured log events.
    fn stop(self) -> Stopped {
        let Run { capture, mut turner, blocks, mut heard, notices, stats, seen, .. } = self;
        drop(capture);
        assert!(!turner.turn(Duration::ZERO), "the stop was not taken");
        heard.extend(blocks.try_iter());
        // Stopped means stopped: nothing comes afterwards.
        assert!(!turner.turn(Duration::ZERO));
        assert!(blocks.try_recv().is_err(), "a block came after the stop");
        Stopped { heard, notices: notices.try_iter().collect(), stats, seen }
    }
}

fn blocks(heard: Vec<(Block, u64)>) -> Vec<Block> {
    heard.into_iter().map(|(block, _)| block).collect()
}

/// Gives a source's thread time to do what it must not, the clock standing still.
fn nothing_from<T>(rx: &mpsc::Receiver<T>) -> bool {
    rx.recv_timeout(Duration::from_millis(100)).is_err()
}

#[test]
fn a_source_that_dies_is_reported_padded_and_opened_again() {
    let (tx, rx) = mpsc::sync_channel(ROOM);
    let mut run = Run::start(vec![device(&tx)]);
    let mut mic = run.opened(&rx);
    run.play(Some(&mut mic), 400, 0.5);
    assert_eq!(run.heard.len(), 4);
    // Unplugged: it says so, and its ring goes with it.
    mic.ender.offer(End::Retry("test.unplugged")).expect("ender has room");
    drop(mic);
    assert_eq!(run.notice(), Notice::Restarted("test.unplugged"));
    // It is opened again a quarter of a second later, by the capture's clock.
    run.play(None, 240, 0.0);
    assert!(nothing_from(&rx), "opened again too soon");
    run.play(None, 20, 0.0);
    let mut mic = run.opened(&rx);
    run.play(Some(&mut mic), 1_140, 0.5);
    let done = run.stop();
    assert!(done.notices.is_empty(), "{:?}", done.notices);
    let blocks = blocks(done.heard);
    unbroken(&blocks);
    // 1.8 s, less the 60 ms the clock had not padded yet when the sound came back: under
    // 100 ms, the policy here keeps that as jitter.
    assert_eq!(blocks.len(), 17);
    assert!(!blocks[..4].iter().any(silent), "no sound before it died");
    assert!(blocks[4..6].iter().all(silent), "the hole was not padded");
    assert!(!blocks[6..].iter().any(silent), "the sound never came back");

    // Observability: opened twice, broke once with the injected code, padded silence, exact counts.
    let opens = done.seen.of("capture.source.open");
    assert_eq!(opens.len(), 2, "{opens:?}");
    assert!(opens.iter().all(|e| e.level == Level::Info && e.u64("source") == Some(0)));
    assert!(opens.iter().all(|e| e.u64("ms").is_some()));

    let broke = done.seen.of("capture.source.broke");
    assert_eq!(broke.len(), 1, "{broke:?}");
    assert_eq!(broke[0].level, Level::Warn);
    assert_eq!(broke[0].u64("source"), Some(0));
    assert_eq!(broke[0].text("why"), Some("test.unplugged"));
    assert_eq!(broke[0].u64("wait_ms"), Some(250));

    let pads = done.seen.of("capture.pad");
    assert!(!pads.is_empty(), "expected at least one capture.pad event");
    assert!(pads.iter().all(|e| e.level == Level::Warn && e.u64("ms").is_some_and(|ms| ms > 0)));
    let padded_sum: u64 = pads.iter().filter_map(|e| e.u64("ms")).sum();

    assert_eq!(stat_count(&done.stats, "capture.reopens"), 1);
    assert_eq!(stat_count(&done.stats, "capture.blocks"), 17);
    assert_eq!(stat_count(&done.stats, "capture.padded_ms"), padded_sum);
    assert_eq!(done.seen.refused(), 0);
}

#[test]
fn a_stall_the_pump_hears_ends_the_device_on_its_own_thread() {
    let (tx, rx) = mpsc::sync_channel(ROOM);
    let mut run = Run::start(vec![device(&tx)]);
    let mut mic = run.opened(&rx);
    run.play(Some(&mut mic), 1_000, 0.5);
    assert_eq!(run.heard.len(), 10);
    // The stream stays open, but nothing comes any more: the pump's verdict, five seconds
    // after the last sound, goes to the source's thread, which lets the device go and opens
    // it again a quarter of a second later.
    run.play(None, STALL_MS, 0.0);
    assert_eq!(run.notice(), Notice::Restarted("audio.stalled"));
    run.play(None, 240, 0.0);
    assert!(nothing_from(&rx), "opened again too soon");
    run.play(None, 20, 0.0);
    let mut mic = run.opened(&rx);
    run.play(Some(&mut mic), 1_000, 0.5);
    let done = run.stop();
    assert!(done.notices.is_empty(), "{:?}", done.notices);
    let blocks = blocks(done.heard);
    unbroken(&blocks);
    // 7.26 s, less the 60 ms of jitter, as above.
    assert_eq!(blocks.len(), 72);
    assert!(!blocks[..10].iter().any(silent), "no sound before it stalled");
    assert!(blocks[10..62].iter().all(silent), "the stall was not padded");
    assert!(!blocks[62..].iter().any(silent), "the sound never came back");

    // Observability: open -> broke("audio.stalled") -> open in order.
    let lifecycle: Vec<_> = done
        .seen
        .all()
        .into_iter()
        .filter(|e| matches!(e.code, "capture.source.open" | "capture.source.broke"))
        .collect();
    assert_eq!(lifecycle.len(), 3, "{lifecycle:?}");
    assert_eq!(lifecycle[0].code, "capture.source.open");
    assert_eq!(lifecycle[1].code, "capture.source.broke");
    assert_eq!(lifecycle[1].level, Level::Warn);
    assert_eq!(lifecycle[1].u64("source"), Some(0));
    assert_eq!(lifecycle[1].text("why"), Some("audio.stalled"));
    assert_eq!(lifecycle[2].code, "capture.source.open");
    assert_eq!(lifecycle[2].u64("source"), Some(0));
    assert_eq!(stat_count(&done.stats, "capture.reopens"), 1);
    assert_eq!(stat_count(&done.stats, "capture.blocks"), 72);
    assert_eq!(done.seen.refused(), 0);
}

#[test]
fn a_source_that_cannot_be_opened_is_fatal_and_the_other_one_carries_on() {
    let (tx, rx) = mpsc::sync_channel(ROOM);
    let denied: Open = Box::new(|_, _| Err(End::Fatal("test.denied")));
    let mut run = Run::start(vec![device(&tx), denied]);
    let mut mic = run.opened(&rx);
    assert_eq!(run.notice(), Notice::Fatal("test.denied"));
    // Both: the microphone is recorded, mixed with the silence of the source that is not there.
    run.play(Some(&mut mic), 700, 0.5);
    let done = run.stop();
    assert!(done.notices.is_empty(), "{:?}", done.notices);
    let blocks = blocks(done.heard);
    unbroken(&blocks);
    assert_eq!(blocks.len(), 7);
    assert!(!blocks.iter().any(silent));

    // Observability: source 1 ended fatally at error level; source 0 opened normally.
    let ended = done.seen.of("capture.source.ended");
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0].level, Level::Error);
    assert_eq!(ended[0].u64("source"), Some(1));
    assert_eq!(ended[0].text("why"), Some("test.denied"));

    let opens = done.seen.of("capture.source.open");
    assert_eq!(opens.len(), 1, "{opens:?}");
    assert_eq!(opens[0].u64("source"), Some(0));
    assert_eq!(done.seen.refused(), 0);
}

#[test]
fn a_device_that_is_no_longer_the_right_one_is_opened_again() {
    // What a default-device change looks like: no error from the stream, only the answer to
    // "would you still pick this one?" changes. It is asked once a second of the clock.
    let (looks, opens) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (theirs, counted) = (looks.clone(), opens.clone());
    let open: Open = Box::new(move |_, lost| {
        counted.fetch_add(1, SeqCst);
        let (_, feed) = Feed::new(16_000, 1, lost.clone())?;
        let looks = theirs.clone();
        Ok((feed, Box::new(move || (looks.fetch_add(1, SeqCst) == 1).then_some("test.moved"))))
    });
    let mut run = Run::start(vec![open]);
    run.attached(1);
    run.play(None, 980, 0.0);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(looks.load(SeqCst), 0, "asked before a second was up");
    run.play(None, 20, 0.0);
    run.wait("it was never asked", |_| (looks.load(SeqCst) == 1).then_some(()));
    run.play(None, 1_000, 0.0);
    assert_eq!(run.notice(), Notice::Restarted("test.moved"));
    run.play(None, 240, 0.0);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(opens.load(SeqCst), 1, "opened again too soon");
    run.play(None, 20, 0.0);
    run.attached(2);
    assert_eq!((opens.load(SeqCst), looks.load(SeqCst)), (2, 2));
    assert!(run.stop().notices.is_empty());
}

/// The microphones plugged in for the tests of choosing another one while it records, by id;
/// the first is the system's default one. The person's choice is no fault: the new device is
/// opened at once, by no clock, with no notice, and the one it replaces is heard until the
/// new one has reached the pump.
const PLUGGED: [&str; 3] = ["built-in", "usb", "desk"];

/// A microphone that opens whichever device is chosen, by the rule the real one picks with,
/// and what the test sees of it: each device opened, the ids they were opened as, how many
/// were closed. When gated, each open says it has read the choice and waits to be let through,
/// as a device that takes its time to open.
struct Mics {
    chosen: Chosen,
    opened: mpsc::Receiver<Played>,
    opened_as: Arc<Mutex<Vec<&'static str>>>,
    closed: Arc<AtomicUsize>,
    entered: mpsc::Receiver<()>,
    through: mpsc::SyncSender<()>,
}

struct Closing(Arc<AtomicUsize>);

impl Drop for Closing {
    fn drop(&mut self) {
        self.0.fetch_add(1, SeqCst);
    }
}

fn mics(gated: bool) -> (Mics, Open) {
    let chosen = Chosen::default();
    let (opened_tx, opened) = mpsc::sync_channel(ROOM);
    let (entered_tx, entered) = mpsc::sync_channel(ROOM);
    let (through, gate) = mpsc::sync_channel::<()>(ROOM);
    let (opened_as, closed) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicUsize::new(0)));
    let (theirs, names, closes) = (chosen.clone(), opened_as.clone(), closed.clone());
    let open: Open = Box::new(move |ender, lost| {
        let there = |id: &str| PLUGGED.iter().copied().find(|plugged| *plugged == id);
        let picked = pick_mic(theirs.device().as_deref(), there, || PLUGGED.first().copied());
        let picked = picked.ok_or(End::Retry("test.none"))?;
        if gated {
            entered_tx.try_send(()).expect("no room to say an open began");
            gate.recv_timeout(WAIT).expect("the open was never let through");
        }
        let (ring, feed) = Feed::new(16_000, 1, lost.clone())?;
        names.lock().expect("names").push(picked);
        opened_tx.try_send(Played { ring, ender: ender.clone() }).expect("no room for a device");
        let closing = Closing(closes.clone());
        Ok((
            feed,
            Box::new(move || {
                let _open = &closing;
                None
            }) as Keep,
        ))
    });
    (Mics { chosen, opened, opened_as, closed, entered, through }, open)
}

impl Mics {
    fn opened_as(&self) -> Vec<&'static str> {
        self.opened_as.lock().expect("names").clone()
    }

    /// A capture over this microphone alone, which `choose_mic` changes.
    fn start(gated: bool) -> (Mics, Run) {
        let (mics, open) = mics(gated);
        let mut run = Run::start(vec![open]);
        run.capture.mic_at(0, mics.chosen.clone());
        (mics, run)
    }
}

impl Run {
    /// Waits until `n` devices have been closed in all.
    fn closed(&mut self, mics: &Mics, n: usize) {
        self.wait("the old device was never let go", |_| {
            (mics.closed.load(SeqCst) >= n).then_some(())
        });
    }
}

/// What a switch must leave behind: no notice, no fault, nothing waited for.
fn chosen_not_broken(done: &Stopped, times: usize) {
    assert!(done.notices.is_empty(), "{:?}", done.notices);
    let chosen = done.seen.of("capture.source.chosen");
    assert_eq!(chosen.len(), times, "{chosen:?}");
    assert!(chosen.iter().all(|e| e.level == Level::Info && e.u64("source") == Some(0)));
    assert!(done.seen.of("capture.source.broke").is_empty());
    assert_eq!(done.seen.of("capture.source.open").len(), times + 1);
    assert_eq!(stat_count(&done.stats, "capture.reopens"), 0);
    assert_eq!(done.seen.refused(), 0);
}

#[test]
fn the_microphone_picked_is_the_named_one_while_it_is_there_else_the_default() {
    let there = |id: &str| PLUGGED.iter().copied().find(|plugged| *plugged == id);
    let default = || PLUGGED.first().copied();
    assert_eq!(pick_mic(Some("usb"), there, default), Some("usb"));
    assert_eq!(pick_mic(None, there, default), Some("built-in"));
    assert_eq!(pick_mic(Some("unplugged"), there, default), Some("built-in"));
    assert_eq!(pick_mic(Some("unplugged"), there, || None), None);
    assert_eq!(pick_mic(Some("usb"), there, || None), Some("usb"));
}

/// The clock stands still from the choice to the new device: whatever a backoff would wait
/// for never comes. Half scale before and a quarter after tell whose sound each block is.
#[test]
fn a_microphone_chosen_while_recording_is_opened_at_once_and_the_old_one_let_go() {
    let (mics, mut run) = Mics::start(false);
    let mut built_in = run.opened(&mics.opened);
    run.play(Some(&mut built_in), 400, 0.5);
    assert_eq!(run.heard.len(), 4);
    assert!(run.capture.choose_mic(Some("usb".into())));
    let mut usb = run.opened(&mics.opened);
    run.closed(&mics, 1);
    assert!(built_in.ring.is_abandoned(), "the pump still holds the old device's ring");
    assert_eq!(mics.opened_as(), ["built-in", "usb"]);
    run.play(Some(&mut usb), 600, 0.25);
    assert_eq!(mics.closed.load(SeqCst), 1, "the new device was let go");
    let done = run.stop();
    chosen_not_broken(&done, 1);
    assert!(done.seen.of("capture.pad").is_empty(), "the switch left a hole");
    assert_eq!(stat_count(&done.stats, "capture.padded_ms"), 0);
    let blocks = blocks(done.heard);
    unbroken(&blocks);
    assert_eq!(blocks.len(), 10);
    assert!(!blocks.iter().any(silent));
    assert!(blocks[..4].iter().all(|block| block.pcm[BLOCK - 1] == 16_384));
    assert!(blocks[4..].iter().all(|block| block.pcm[BLOCK - 1] == 8_192));
}

/// The choice is seen within a tick of real time, whatever the capture's clock says; then the
/// new device takes a second of that clock to open, and nothing is lost meanwhile.
#[test]
fn while_the_chosen_microphone_opens_the_old_one_is_still_heard() {
    let (mics, mut run) = Mics::start(true);
    mics.through.send(()).expect("gate");
    let mut built_in = run.opened(&mics.opened);
    mics.entered.recv_timeout(WAIT).expect("the first open began");
    run.play(Some(&mut built_in), 300, 0.5);
    assert!(run.capture.choose_mic(Some("usb".into())));
    mics.entered.recv_timeout(WAIT).expect("the chosen device was never opened");
    run.play(Some(&mut built_in), 1_000, 0.5);
    assert_eq!(run.heard.len(), 13);
    assert_eq!(mics.closed.load(SeqCst), 0, "the old device was let go before the new one came");
    mics.through.send(()).expect("gate");
    let mut usb = run.opened(&mics.opened);
    run.closed(&mics, 1);
    run.play(Some(&mut usb), 700, 0.25);
    let done = run.stop();
    chosen_not_broken(&done, 1);
    assert!(done.seen.of("capture.pad").is_empty(), "the switch left a hole");
    let blocks = blocks(done.heard);
    unbroken(&blocks);
    assert_eq!(blocks.len(), 20);
    assert!(!blocks.iter().any(silent));
    assert!(blocks[..13].iter().all(|block| block.pcm[BLOCK - 1] == 16_384));
    assert!(blocks[13..].iter().all(|block| block.pcm[BLOCK - 1] == 8_192));
}

#[test]
fn a_microphone_chosen_while_paused_is_the_one_heard_on_resume() {
    let (mics, mut run) = Mics::start(false);
    let mut built_in = run.opened(&mics.opened);
    run.play(Some(&mut built_in), 300, 0.5);
    run.capture.pause();
    run.play(Some(&mut built_in), 200, 0.5);
    assert!(run.capture.choose_mic(Some("usb".into())));
    let mut usb = run.opened(&mics.opened);
    run.closed(&mics, 1);
    run.play(Some(&mut usb), 400, 0.25);
    assert_eq!(run.heard.len(), 3, "blocks were delivered while paused");
    run.capture.resume();
    run.play(Some(&mut usb), 400, 0.25);
    let done = run.stop();
    chosen_not_broken(&done, 1);
    assert!(done.heard.iter().all(|(_, at)| !(START + 301..START + 900).contains(at)));
    let blocks = blocks(done.heard);
    unbroken(&blocks);
    assert_eq!(blocks.len(), 7);
    assert!(!blocks.iter().any(silent));
    assert!(blocks[..3].iter().all(|block| block.pcm[BLOCK - 1] == 16_384));
    assert!(blocks[3..].iter().all(|block| block.pcm[BLOCK - 1] == 8_192));
}

/// Chosen a second time, the device that is not there is the choice already made: nothing is
/// opened for it.
#[test]
fn a_chosen_microphone_that_is_not_there_falls_back_to_the_default_one() {
    let (mics, mut run) = Mics::start(false);
    let _built_in = run.opened(&mics.opened);
    assert!(run.capture.choose_mic(Some("usb".into())));
    let mut usb = run.opened(&mics.opened);
    run.closed(&mics, 1);
    run.play(Some(&mut usb), 300, 0.5);
    assert!(run.capture.choose_mic(Some("unplugged".into())));
    let mut fallback = run.opened(&mics.opened);
    run.closed(&mics, 2);
    assert_eq!(mics.opened_as(), ["built-in", "usb", "built-in"]);
    run.play(Some(&mut fallback), 300, 0.25);
    assert!(run.capture.choose_mic(Some("unplugged".into())));
    run.play(Some(&mut fallback), 400, 0.25);
    assert!(nothing_from(&mics.opened), "the same choice opened a device again");
    let done = run.stop();
    chosen_not_broken(&done, 2);
    let blocks = blocks(done.heard);
    unbroken(&blocks);
    assert_eq!(blocks.len(), 10);
    assert!(!blocks.iter().any(silent));
}

/// The second choice comes while the first is still being opened.
#[test]
fn two_choices_in_a_row_end_on_the_last_and_let_every_other_device_go() {
    let (mics, mut run) = Mics::start(true);
    mics.through.send(()).expect("gate");
    let mut built_in = run.opened(&mics.opened);
    mics.entered.recv_timeout(WAIT).expect("the first open began");
    run.play(Some(&mut built_in), 300, 0.5);
    assert!(run.capture.choose_mic(Some("usb".into())));
    mics.entered.recv_timeout(WAIT).expect("the first choice was never opened");
    assert!(run.capture.choose_mic(Some("desk".into())));
    run.play(Some(&mut built_in), 200, 0.5);
    mics.through.send(()).expect("gate");
    let _usb = run.opened(&mics.opened);
    mics.entered.recv_timeout(WAIT).expect("the second choice was never opened");
    mics.through.send(()).expect("gate");
    let mut desk = run.opened(&mics.opened);
    run.closed(&mics, 2);
    assert_eq!(mics.opened_as(), ["built-in", "usb", "desk"]);
    run.play(Some(&mut desk), 500, 0.25);
    assert_eq!(mics.closed.load(SeqCst), 2, "the last device chosen was let go");
    let done = run.stop();
    chosen_not_broken(&done, 2);
    let blocks = blocks(done.heard);
    unbroken(&blocks);
    assert_eq!(blocks.len(), 10);
    assert!(!blocks.iter().any(silent));
    assert!(blocks[5..].iter().all(|block| block.pcm[BLOCK - 1] == 8_192));
}

/// A quarter second was to be waited after the break. The person does not wait for it.
#[test]
fn a_choice_cuts_short_the_wait_after_a_device_broke_and_starts_the_waits_over() {
    let (mics, mut run) = Mics::start(false);
    let mut built_in = run.opened(&mics.opened);
    run.play(Some(&mut built_in), 300, 0.5);
    built_in.ender.offer(End::Retry("test.unplugged")).expect("ender has room");
    drop(built_in);
    assert_eq!(run.notice(), Notice::Restarted("test.unplugged"));
    run.play(None, 100, 0.0);
    assert!(nothing_from(&mics.opened), "opened again before the wait was over");
    assert!(run.capture.choose_mic(Some("usb".into())));
    let mut usb = run.opened(&mics.opened);
    assert_eq!(mics.opened_as(), ["built-in", "usb"]);
    run.play(Some(&mut usb), 600, 0.25);
    let done = run.stop();
    assert!(done.notices.is_empty(), "{:?}", done.notices);
    assert_eq!(stat_count(&done.stats, "capture.reopens"), 1);
    assert!(done.seen.of("capture.source.chosen").is_empty(), "no device was held to let go");
    let blocks = blocks(done.heard);
    unbroken(&blocks);
    assert_eq!(blocks.len(), 10);
    assert!(blocks[3..4].iter().all(silent), "the break was not padded");
    assert!(!blocks[4..].iter().any(silent), "the chosen device was not heard");
}

#[test]
fn a_capture_with_no_microphone_of_its_own_refuses_a_choice() {
    let (tx, rx) = mpsc::sync_channel(ROOM);
    let mut run = Run::start(vec![device(&tx)]);
    let mut computer = run.opened(&rx);
    assert!(!run.capture.choose_mic(Some("usb".into())));
    run.play(Some(&mut computer), 300, 0.5);
    assert!(nothing_from(&rx), "a source that is no microphone was opened again");
    let done = run.stop();
    assert!(done.seen.of("capture.source.chosen").is_empty());
    assert_eq!(done.heard.len(), 3);
}

#[test]
fn paused_the_clock_stands_still_and_resumed_it_goes_on() {
    let (tx, rx) = mpsc::sync_channel(ROOM);
    let mut run = Run::start(vec![device(&tx)]);
    let mut mic = run.opened(&rx);
    run.play(Some(&mut mic), 300, 0.5);
    assert_eq!(run.heard.len(), 3);
    run.capture.pause();
    run.play(None, 600, 0.0);
    assert_eq!(run.heard.len(), 3, "blocks were delivered while paused");
    run.capture.resume();
    run.play(Some(&mut mic), 400, 0.5);
    let done = run.stop();
    // Had the clock run on, the pause would be six blocks of silence in the middle.
    assert!(done.heard.iter().all(|(_, at)| !(START + 301..START + 900).contains(at)));
    let blocks = blocks(done.heard);
    unbroken(&blocks);
    assert_eq!(blocks.len(), 7);
    assert!(!blocks.iter().any(silent));

    // Observability: pause then resume recorded on the pump.
    let pauses = done.seen.of("capture.pause");
    assert_eq!(pauses.len(), 2, "{pauses:?}");
    assert_eq!(pauses[0].level, Level::Info);
    assert_eq!(pauses[0].bool("paused"), Some(true));
    assert_eq!(pauses[1].level, Level::Info);
    assert_eq!(pauses[1].bool("paused"), Some(false));
    assert_eq!(done.seen.refused(), 0);
}

#[test]
fn a_closed_lid_ends_the_capture_out_loud() {
    let (tx, rx) = mpsc::sync_channel(ROOM);
    let mut run = Run::start(vec![device(&tx)]);
    let mut mic = run.opened(&rx);
    run.play(Some(&mut mic), 300, 0.5);
    assert_eq!(run.heard.len(), 3);
    // Two minutes asleep: the clock jumps while nothing runs, then the pump turns once. The
    // gap policy ends it, and says so.
    run.clock.fetch_add(120_000, SeqCst);
    assert!(!run.turn(Duration::ZERO), "it slept through");
    assert_eq!(run.notice(), Notice::Ended);
    let done = run.stop();
    assert!(done.notices.is_empty(), "{:?}", done.notices);
    assert_eq!(done.heard.len(), 3, "the time asleep was delivered");

    // Observability: capture.end emitted at error level.
    let ended = done.seen.of("capture.end");
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0].level, Level::Error);
    assert_eq!(ended[0].text("why"), Some("asleep"));
    assert_eq!(done.seen.refused(), 0);
}

#[test]
fn a_device_that_hangs_in_the_system_holds_up_nothing() {
    // Closing a CoreAudio tap or a WASAPI loopback has hung before. Here one device never
    // finishes closing and another never finishes opening: the third source is recorded, and
    // the stop waits for the pump thread alone. This one runs the real pump thread.
    struct Stuck;
    impl Drop for Stuck {
        fn drop(&mut self) {
            thread::sleep(Duration::from_secs(3_600));
        }
    }
    let seen = zutalk_log::capture(Level::Info);
    let stats = Stats::new();
    let (tx, rx) = mpsc::sync_channel(ROOM);
    let closing: Open = Box::new(|ender, lost| {
        let (_, feed) = Feed::new(16_000, 1, lost.clone())?;
        ender.offer(End::Retry("test.unplugged")).expect("ender has room");
        let stuck = Stuck;
        Ok((feed, Box::new(move || [None, Some("test.never")][usize::from(drop_never(&stuck))])))
    });
    let opening: Open = Box::new(|_, _| {
        thread::sleep(Duration::from_secs(3_600));
        Err(End::Done)
    });
    let ((blocks, heard), (notices, told)) = (mpsc::sync_channel(ROOM), mpsc::sync_channel(ROOM));
    let clock = Arc::new(AtomicU64::new(START));
    let theirs = clock.clone();
    let capture = Capture::with(
        vec![device(&tx), closing, opening],
        policy,
        &stats,
        move || theirs.load(SeqCst),
        move |block| blocks.try_send(block).expect("no room for a block"),
        move |notice| notices.try_send(notice).expect("no room for a notice"),
    );
    let mut mic = rx.recv_timeout(WAIT).expect("the device was never opened");
    assert_eq!(told.recv_timeout(WAIT), Ok(Notice::Restarted("test.unplugged")));
    for _ in 0..40 {
        offer(&mut mic.ring, vec![0.5; 320].into_iter());
        clock.fetch_add(20, SeqCst);
    }
    // The clock stands at 800 ms; however the pump thread was scheduled, it drains all of it.
    for _ in 0..5 {
        heard.recv_timeout(WAIT).expect("too few blocks came");
    }
    let started = Instant::now();
    capture.stop();
    assert!(started.elapsed() < WAIT, "the stop was held up");
    let notices: Vec<Notice> = told.try_iter().collect();
    assert!(notices.is_empty(), "{notices:?}");
    // After stop joins the pump thread, draining leaves the channel closed: no further blocks.
    heard.try_iter().for_each(drop);
    assert!(matches!(
        heard.recv_timeout(Duration::from_millis(50)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));

    // Observability: named pump thread started and ended cleanly.
    let pump_starts: Vec<_> = seen
        .of("thread.start")
        .into_iter()
        .filter(|e| e.text("thread") == Some("capture.pump"))
        .collect();
    let pump_ends: Vec<_> = seen
        .of("thread.end")
        .into_iter()
        .filter(|e| e.text("thread") == Some("capture.pump"))
        .collect();
    assert_eq!(pump_starts.len(), 1, "{pump_starts:?}");
    assert_eq!(pump_ends.len(), 1, "{pump_ends:?}");
    assert_eq!(pump_ends[0].text("code"), Some("done"));
    assert_eq!(seen.refused(), 0);
}

#[test]
fn a_stop_reaches_a_pump_that_takes_no_messages() {
    let seen = zutalk_log::capture(Level::Info);
    let stats = Stats::new();
    let (capture, mut turner) = Capture::by_hand(vec![], policy, &stats, || START, |_| {}, |_| {});
    for n in 0..200 {
        if n % 2 == 0 {
            capture.pause();
        } else {
            capture.resume();
        }
    }
    drop(capture);
    assert!(!turner.turn(Duration::ZERO), "stop did not reach the full pump");
    assert!(!turner.turn(Duration::ZERO), "pump kept turning after stop");

    let full_events: Vec<_> = seen
        .of("queue.full")
        .into_iter()
        .filter(|e| e.text("queue") == Some("capture.pump"))
        .collect();
    assert_eq!(full_events.len(), 1, "{full_events:?}");
    assert_eq!(full_events[0].text("policy"), Some("drop"));
    assert_eq!(full_events[0].u64("capacity"), Some(PUMP_MAIL_MSGS as u64));

    let row = stats
        .tally()
        .queues
        .into_iter()
        .find(|r| r.name == "capture.pump")
        .expect("capture.pump queue row");
    // 200 pause/resume calls + 1 wake-up Stop offer in Drop = 201 offers; 64 fit, 137 rejected.
    assert_eq!(row.full, (200 - PUMP_MAIL_MSGS + 1) as u64);
    assert_eq!(row.lost, (200 - PUMP_MAIL_MSGS + 1) as u64);
    assert_eq!(row.deepest, PUMP_MAIL_MSGS as u64);
    assert_eq!(seen.refused(), 0);
}

#[test]
fn samples_the_ring_could_not_take_are_counted_and_said() {
    let (tx, rx) = mpsc::sync_channel(ROOM);
    let mut run = Run::start(vec![device(&tx)]);
    let mut mic = run.opened(&rx);
    // 16 kHz mono ring holds 32,000 samples (2 s); fill it, then offer 400 more that cannot fit.
    offer(&mut mic.ring, std::iter::repeat_n(0.25f32, 32_000));
    offer(&mut mic.ring, std::iter::repeat_n(0.5f32, 400));
    assert!(run.turn(Duration::ZERO), "capture should keep running after ring overflow");
    let done = run.stop();

    assert_eq!(stat_count(&done.stats, "capture.ring.lost_samples"), 400);
    let lost = done.seen.of("capture.ring.lost");
    assert_eq!(lost.len(), 1, "{lost:?}");
    assert_eq!(lost[0].level, Level::Warn);
    assert_eq!(lost[0].u64("source"), Some(0));
    assert_eq!(lost[0].u64("samples"), Some(400));
    assert_eq!(done.seen.refused(), 0);
}

/// Keeps `_stuck` in the closure that owns it.
fn drop_never<T>(_stuck: &T) -> bool {
    false
}

/// Verifies microphone access decision table and macOS `AVCaptureDevice` status query linkage.
#[test]
fn mic_access_rule_grants_authorized_refuses_denied_and_asks_only_when_undetermined() {
    assert_eq!(
        check_mic_access(MicAccess::Authorized, || panic!("must not prompt when authorized")),
        Ok(())
    );
    assert_eq!(
        check_mic_access(MicAccess::Denied, || panic!("must not prompt when denied")),
        Err(End::Fatal("audio.mic.denied"))
    );
    assert_eq!(
        check_mic_access(MicAccess::Restricted, || panic!("must not prompt when restricted")),
        Err(End::Fatal("audio.mic.denied"))
    );
    assert_eq!(check_mic_access(MicAccess::NotDetermined, || Some(true)), Ok(()));
    assert_eq!(
        check_mic_access(MicAccess::NotDetermined, || Some(false)),
        Err(End::Fatal("audio.mic.denied"))
    );
    assert_eq!(check_mic_access(MicAccess::NotDetermined, || None), Err(End::Done));

    #[cfg(target_os = "macos")]
    {
        let status = zutalk_core::capture::audio::macos_mic_status();
        assert!(matches!(
            status,
            MicAccess::Authorized
                | MicAccess::Denied
                | MicAccess::Restricted
                | MicAccess::NotDetermined
        ));
    }
}

#[test]
fn consecutive_open_failures_emit_restarted_once_until_code_changes() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counted = attempts.clone();
    let flaky: Open = Box::new(move |_, _| {
        let n = counted.fetch_add(1, SeqCst);
        if n < 3 { Err(End::Retry("audio.mic.open")) } else { Err(End::Retry("audio.mic.busy")) }
    });
    let mut run = Run::start(vec![flaky]);
    assert_eq!(run.notice(), Notice::Restarted("audio.mic.open"));
    run.play(None, 260, 0.0);
    run.wait("second open attempt", |_| (attempts.load(SeqCst) >= 2).then_some(()));
    run.play(None, 520, 0.0);
    run.wait("third open attempt", |_| (attempts.load(SeqCst) >= 3).then_some(()));
    assert!(nothing_from(&run.notices), "identical consecutive open failure must not spam notices");
    run.play(None, 1_020, 0.0);
    assert_eq!(run.notice(), Notice::Restarted("audio.mic.busy"));
    let done = run.stop();
    assert!(stat_count(&done.stats, "capture.reopens") >= 4);
}

// ---- By hand ----

/// Records `source` and prints, for every second, how loud it was, the pitch if it was a
/// tone, and what was reported. The sound itself goes nowhere.
fn manual(source: Source) {
    let seconds: u64 = std::env::var("ZUTALK_AUDIO_SECONDS").map_or(10, |s| s.parse().unwrap());
    let ((blocks, heard), started) = (mpsc::sync_channel(ROOM), Instant::now());
    let notice = move |notice| println!("{:>8.1} s  {notice:?}", started.elapsed().as_secs_f32());
    let capture = Capture::start(
        source,
        MEETING,
        policy,
        &Stats::new(),
        move |b| blocks.try_send(b).expect("no room for a manual block"),
        notice,
    )
    .unwrap();
    let (mut count, mut second) = (0usize, Vec::new());
    let mut switch = std::env::var("ZUTALK_AUDIO_SWITCH").ok();
    while started.elapsed() < Duration::from_secs(seconds) {
        if started.elapsed() >= Duration::from_secs(seconds / 2)
            && let Some(id) = switch.take()
        {
            let taken = capture.choose_mic(Some(id).filter(|id| !id.is_empty()));
            println!(
                "{:>8.1} s  chose another microphone: {taken}",
                started.elapsed().as_secs_f32()
            );
        }
        let Ok(block) = heard.recv_timeout(Duration::from_millis(500)) else { continue };
        assert_eq!(block.t_ms as usize, count * 100, "the timeline has a hole");
        count += 1;
        second.extend(block.pcm);
        if second.len() == 16_000 {
            let peak = second.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
            println!("{:>8} s  peak {peak:>5}  pitch {:>5} Hz", count / 10, pitch(&second));
            second.clear();
        }
    }
    capture.stop();
    let expected = started.elapsed().as_millis() as usize / 100;
    println!("{count} blocks in {:.1} s", started.elapsed().as_secs_f32());
    assert!(count + 15 >= expected && count <= expected + 5, "{count} blocks, {expected} expected");
}

#[test]
#[ignore = "opens the microphone"]
fn manual_microphone() {
    manual(Source::Mic { device: std::env::var("ZUTALK_AUDIO_DEVICE").ok() });
}

#[test]
#[ignore = "records what the computer is playing"]
fn manual_system_audio() {
    manual(Source::System);
}

#[test]
#[ignore = "opens the microphone and records what the computer is playing"]
fn manual_both() {
    manual(Source::Both { device: std::env::var("ZUTALK_AUDIO_DEVICE").ok() });
}

#[test]
#[ignore = "asks the system for its microphones"]
fn manual_devices() {
    for device in devices() {
        println!("{}  {}  {}", if device.default { "*" } else { " " }, device.id, device.name);
    }
}

/// Builds interleaved multichannel frames carrying a 1 kHz sine wave on `active_channels`
/// at `amplitude` and silence on all other channels.
fn multichannel_sine(
    channels: usize,
    frames: usize,
    rate: u32,
    amplitude: f32,
    active_channels: &[usize],
) -> Vec<f32> {
    (0..frames)
        .flat_map(|frame| {
            let tone = amplitude * (TAU * 1000.0 * frame as f32 / rate as f32).sin();
            (0..channels).map(move |ch| if active_channels.contains(&ch) { tone } else { 0.0 })
        })
        .collect()
}

/// Identical stereo and multichannel signals downmix identically to a simple average.
#[test]
fn power_weighted_downmix_matches_simple_average_for_identical_stereo() {
    let rate = 48_000;
    let frames = 960;
    let mut downmix = Downmix::new(2, rate);
    assert_eq!(downmix.channels(), 2);
    for _ in 0..4 {
        let interleaved = multichannel_sine(2, frames, rate, 0.35, &[0, 1]);
        let mono = downmix.mix(&interleaved);
        assert_eq!(mono.len(), frames);
        for (index, &sample) in mono.iter().enumerate() {
            let avg = 0.5 * (interleaved[index * 2] + interleaved[index * 2 + 1]);
            assert!((sample - avg).abs() < 1e-5, "frame {index}: {sample} vs {avg}");
        }
    }
}

/// A single active input on a 2-channel or 6-channel interface keeps its full level without
/// the 1/N attenuation of a simple average.
#[test]
fn power_weighted_downmix_preserves_single_active_channel_level() {
    let rate = 48_000;
    let frames = 960;
    let amplitude = 0.4;
    let expected_rms = amplitude / 2.0_f32.sqrt();

    for (channels, active) in [(1usize, 0usize), (2, 0), (6, 2)] {
        let mut downmix = Downmix::new(channels, rate);
        let interleaved = multichannel_sine(channels, frames, rate, amplitude, &[active]);
        let mut mono = Vec::new();
        for _ in 0..4 {
            mono = downmix.mix(&interleaved);
        }
        assert_eq!(mono.len(), frames);
        let rms = (mono.iter().map(|&s| s * s).sum::<f32>() / mono.len() as f32).sqrt();
        assert!(
            (rms - expected_rms).abs() < 1e-3,
            "{channels}ch single active rms={rms}, expected {expected_rms}"
        );
        if channels > 1 {
            assert!(downmix.weights()[active] > 0.999);
        }
    }
}

/// Convex weights (non-negative, summing to 1) ensure full-scale multichannel audio never clips
/// even as active channels switch or carry unequal amplitudes.
#[test]
fn power_weighted_downmix_never_clips_full_scale_inputs() {
    let rate = 48_000;
    let frames = 480;
    let mut downmix = Downmix::new(6, rate);
    let patterns: [&[usize]; 5] = [&[0], &[0, 1, 2, 3, 4, 5], &[3, 5], &[1], &[0, 2, 4]];
    for active in patterns {
        let interleaved: Vec<f32> = (0..frames)
            .flat_map(|frame| {
                let sign = if frame % 2 == 0 { 1.0_f32 } else { -1.0_f32 };
                (0..6).map(move |ch| if active.contains(&ch) { sign } else { 0.0 })
            })
            .collect();
        let mono = downmix.mix(&interleaved);
        assert_eq!(mono.len(), frames);
        for &sample in &mono {
            assert!(sample.abs() <= 1.0 + 1e-6, "clipped sample {sample}");
        }
        let weight_sum: f32 = downmix.weights().iter().sum();
        assert!((weight_sum - 1.0).abs() < 1e-5, "weights sum to {weight_sum}");
        assert!(downmix.weights().iter().all(|&w| w >= 0.0));
    }
}

/// Silence falls back to equal weights, a voice holds its weight across a short pause,
/// and a trailing partial frame is dropped cleanly.
#[test]
fn power_weighted_downmix_handles_silence_pauses_and_partial_frames() {
    let rate = 48_000;
    let mut silent = Downmix::new(4, rate);
    let out = silent.mix(&[0.0_f32; 4 * 64]);
    assert!(out.iter().all(|&s| s == 0.0));
    assert!(silent.weights().iter().all(|&w| (w - 0.25).abs() < 1e-5));

    let mut voice = Downmix::new(4, rate);
    let active = multichannel_sine(4, 480, rate, 0.3, &[0]);
    voice.mix(&active);
    let hiss: Vec<f32> = (0..480)
        .flat_map(|f| {
            let v = if f % 2 == 0 { 0.001_f32 } else { -0.001_f32 };
            [v, v, v, v]
        })
        .collect();
    for _ in 0..30 {
        voice.mix(&hiss);
    }
    assert!(voice.weights()[0] > 0.9, "voice lost weight during pause: {:?}", voice.weights());

    let mut stereo = Downmix::new(2, rate);
    assert!(stereo.mix(&[0.5_f32]).is_empty());
    assert_eq!(stereo.mix(&[0.5_f32, 0.5, 0.5]), vec![0.5]);
}

/// End-to-end through `Pump::step`, a 6-channel audio interface with a microphone only on
/// channel 2 delivers full-level 16 kHz PCM blocks without 1/6 attenuation.
#[test]
fn pump_downmixes_six_channel_single_active_input_without_attenuation() {
    let mut script = Script::new(1);
    let rate = 48_000;
    let channels = 6u16;
    let (mut ring, feed) = Feed::new(rate, channels, detached_lost()).unwrap();
    script.pump.attach(0, feed, script.now);
    let mut played = 0u64;
    script.run(1_000, |_| {
        let frames = rate as u64 * 20 / 1_000;
        let samples: Vec<f32> = (played..played + frames)
            .flat_map(|n| {
                let tone = 0.5 * (TAU * 1000.0 * n as f32 / rate as f32).sin();
                (0..channels).map(move |ch| if ch == 2 { tone } else { 0.0 })
            })
            .collect();
        played += frames;
        offer(&mut ring, samples.into_iter());
    });
    assert!(script.out.len() >= 8);
    let steady = script.out.last().unwrap();
    let level = zutalk_core::app::proto::Level::of(&steady.pcm);
    let expected_rms = (0.5 * 32_768.0 / 2.0_f64.sqrt()) as u16;
    assert!(
        level.rms.abs_diff(expected_rms) < 400,
        "expected ~{expected_rms} RMS on single-channel 6ch input, got {}",
        level.rms
    );
}
