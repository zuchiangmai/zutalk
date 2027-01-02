/** @vitest-environment jsdom */
export const LISTEN_SUITE = true;

import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Query } from '$proto/Query';
import type { QueryReply } from '$proto/QueryReply';
import type { Said } from '$proto/Said';
import { EMPTY, MOCK_LISTEN_FAULTS, mockBus } from '../dev/mock';
import { type Bus, resetChannel, startBus } from '../src/bus/channel';
import {
  attachListen,
  type AudioOut,
  decodePcm,
  LISTEN_KEPT_STRETCHES,
  LISTEN_SKIP_MS,
  LISTEN_STRETCH_MS,
  LISTEN_TICK_MS,
  listenSource,
  pauseListen,
  playListen,
  releaseListen,
  seekListen,
  setAudioOut,
  skipListen,
  toggleListen,
} from '../src/bus/listen';
import { ui } from '../src/bus/words';
import { heardLineAt, ReaderPage } from '../src/pages/ReaderPage';
import { TranscriptList } from '../src/pages/TranscriptList';
import { installDomMocks } from './dom';

type Started = { frames: number; rateHz: number; whenS: number; offsetS: number; stopped: boolean };

function fakeOut() {
  const started: Started[] = [];
  const seen = { clock: 0, opened: 0, closed: 0, resting: false };
  const open = (): AudioOut => {
    seen.opened++;
    return {
      now: () => seen.clock,
      start(pcm, rateHz, whenS, offsetS) {
        const sound = { frames: pcm.length, rateHz, whenS, offsetS, stopped: false };
        started.push(sound);
        return { stop: () => void (sound.stopped = true) };
      },
      wake: () => void (seen.resting = false),
      rest: () => void (seen.resting = true),
      close: () => void seen.closed++,
    };
  };
  return { started, seen, open };
}

const silence = (ms: number) => btoa('\0'.repeat(ms * 32));

function stretchBus(lengthMs: number, answer?: (stretch: number) => Promise<void> | void) {
  const asked: number[] = [];
  const bus: Bus = {
    async send() {},
    async query(q: Query): Promise<QueryReply> {
      if (q.view !== 'Listen') return { version: 1, value: { view: 'Glossary', data: [] } };
      asked.push(q.stretch);
      await answer?.(q.stretch);
      const from_ms = Math.min(lengthMs, q.stretch * LISTEN_STRETCH_MS);
      const pcm = silence(Math.min(lengthMs, from_ms + LISTEN_STRETCH_MS) - from_ms);
      return { version: 1, value: { view: 'Listen', data: {
        id: q.id, stretch: q.stretch, from_ms, length_ms: lengthMs, rate_hz: 16_000, pcm,
      } } };
    },
    listen(on) {
      on({ kind: 'State', is: EMPTY });
      return () => {};
    },
  };
  return { asked, bus };
}

let restoreDom: () => void = () => {};
let stopBus: () => void = () => {};

beforeEach(() => {
  restoreDom = installDomMocks({ viewportWidth: 800, viewportHeight: 600, reducedMotion: true });
  resetChannel();
  ui.lang = 'en';
});

afterEach(() => {
  setAudioOut(null);
  vi.useRealTimers();
  stopBus();
  stopBus = () => {};
  cleanup();
  resetChannel();
  restoreDom();
});

