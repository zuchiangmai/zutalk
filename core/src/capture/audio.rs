//! Sound in, as one unbroken timeline of 100 ms blocks: the microphone, what the computer
//! plays, or a file. Every device is cpal's: what the computer plays is its default output
//! opened as an input (a process tap on macOS 14.6+, WASAPI loopback, a PipeWire sink).
//!
//! Each source has a thread of its own, where its device is opened, held and closed: a system
//! call that hangs there (closing a CoreAudio tap or a WASAPI loopback has) holds up that
//! source alone. Callbacks only fill rings. The pump thread only reads them: it keeps a
//! `Clock` per source, so that a hole is silence, mixes, and says which source must be opened
//! again. A stop waits for the pump, and for no device.

mod file;
mod os;

pub use file::decode_file;
pub use os::{
    HOST_OS, Os, OsVersion, SYSTEM_AUDIO_NEEDS, SYSTEM_AUDIO_UNSUPPORTED, SystemAudioNeed,
    os_version, parse_os_version, system_audio_supported,
};

use crate::capture::clock::{BLOCK, Block, Clock, GapPolicy, RATE, Span, Wide, wall_ms};
use crate::capture::codec::Format;
use crate::rt::queue::{self, Back, Full, RecvTimeoutError, ThreadRx, ThreadTx};
use crate::rt::stats::{Counter, Stats};
use crate::rt::supervise::{self, Backoff, End};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rtrb::{Consumer, Producer, RingBuffer};
use rubato::{Fft, FixedSync, Resampler as _, audioadapter_buffers::direct::InterleavedSlice};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};
use std::{path::PathBuf, sync::Arc, thread, time::Duration};
use zutalk_log::{error, info, warn};

/// How often the pump drains the rings, and so the most a block waits for it: a fifth of a
/// 100 ms block.
const TICK_MS: u64 = 20;
/// How often an open device is asked whether it is still the one that would be picked.
const LOOK_MS: u64 = 1_000;
/// A steady source that sent nothing this long has stopped, whatever the system says (long
/// enough for a headset to change profile); one that sent only exact zeros this long is deaf.
pub const STALL_MS: u64 = 5_000;
/// Exact zeros this long make a source deaf (see above). Origin to be traced.
pub const ZERO_RUN_MS: u64 = 10_000;
/// How much audio a device ring holds before dropping callbacks: two seconds absorbs short pump
/// stalls (`P1.md` §3.7).
pub const RING_MS: u64 = 2_000;
/// Capacity of the pump's control mailbox: the pump drains every 20 ms and two sources send at
/// most a couple of messages each (`P1.md` §3.7).
pub const PUMP_MAIL_MSGS: usize = 64;
/// Capacity of each source's "I broke" channel: if full, a failure notice is already on its way
/// (`P1.md` §3.7).
const ENDED_MSGS: usize = 2;
/// Capacity of the file reader thread's mailbox: only pause, resume and stop travel here
/// (`P1.md` §3.7).
const FILE_MAIL_MSGS: usize = 8;
/// Names of the source threads, indexed by source slot (microphone, computer sound).
const SOURCE_THREADS: [&str; 2] = ["capture.source.0", "capture.source.1"];
/// What a source's trouble is called (none, denied, gone, changed): microphone, computer.
/// On macOS, microphone authorization is verified through `AVCaptureDevice` before opening
/// CoreAudio; for a system audio tap where the OS delivers exact zeros without an error, the
/// zero-run watchdog reports `audio.silent`, ever more patiently.
const CODES: [[&str; 4]; 2] = [
    ["audio.mic.none", "audio.mic.denied", "audio.mic.gone", "audio.mic.changed"],
    ["audio.system.none", "audio.system.denied", "audio.system.lost", "audio.system.output"],
];

/// Microphone authorization states reported by the operating system before opening hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicAccess {
    Authorized,
    Denied,
    Restricted,
    NotDetermined,
}

/// Pure microphone authorization rule: grants immediately when `Authorized`, refuses with
/// `End::Fatal("audio.mic.denied")` when `Denied`, `Restricted`, or declined in `ask`, and
/// ends cleanly with `End::Done` if cancelled before `ask` answers.
pub fn check_mic_access(status: MicAccess, ask: impl FnOnce() -> Option<bool>) -> Result<(), End> {
    match status {
        MicAccess::Authorized => Ok(()),
        MicAccess::Denied | MicAccess::Restricted => Err(End::Fatal("audio.mic.denied")),
        MicAccess::NotDetermined => match ask() {
            Some(true) => Ok(()),
            Some(false) => Err(End::Fatal("audio.mic.denied")),
            None => Err(End::Done),
        },
    }
}

#[cfg(target_os = "macos")]
#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {}

/// Queries macOS `AVCaptureDevice` microphone authorization without triggering a system prompt.
#[cfg(target_os = "macos")]
pub fn macos_mic_status() -> MicAccess {
    let cls = objc2::class!(AVCaptureDevice);
    let media = objc2_foundation::ns_string!("soun");
    let raw: isize = unsafe { objc2::msg_send![cls, authorizationStatusForMediaType: media] };
    match raw {
        0 => MicAccess::NotDetermined,
        1 => MicAccess::Restricted,
        2 => MicAccess::Denied,
        _ => MicAccess::Authorized,
    }
}

#[cfg(target_os = "macos")]
fn ensure_mic_access() -> Result<(), End> {
    check_mic_access(macos_mic_status(), || {
        let pair = Arc::new((std::sync::Mutex::new(None::<bool>), std::sync::Condvar::new()));
        let pair_cb = pair.clone();
        let block = block2::RcBlock::new(move |granted: objc2::runtime::Bool| {
            if let Ok(mut slot) = pair_cb.0.lock() {
                *slot = Some(granted.as_bool());
                pair_cb.1.notify_all();
            }
        });
        let cls = objc2::class!(AVCaptureDevice);
        let media = objc2_foundation::ns_string!("soun");
        unsafe {
            let (): () =
                objc2::msg_send![cls, requestAccessForMediaType: media, completionHandler: &*block];
        }
        let Ok(mut guard) = pair.0.lock() else {
            return None;
        };
        while guard.is_none() {
            let Ok(next) = pair.1.wait(guard) else {
                return None;
            };
            guard = next;
        }
        *guard
    })
}

