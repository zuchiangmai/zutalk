//! Pure adaptive voice-activity detector and 15-second memory pre-roll ring for Venue Mode.
//!
//! All time values (`now_ms`, `local_min`) and audio samples arrive as explicit arguments: this
//! module performs zero IO and reads no system clock.

use std::collections::VecDeque;

/// Fixed 15-second memory pre-roll ring (150 × 100 ms blocks) preserving speech onset syllables.
pub const VENUE_PREROLL_BLOCKS: usize = 150;
/// Duration of one 16 kHz capture block in milliseconds.
pub const VAD_BLOCK_MS: u64 = 100;
/// Pre-roll duration in milliseconds corresponding to a full [`VENUE_PREROLL_BLOCKS`] ring.
pub const VENUE_PREROLL_MS: i64 = (VENUE_PREROLL_BLOCKS as i64) * (VAD_BLOCK_MS as i64);
/// Samples in one 20 ms sub-frame at 16 kHz (five sub-frames per 100 ms block).
pub const VAD_SUBFRAME_SAMPLES: usize = 320;
/// Rolling 20 ms sub-frame envelope history (50 frames = 1.0 s, four cycles of 4 Hz speech).
pub const VAD_ENVELOPE_FRAMES: usize = 50;
/// Sliding onset window in 100 ms blocks (50 blocks = 5.0 s).
pub const VAD_OPEN_WINDOW_BLOCKS: usize = 50;
/// Voiced blocks required inside [`VAD_OPEN_WINDOW_BLOCKS`] to open a reel (3.5 s of speech).
pub const VAD_OPEN_VOICED_BLOCKS: usize = 35;
/// Soft-cut threshold (55 minutes) after which >= 1.5 s of silence rotates to a fresh reel.
pub const VENUE_SOFT_CUT_MS: u64 = 3_300_000;
/// Pause duration (1.5 seconds) required to trigger a 55-minute soft reel rotation.
pub const VENUE_SOFT_CUT_SILENCE_MS: u64 = 1_500;
/// Hard-cut ceiling (60 minutes) forcing a 0 ms-loss reel rotation when speech never pauses.
pub const VENUE_HARD_CUT_MS: u64 = 3_600_000;
/// Continuous silence duration (3 minutes) that auto-seals an active reel back to `Armed`.
pub const VENUE_SILENCE_SEAL_MS: u64 = 180_000;
/// Natural room decay kept after the last voiced block when auto-sealing on silence (5 seconds).
pub const VENUE_TAIL_DECAY_MS: u64 = 5_000;
/// Maximum silent blocks held past [`VENUE_TAIL_DECAY_MS`] before 3-minute auto-seal (175 seconds).
pub const VENUE_PENDING_SILENCE_BLOCKS: usize = 1_750;
/// Mid-session silence duration (60 seconds) after which optional live caption streaming pauses.
pub const VENUE_CAPTION_SILENCE_GATE_MS: u64 = 60_000;

/// Lowest dBFS value reported by [`rms_dbfs`] for digital silence or pure DC offset (~16-bit floor).
pub const VAD_LEVEL_FLOOR_DBFS: f32 = -96.0;
/// Lower clamp of the adaptive room noise floor in dBFS.
pub const VAD_FLOOR_MIN_DB: f32 = -72.0;
/// Upper clamp of the adaptive room noise floor in dBFS.
pub const VAD_FLOOR_MAX_DB: f32 = -28.0;
/// Default initial room noise-floor estimate in dBFS before ambient settling.
pub const VAD_FLOOR_INIT_DB: f32 = -56.0;
/// Required SNR above `floor_db` to classify a block as voiced onset (+9.0 dB).
pub const VAD_SNR_OPEN_DB: f32 = 9.0;
/// Required SNR above `floor_db` to sustain voiced state while already capturing (+6.0 dB).
pub const VAD_SNR_HOLD_DB: f32 = 6.0;
/// Minimum 1.0 s 20 ms-envelope modulation depth (p90 − p10 in dB) rejecting steady AC/fan noise.
pub const VAD_MIN_MODULATION_DB: f32 = 3.0;
/// Maximum intra-block 20 ms sub-frame spread (dB) considered unmodulated steady ambient on boot.
const VAD_STEADY_BOOT_SPREAD_DB: f32 = 2.5;
/// Fast downward noise-floor tracking step per 100 ms block (10.0 dB/s).
pub const VAD_FLOOR_DOWN_DB_PER_BLOCK: f32 = 1.0;
/// Slow upward noise-floor creep per 100 ms block on non-speech ambient sound (0.5 dB/s).
pub const VAD_FLOOR_UP_DB_PER_BLOCK: f32 = 0.05;

