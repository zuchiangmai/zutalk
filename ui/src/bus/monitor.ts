import type { Frame } from '$proto/Frame';
import type { OverviewAnchor } from '$proto/OverviewAnchor';
import type { Level } from '$proto/Level';
import type { Status } from '$proto/Status';

const PCM_FULL_SCALE = 32768;
const FLOOR_DB = -60;
/** Same quiet input threshold as the caption sender's silence gate. */
export const QUIET_RMS = 80;
const REVIEW_RMS = 160;
const REVIEW_MS = 20_000;
const QUIET_MS = 1500;
const SAMPLE_GAP_MS = 1200;
const INITIAL_BIN_MS = 1000;
const MAX_BINS = 240;
const REST = 0.2;
/** Last 1.8 seconds at the normal 10 Hz input rate. */
export const LEVEL_BARS_COUNT = 18;

/** dB relative to full-scale signed 16-bit PCM, with a display floor for silence. */
export function dbfs(rms: number) {
  return Math.max(FLOOR_DB, Math.min(0, 20 * Math.log10(Math.max(1, rms) / PCM_FULL_SCALE)));
}

/** Live dots react down to the display floor, including quiet syllables below the caption gate. */
export function waveLevel(rms: number) {
  return REST + (1 - REST) * (1 - dbfs(rms) / FLOOR_DB);
}

/** Fixed gain keeps desktop and venue meters comparable across sessions. */
export function barScale(rms: number) {
  return rms <= QUIET_RMS ? REST : waveLevel(rms);
}

/** The newest block goes on the right. The preceding slots are idle until sampled. */
export function levelBarHeights(level: Level, paused: boolean, previous: number[] = []) {
  const rest = Array<number>(LEVEL_BARS_COUNT).fill(REST);
  return paused ? rest : [...rest, ...previous, barScale(level.rms)].slice(-LEVEL_BARS_COUNT);
}

const DISABLED = new Set(['file', 'captions.off', 'captions.no_key', 'captions.quota', 'captions.quota.daily']);

/** These sources never start a live caption connection. */
export function captionsDisabled(why: string) {
  return DISABLED.has(why);
}

/** Keep caption connectivity independent from sound level. */
export function captionState(status: Status, input: MeterReading) {
  switch (status.is) {
    case 'Paused': return 'paused';
    case 'Connecting': return 'connecting';
    case 'Behind': return 'behind';
    case 'AudioOnly': return captionsDisabled(status.why) ? 'off' : 'lost';
    case 'Recording': return input.review ? 'review' : input.quiet ? 'quiet' : 'live';
  }
}

/** A bounded view of the audio meter, independent of the transcript length. */
export type MeterReading = {
  bars: number[];
  sampled?: boolean;
  quiet: boolean;
  review: boolean;
  at: number;
  rms: number;
};

/** Evidence observed during a time interval. No audio or caption content is retained. */
export type Interval = {
  rms: number;
  seen: boolean;
  words: boolean;
  lost: boolean;
  review: boolean;
  off?: boolean;
  anchor?: OverviewAnchor | null;
};

/** A saved projection or the last live summary when the local index is unavailable. */
export type Overview = {
  id: string;
  take?: number;
  pending?: boolean;
  last_text_ms?: number | null;
  tail_needs_review?: boolean;
  width: number;
  duration: number;
  bins: Interval[];
};

function blank(): Interval {
  return { rms: 0, seen: false, words: false, lost: false, review: false, off: false };
}

function merge(a: Interval, b: Interval): Interval {
  return {
    rms: Math.max(a.rms, b.rms), seen: a.seen || b.seen, words: a.words || b.words,
    lost: a.lost || b.lost, review: a.review || b.review, off: a.off || b.off,
  };
}

/** Consumes capture-clock samples and visible caption changes, never wall-clock ticks. */
export class InputMonitor {
  private bins: Interval[] = [];
  private width = INITIAL_BIN_MS;
  private at = 0;
  private lastSound = -QUIET_MS;
  private lastActive = -QUIET_MS;
  private activeSince: number | null = null;
  private activeMs = 0;
  private sampled = false;
  private review = false;
  private lastText = '';
  private textAt = 0;
  private bars: number[] = [];
  private rms = 0;

  constructor(readonly id: string) {}

  private bin(at: number) {
    while (at > MAX_BINS * this.width) {
      const packed: Interval[] = [];
      for (let i = 0; i < this.bins.length; i += 2) {
        packed.push(merge(this.bins[i], this.bins[i + 1] ?? blank()));
      }
      this.bins = packed;
      this.width *= 2;
    }
    const index = Math.max(0, Math.ceil(at / this.width) - 1);
    while (this.bins.length <= index) this.bins.push(blank());
    return this.bins[index];
  }

  frame(frame: Frame) {
    const text = frame.columns.map(c => (c.tail ?? c.lines.at(-1))?.text.trim())
      .filter(s => s && s !== '…').join('\n');
    if (!text || text === this.lastText || frame.t_audio < this.textAt) return;
    this.lastText = text;
    this.textAt = frame.t_audio;
    if (this.textAt > 0) this.bin(this.textAt).words = true;
    this.resetActivity();
  }

  private resetActivity() {
    this.activeSince = null;
    this.activeMs = 0;
    this.review = false;
  }

  pause() {
    this.resetActivity();
    this.sampled = false;
    this.lastSound = -QUIET_MS;
    this.lastActive = -QUIET_MS;
    this.bars = levelBarHeights({ rms: 0, peak: 0 }, true);
    this.rms = 0;
  }

  level(level: Level, status: Status) {
    const at = level.at_ms;
    if (!at || at <= this.at || status.is === 'Paused') return;
    if (at - this.at > SAMPLE_GAP_MS) this.pause();
    const elapsed = at - this.at;
    const continuing = this.lastActive === this.at;
    this.at = at;
    this.sampled = true;
    this.rms = level.rms;
    this.bars = levelBarHeights(level, false, this.bars);
    const bin = this.bin(at);
    bin.seen = true;
    bin.rms = Math.max(bin.rms, level.rms);
    if (level.rms > QUIET_RMS) this.lastSound = at;
    if (status.is === 'AudioOnly') {
      if (captionsDisabled(status.why)) bin.off = true;
      else bin.lost = true;
    }
    if (status.is !== 'Recording' || at - this.lastActive >= QUIET_MS) this.resetActivity();
    if (status.is === 'Recording' && level.rms >= REVIEW_RMS) {
      if (continuing && this.activeSince !== null) this.activeMs += elapsed;
      this.lastActive = at;
      this.activeSince ??= at;
      if (!this.review && this.activeMs >= REVIEW_MS) {
        for (let t = this.activeSince; t < at; t += this.width) this.bin(t).review = true;
        this.review = true;
      }
    }
    if (this.review) bin.review = true;
  }

  read(): MeterReading {
    return { bars: this.bars, at: this.at, rms: this.rms, sampled: this.sampled,
      quiet: this.sampled && this.at - this.lastSound >= QUIET_MS, review: this.review };
  }

  finish(): Overview {
    const count = Math.ceil(this.at / this.width);
    return { id: this.id, width: this.width, duration: this.at, bins: this.bins.slice(0, count) };
  }
}