#[cfg(not(target_os = "macos"))]
fn ensure_mic_access() -> Result<(), End> {
    Ok(())
}

pub enum Source {
    Mic { device: Option<String> }, // by its id from `devices()`, else the default one
    System,
    Both { device: Option<String> },
    File(PathBuf), // decoded as fast as it reads, with no wall clock
}

impl Source {
    /// The stable name of this source kind, for records and logs.
    pub fn code(&self) -> &'static str {
        match self {
            Source::Mic { .. } => "mic",
            Source::System => "system",
            Source::Both { .. } => "both",
            Source::File(_) => "file",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, ts_rs::TS)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub default: bool,
}

/// The microphones that can be recorded from.
pub fn devices() -> Vec<Device> {
    let host = cpal::default_host();
    let default = host.default_input_device().and_then(|device| device.id().ok());
    let device = |device: cpal::Device| {
        let (name, id) = (device.to_string(), device.id().ok()?);
        Some(Device { name, default: Some(&id) == default.as_ref(), id: id.to_string() })
    };
    host.input_devices().into_iter().flatten().filter_map(device).collect()
}

/// A source was opened again, the time it lost silence; or cannot be opened, and stays
/// silent; or the file is read to its end, or the gap policy ended the recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    Restarted(&'static str),
    Fatal(&'static str),
    Ended,
}

/// The microphone a capture should be holding, which the person may change while it records:
/// a device id from `devices()`, or `None` for the system's default one. A source reads it on
/// its own thread when it opens its device, never in an audio callback.
#[derive(Clone, Default)]
pub struct Chosen(Arc<Mutex<Option<String>>>);

impl Chosen {
    pub fn new(device: Option<String>) -> Self {
        Self(Arc::new(Mutex::new(device)))
    }

    /// The device wanted now.
    pub fn device(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Replaces the choice. `false`: it already was this one.
    fn replace(&self, device: Option<String>) -> bool {
        let mut chosen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let changed = *chosen != device;
        *chosen = device;
        changed
    }
}

/// The device a microphone choice opens: the one named while it is there, else the default
/// one, so that a device unplugged or never there is not a recording of nothing.
pub fn pick_mic<D>(
    wanted: Option<&str>,
    named: impl FnOnce(&str) -> Option<D>,
    default: impl FnOnce() -> Option<D>,
) -> Option<D> {
    wanted.and_then(named).or_else(default)
}

/// An open device, asked once a second why it must be opened again; dropped, it closes. It
/// lives and dies on its source's thread.
pub type Keep = Box<dyn FnMut() -> Option<&'static str>>;
/// Opens a source from scratch. Its callbacks say through the sender when it broke, and count
/// dropped samples on the given counter.
pub type Open = Box<dyn FnMut(&ThreadTx<End>, &Counter) -> Result<(Feed, Keep), End> + Send>;

/// Producer side of one source's audio ring, paired with its lost-sample counters.
/// Every operation here is lock-free and allocation-free so it is safe in an audio callback.
pub struct Ring {
    producer: Producer<f32>,
    source_lost: Arc<AtomicU64>,
    total_lost: Counter,
}

impl Ring {
    /// `true` once the pump has dropped the consumer side of this ring.
    pub fn is_abandoned(&self) -> bool {
        self.producer.is_abandoned()
    }
}

/// Release time constant for multichannel power-weighted downmix so a voice keeps its weight
/// across short pauses between words.
const DOWNMIX_RELEASE_MS: u64 = 500;
/// Total channel power floor (~-120 dBFS) below which downmix weights fall back to equal 1/N.
const DOWNMIX_SILENT_POWER: f32 = 1e-12;

/// Folds a multichannel interleaved stream to mono by weighting each channel by its share of
/// tracked power: identical channels average equally, a lone live channel keeps full level,
/// and convex weights (`>= 0`, summing to `1`) prevent clipping.
pub struct Downmix {
    channels: usize,
    sample_rate_hz: f32,
    levels: Vec<f32>,
    weights: Vec<f32>,
    scratch: Vec<f32>,
}

impl Downmix {
    /// Creates a downmixer for `channels` interleaved channels at `sample_rate_hz`.
    pub fn new(channels: usize, sample_rate_hz: u32) -> Self {
        let channels = channels.max(1);
        Self {
            channels,
            sample_rate_hz: sample_rate_hz.max(1) as f32,
            levels: vec![0.0; channels],
            weights: vec![1.0 / channels as f32; channels],
            scratch: vec![0.0; channels],
        }
    }

    /// Number of interleaved input channels handled by this downmixer.
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Current per-channel mix weights after the latest processed chunk.
    pub fn weights(&self) -> &[f32] {
        &self.weights
    }

    /// Mixes interleaved `samples` into `out`, gliding smoothly from the previous chunk's weights
    /// to the new power-share weights; any trailing partial frame is ignored.
    pub fn mix_into(&mut self, samples: &[f32], out: &mut Vec<f32>) {
        out.clear();
        let channels = self.channels;
        let frames = samples.len() / channels;
        if frames == 0 {
            return;
        }
        if channels == 1 {
            out.extend_from_slice(&samples[..frames]);
            return;
        }
        self.measure(samples, frames);
        let step = 1.0 / frames as f32;
        out.reserve(frames);
        for frame in 0..frames {
            let along = (frame + 1) as f32 * step;
            let base = frame * channels;
            let mut sum = 0.0_f32;
            for channel in 0..channels {
                let from = self.weights[channel];
                let to = self.scratch[channel];
                sum += samples[base + channel] * (from + (to - from) * along);
            }
            out.push(sum);
        }
        std::mem::swap(&mut self.weights, &mut self.scratch);
    }

    /// Mixes interleaved `samples` to mono and returns the resulting samples.
    pub fn mix(&mut self, samples: &[f32]) -> Vec<f32> {
        let mut out = Vec::with_capacity(samples.len() / self.channels);
        self.mix_into(samples, &mut out);
        out
    }