/// Consecutive quiet 100 ms blocks (3.0 s) before live captions gate audio or refine zeroes interior silence.
pub const SILENCE_GATE_BLOCKS: usize = 30;
/// Duration in milliseconds matching [`SILENCE_GATE_BLOCKS`] (3,000 ms).
pub const SILENCE_GATE_MS: u32 = (SILENCE_GATE_BLOCKS as u32) * (VAD_BLOCK_MS as u32);
/// Quiet margin blocks (300 ms) retained as pre-roll on live resume and release/onset padding on refine upload.
pub const SILENCE_PREROLL_BLOCKS: usize = 3;
/// Minimum observed 100 ms blocks (500 ms) before the silence gate may close on cold start.
pub const SILENCE_WARMUP_BLOCKS: usize = 5;
/// Absolute quiet ceiling in dBFS: blocks at or below -70 dBFS (digital silence, mic dither) are
/// always quiet, keeping 12-15 dB of headroom below -55..-58 dBFS soft built-in microphone speech.
pub const SILENCE_ABS_FLOOR_DBFS: f32 = -70.0;
/// Margin above the adaptive room noise floor (4.5 dB): exceeds steady broadband/AC block jitter
/// (~±1.5 dB) while still passing quiet speech sitting +5 dB above steady background noise.
pub const SILENCE_MARGIN_DB: f32 = 4.5;
/// Lower clamp of the silence-gate noise floor (-74.5 dBFS) so `min + margin == SILENCE_ABS_FLOOR_DBFS`.
pub const SILENCE_FLOOR_MIN_DBFS: f32 = SILENCE_ABS_FLOOR_DBFS - SILENCE_MARGIN_DB;
/// Upper clamp of the silence-gate noise floor (-28.0 dBFS, shared with Venue Mode) so steady venue
/// noise up to -28 dBFS is gated while loud speech (-20..-12 dBFS) is never mistaken for room floor.
pub const SILENCE_FLOOR_MAX_DBFS: f32 = VAD_FLOOR_MAX_DB;
/// Conservative initial silence-gate noise floor (-74.5 dBFS) so soft speech at recording start passes.
pub const SILENCE_FLOOR_INIT_DBFS: f32 = SILENCE_FLOOR_MIN_DBFS;
/// Fast downward silence-gate floor recovery per 100 ms block (40.0 dB/s) when loud ambient noise stops.
pub const SILENCE_FLOOR_DOWN_DB_PER_BLOCK: f32 = 4.0;
/// Slow upward silence-gate floor creep per 100 ms block (0.5 dB/s) before steady ambient is confirmed.
pub const SILENCE_FLOOR_UP_SLOW_DB_PER_BLOCK: f32 = VAD_FLOOR_UP_DB_PER_BLOCK;
/// Accelerated upward silence-gate floor adaptation per 100 ms block (4.0 dB/s) after steady jump confirmation.
pub const SILENCE_FLOOR_UP_FAST_DB_PER_BLOCK: f32 = 0.4;
/// Consecutive flat unmodulated blocks (1.0 s after envelope settling) required before fast upward tracking.
pub const SILENCE_FLOOR_ADAPT_BLOCKS: usize = 10;
/// Maximum 1.0 s 20 ms-envelope modulation depth (p90 - p10 in dB) treated as unmodulated steady noise.
pub const SILENCE_STEADY_MODULATION_DB: f32 = 2.5;
/// Floor drop in dB during an open quiet run that invalidates earlier floor-level blocks conservatively.
pub const SILENCE_FLOOR_DROP_RESET_DB: f32 = SILENCE_MARGIN_DB;

/// Minutes in one 24-hour wall day.
const MINUTES_PER_DAY: u16 = 1_440;
/// Milliseconds in one wall minute.
const MS_PER_MIN: i64 = 60_000;
/// Milliseconds in one 24-hour wall day.
const MS_PER_DAY: i64 = 86_400_000;