describe('playback engine', () => {
  const tick = (ms = LISTEN_TICK_MS) => vi.advanceTimersByTimeAsync(ms);

  it('decodes little-endian 16-bit samples', () => {
    const pcm = decodePcm(btoa(String.fromCharCode(0x00, 0x00, 0x00, 0x40, 0x00, 0x80, 0xff, 0x7f)));
    expect([...pcm]).toEqual([0, 0.5, -1, 32_767 / 32_768]);
    expect(decodePcm('').length).toBe(0);
  });

  it('plays stretch after stretch without a gap and keeps a bounded amount of a two-hour recording', async () => {
    vi.useFakeTimers();
    const out = fakeOut();
    setAudioOut(out.open);
    const { asked, bus } = stretchBus(7_200_000);
    stopBus = startBus(bus);
    attachListen('long', 7_200_000);
    expect(listenSource.getSnapshot()).toMatchObject({ id: 'long', status: 'idle', at: 0 });
    expect(out.seen.opened).toBe(0);

    playListen();
    expect(listenSource.getSnapshot().status).toBe('loading');
    await tick();
    expect(asked[0]).toBe(0);
    expect(listenSource.getSnapshot().status).toBe('playing');
    expect(out.started).toHaveLength(1);
    expect(out.started[0]).toMatchObject({ frames: 160_000, rateHz: 16_000, offsetS: 0 });
    const lead = out.started[0].whenS;

    for (let second = 1; second <= 55; second++) {
      out.seen.clock = second;
      await tick();
    }
    expect(asked).toEqual([0, 1, 2, 3, 4, 5, 6]);
    expect(out.started.map(s => Math.round((s.whenS - lead) * 1000))).toEqual([0, 10_000, 20_000, 30_000, 40_000, 50_000]);
    expect(Math.round(listenSource.getSnapshot().at / 1000)).toBe(55);

    seekListen(3_604_000);
    await tick();
    expect(asked.slice(7)).toEqual([360, 361]);
    expect(out.started.slice(0, 6).every(s => s.stopped)).toBe(true);
    expect(out.started.slice(6)).toHaveLength(1);
    expect(out.started[6]).toMatchObject({ offsetS: 4, stopped: false });
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'playing', at: 3_604_000 });
    expect(LISTEN_KEPT_STRETCHES).toBeLessThanOrEqual(3);
  });

  it('pauses in place, skips, resumes, ends at the end and starts over', async () => {
    vi.useFakeTimers();
    const out = fakeOut();
    setAudioOut(out.open);
    stopBus = startBus(stretchBus(12_000).bus);
    attachListen('short', 12_000);
    toggleListen();
    await tick();
    const lead = out.started[0].whenS;
    out.seen.clock = lead + 3;
    await tick();
    pauseListen();
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'paused', at: 3_000 });
    expect(out.started[0].stopped).toBe(true);
    expect(out.seen.resting).toBe(true);

    skipListen(LISTEN_SKIP_MS);
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'paused', at: 8_000 });
    skipListen(-60_000);
    expect(listenSource.getSnapshot().at).toBe(0);
    seekListen(8_000);

    toggleListen();
    await tick();
    expect(out.seen.resting).toBe(false);
    expect(out.started.at(-2)).toMatchObject({ frames: 160_000, offsetS: 8, stopped: false });
    expect(out.started.at(-1)).toMatchObject({ frames: 32_000, offsetS: 0, stopped: false });
    expect(out.started.at(-1)!.whenS - out.started.at(-2)!.whenS).toBeCloseTo(2);
    out.seen.clock += 5;
    await tick();
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'paused', at: 12_000 });

    toggleListen();
    await tick();
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'playing', at: 0 });
  });

  it('waits when the next stretch is late and goes on from the same place', async () => {
    vi.useFakeTimers();
    const out = fakeOut();
    setAudioOut(out.open);
    let late: () => void = () => {};
    const { bus } = stretchBus(40_000, stretch =>
      stretch === 1 ? new Promise<void>(resolve => (late = resolve)) : undefined);
    stopBus = startBus(bus);
    attachListen('slow', 40_000);
    playListen();
    await tick();
    out.seen.clock = 11;
    await tick();
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'loading', at: 10_000 });
    out.seen.clock = 14;
    await tick();
    expect(listenSource.getSnapshot().at).toBe(10_000);
    late();
    await tick();
    expect(listenSource.getSnapshot().status).toBe('playing');
    expect(out.started.at(-1)).toMatchObject({ offsetS: 0 });
    expect(out.started.at(-1)!.whenS).toBeGreaterThan(14);
  });

  it('reports a failed read with its code, retries, and releases everything', async () => {
    vi.useFakeTimers();
    const out = fakeOut();
    setAudioOut(out.open);
    let broken = true;
    const { asked, bus } = stretchBus(30_000, () => {
      if (broken) throw 'listen.read';
    });
    stopBus = startBus(bus);
    attachListen('a', 30_000);
    playListen(12_000);
    await tick();
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'error', error: 'listen.read', at: 12_000 });
    expect(out.started).toHaveLength(0);
    await tick(1_000);
    expect(asked).toEqual([1]);

    broken = false;
    toggleListen();
    await tick();
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'playing', error: null });
    expect(out.started[0]).toMatchObject({ offsetS: 2 });

    attachListen('b', 5_000);
    expect(out.started[0].stopped).toBe(true);
    expect(out.seen.closed).toBe(1);
    expect(listenSource.getSnapshot()).toMatchObject({ id: 'b', status: 'idle', at: 0 });
    releaseListen('a');
    expect(listenSource.getSnapshot().id).toBe('b');
    releaseListen('b');
    expect(listenSource.getSnapshot()).toMatchObject({ id: null, status: 'idle' });
    playListen();
    expect(listenSource.getSnapshot().status).toBe('idle');
  });

  it('ends where the tape ends when it is shorter than the record says', async () => {
    vi.useFakeTimers();
    const out = fakeOut();
    setAudioOut(out.open);
    stopBus = startBus(stretchBus(4_000).bus);
    attachListen('cut', 25_000);
    playListen();
    await tick();
    expect(listenSource.getSnapshot().duration).toBe(4_000);
    out.seen.clock = 6;
    await tick();
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'paused', at: 4_000 });
  });

  it('says so when the device has no audio output', () => {
    stopBus = startBus(stretchBus(5_000).bus);
    attachListen('mute', 5_000);
    playListen();
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'error', error: 'listen.output' });
  });
});