    fn measure(&mut self, samples: &[f32], frames: usize) {
        let channels = self.channels;
        self.scratch.fill(0.0);
        for frame in 0..frames {
            let base = frame * channels;
            for (channel, power) in self.scratch.iter_mut().enumerate() {
                let value = samples[base + channel];
                *power += value * value;
            }
        }
        let release_frames = self.sample_rate_hz * (DOWNMIX_RELEASE_MS as f32 / 1_000.0);
        let release = 1.0 - (-(frames as f32) / release_frames).exp();
        for (level, power) in self.levels.iter_mut().zip(&self.scratch) {
            let mean_power = *power / frames as f32;
            *level = if mean_power >= *level {
                mean_power
            } else {
                *level + release * (mean_power - *level)
            };
        }
        let total: f32 = self.levels.iter().sum();
        let equal = 1.0 / channels as f32;
        for (weight, level) in self.scratch.iter_mut().zip(&self.levels) {
            *weight = if total > DOWNMIX_SILENT_POWER { *level / total } else { equal };
        }
    }
}

/// An opened device as the pump sees it: interleaved samples in a ring of `RING_MS`. A
/// loopback sends nothing while nothing plays: it is not `steady`.
pub struct Feed {
    ring: Consumer<f32>,
    lost: Arc<AtomicU64>,
    channels: usize,
    rate: u32,
    downmix: Downmix,
    resampler: Resampler,
    pub steady: bool,
}

impl Feed {
    pub fn new(rate: u32, channels: u16, lost: Counter) -> Result<(Ring, Feed), End> {
        let resampler = Resampler::new(rate).filter(|_| channels > 0);
        let resampler = resampler.ok_or(End::Retry("audio.format"))?;
        let capacity = (rate as u64 * channels as u64 * RING_MS / 1_000) as usize;
        let (producer, ring) = RingBuffer::new(capacity);
        let source_lost = Arc::new(AtomicU64::new(0));
        let tx = Ring { producer, source_lost: source_lost.clone(), total_lost: lost };
        Ok((
            tx,
            Feed {
                ring,
                lost: source_lost,
                channels: channels as usize,
                rate,
                downmix: Downmix::new(channels as usize, rate),
                resampler,
                steady: true,
            },
        ))
    }
}

/// All of a callback's samples or none, so that a frame is never split. When the ring is
/// full they are lost, counted atomically, and the clock pads the hole.
pub fn offer(ring: &mut Ring, samples: impl ExactSizeIterator<Item = f32>) {
    let n = samples.len();
    if let Ok(chunk) = ring.producer.write_chunk_uninit(n) {
        chunk.fill_from_iter(samples);
    } else if n > 0 {
        ring.source_lost.fetch_add(n as u64, Relaxed);
        ring.total_lost.add(n as u64);
    }
}

/// Each rebuild that brings no sound back doubles the wait, up to 320 s. Rebuilt in true
/// silence, nothing is lost.
pub fn zero_run(zeros_ms: u64, rebuilds: u32) -> bool {
    zeros_ms >= ZERO_RUN_MS << rebuilds.min(5)
}

/// Adds sources sample by sample: exact under the knee, bent towards full scale above it
/// instead of clipping. One source alone passes as it is.
pub fn mix(parts: &[&[i16]]) -> Vec<i16> {
    const KNEE: f32 = 24_000.0;
    const ROOM: f32 = 32_767.0 - KNEE;
    let limit = |sum: i32| match sum.unsigned_abs() as f32 {
        size if size <= KNEE => sum as i16,
        size => (KNEE + ROOM * ((size - KNEE) / ROOM).tanh()) as i16 * sum.signum() as i16,
    };
    let len = parts.iter().map(|part| part.len()).min().unwrap_or(0);
    match parts {
        [one] => one.to_vec(),
        _ => (0..len).map(|n| limit(parts.iter().map(|part| part[n] as i32).sum())).collect(),
    }
}

/// Input frames a capture resampler takes at a time.
const RESAMPLE_CHUNK_FRAMES: usize = 1_024;

/// Any rate to another with fixed sizes on both sides, so the length never drifts. A source
/// whose rate changes is opened again, and gets a new one.
pub struct Resampler {
    /// None when the input and output sample rates are equal.
    fft: Option<Fft<f32>>,
    waiting: Vec<f32>,
    made: Vec<f32>,
    floats: Vec<f32>,
}

impl Resampler {
    /// To the live path's 16 kHz. `None` for a rate no real device has.
    pub fn new(rate: u32) -> Option<Self> {
        Self::between(rate, RATE as u32, RESAMPLE_CHUNK_FRAMES)
    }

    /// From `from` to `to`, taking `chunk` input frames at a time. `None` for a rate no real
    /// device has.
    pub fn between(from: u32, to: u32, chunk: usize) -> Option<Self> {
        let fft = match from {
            rate if rate == to => None,
            4_000..=768_000 => {
                Some(Fft::new(from as usize, to as usize, chunk, 1, FixedSync::Both).ok()?)
            }
            _ => return None,
        };
        let made = vec![0.0; fft.as_ref().map_or(0, |fft| fft.output_frames_max())];
        Some(Self { fft, waiting: Vec::new(), made, floats: Vec::new() })
    }

    /// Output samples that come out before the first input sample does.
    pub fn delay(&self) -> usize {
        self.fft.as_ref().map_or(0, |fft| fft.output_delay())
    }

    /// Mono samples in, mono samples out at the other rate; what does not fill a chunk waits.
    pub fn push_float(&mut self, mono: &[f32], out: &mut Vec<f32>) {
        let Some(fft) = &mut self.fft else { return out.extend_from_slice(mono) };
        self.waiting.extend_from_slice(mono);
        let (need, room, mut used) = (fft.input_frames_next(), self.made.len(), 0);
        while self.waiting.len() - used >= need {
            let input = InterleavedSlice::new(&self.waiting[used..used + need], 1, need);
            let output = InterleavedSlice::new_mut(&mut self.made, 1, room);
            let (Ok(input), Ok(mut output)) = (input, output) else { break };
            let Ok((_, made)) = fft.process_into_buffer(&input, &mut output, None) else { break };
            out.extend_from_slice(&self.made[..made]);
            used += need;
        }
        self.waiting.drain(..used);
    }