/// Operating state of the venue voice-activity detector.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Off,
    Quiet,
    Paused,
    Armed,
    Capturing,
}

impl Phase {
    /// True when the OS audio input device must remain physically closed (menu-bar mic light off).
    pub const fn releases_mic(self) -> bool {
        matches!(self, Phase::Off | Phase::Quiet | Phase::Paused)
    }
}

/// Pure policy inputs controlling quiet hours and manual privacy pause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VadGate {
    pub enabled: bool,
    pub quiet_hours_on: bool,
    pub quiet_start_min: u16,
    pub quiet_end_min: u16,
    pub paused_until_ms: Option<i64>,
}

impl Default for VadGate {
    fn default() -> Self {
        Self {
            enabled: false,
            quiet_hours_on: true,
            quiet_start_min: 23 * 60 + 30,
            quiet_end_min: 7 * 60 + 30,
            paused_until_ms: None,
        }
    }
}

/// Computes local minute-of-day (`0..1440`) from UTC epoch `now_ms` and `tz_offset_min` (east > 0).
pub fn local_minute_of_day(now_ms: i64, tz_offset_min: i32) -> u16 {
    let shifted = now_ms.saturating_add(i64::from(tz_offset_min) * MS_PER_MIN);
    (shifted.rem_euclid(MS_PER_DAY) / MS_PER_MIN) as u16
}

/// True when `local_min` (`0..1440`) falls inside `[start_min, end_min)` (handling overnight wrap).
pub fn in_quiet_hours(quiet_on: bool, start_min: u16, end_min: u16, local_min: u16) -> bool {
    if !quiet_on {
        return false;
    }
    let start = start_min % MINUTES_PER_DAY;
    let end = end_min % MINUTES_PER_DAY;
    let cur = local_min % MINUTES_PER_DAY;
    if start == end {
        false
    } else if start < end {
        cur >= start && cur < end
    } else {
        cur >= start || cur < end
    }
}

/// Why an active venue reel was sealed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SealReason {
    Silence,
    SoftCut,
    HardCut,
    SpaceSwitch,
    Manual,
    Paused,
    QuietHours,
    Disabled,
}

impl SealReason {
    /// Stable plain log code for `venue.reel` events.
    pub const fn code(self) -> &'static str {
        match self {
            SealReason::Silence => "silence",
            SealReason::SoftCut => "soft_cut",
            SealReason::HardCut => "hard_cut",
            SealReason::SpaceSwitch => "space_switch",
            SealReason::Manual => "manual",
            SealReason::Paused => "paused",
            SealReason::QuietHours => "quiet_hours",
            SealReason::Disabled => "disabled",
        }
    }
}

/// Deterministic spool operation emitted by [`Vad`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VadOp<B> {
    OpenReel { start_ms: i64, preroll: Vec<B> },
    Append(Vec<B>),
    SealReel { end_ms: i64, reason: SealReason },
}

/// Output of one pure [`Vad`] step or gate check.
#[derive(Debug, Clone, PartialEq)]
pub struct VadOut<B> {
    pub phase: Phase,
    pub voiced: bool,
    pub block_db: f32,
    pub floor_db: f32,
    pub modulation_db: f32,
    pub captions_gate_open: bool,
    pub release_mic: bool,
    pub ops: Vec<VadOp<B>>,
}

struct BlockEnvelope {
    block_db: f32,
    intra_spread_db: f32,
    modulation_db: f32,
    p10_db: f32,
}

/// Shared rolling 20 ms sub-frame envelope and adaptive room noise-floor state used by both
/// Venue Mode [`Vad`] and the adaptive [`SilenceGate`].
#[derive(Debug, Clone)]
struct NoiseFloor {
    floor_db: f32,
    min_db: f32,
    max_db: f32,
    seeded: bool,
    envelope_db: VecDeque<f32>,
}

impl NoiseFloor {
    fn new(init_db: f32, min_db: f32, max_db: f32) -> Self {
        Self {
            floor_db: init_db.clamp(min_db, max_db),
            min_db,
            max_db,
            seeded: false,
            envelope_db: VecDeque::with_capacity(VAD_ENVELOPE_FRAMES),
        }
    }

