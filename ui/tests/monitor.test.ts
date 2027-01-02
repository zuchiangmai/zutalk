import { describe, expect, it } from 'vitest';
import { InputMonitor, captionState, dbfs, barScale, waveLevel } from '../src/bus/monitor';
import {
  METER_CLIP_DB, METER_FLOOR_DB, METER_LOUD_DB, METER_LOW_DB, METER_SAMPLE_MS,
  meterPosition, meterReadout, meterSettled, meterTarget, meterVerdict, restingMeter, stepMeter,
} from '../src/bus/monitor';
import type { Frame } from '$proto/Frame';

const live = { is: 'Recording' } as const;
const frame = (t_audio: number, text: string): Frame => ({
  t_audio,
  columns: [{ language: 'en', lines: [], rate: 1, health: { is: 'Live' },
    tail: { speaker: '1', text, units: [] } }],
});

describe('input and caption activity', () => {
  it('shows soft syllables on the live wave without treating them as speech in a recording', () => {
    const rest = barScale(0);
    expect(waveLevel(31)).toBe(rest);
    expect(waveLevel(43)).toBeGreaterThan(rest);
    expect(waveLevel(43)).toBeLessThan(waveLevel(64));
    expect(waveLevel(64)).toBeLessThan(waveLevel(81));
    expect(waveLevel(167)).toBe(barScale(167));
    expect(waveLevel(32_768)).toBe(1);
    const monitor = new InputMonitor('a');
    for (let at_ms = 100; at_ms <= 2000; at_ms += 100) {
      monitor.level({ at_ms, rms: 64, peak: 223 }, live);
    }
    expect(monitor.read().quiet).toBe(true);
    expect(monitor.read().bars.every(height => height === rest)).toBe(true);
  });

  it('scales signed 16 bit samples using a fixed reference', () => {
    expect(dbfs(32768)).toBe(0);
    expect(dbfs(3277)).toBeCloseTo(-20, 1);
    expect(barScale(4)).toBe(barScale(0));
    expect(barScale(800)).toBeLessThan(barScale(8000));
    expect(barScale(8000)).toBeLessThan(1);
  });

  it('requires sustained sound without new words and ignores advancing gap timestamps', () => {
    const m = new InputMonitor('a');
    m.frame(frame(100, 'start'));
    for (let at_ms = 100; at_ms <= 20_000; at_ms += 100) {
      m.frame(frame(at_ms, 'start'));
      m.level({ at_ms, rms: 2400, peak: 6000 }, live);
    }
    expect(m.read().review).toBe(false);
    m.frame(frame(20100, '…'));
    m.level({ at_ms: 20100, rms: 3000, peak: 8000 }, live);
    expect(m.read().review).toBe(true);
    expect(m.finish().bins[1].review).toBe(true);
    m.frame(frame(20200, 'more'));
    m.level({ at_ms: 20200, rms: 3000, peak: 8000 }, live);
    expect(m.read().review).toBe(false);
    expect(m.finish().bins.at(-1)?.words).toBe(true);
  });

  it('excludes quiet, paused, unsampled, disabled and disconnected intervals from warnings', () => {
    const m = new InputMonitor('a');
    for (let at_ms = 100; at_ms <= 30_000; at_ms += 100) {
      m.level({ at_ms, rms: 12, peak: 60 }, live);
    }
    expect(m.read().quiet).toBe(true);
    for (let at_ms = 30_100; at_ms <= 48_000; at_ms += 100) {
      m.level({ at_ms, rms: 800, peak: 900 }, live);
    }
    m.pause();
    m.level({ at_ms: 48_100, rms: 800, peak: 900 }, live);
    m.level({ at_ms: 80_000, rms: 800, peak: 900 }, live);
    expect(m.read().review).toBe(false);
    for (const why of ['captions.off', 'file', 'captions.no_key', 'captions.quota', 'captions.quota.daily']) {
      expect(captionState({ is: 'AudioOnly', why }, m.read())).toBe('off');
    }
    const lost = { is: 'AudioOnly', why: 'silent' } as const;
    m.level({ at_ms: 80_100, rms: 16000, peak: 24000 }, lost);
    expect(captionState(lost, m.read())).toBe('lost');
    expect(m.finish().bins.at(-1)?.lost).toBe(true);
    expect(m.finish().bins[65].seen).toBe(false);
    expect(m.finish().bins.some(b => b.review)).toBe(false);
  });

  it.each(['quota', 'quota.daily', 'keys.quota', 'keys.quota.daily'])(
    'keeps a %s interruption distinct from starting with captions off', why => {
      const m = new InputMonitor('meeting');
      const status = { is: 'AudioOnly', why } as const;
      m.level({ at_ms: 1000, rms: 350, peak: 900 }, status);
      expect(captionState(status, m.read())).toBe('lost');
      expect(m.finish().bins[0]).toMatchObject({ lost: true, off: false, seen: true });
    },
  );

  it('waits for input before inferring silence at start and after a pause', () => {
    const m = new InputMonitor('resume');
    expect(m.read().quiet).toBe(false);
    m.level({ at_ms: 100, rms: 0, peak: 0 }, live);
    expect(m.read().quiet).toBe(true);
    m.pause();
    expect(m.read()).toMatchObject({ sampled: false, quiet: false });
    m.level({ at_ms: 200, rms: 340, peak: 400 }, live);
    expect(m.read()).toMatchObject({ sampled: true, quiet: false });
  });

  it('does not turn isolated taps into sustained sound', () => {
    const m = new InputMonitor('taps');
    for (let at_ms = 100; at_ms <= 30_000; at_ms += 100) {
      m.level({ at_ms, rms: at_ms % 1000 === 0 ? 3000 : 0, peak: 4000 }, live);
    }
    expect(m.read().review).toBe(false);
  });

  it('bounds hours of data and preserves brief outages while merging bins', () => {
    const m = new InputMonitor('a');
    for (let i = 1; i <= 7200; i++) {
      m.level({ at_ms: i * 1000, rms: 4, peak: 40 },
        i === 40 ? { is: 'AudioOnly', why: 'silent' } : live);
    }
    const result = m.finish();
    expect(result.bins.length).toBeLessThanOrEqual(240);
    expect(result.bins.some(b => b.lost)).toBe(true);
    expect(result.duration).toBe(7_200_000);
    expect(m.read().bars).toHaveLength(18);
  });
});