    /// Mono samples in, 16-bit samples out; what does not fill a chunk waits.
    pub fn push(&mut self, mono: &[f32], out: &mut Vec<i16>) {
        let mut floats = std::mem::take(&mut self.floats);
        floats.clear();
        self.push_float(mono, &mut floats);
        out.extend(floats.iter().map(|s| (s * 32_768.0).clamp(-32_768.0, 32_767.0) as i16));
        self.floats = floats;
    }
}

/// One source on its clock: its feed while open, when it last sent anything, and for how long
/// that was nothing but zeros.
struct Input {
    feed: Option<Feed>,
    clock: Clock,
    wide: Option<WideInput>,
    pcm: Vec<i16>,
    blocks: Vec<Block>,
    heard_ms: u64,
    zeros_ms: u64,
    rebuilds: u32, // for zeros, since the last sound
}

/// A source as a wide tier keeps it besides the live path: resampled to the tier's rate, on a
/// clock at that rate, and brought down to 16 kHz from there, so both stay block for block.
struct WideInput {
    rate: u32,
    up: Option<Resampler>,
    clock: Clock<f32>,
    samples: Vec<f32>,
    spans: Vec<Span<f32>>,
    down: Resampler,
    narrow: Vec<i16>,
}

impl WideInput {
    fn new(rate: u32, policy: GapPolicy) -> Option<Self> {
        let block = (rate / 10) as usize;
        Some(Self {
            rate,
            up: None,
            clock: Clock::at(u64::from(rate), policy),
            samples: Vec::new(),
            spans: Vec::new(),
            down: Resampler::between(rate, RATE as u32, block)?,
            narrow: Vec::new(),
        })
    }
}

/// Rings in, one timeline out. No device and no clock of its own: time is handed in.
pub struct Pump {
    inputs: Vec<Input>,
    started: bool,              // nothing is timed before the first sound
    paused: (Option<u64>, u64), // since when, and for how long in all
}

impl Pump {
    pub fn new(inputs: usize, policy: GapPolicy) -> Self {
        Self::at(inputs, policy, None)
    }

    /// A pump that also keeps every source at `wide_hz` (`None`: the live path's 16 kHz only),
    /// for a tier that keeps more than the live path hears. A rate no resampler takes is kept
    /// narrow.
    pub fn at(inputs: usize, policy: GapPolicy, wide_hz: Option<u32>) -> Self {
        let input = |_| Input {
            feed: None,
            clock: Clock::new(policy),
            wide: wide_hz.and_then(|rate| WideInput::new(rate, policy)),
            pcm: Vec::new(),
            blocks: Vec::new(),
            heard_ms: 0,
            zeros_ms: 0,
            rebuilds: 0,
        };
        Self { inputs: (0..inputs).map(input).collect(), started: false, paused: (None, 0) }
    }

    /// A source was opened, or opened again; what the old feed still held is dropped.
    pub fn attach(&mut self, input: usize, feed: Feed, now_ms: u64) {
        let Some(input) = self.inputs.get_mut(input) else { return };
        if let Some(wide) = &mut input.wide {
            wide.up = Resampler::between(feed.rate, wide.rate, RESAMPLE_CHUNK_FRAMES);
        }
        (input.feed, input.heard_ms, input.zeros_ms) = (Some(feed), now_ms, 0);
    }

    /// Paused at `at`, or resumed. Paused, the sources are still watched, but nothing is
    /// delivered and the clock stands.
    pub fn pause(&mut self, paused: bool, at: u64) {
        let (since, total) = &mut self.paused;
        if let (false, Some(from)) = (paused, *since) {
            *total += at.saturating_sub(from);
        }
        *since = paused.then(|| since.unwrap_or(at));
    }