    fn observe(&mut self, pcm: &[i16]) -> BlockEnvelope {
        let (block_db, sub_dbs, intra_spread_db) = analyze_pcm(pcm);
        for &sub_db in &sub_dbs {
            if self.envelope_db.len() >= VAD_ENVELOPE_FRAMES {
                self.envelope_db.pop_front();
            }
            self.envelope_db.push_back(sub_db);
        }
        let (modulation_db, p10_db) = envelope_modulation_and_p10_db(&self.envelope_db);
        BlockEnvelope { block_db, intra_spread_db, modulation_db, p10_db }
    }

    fn step_down(&mut self, target_db: f32, step_db: f32) {
        self.floor_db = (self.floor_db - step_db).max(target_db).clamp(self.min_db, self.max_db);
    }

    fn step_up(&mut self, target_db: f32, step_db: f32) {
        self.floor_db = (self.floor_db + step_db).min(target_db).clamp(self.min_db, self.max_db);
    }
}

/// Per-block decision emitted by [`SilenceGate::step`] for live captions and refine uploads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SilenceDecision {
    /// True when the block sits at or below `max(floor_db + SILENCE_MARGIN_DB, SILENCE_ABS_FLOOR_DBFS)`.
    pub block_quiet: bool,
    /// True once consecutive quiet blocks reach [`SILENCE_GATE_BLOCKS`] after cold-start warmup.
    pub gated: bool,
    /// True on the exact block that closes the silence gate (`false -> true`).
    pub just_gated: bool,
    /// True on the exact block that reopens the silence gate (`true -> false`).
    pub just_reopened: bool,
    /// True when an open quiet run restarted because the noise floor dropped significantly.
    pub floor_reset: bool,
    /// DC-removed RMS level of this 100 ms block in dBFS.
    pub block_db: f32,
    /// Current adaptive room noise-floor estimate in dBFS.
    pub floor_db: f32,
    /// Active silence threshold in dBFS (`max(floor_db + margin, abs_floor)`).
    pub threshold_db: f32,
}

/// Pure adaptive silence gate shared by live caption streaming (`live::lane`) and whole-session
/// refinement PCM upload (`ai::write`) so both paths agree on quiet vs. speech blocks.
#[derive(Debug, Clone)]
pub struct SilenceGate {
    noise: NoiseFloor,
    observed_blocks: usize,
    quiet_blocks: usize,
    quiet_run_start_floor_db: f32,
    steady_above_blocks: usize,
    gated: bool,
}

impl Default for SilenceGate {
    fn default() -> Self {
        Self::new()
    }
}

impl SilenceGate {
    /// Creates a silence gate with a conservative cold-start noise floor.
    pub fn new() -> Self {
        Self {
            noise: NoiseFloor::new(
                SILENCE_FLOOR_INIT_DBFS,
                SILENCE_FLOOR_MIN_DBFS,
                SILENCE_FLOOR_MAX_DBFS,
            ),
            observed_blocks: 0,
            quiet_blocks: 0,
            quiet_run_start_floor_db: SILENCE_FLOOR_INIT_DBFS,
            steady_above_blocks: 0,
            gated: false,
        }
    }

    /// True while the silence gate is currently closed.
    pub fn is_gated(&self) -> bool {
        self.gated
    }

    /// Current adaptive room noise-floor estimate in dBFS.
    pub fn floor_db(&self) -> f32 {
        self.noise.floor_db
    }

    /// Current active silence threshold in dBFS (`max(floor_db + margin, abs_floor)`).
    pub fn threshold_db(&self) -> f32 {
        (self.noise.floor_db + SILENCE_MARGIN_DB).max(SILENCE_ABS_FLOOR_DBFS)
    }