describe('the transcript line being heard', () => {
  const line = (n: number, t0: number, t1: number): [string, Said] => [`rec.1.${String(n).padStart(5, '0')}`, {
    t0, t1, speaker: '1', language: 'en', text: `line ${n}`, translations: {}, via: { text: 'x' }, incomplete: false,
  }];
  const lines = [line(0, 0, 3_000), line(1, 4_000, 7_000), line(40, 200_000, 204_000)];
  const timeline = { width: 10_000, bins: [{ anchor: { seq: 0, key: 'rec.1.00000' } }, {}, { anchor: { seq: 9, key: 'rec.1.00009' } }] };

  it('prefers a loaded line, lingers briefly, then falls back to the waveform anchor', () => {
    expect(heardLineAt(lines, timeline, 5_000)).toEqual({ seq: 1, key: 'rec.1.00001' });
    expect(heardLineAt(lines, timeline, 3_500)).toEqual({ seq: 0, key: 'rec.1.00000' });
    expect(heardLineAt(lines, timeline, 8_400)).toEqual({ seq: 1, key: 'rec.1.00001' });
    expect(heardLineAt(lines, timeline, 15_000)).toBeNull();
    expect(heardLineAt(lines, timeline, 25_000)).toEqual({ seq: 9, key: 'rec.1.00009' });
    expect(heardLineAt(lines, null, 25_000)).toBeNull();
    expect(heardLineAt([], timeline, 999_000)).toBeNull();
  });
});