describe('the input meter scale and motion', () => {
  const speech = meterTarget({ rms: 2067, peak: 11_627 });
  const run = (from = restingMeter(), to = speech, ms = 1000, stepMs = 16) => {
    let at = from;
    for (let spent = 0; spent < ms; spent += stepMs) at = stepMeter(at, to, stepMs);
    return at;
  };

  it('maps dB evenly from the floor to full scale, with ordinary speech in the upper middle', () => {
    expect(meterPosition(METER_FLOOR_DB)).toBe(0);
    expect(meterPosition(-200)).toBe(0);
    expect(meterPosition(0)).toBe(1);
    expect(meterPosition(6)).toBe(1);
    expect(meterPosition(-30)).toBeCloseTo(0.5, 5);
    expect(meterPosition(-12)).toBeCloseTo(0.8, 5);
    expect(meterPosition(METER_LOW_DB)).toBeLessThan(meterPosition(-30));
    expect(meterPosition(METER_LOUD_DB)).toBeGreaterThan(meterPosition(-12));
    expect(speech.level).toBeCloseTo(-24, 1);
    expect(speech.peak).toBeCloseTo(-9, 1);
    expect(meterTarget({ rms: 2067, peak: 0 }).peak).toBe(speech.level);
    expect(meterTarget({ rms: 0, peak: 0 })).toEqual({ level: METER_FLOOR_DB, peak: METER_FLOOR_DB });
  });

  it('rises within a sample, falls slowly and is continuous between samples', () => {
    const risen = stepMeter(restingMeter(), speech, METER_SAMPLE_MS);
    expect(risen.level).toBeGreaterThan(-29);
    expect(risen.steady).toBe(speech.level);
    const silence = meterTarget({ rms: 0, peak: 0 });
    let at = run();
    let last = at.level;
    for (let frame = 0; frame < 6; frame++) {
      at = stepMeter(at, silence, 16);
      expect(last - at.level).toBeGreaterThan(0);
      expect(last - at.level).toBeLessThan(2);
      last = at.level;
    }
    expect(stepMeter(run(), silence, METER_SAMPLE_MS).level).toBeGreaterThan(-35);
    expect(run(run(), silence, 3000).level).toBeLessThan(-59);
  });

  it('holds the peak, then lets it fall, and never below the current peak', () => {
    const quiet = meterTarget({ rms: 300, peak: 900 });
    const held = run(run(), quiet, 1000);
    expect(held.peak).toBe(speech.peak);
    const falling = run(held, quiet, 1000);
    expect(falling.peak).toBeLessThan(speech.peak - 10);
    expect(falling.peak).toBeGreaterThan(quiet.peak);
    expect(run(held, quiet, 6000).peak).toBe(quiet.peak);
    expect(stepMeter(falling, speech, 16).peak).toBe(speech.peak);
  });

  it('judges and reads the steady level, so a gap between words changes neither', () => {
    const talking = run();
    expect(meterReadout(talking)).toBe(-24);
    expect(meterVerdict(talking)).toBe('good');
    const gap = run(talking, meterTarget({ rms: 100, peak: 300 }), 300);
    expect(meterVerdict(gap)).toBe('good');
    expect(meterReadout(gap)).toBe(-24);
    expect(meterReadout(run(gap, meterTarget({ rms: 100, peak: 300 }), 6000))).toBeLessThan(-45);
    expect(meterVerdict(run(restingMeter(), meterTarget({ rms: 200, peak: 500 })))).toBe('low');
    expect(meterVerdict(run(restingMeter(), meterTarget({ rms: 60, peak: 90 })))).toBe('silent');
    expect(meterVerdict(run(restingMeter(), meterTarget({ rms: 18_000, peak: 24_000 })))).toBe('loud');
    const clipped = run(restingMeter(), meterTarget({ rms: 2067, peak: 32_768 }));
    expect(clipped.peak).toBeGreaterThanOrEqual(METER_CLIP_DB);
    expect(meterVerdict(clipped)).toBe('loud');
    expect(meterReadout(restingMeter())).toBeNull();
    expect(meterVerdict(restingMeter())).toBe('silent');
  });

  it('stops moving once the bar, the number and the peak have arrived', () => {
    expect(meterSettled(restingMeter(), meterTarget({ rms: 0, peak: 0 }))).toBe(true);
    expect(meterSettled(stepMeter(restingMeter(), speech, 16), speech)).toBe(false);
    expect(meterSettled(run(restingMeter(), speech, 2000), speech)).toBe(true);
    const after = run(run(), meterTarget({ rms: 0, peak: 0 }), 500);
    expect(meterSettled(after, meterTarget({ rms: 0, peak: 0 }))).toBe(false);
    expect(meterSettled(run(after, meterTarget({ rms: 0, peak: 0 }), 20_000), meterTarget({ rms: 0, peak: 0 }))).toBe(true);
  });

  it('forwards optional 20ms subframe RMS values on MeterReading and clears them on pause', () => {
    const monitor = new InputMonitor('sub');
    monitor.level({ at_ms: 100, rms: 1200, peak: 3000 }, live);
    expect(monitor.read().subRms).toBeUndefined();
    const sub: [number, number, number, number, number] = [200, 900, 2100, 1400, 500];
    monitor.level({ at_ms: 200, rms: 1200, peak: 3000, sub_rms: sub }, live);
    expect(monitor.read().subRms).toEqual(sub);
    monitor.pause();
    expect(monitor.read().subRms).toBeUndefined();
  });
});