    /// Classifies one 100 ms 16 kHz mono PCM block and updates the adaptive noise floor and gate state.
    pub fn step(&mut self, pcm: &[i16]) -> SilenceDecision {
        self.observed_blocks = self.observed_blocks.saturating_add(1);
        let env = self.noise.observe(pcm);
        let steady_block = env.intra_spread_db <= VAD_STEADY_BOOT_SPREAD_DB
            && env.modulation_db < SILENCE_STEADY_MODULATION_DB;

        if !self.noise.seeded && steady_block && env.block_db <= SILENCE_FLOOR_MAX_DBFS {
            self.noise.seeded = true;
            self.noise.floor_db =
                env.block_db.clamp(SILENCE_FLOOR_MIN_DBFS, SILENCE_FLOOR_MAX_DBFS);
            self.steady_above_blocks = 0;
        } else {
            let lower_target = env.block_db.min(env.p10_db);
            if lower_target < self.noise.floor_db {
                self.noise.step_down(lower_target, SILENCE_FLOOR_DOWN_DB_PER_BLOCK);
                self.steady_above_blocks = 0;
            } else if steady_block
                && env.block_db <= SILENCE_FLOOR_MAX_DBFS
                && env.block_db > self.noise.floor_db
            {
                self.steady_above_blocks = self.steady_above_blocks.saturating_add(1);
                let step_db = if self.steady_above_blocks >= SILENCE_FLOOR_ADAPT_BLOCKS {
                    SILENCE_FLOOR_UP_FAST_DB_PER_BLOCK
                } else {
                    SILENCE_FLOOR_UP_SLOW_DB_PER_BLOCK
                };
                self.noise.step_up(env.block_db, step_db);
            } else {
                self.steady_above_blocks = 0;
            }
        }

        let threshold_db = self.threshold_db();
        let block_quiet = env.block_db <= threshold_db;
        let prev_gated = self.gated;
        let mut floor_reset = false;

        if block_quiet {
            if self.quiet_blocks == 0 {
                self.quiet_run_start_floor_db = self.noise.floor_db;
                self.quiet_blocks = 1;
            } else if !self.gated
                && self.quiet_run_start_floor_db - self.noise.floor_db
                    >= SILENCE_FLOOR_DROP_RESET_DB
            {
                self.quiet_run_start_floor_db = self.noise.floor_db;
                self.quiet_blocks = 1;
                floor_reset = true;
            } else {
                self.quiet_blocks = self.quiet_blocks.saturating_add(1);
            }
            if !self.gated
                && self.observed_blocks >= SILENCE_WARMUP_BLOCKS
                && self.quiet_blocks >= SILENCE_GATE_BLOCKS
            {
                self.gated = true;
            }
        } else {
            self.quiet_blocks = 0;
            self.gated = false;
        }

        SilenceDecision {
            block_quiet,
            gated: self.gated,
            just_gated: !prev_gated && self.gated,
            just_reopened: prev_gated && !self.gated,
            floor_reset,
            block_db: env.block_db,
            floor_db: self.noise.floor_db,
            threshold_db,
        }
    }
}

/// Pure adaptive noise-floor VAD + 15-second pre-roll state machine.
pub struct Vad<B> {
    phase: Phase,
    noise: NoiseFloor,
    voiced_window: VecDeque<bool>,
    voiced_count: usize,
    preroll: VecDeque<B>,
    pending_silence: VecDeque<B>,
    reel_start_ms: i64,
    written_blocks: u64,
    reel_blocks: u64,
    silence_ms: u64,
}

impl<B> Default for Vad<B> {
    fn default() -> Self {
        Self::new()
    }
}

impl<B> Vad<B> {
    /// Creates a new detector starting in [`Phase::Off`] with default noise floor.
    pub fn new() -> Self {
        Self {
            phase: Phase::Off,
            noise: NoiseFloor::new(VAD_FLOOR_INIT_DB, VAD_FLOOR_MIN_DB, VAD_FLOOR_MAX_DB),
            voiced_window: VecDeque::with_capacity(VAD_OPEN_WINDOW_BLOCKS),
            voiced_count: 0,
            preroll: VecDeque::with_capacity(VENUE_PREROLL_BLOCKS),
            pending_silence: VecDeque::with_capacity(VENUE_PENDING_SILENCE_BLOCKS),
            reel_start_ms: 0,
            written_blocks: 0,
            reel_blocks: 0,
            silence_ms: 0,
        }
    }

    /// Current operating phase.
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Current adaptive room noise-floor estimate in dBFS (`[-72.0, -28.0]`).
    pub fn floor_db(&self) -> f32 {
        self.noise.floor_db
    }

    /// Number of 100 ms blocks currently held in the 15-second pre-roll ring.
    pub fn preroll_len(&self) -> usize {
        self.preroll.len()
    }