describe('reader playback against the stand-in core', () => {
  const settle = () => act(async () => {
    await new Promise(resolve => setTimeout(resolve, LISTEN_TICK_MS * 2));
  });

  it('plays from the waveform, shows progress, follows the transcript, obeys the keyboard and stops on leaving', async () => {
    const out = fakeOut();
    setAudioOut(out.open);
    stopBus = startBus(mockBus());
    const { container, unmount } = render(<ReaderPage id="r1" />);
    const play = await screen.findByRole('button', { name: 'Play' });
    expect(container.querySelector('.overview-time')?.textContent).toBe('0:00 / 30:20');
    expect(container.querySelector('.audio-overview')?.getAttribute('data-listening')).toBe('false');
    expect(out.seen.opened).toBe(0);

    fireEvent.click(play);
    await screen.findByRole('button', { name: 'Pause' });
    await waitFor(() => expect(listenSource.getSnapshot().status).toBe('playing'));
    expect(out.started[0]).toMatchObject({ rateHz: 16_000, frames: 160_000, offsetS: 0 });
    out.seen.clock = out.started[0].whenS + 5;
    await settle();
    expect(container.querySelector('.overview-time')?.textContent).toBe('0:05 / 30:20');
    expect(container.querySelector('.audio-overview')?.getAttribute('data-listening')).toBe('true');
    expect(container.querySelectorAll('.overview-bin[data-played=true]').length).toBe(1);
    expect(container.querySelectorAll('.overview-bin[data-played=false]').length).toBeGreaterThan(100);
    expect(container.querySelector('.overview-pin')?.getAttribute('data-playing')).toBe('true');
    expect(container.querySelector('.tl-row.heard')?.getAttribute('data-line-key')).toBe('k1');

    fireEvent.keyDown(document.body, { key: ' ' });
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'paused', at: 5_000 });
    expect(screen.getByRole('button', { name: 'Play' })).toBeTruthy();
    fireEvent.keyDown(document.body, { key: 'ArrowRight' });
    expect(listenSource.getSnapshot().at).toBe(10_000);
    fireEvent.keyDown(document.body, { key: 'ArrowLeft' });
    fireEvent.keyDown(document.body, { key: 'ArrowLeft' });
    fireEvent.keyDown(document.body, { key: 'ArrowLeft' });
    expect(listenSource.getSnapshot().at).toBe(0);
    fireEvent.keyDown(screen.getByRole('textbox', { name: 'Title' }), { key: ' ' });
    fireEvent.keyDown(screen.getByRole('textbox', { name: 'Title' }), { key: 'ArrowRight' });
    fireEvent.keyDown(document.body, { key: ' ', metaKey: true });
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'paused', at: 0 });

    const stamp = screen.getByRole('button', { name: '0:12' });
    expect(stamp.getAttribute('title')).toBe('Play from here');
    fireEvent.click(stamp);
    await waitFor(() => expect(listenSource.getSnapshot()).toMatchObject({ status: 'playing', at: 12_600 }));
    expect(out.started.at(-1)!.offsetS).toBeCloseTo(2.6);
    await waitFor(() => expect(container.querySelector('.tl-row.heard')?.getAttribute('data-line-key')).toBe('k3'));

    const axis = screen.getByRole('slider');
    const box = { left: 0, top: 0, width: 1_000, height: 44, right: 1_000, bottom: 44, x: 0, y: 0, toJSON: () => ({}) };
    axis.getBoundingClientRect = () => box;
    fireEvent.pointerDown(axis, { button: 0, clientX: 100, pointerId: 1 });
    fireEvent.pointerMove(axis, { clientX: 500, pointerId: 1 });
    expect(container.querySelector<HTMLElement>('.overview-pin')!.style.left).toBe('50%');
    fireEvent.pointerUp(axis, { clientX: 500, pointerId: 1 });
    fireEvent.click(axis, { clientX: 500, detail: 1 });
    await waitFor(() => expect(listenSource.getSnapshot()).toMatchObject({ status: 'playing', at: 910_000 }));
    expect(out.started.at(-1)!.offsetS).toBeCloseTo(0);
    fireEvent.keyDown(axis, { key: 'ArrowRight' });
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'playing', at: 915_000 });
    fireEvent.keyDown(axis, { key: ' ' });
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'paused', at: 915_000 });
    fireEvent.keyDown(axis, { key: ' ' });
    await waitFor(() => expect(listenSource.getSnapshot().status).toBe('playing'));

    unmount();
    expect(listenSource.getSnapshot()).toMatchObject({ id: null, status: 'idle' });
    expect(out.started.every(s => s.stopped)).toBe(true);
    expect(out.seen.closed).toBe(1);
  });

  it('says there is nothing to play back when the audio is not on this device', async () => {
    const out = fakeOut();
    setAudioOut(out.open);
    stopBus = startBus(mockBus());
    render(<ReaderPage id="r5" />);
    expect(await screen.findByText('This recording has no audio to play back')).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Play' })).toBeNull();
    fireEvent.keyDown(document.body, { key: ' ' });
    expect(listenSource.getSnapshot().id).toBeNull();
    expect(out.seen.opened).toBe(0);
  });

  it('shows why playback failed and offers another try', async () => {
    expect(MOCK_LISTEN_FAULTS).toContainEqual({ id: 'r4', code: 'listen.read' });
    const out = fakeOut();
    setAudioOut(out.open);
    stopBus = startBus(mockBus());
    const { container } = render(<ReaderPage id="r4" />);
    fireEvent.click(await screen.findByRole('button', { name: 'Play' }));
    const alert = await screen.findByRole('alert');
    expect(alert.textContent).toBe('Can’t play: This recording’s audio could not be read');
    expect(container.querySelector('.overview-play')?.getAttribute('data-state')).toBe('error');
    expect(screen.getByRole('button', { name: 'Play' }).getAttribute('title')).toBe('Try playing again');
    expect(out.started).toHaveLength(0);
  });

  it('offers no playback for the recording under way, and the stand-in core refuses it too', async () => {
    const bus = mockBus(true);
    stopBus = startBus(bus);
    const state = await bus.query!({ view: 'LibraryRecent', filter: { audio_only: false, query: '', tag: null, topic: null } as never, limit: 50, offset: 0 });
    expect(state.value.view).toBe('LibraryPage');
    await expect(bus.query!({ view: 'Listen', id: 'missing', stretch: 0 })).rejects.toBe('listen.no_audio');
    await expect(bus.query!({ view: 'Listen', id: 'r5', stretch: 0 })).rejects.toBe('listen.no_audio');
    const tail = await bus.query!({ view: 'Listen', id: 'r2', stretch: 31 });
    expect(tail.value).toMatchObject({ view: 'Listen', data: { from_ms: 310_000, length_ms: 312_000 } });
    expect(tail.value.view === 'Listen' && decodePcm(tail.value.data.pcm).length).toBe(32_000);
    const past = await bus.query!({ view: 'Listen', id: 'r2', stretch: 99 });
    expect(past.value).toMatchObject({ view: 'Listen', data: { from_ms: 312_000, pcm: '' } });
  });
});