    /// Drains the rings and adds the blocks whole in every source to `out`. A source that must
    /// be opened again is named in `rebuild`, and dropped. `false`: the gap policy ended it.
    pub fn step(
        &mut self,
        now: u64,
        out: &mut Vec<Block>,
        rebuild: &mut Vec<(usize, &'static str)>,
    ) -> bool {
        for (i, input) in self.inputs.iter_mut().enumerate() {
            input.pcm.clear();
            if let Some(wide) = &mut input.wide {
                wide.samples.clear();
            }
            let Some(feed) = &mut input.feed else { continue };
            let chunk = feed.ring.read_chunk(feed.ring.slots() / feed.channels * feed.channels);
            let raw: Vec<f32> = chunk.map(|chunk| chunk.into_iter().collect()).unwrap_or_default();
            if !raw.is_empty() {
                let deaf = raw.iter().all(|&sample| sample == 0.0);
                let since = now.saturating_sub(input.heard_ms);
                input.zeros_ms = if deaf { input.zeros_ms + since } else { 0 };
                input.rebuilds = if deaf { input.rebuilds } else { 0 };
                input.heard_ms = now;
            }
            let mut mono = Vec::new();
            feed.downmix.mix_into(&raw, &mut mono);
            match &mut input.wide {
                Some(WideInput { up: Some(up), samples, .. }) => up.push_float(&mono, samples),
                _ => feed.resampler.push(&mono, &mut input.pcm),
            }
            let why = if feed.steady && now.saturating_sub(input.heard_ms) >= STALL_MS {
                Some("audio.stalled")
            } else if zero_run(input.zeros_ms, input.rebuilds) {
                input.rebuilds += 1;
                Some("audio.silent")
            } else {
                None
            };
            rebuild.extend(why.map(|why| (i, why)));
            // A ring whose writer is gone belongs to a device that was closed.
            if why.is_some() || (raw.is_empty() && feed.ring.is_abandoned()) {
                input.feed = None;
            }
        }
        if self.paused.0.is_some() {
            return true;
        }
        // The capture clock is the wall clock without the time spent paused.
        let now = now.saturating_sub(self.paused.1);
        if !self.started {
            if self.inputs.iter().all(Input::heard_nothing) {
                return true;
            }
            // Every source's time starts with the first sound, whichever source made it.
            let heard = self.inputs.iter().map(Input::heard_ms);
            let first = now.saturating_sub(heard.max().unwrap_or(0));
            self.inputs.iter_mut().for_each(|i| _ = i.tick(first));
            self.started = true;
        }
        if !self.inputs.iter_mut().all(|i| i.push(now)) {
            return false;
        }
        if self.inputs.first().is_some_and(|input| input.wide.is_some()) {
            self.deliver_wide(out);
            return true;
        }
        // A source that is behind holds the others back until its clock has padded it.
        let whole = self.inputs.iter().map(|input| input.blocks.len()).min().unwrap_or(0);
        for n in 0..whole {
            let parts: Vec<&[i16]> = self.inputs.iter().map(|i| &i.blocks[n].pcm[..]).collect();
            out.push(Block { wide: None, t_ms: self.inputs[0].blocks[n].t_ms, pcm: mix(&parts) });
        }
        self.inputs.iter_mut().for_each(|input| drop(input.blocks.drain(..whole)));
        true
    }

    /// Wide blocks whole in every source: each brought down to 16 kHz and mixed for the live
    /// path, and kept side by side, unmixed, for the tape.
    fn deliver_wide(&mut self, out: &mut Vec<Block>) {
        let spans = |input: &Input| input.wide.as_ref().map_or(0, |wide| wide.spans.len());
        let whole = self.inputs.iter().map(spans).min().unwrap_or(0);
        let sources = self.inputs.len();
        for n in 0..whole {
            let mut samples = Vec::new();
            let mut t_ms = 0;
            for input in &mut self.inputs {
                let Some(wide) = &mut input.wide else { continue };
                let span = &wide.spans[n];
                t_ms = span.t_ms;
                wide.narrow.clear();
                wide.down.push(&span.samples, &mut wide.narrow);
                wide.narrow.resize(BLOCK, 0);
            }
            for frame in 0..self.inputs[0].wide.as_ref().map_or(0, |w| w.spans[n].samples.len()) {
                for input in &self.inputs {
                    samples.push(input.wide.as_ref().map_or(0.0, |w| w.spans[n].samples[frame]));
                }
            }
            let parts: Vec<&[i16]> =
                self.inputs.iter().filter_map(|i| Some(&i.wide.as_ref()?.narrow[..])).collect();
            let rate = self.inputs[0].wide.as_ref().map_or(0, |wide| wide.rate);
            let wide = Wide { rate_hz: rate, sources: sources as u8, samples };
            out.push(Block { t_ms, pcm: mix(&parts), wide: Some(Arc::new(wide)) });
        }
        for input in &mut self.inputs {
            if let Some(wide) = &mut input.wide {
                wide.spans.drain(..whole);
            }
        }
    }

    /// Total silence milliseconds padded across all sources so far.
    pub fn padded_ms(&self) -> u64 {
        let padded =
            |i: &Input| i.wide.as_ref().map_or(i.clock.padded_ms(), |w| w.clock.padded_ms());
        self.inputs.iter().map(padded).sum()
    }
}

impl Input {
    fn heard_nothing(&self) -> bool {
        self.wide.as_ref().map_or(self.pcm.is_empty(), |wide| wide.samples.is_empty())
    }

    /// Milliseconds of audio this turn brought.
    fn heard_ms(&self) -> u64 {
        match &self.wide {
            Some(wide) => wide.samples.len() as u64 * 1000 / u64::from(wide.rate),
            None => self.pcm.len() as u64 * 1000 / RATE,
        }
    }

    fn tick(&mut self, now: u64) -> bool {
        match &mut self.wide {
            Some(wide) => wide.clock.tick_spans(now, &mut wide.spans),
            None => self.clock.tick(now, &mut self.blocks),
        }
    }