    /// Start timestamp (UTC ms) of the currently open reel, when in [`Phase::Capturing`].
    pub fn reel_start_ms(&self) -> Option<i64> {
        (self.phase == Phase::Capturing).then_some(self.reel_start_ms)
    }

    /// Elapsed duration (ms) of the currently open reel, when in [`Phase::Capturing`].
    pub fn reel_elapsed_ms(&self) -> u64 {
        if self.phase == Phase::Capturing { self.reel_blocks * VAD_BLOCK_MS } else { 0 }
    }

    /// Continuous unvoiced duration (ms) observed during [`Phase::Capturing`].
    pub fn silence_ms(&self) -> u64 {
        if self.phase == Phase::Capturing { self.silence_ms } else { 0 }
    }

    /// True while optional live captions should stream audio (`Capturing` with `< 60 s` silence).
    pub fn captions_gate_open(&self) -> bool {
        self.phase == Phase::Capturing && self.silence_ms < VENUE_CAPTION_SILENCE_GATE_MS
    }

    fn written_end_ms(&self) -> i64 {
        self.reel_start_ms.saturating_add((self.written_blocks * VAD_BLOCK_MS) as i64)
    }

    fn clear_armed_buffers(&mut self) {
        self.voiced_window.clear();
        self.voiced_count = 0;
        self.preroll.clear();
        self.pending_silence.clear();
    }

    fn seal_into(&mut self, next_phase: Phase, reason: SealReason, ops: &mut Vec<VadOp<B>>) {
        if self.phase == Phase::Capturing {
            let end_ms = self.written_end_ms();
            ops.push(VadOp::SealReel { end_ms, reason });
        }
        self.reel_blocks = 0;
        self.written_blocks = 0;
        self.silence_ms = 0;
        self.clear_armed_buffers();
        self.phase = next_phase;
    }

    /// Evaluates `gate` at `(now_ms, local_min)` without consuming an audio block (used on 1 Hz
    /// timer ticks, `Pause 30m`, `Resume`, quiet-hours transitions, and settings updates).
    pub fn sync_gate(&mut self, gate: &VadGate, now_ms: i64, local_min: u16) -> VadOut<B> {
        let mut ops = Vec::new();
        let paused = gate.paused_until_ms.is_some_and(|until| now_ms < until);
        let quiet = in_quiet_hours(
            gate.quiet_hours_on,
            gate.quiet_start_min,
            gate.quiet_end_min,
            local_min,
        );

        if !gate.enabled {
            if self.phase != Phase::Off {
                self.seal_into(Phase::Off, SealReason::Disabled, &mut ops);
            }
        } else if paused {
            if self.phase != Phase::Paused {
                self.seal_into(Phase::Paused, SealReason::Paused, &mut ops);
            }
        } else if quiet {
            if self.phase != Phase::Quiet {
                self.seal_into(Phase::Quiet, SealReason::QuietHours, &mut ops);
            }
        } else if self.phase.releases_mic() {
            self.clear_armed_buffers();
            self.phase = Phase::Armed;
        }

        self.snapshot(false, self.noise.floor_db, 0.0, ops)
    }

    /// Seals any active reel for a mid-stream space switch at `now_ms`. When speech is actively
    /// underway (`Capturing` with `<= 5 s` silence), immediately opens a fresh reel at `now_ms`
    /// so zero words are lost; otherwise resets cleanly to `Armed` for the new space.
    pub fn switch_space(&mut self, now_ms: i64) -> VadOut<B> {
        let mut ops = Vec::new();
        match self.phase {
            Phase::Capturing => {
                let end_ms = self.written_end_ms();
                let active_speech = self.silence_ms <= VENUE_TAIL_DECAY_MS;
                ops.push(VadOp::SealReel { end_ms, reason: SealReason::SpaceSwitch });
                self.pending_silence.clear();
                self.clear_armed_buffers();
                if active_speech {
                    let start_ms = now_ms.max(end_ms);
                    self.reel_start_ms = start_ms;
                    self.written_blocks = 0;
                    self.reel_blocks = 0;
                    self.silence_ms = 0;
                    self.phase = Phase::Capturing;
                    ops.push(VadOp::OpenReel { start_ms, preroll: Vec::new() });
                } else {
                    self.reel_blocks = 0;
                    self.written_blocks = 0;
                    self.silence_ms = 0;
                    self.phase = Phase::Armed;
                }
            }
            Phase::Armed => {
                self.clear_armed_buffers();
            }
            Phase::Off | Phase::Quiet | Phase::Paused => {}
        }
        self.snapshot(false, self.noise.floor_db, 0.0, ops)
    }