describe('transcript follow', () => {
  function transcriptBus(total: number): Bus {
    return {
      async send() {},
      async query(q: Query): Promise<QueryReply> {
        if (q.view !== 'Transcript') return { version: 1, value: { view: 'Glossary', data: [] } };
        const lines: [string, Said][] = [];
        for (let i = q.chunk * 64; i < Math.min(total, q.chunk * 64 + 64); i++) {
          lines.push([`k${i}`, {
            t0: i * 5_000, t1: i * 5_000 + 4_000, speaker: '1', language: 'en', text: `Line ${i}`,
            translations: {}, via: { text: 'x' }, incomplete: false,
          }]);
        }
        return { version: 1, value: { view: 'Transcript', data: {
          id: q.id, take: 1, chunk: q.chunk, total_lines: total, total_chunks: Math.ceil(total / 64), lines,
        } } };
      },
      listen(on) {
        on({ kind: 'State', is: EMPTY });
        return () => {};
      },
    };
  }

  it('scrolls to the heard line only while the reader has not scrolled away, and keeps the list virtual', async () => {
    stopBus = startBus(transcriptBus(600));
    const props = { id: 'rec', take: 1, speakers: {}, notes: [], activeLangs: ['en'] };
    const { container, rerender } = render(<TranscriptList {...props} />);
    await screen.findByText('Line 0');
    const shown = () => [...container.querySelectorAll<HTMLElement>('li[data-row-index]')].map(li => Number(li.dataset.rowIndex));

    rerender(<TranscriptList {...props} heardLineKey="k300" followIndex={300} />);
    await waitFor(() => expect(shown()).toContain(300));
    await waitFor(() => expect(container.querySelector('.tl-row.heard')?.textContent).toContain('Line 300'));
    expect(shown().length).toBeLessThanOrEqual(40);

    fireEvent.wheel(container.querySelector('.tl-wrap')!);
    rerender(<TranscriptList {...props} heardLineKey="k20" followIndex={20} />);
    await act(async () => {
      await new Promise(resolve => setTimeout(resolve, 50));
    });
    expect(shown()).toContain(300);
    expect(shown()).not.toContain(20);

    rerender(<TranscriptList {...props} heardLineKey="k20" followIndex={20} followRevision={1} />);
    await waitFor(() => expect(shown()).toContain(20));
    expect(shown()).not.toContain(300);
  });
});
