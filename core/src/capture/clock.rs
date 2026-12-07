//! The capture clock, the one clock the app keeps time by. Audio that arrives whenever it
//! likes becomes 100 ms blocks whose position is the recording's time, never behind the wall
//! clock: a source that stalls or restarts leaves a hole, and the hole is silence.

/// Samples per second, every source resampled to it; and in one block, 100 ms of mono.
pub const RATE: u64 = 16_000;
pub const BLOCK: usize = 1_600;

/// 100 ms of audio starting at `t_ms` on the capture clock: 16 kHz mono for the live path,
/// and, when the recording's tier keeps more, the same 100 ms as wide as it was heard.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub t_ms: u32,
    pub pcm: Vec<i16>,
    pub wide: Option<std::sync::Arc<Wide>>,
}

/// The same 100 ms at the tier's rate, one channel per source in the order they were opened
/// (the microphone first), interleaved and in -1..1. Nothing is mixed yet.
#[derive(Debug, Clone, PartialEq)]
pub struct Wide {
    pub rate_hz: u32,
    pub sources: u8,
    pub samples: Vec<f32>,
}

/// What to do when the audio is behind the wall clock: nothing, for sources deliver in
/// bursts; pad this many ms of silence before what just arrived; or end the recording here,
/// for the process was not running (the lid was closed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gap {
    Keep,
    Pad(u32),
    End,
}

/// The wall clock, read here and nowhere else. It keeps counting while the computer sleeps,
/// so a closed lid shows up as a gap, and the gap policy decides what that means.
pub fn wall_ms() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |since| since.as_millis() as u64)
}

/// Decides what a lag of `behind_ms` means. A plain function, so tests can bring their own.
pub type GapPolicy = fn(behind_ms: u64) -> Gap;

/// Up to this much lag is a source delivering in bursts, and is left alone. The price: with a
/// second source that is quiet (a loopback while nothing plays), the mix waits this long, plus
/// up to a block, before it is padded. Provisional decision 3 in `docs/build/DECISIONS.md`.
pub const JITTER_MS: u64 = 300;
/// More lag than this means the process was not running, most likely a closed lid: the
/// recording ends rather than fill the time with silence. Provisional decision 3.
pub const ASLEEP_MS: u64 = 60_000;

/// The policy the app records with.
pub fn wall_clock_policy(behind_ms: u64) -> Gap {
    if behind_ms <= JITTER_MS {
        Gap::Keep
    } else if behind_ms <= ASLEEP_MS {
        Gap::Pad(behind_ms as u32)
    } else {
        Gap::End
    }
}

/// One source's audio on the capture clock at `rate` samples a second, in 100 ms blocks.
pub struct Clock<S = i16> {
    policy: GapPolicy,
    rate: u64,
    origin_ms: Option<u64>, // wall time of the first sample
    blocks: u32,
    pending: Vec<S>,
    padded_ms: u64,
}

/// 100 ms of one source at its clock's rate, starting at `t_ms`.
#[derive(Debug, Clone, PartialEq)]
pub struct Span<S> {
    pub t_ms: u32,
    pub samples: Vec<S>,
}

impl Clock<i16> {
    /// The live path's clock: 16 kHz.
    pub fn new(policy: GapPolicy) -> Self {
        Self::at(RATE, policy)
    }

    /// Audio that finished arriving at wall time `now_ms`. Completed blocks go to `out`.
    /// Returns `false` when the policy ends the recording; nothing is added in that case.
    pub fn push(&mut self, pcm: &[i16], now_ms: u64, out: &mut Vec<Block>) -> bool {
        let mut spans = Vec::new();
        let alive = self.push_spans(pcm, now_ms, &mut spans);
        out.extend(spans.into_iter().map(|span| Block {
            t_ms: span.t_ms,
            pcm: span.samples,
            wide: None,
        }));
        alive
    }

    /// No audio arrived. Call this on a timer so that a stalled source is still padded.
    pub fn tick(&mut self, now_ms: u64, out: &mut Vec<Block>) -> bool {
        self.push(&[], now_ms, out)
    }
}

impl<S: Copy + Default> Clock<S> {
    /// A clock at `rate` samples a second: the same policy and positions as the live path's,
    /// with blocks of a tenth of `rate`.
    pub fn at(rate: u64, policy: GapPolicy) -> Self {
        Self { policy, rate, origin_ms: None, blocks: 0, pending: Vec::new(), padded_ms: 0 }
    }

    /// Total silence milliseconds padded by the gap policy so far.
    pub fn padded_ms(&self) -> u64 {
        self.padded_ms
    }

    fn block(&self) -> usize {
        (self.rate / 10) as usize
    }

    /// As [`Clock::push`], for any rate: completed blocks go to `out` as spans.
    pub fn push_spans(&mut self, pcm: &[S], now_ms: u64, out: &mut Vec<Span<S>>) -> bool {
        let chunk_ms = pcm.len() as u64 * 1000 / self.rate;
        let origin = *self.origin_ms.get_or_insert(now_ms.saturating_sub(chunk_ms));
        let starts_at = now_ms.saturating_sub(origin).saturating_sub(chunk_ms);
        let got_to = self.blocks as u64 * 100 + self.pending.len() as u64 * 1000 / self.rate;
        match (self.policy)(starts_at.saturating_sub(got_to)) {
            Gap::Keep => {}
            Gap::Pad(ms) => {
                self.padded_ms += ms as u64;
                self.take(&vec![S::default(); (ms as u64 * self.rate / 1000) as usize], out);
            }
            Gap::End => return false,
        }
        self.take(pcm, out);
        true
    }

    /// As [`Clock::tick`], for any rate.
    pub fn tick_spans(&mut self, now_ms: u64, out: &mut Vec<Span<S>>) -> bool {
        self.push_spans(&[], now_ms, out)
    }

    fn take(&mut self, pcm: &[S], out: &mut Vec<Span<S>>) {
        let block = self.block();
        self.pending.extend_from_slice(pcm);
        while self.pending.len() >= block {
            out.push(Span {
                t_ms: self.blocks * 100,
                samples: self.pending.drain(..block).collect(),
            });
            self.blocks += 1;
        }
    }
}