    fn push(&mut self, now: u64) -> bool {
        match &mut self.wide {
            Some(wide) => wide.clock.push_spans(&wide.samples, now, &mut wide.spans),
            None => self.clock.push(&self.pcm, now, &mut self.blocks),
        }
    }
}

/// The chosen microphone by id, or the default one when none is named or the named one is
/// not there; with `output`, what the default output plays. In the format the device runs
/// at, so nothing else using it is disturbed. A device that would no longer be the one picked
/// for the choice it was opened with (plugged in, unplugged, default changed) is opened again.
fn cpal_source(output: bool, chosen: Chosen) -> Open {
    let code = move |n: usize| CODES[output as usize][n];
    Box::new(move |ender, lost| {
        if !output {
            ensure_mic_access()?;
        }
        let wanted = chosen.device();
        let pick = move |host: &cpal::Host| match output {
            true => host.default_output_device(),
            false => pick_mic(
                wanted.as_deref(),
                |id| host.device_by_id(&id.parse().ok()?),
                || host.default_input_device(),
            ),
        };
        let host = cpal::default_host();
        let device = pick(&host).ok_or(End::Retry(code(0)))?;
        let broke = move |error: cpal::Error| match error.kind() {
            cpal::ErrorKind::PermissionDenied => End::Fatal(code(1)),
            cpal::ErrorKind::DeviceNotAvailable => End::Retry(code(2)),
            _ => End::Retry(code(3)),
        };
        let config =
            if output { device.default_output_config() } else { device.default_input_config() };
        let config = config.map_err(broke)?;
        let (mut ring, feed) = Feed::new(config.sample_rate(), config.channels(), lost.clone())?;
        let heard = move |data: &[f32], _: &_| offer(&mut ring, data.iter().copied());
        // A glitch is not a break: the samples lost are padded by the clock.
        let (ender, id) = (ender.clone(), device.id().ok());
        let lost = move |error: cpal::Error| match error.kind() {
            cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied => {}
            _ => {
                let _ = ender.offer(broke(error)); // dropped: full means a break is already queued; closed means source ended
            }
        };
        let stream = device.build_input_stream::<f32, _, _>(config.config(), heard, lost, None);
        let stream = stream.map_err(broke)?;
        stream.play().map_err(broke)?;
        let moved = move || {
            let _open = &stream; // the device stays open while this lives
            (pick(&host).and_then(|device| device.id().ok()) != id).then_some(code(3))
        };
        Ok((Feed { steady: !output, ..feed }, Box::new(moved) as Keep))
    })
}

/// What the pump hears, in the order it happened: a source's device was opened, and how to
/// end it; a source's news; the person paused or resumed, at this time on the clock; stop.
enum Msg {
    Feed(usize, Box<Feed>, ThreadTx<End>),
    Notice(Notice),
    Pause(bool, u64),
    Stop,
}

/// Offers `msg` to the pump's mailbox, retrying every `TICK_MS` while the capture is still
/// running so a source thread never blocks indefinitely on a full mailbox.
fn deliver(tx: &ThreadTx<Msg>, mut msg: Msg, over: &AtomicBool) -> bool {
    loop {
        if over.load(Relaxed) {
            return false;
        }
        match tx.offer(msg) {
            Ok(()) => return true,
            Err(Back::Full(back)) => {
                msg = back;
                thread::sleep(Duration::from_millis(TICK_MS));
            }
            Err(Back::Closed(_)) => return false,
        }
    }
}

/// One source's own thread: its device is opened, held and closed here and nowhere else. It
/// ends once the pump is `over`, or when opening again cannot help. A new `turn` is the person
/// choosing another device: it is opened at once, with no wait and no notice, and the one it
/// replaces stays open and heard until the new one has reached the pump.
fn hold(
    i: usize,
    mut open: Open,
    now_ms: &dyn Fn() -> u64,
    tx: &ThreadTx<Msg>,
    stats: &Stats,
    over: &AtomicBool,
    turn: &AtomicU64,
) {
    let reopens = stats.counter("capture.reopens");
    let lost = stats.counter("capture.ring.lost_samples");
    let (mut backoff, mut due) = (Backoff::default(), 0);
    let mut told_retry: Option<&'static str> = None;
    let mut taken = turn.load(Relaxed);
    let mut replaced: Option<Keep> = None;
    while !over.load(Relaxed) {
        let asked = turn.load(Relaxed);
        if asked != taken {
            (taken, due, backoff, told_retry) = (asked, 0, Backoff::default(), None);
        }
        if now_ms() < due {
            thread::sleep(Duration::from_millis(TICK_MS));
            continue;
        }
        let started = std::time::Instant::now();
        let (opened, (ender, ended)) =
            (now_ms(), queue::threads(stats, "capture.ended", ENDED_MSGS, Full::Drop));
        let (end, device) = match open(&ender, &lost) {
            Err(end) => (Some(Gone::Broke(end)), None),
            Ok((feed, mut keep)) => {
                let open_ms = started.elapsed().as_millis() as u64;
                if !over.load(Relaxed) {
                    info!("capture.source.open", source = i, ms = open_ms);
                }
                if deliver(tx, Msg::Feed(i, Box::new(feed), ender), over) {
                    drop(replaced.take());
                    (held(&ended, &mut keep, opened, now_ms, over, (turn, taken)), Some(keep))
                } else {
                    (None, Some(keep))
                }
            }
        };
        let notice = match end {
            Some(Gone::Chosen) => {
                info!("capture.source.chosen", source = i);
                replaced = device;
                continue;
            }
            Some(Gone::Broke(End::Retry(why))) => {
                let ran_ms = now_ms().saturating_sub(opened);
                if ran_ms >= Backoff::HEALTHY_MS {
                    told_retry = None;
                }
                let wait_ms = backoff.next(ran_ms);
                due = now_ms() + wait_ms;
                reopens.add(1);
                warn!("capture.source.broke", source = i, why = why, wait_ms = wait_ms);
                if told_retry == Some(why) {
                    None
                } else {
                    told_retry = Some(why);
                    Some(Notice::Restarted(why))
                }
            }
            Some(Gone::Broke(End::Fatal(why))) => {
                error!("capture.source.ended", source = i, why = why);
                Some(Notice::Fatal(why))
            }
            _ => return,
        };
        // Said before the device is let go: closing one can hang, and then only this waits.
        if let Some(notice) = notice
            && (!deliver(tx, Msg::Notice(notice), over) || matches!(notice, Notice::Fatal(_)))
        {
            return;
        }
        drop(device);
        drop(replaced.take());
    }
}

/// Why a source's thread lets go of the device it holds: it broke, or the person chose
/// another one, which is no fault and waits for nothing.
enum Gone {
    Broke(End),
    Chosen,
}

/// Holds a device opened at `looked` until it must be opened again; `None` once the pump is
/// over. `chosen` is the source's turn counter and the turn this device was opened for: a
/// new turn is seen within a `TICK_MS`.
fn held(
    ended: &ThreadRx<End>,
    keep: &mut Keep,
    mut looked: u64,
    now_ms: &dyn Fn() -> u64,
    over: &AtomicBool,
    chosen: (&AtomicU64, u64),
) -> Option<Gone> {
    loop {
        match ended.recv_timeout(Duration::from_millis(TICK_MS)) {
            Ok(end) => return Some(Gone::Broke(end)),
            Err(RecvTimeoutError::Timeout) if !over.load(Relaxed) => {}
            Err(_) => return None,
        }
        if chosen.0.load(Relaxed) != chosen.1 {
            return Some(Gone::Chosen);
        }
        if now_ms() >= looked + LOOK_MS {
            looked = now_ms();
            if let Some(why) = keep() {
                return Some(Gone::Broke(End::Retry(why)));
            }
        }
    }
}

/// The pump's work, one turn at a time. `Capture::with` turns it on a thread of its own every
/// `TICK_MS`; a test turns it by hand, so the clock it moves and the pump that reads it never race.
pub struct Turner {
    pump: Pump,
    rx: ThreadRx<Msg>,
    enders: Vec<Option<ThreadTx<End>>>,
    ring_lost: Vec<(Option<Arc<AtomicU64>>, u64)>,
    padded_ms: u64,
    blocks_stat: Counter,
    padded_ms_stat: Counter,
    sink: Box<dyn FnMut(Block) + Send>,
    notice: Box<dyn FnMut(Notice) + Send>,
    now_ms: Arc<dyn Fn() -> u64 + Send + Sync>,
    stop: Arc<AtomicBool>,
    over: Arc<AtomicBool>,
    attached: usize,
    blocks: Vec<Block>,
    rebuild: Vec<(usize, &'static str)>,
}

impl Turner {
    fn check_ring_lost(&mut self, i: usize) {
        if let Some((Some(counter), seen)) = self.ring_lost.get_mut(i) {
            let now = counter.load(Relaxed);
            let delta = now.saturating_sub(*seen);
            if delta > 0 {
                *seen = now;
                warn!("capture.ring.lost", source = i, samples = delta);
            }
        }
    }