    /// Manually seals the current capturing reel (`Seal Segment`) and returns to [`Phase::Armed`].
    pub fn manual_seal(&mut self) -> VadOut<B> {
        let mut ops = Vec::new();
        if self.phase == Phase::Capturing {
            self.seal_into(Phase::Armed, SealReason::Manual, &mut ops);
        }
        self.snapshot(false, self.noise.floor_db, 0.0, ops)
    }

    /// Processes one 100 ms 16 kHz mono PCM block ending at `now_ms` (`local_min` in `0..1440`).
    pub fn step(
        &mut self,
        pcm: &[i16],
        payload: B,
        gate: &VadGate,
        now_ms: i64,
        local_min: u16,
    ) -> VadOut<B> {
        let gated = self.sync_gate(gate, now_ms, local_min);
        if self.phase.releases_mic() {
            return gated;
        }
        let mut ops = gated.ops;
        let env = self.noise.observe(pcm);
        let (block_db, modulation_db) = (env.block_db, env.modulation_db);

        if !self.noise.seeded {
            self.noise.seeded = true;
            if env.intra_spread_db <= VAD_STEADY_BOOT_SPREAD_DB && block_db <= VAD_FLOOR_MAX_DB {
                self.noise.floor_db = block_db.clamp(VAD_FLOOR_MIN_DB, VAD_FLOOR_MAX_DB);
            }
        }

        let snr_db = block_db - self.noise.floor_db;
        let modulated = modulation_db >= VAD_MIN_MODULATION_DB;
        let voiced = match self.phase {
            Phase::Capturing => {
                (snr_db >= VAD_SNR_OPEN_DB && modulated)
                    || (snr_db >= VAD_SNR_HOLD_DB && modulation_db >= VAD_MIN_MODULATION_DB * 0.75)
            }
            _ => snr_db >= VAD_SNR_OPEN_DB && modulated,
        };

        if !modulated {
            if block_db < self.noise.floor_db {
                self.noise.step_down(block_db, VAD_FLOOR_DOWN_DB_PER_BLOCK);
            } else if !voiced && block_db > self.noise.floor_db {
                self.noise.step_up(block_db, VAD_FLOOR_UP_DB_PER_BLOCK);
            }
        }

        match self.phase {
            Phase::Armed => {
                if self.preroll.len() >= VENUE_PREROLL_BLOCKS {
                    self.preroll.pop_front();
                }
                self.preroll.push_back(payload);

                if self.voiced_window.len() >= VAD_OPEN_WINDOW_BLOCKS
                    && let Some(oldest) = self.voiced_window.pop_front()
                    && oldest
                {
                    self.voiced_count = self.voiced_count.saturating_sub(1);
                }
                self.voiced_window.push_back(voiced);
                if voiced {
                    self.voiced_count += 1;
                }

                if self.voiced_count >= VAD_OPEN_VOICED_BLOCKS {
                    let preroll: Vec<B> = self.preroll.drain(..).collect();
                    let count = preroll.len() as u64;
                    let start_ms = now_ms - (count * VAD_BLOCK_MS) as i64;
                    self.voiced_window.clear();
                    self.voiced_count = 0;
                    self.pending_silence.clear();
                    self.reel_start_ms = start_ms;
                    self.written_blocks = count;
                    self.reel_blocks = count;
                    self.silence_ms = 0;
                    self.phase = Phase::Capturing;
                    ops.push(VadOp::OpenReel { start_ms, preroll });
                }
            }
            Phase::Capturing => {
                self.reel_blocks += 1;
                if voiced {
                    self.silence_ms = 0;
                    let mut batch: Vec<B> = self.pending_silence.drain(..).collect();
                    batch.push(payload);
                    self.written_blocks += batch.len() as u64;
                    ops.push(VadOp::Append(batch));
                } else {
                    self.silence_ms += VAD_BLOCK_MS;
                    if self.silence_ms <= VENUE_TAIL_DECAY_MS {
                        self.written_blocks += 1;
                        ops.push(VadOp::Append(vec![payload]));
                    } else if self.pending_silence.len() < VENUE_PENDING_SILENCE_BLOCKS {
                        self.pending_silence.push_back(payload);
                    }
                }

                let elapsed_ms = self.reel_blocks * VAD_BLOCK_MS;
                if self.silence_ms >= VENUE_SILENCE_SEAL_MS {
                    self.seal_into(Phase::Armed, SealReason::Silence, &mut ops);
                } else if elapsed_ms >= VENUE_HARD_CUT_MS
                    || (elapsed_ms >= VENUE_SOFT_CUT_MS
                        && self.silence_ms >= VENUE_SOFT_CUT_SILENCE_MS)
                {
                    let reason = if elapsed_ms >= VENUE_HARD_CUT_MS {
                        SealReason::HardCut
                    } else {
                        SealReason::SoftCut
                    };
                    if !self.pending_silence.is_empty() {
                        let tail: Vec<B> = self.pending_silence.drain(..).collect();
                        self.written_blocks += tail.len() as u64;
                        ops.push(VadOp::Append(tail));
                    }
                    let cut_ms = self.written_end_ms();
                    ops.push(VadOp::SealReel { end_ms: cut_ms, reason });
                    self.reel_start_ms = cut_ms;
                    self.written_blocks = 0;
                    self.reel_blocks = 0;
                    self.silence_ms = 0;
                    ops.push(VadOp::OpenReel { start_ms: cut_ms, preroll: Vec::new() });
                }
            }
            Phase::Off | Phase::Quiet | Phase::Paused => {}
        }

        self.snapshot(voiced, block_db, modulation_db, ops)
    }

