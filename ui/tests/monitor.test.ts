import { describe, expect, it } from 'vitest';
import { InputMonitor, captionState, dbfs, barScale, waveLevel } from '../src/bus/monitor';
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