    /// Takes the news that has come (waiting up to `wait` for the first), steps the pump at
    /// the clock's time, and delivers what is whole. `false`: it has stopped.
    pub fn turn(&mut self, wait: Duration) -> bool {
        if self.over.load(Relaxed) {
            return false;
        }
        let mut stop = self.stop.load(Relaxed);
        let wait = if stop { Duration::ZERO } else { wait };
        // All news first, in order: what was whole at a stop is still delivered.
        let mut first = match self.rx.recv_timeout(wait) {
            Ok(msg) => Some(msg),
            Err(RecvTimeoutError::Timeout) => None,
            // Only after a `Stop`, which the `Capture` sends before it lets go of its sender.
            Err(RecvTimeoutError::Disconnected) => Some(Msg::Stop),
        };
        while let Some(msg) = first.take().or_else(|| self.rx.try_recv().ok()) {
            match msg {
                Msg::Feed(i, feed, ender) => {
                    self.check_ring_lost(i);
                    let lost = feed.lost.clone();
                    self.pump.attach(i, *feed, (self.now_ms)());
                    self.enders[i] = Some(ender);
                    if let Some(slot) = self.ring_lost.get_mut(i) {
                        *slot = (Some(lost), 0);
                    }
                    self.attached += 1;
                }
                Msg::Notice(heard) => (self.notice)(heard),
                Msg::Pause(paused, at) => {
                    self.pump.pause(paused, at);
                    info!("capture.pause", paused = paused);
                }
                Msg::Stop => stop = true,
            }
        }
        if self.stop.load(Relaxed) {
            stop = true;
        }
        let alive = self.pump.step((self.now_ms)(), &mut self.blocks, &mut self.rebuild);
        let padded_now = self.pump.padded_ms();
        let padded_delta = padded_now.saturating_sub(self.padded_ms);
        if padded_delta > 0 {
            self.padded_ms = padded_now;
            self.padded_ms_stat.add(padded_delta);
            warn!("capture.pad", ms = padded_delta);
        }
        for i in 0..self.ring_lost.len() {
            self.check_ring_lost(i);
        }
        let delivered = self.blocks.len() as u64;
        if delivered > 0 {
            self.blocks_stat.add(delivered);
        }
        self.blocks.drain(..).for_each(&mut self.sink);
        for (i, why) in self.rebuild.drain(..) {
            if let Some(ender) = self.enders[i].take() {
                let _ = ender.offer(End::Retry(why)); // dropped: full means a break is already queued; closed means source ended
            }
        }
        if !alive {
            error!("capture.end", why = "asleep");
            (self.notice)(Notice::Ended);
            stop = true;
        }
        if stop {
            self.over.store(true, Relaxed);
        }
        !stop
    }

    /// How many devices have been handed to the pump so far.
    pub fn attached(&self) -> usize {
        self.attached
    }
}

/// A turner let go of is a pump that is over, stopped or not: the sources' threads end.
impl Drop for Turner {
    fn drop(&mut self) {
        self.over.store(true, Relaxed);
    }
}

/// A capture under way, as whoever started it holds it. Dropped, it stops.
pub trait Hearing: Send {
    fn pause(&self);
    fn resume(&self);