    fn snapshot(
        &self,
        voiced: bool,
        block_db: f32,
        modulation_db: f32,
        ops: Vec<VadOp<B>>,
    ) -> VadOut<B> {
        VadOut {
            phase: self.phase,
            voiced,
            block_db,
            floor_db: self.noise.floor_db,
            modulation_db,
            captions_gate_open: self.captions_gate_open(),
            release_mic: self.phase.releases_mic(),
            ops,
        }
    }
}

/// DC-removed RMS energy of 16-bit mono PCM samples in dBFS (`[VAD_LEVEL_FLOOR_DBFS, 0.0]`).
pub fn rms_dbfs(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return VAD_LEVEL_FLOOR_DBFS;
    }
    let count = samples.len() as f64;
    let mean = samples.iter().map(|&s| f64::from(s)).sum::<f64>() / count;
    let variance: f64 = samples
        .iter()
        .map(|&s| {
            let centered = (f64::from(s) - mean) / 32_768.0;
            centered * centered
        })
        .sum::<f64>()
        / count;
    let rms = variance.sqrt();
    if rms <= 1e-5 {
        VAD_LEVEL_FLOOR_DBFS
    } else {
        (20.0 * rms.log10() as f32).clamp(VAD_LEVEL_FLOOR_DBFS, 0.0)
    }
}

fn analyze_pcm(pcm: &[i16]) -> (f32, [f32; 5], f32) {
    let block_db = rms_dbfs(pcm);
    if pcm.len() < VAD_SUBFRAME_SAMPLES * 5 {
        return (block_db, [block_db; 5], 0.0);
    }
    let mut subs = [0.0f32; 5];
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    for (i, chunk) in pcm.chunks(VAD_SUBFRAME_SAMPLES).take(5).enumerate() {
        let db = rms_dbfs(chunk);
        subs[i] = db;
        lo = lo.min(db);
        hi = hi.max(db);
    }
    (block_db, subs, (hi - lo).max(0.0))
}

fn envelope_modulation_and_p10_db(history: &VecDeque<f32>) -> (f32, f32) {
    let n = history.len();
    if n < 2 {
        let level = history.front().copied().unwrap_or(VAD_LEVEL_FLOOR_DBFS);
        return (0.0, level);
    }
    let mut sorted: Vec<f32> = history.iter().copied().collect();
    sorted.sort_by(f32::total_cmp);
    let lo_idx = n / 10;
    let hi_idx = (n * 9 / 10).min(n - 1);
    let p10 = sorted[lo_idx];
    let p90 = sorted[hi_idx];
    ((p90 - p10).max(0.0), p10)
}