    /// The person chose another microphone while this runs. `false`: this capture has no
    /// microphone it can change, and carries on as it was.
    fn choose_mic(&self, _device: Option<String>) -> bool {
        false
    }
}

/// Receives 100 ms blocks in order on the capture's clock.
pub type Sink = Box<dyn FnMut(Block) + Send>;

/// Receives lifecycle notices from a running capture.
pub type Tell = Box<dyn FnMut(Notice) + Send>;

/// How sound is heard: opens a capture for `Source`, delivering blocks to `Sink` and notices to
/// `Tell`. Replaced by a fake microphone in tests.
pub type Hear = Arc<
    dyn Fn(Source, &'static Format, Sink, Tell, &Stats) -> Result<Box<dyn Hearing>, End>
        + Send
        + Sync,
>;

/// A running capture: the pump, or the file's reader. Dropped, it delivers what is whole and
/// joins that one thread; the sources' threads let their devices go on their own.
pub struct Capture {
    tx: ThreadTx<Msg>,
    stop: Arc<AtomicBool>,
    now_ms: Arc<dyn Fn() -> u64 + Send + Sync>,
    thread: Option<thread::JoinHandle<()>>,
    turns: Vec<Arc<AtomicU64>>,
    mic: Option<(usize, Chosen)>,
}

impl Capture {
    /// Blocks and notices arrive on the capture's thread, in order and without holes. The
    /// sink must not block for long: two seconds, and audio is lost. Devices are opened behind
    /// this call; what goes wrong there is a notice. A file that cannot be read is refused here.
    pub fn start(
        source: Source,
        format: &'static Format,
        policy: GapPolicy,
        stats: &Stats,
        sink: impl FnMut(Block) + Send + 'static,
        notice: impl FnMut(Notice) + Send + 'static,
    ) -> Result<Capture, End> {
        let system = || cpal_source(true, Chosen::default());
        let (opens, chosen) = match source {
            Source::Mic { device } => {
                let chosen = Chosen::new(device);
                (vec![cpal_source(false, chosen.clone())], Some(chosen))
            }
            Source::System => (vec![system()], None),
            Source::Both { device } => {
                let chosen = Chosen::new(device);
                (vec![cpal_source(false, chosen.clone()), system()], Some(chosen))
            }
            Source::File(path) => {
                let decoder = file::Decoder::open(&path)?;
                let (tx, rx) = queue::threads(stats, "capture.file", FILE_MAIL_MSGS, Full::Drop);
                let stop = Arc::new(AtomicBool::new(false));
                let stop_file = stop.clone();
                let thread = supervise::thread("capture.file", move || {
                    file::run(decoder, &rx, &stop_file, sink, notice);
                });
                return Ok(Capture {
                    tx,
                    stop,
                    now_ms: Arc::new(wall_ms),
                    thread: Some(thread),
                    turns: Vec::new(),
                    mic: None,
                });
            }
        };
        let wide = format.wide().then_some(format.rate_hz);
        let (mut capture, turner) =
            Self::by_hand_at(opens, policy, wide, stats, wall_ms, sink, notice);
        if let Some(chosen) = chosen {
            capture.mic_at(0, chosen);
        }
        capture.turn_on(turner);
        Ok(capture)
    }

    fn turn_on(&mut self, mut turner: Turner) {
        self.thread = Some(supervise::thread("capture.pump", move || {
            while turner.turn(Duration::from_millis(TICK_MS)) {}
        }));
    }

    /// The same capture over any sources and any clock, its pump turned on a thread of its own.
    pub fn with(
        opens: Vec<Open>,
        policy: GapPolicy,
        stats: &Stats,
        now_ms: impl Fn() -> u64 + Send + Sync + 'static,
        sink: impl FnMut(Block) + Send + 'static,
        notice: impl FnMut(Notice) + Send + 'static,
    ) -> Capture {
        let (mut capture, turner) = Self::by_hand(opens, policy, stats, now_ms, sink, notice);
        capture.turn_on(turner);
        capture
    }

    /// The same capture, with no pump thread: whoever holds the `Turner` turns it. Dropped,
    /// the capture sets the stop flag and offers `Stop`; the next turn takes it and returns `false`.
    pub fn by_hand(
        opens: Vec<Open>,
        policy: GapPolicy,
        stats: &Stats,
        now_ms: impl Fn() -> u64 + Send + Sync + 'static,
        sink: impl FnMut(Block) + Send + 'static,
        notice: impl FnMut(Notice) + Send + 'static,
    ) -> (Capture, Turner) {
        Self::by_hand_at(opens, policy, None, stats, now_ms, sink, notice)
    }

    /// As [`Capture::by_hand`], keeping every source at `wide_hz` as well (`Pump::at`).
    pub fn by_hand_at(
        opens: Vec<Open>,
        policy: GapPolicy,
        wide_hz: Option<u32>,
        stats: &Stats,
        now_ms: impl Fn() -> u64 + Send + Sync + 'static,
        sink: impl FnMut(Block) + Send + 'static,
        notice: impl FnMut(Notice) + Send + 'static,
    ) -> (Capture, Turner) {
        let now_ms: Arc<dyn Fn() -> u64 + Send + Sync> = Arc::new(now_ms);
        let over = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = queue::threads(stats, "capture.pump", PUMP_MAIL_MSGS, Full::Wait);
        let drop_tx = tx.with(Full::Drop);
        let count = opens.len();
        let (pump, enders) = (Pump::at(count, policy, wide_hz), vec![None; count]);
        let turns: Vec<_> = (0..count).map(|_| Arc::new(AtomicU64::new(0))).collect();
        for (i, open) in opens.into_iter().enumerate() {
            let (now_ms, tx, stats, over, turn) =
                (now_ms.clone(), tx.clone(), stats.clone(), over.clone(), turns[i].clone());
            let name = SOURCE_THREADS.get(i).copied().unwrap_or("capture.source.extra");
            // Not joined: a device call can hang in the OS, and stop must never wait on it; the
            // thread watches `over` and exits on its own.
            supervise::thread(name, move || hold(i, open, &*now_ms, &tx, &stats, &over, &turn));
        }
        let turner = Turner {
            pump,
            rx,
            enders,
            ring_lost: vec![(None, 0); count],
            padded_ms: 0,
            blocks_stat: stats.counter("capture.blocks"),
            padded_ms_stat: stats.counter("capture.padded_ms"),
            sink: Box::new(sink),
            notice: Box::new(notice),
            now_ms: now_ms.clone(),
            stop: stop.clone(),
            over,
            attached: 0,
            blocks: Vec::new(),
            rebuild: Vec::new(),
        };
        (Capture { tx: drop_tx, stop, now_ms, thread: None, turns, mic: None }, turner)
    }

    /// Says which source is the microphone `choose_mic` changes: the one in `slot`, whose
    /// `Open` reads `chosen` each time it opens.
    pub fn mic_at(&mut self, slot: usize, chosen: Chosen) {
        self.mic = Some((slot, chosen));
    }

    /// The person chose another microphone: the source that holds one opens it at once and
    /// lets the old one go when the new one is heard; the other sources are left alone.
    /// Choosing the one already chosen changes nothing. `false`: no source here has a
    /// microphone to change (computer sound alone, or a file).
    pub fn choose_mic(&self, device: Option<String>) -> bool {
        let Some((chosen, turn)) =
            self.mic.as_ref().and_then(|(slot, chosen)| Some((chosen, self.turns.get(*slot)?)))
        else {
            return false;
        };
        if chosen.replace(device) {
            turn.fetch_add(1, Relaxed);
        }
        true
    }

    /// Paused, the sources stay open, nothing is delivered, and the clock stands from now.
    pub fn pause(&self) {
        let _ = self.tx.offer(Msg::Pause(true, (self.now_ms)())); // dropped: a pump that takes no messages is seen by the Capture mark
    }

    pub fn resume(&self) {
        let _ = self.tx.offer(Msg::Pause(false, (self.now_ms)())); // dropped: a pump that takes no messages is seen by the Capture mark
    }

    /// Delivers what is whole and joins the one thread. Nothing here waits for a device.
    pub fn stop(self) {}
}

impl Hearing for Capture {
    fn pause(&self) {
        Capture::pause(self);
    }

    fn resume(&self) {
        Capture::resume(self);
    }

    fn choose_mic(&self, device: Option<String>) -> bool {
        Capture::choose_mic(self, device)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        let _ = self.tx.offer(Msg::Stop); // dropped: stop flag is set; offer only wakes a waiting pump early
        if let Some(thread) = self.thread.take() {
            let _ = thread.join(); // dropped: Drop cannot propagate a panic; supervise::thread logs it
        }
    }
}
