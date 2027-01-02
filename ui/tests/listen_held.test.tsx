/** @vitest-environment jsdom */
export const LISTEN_HELD_SUITE = true;

import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Event } from '$proto/Event';
import type { Query } from '$proto/Query';
import type { QueryReply } from '$proto/QueryReply';
import type { Session } from '$proto/Session';
import { EMPTY, mockBus } from '../dev/mock';
import { type Bus, resetChannel, sessionSource, startBus } from '../src/bus/channel';
import {
  attachListen,
  type AudioOut,
  LISTEN_STRETCH_MS,
  LISTEN_TICK_MS,
  listenHeld,
  listenSource,
  playListen,
  releaseListen,
  seekListen,
  setAudioOut,
  toggleListen,
} from '../src/bus/listen';
import { queryCache } from '../src/bus/query';
import { LANGS, ui, wordsIn } from '../src/bus/words';
import { ReaderPage } from '../src/pages/ReaderPage';
import { installDomMocks } from './dom';

const LENGTH_MS = 60_000;
const SIGNAL_FRAME_MS = 50;
const LATE_SEQ_FLOOR = 1_000_000_000;
const OTHER: Session = {
  id: 'now-recording',
  started: 1,
  status: { is: 'Recording' },
  outbound: false,
  viewers: 0,
  event_title: null,
};

function fakeOut() {
  const seen = { opened: 0, started: 0, stopped: 0, resting: false };
  const open = (): AudioOut => {
    seen.opened++;
    return {
      now: () => 0,
      start() {
        seen.started++;
        return { stop: () => void seen.stopped++ };
      },
      wake: () => void (seen.resting = false),
      rest: () => void (seen.resting = true),
      close() {},
    };
  };
  return { seen, open };
}

function soundBus(gate?: Promise<void>) {
  let emit: (event: Event) => void = () => {};
  let seq = 0;
  const bus: Bus = {
    async send() {},
    async query(q: Query): Promise<QueryReply> {
      if (q.view !== 'Listen') return { version: 1, value: { view: 'Glossary', data: [] } };
      await gate;
      const from_ms = Math.min(LENGTH_MS, q.stretch * LISTEN_STRETCH_MS);
      return { version: 1, value: { view: 'Listen', data: {
        id: q.id, stretch: q.stretch, from_ms, length_ms: LENGTH_MS, rate_hz: 16_000,
        pcm: btoa('\\0'.repeat((Math.min(LENGTH_MS, from_ms + LISTEN_STRETCH_MS) - from_ms) * 32)),
      } } };
    },
    listen(on) {
      emit = on;
      on({ kind: 'State', is: EMPTY });
      return () => {};
    },
  };
  const session = (is: Session | null) =>
    emit({ kind: 'Signal', is: { seq: ++seq, signal: { of: 'Session', is } } });
  return { bus, session };
}

function readerBus() {
  const inner = mockBus();
  let emit: (event: Event) => void = () => {};
  const bus: Bus = {
    ...inner,
    listen(on) {
      emit = on;
      return inner.listen(on);
    },
  };
  const session = (is: Session | null) =>
    emit({ kind: 'Signal', is: { seq: ++lateSeq, signal: { of: 'Session', is } } });
  return { bus, session };
}

let lateSeq = LATE_SEQ_FLOOR;
let restoreDom: () => void = () => {};
let stopBus: () => void = () => {};

beforeEach(() => {
  restoreDom = installDomMocks({ viewportWidth: 800, viewportHeight: 600, reducedMotion: true });
  resetChannel();
  queryCache.clear();
  ui.lang = 'en';
});

afterEach(() => {
  releaseListen();
  setAudioOut(null);
  vi.useRealTimers();
  stopBus();
  stopBus = () => {};
  cleanup();
  resetChannel();
  queryCache.clear();
  restoreDom();
});

describe('no playback while a recording is under way', () => {
  it('stops at once when a recording starts, refuses to play during it, and plays again after it', async () => {
    vi.useFakeTimers();
    const out = fakeOut();
    setAudioOut(out.open);
    const { bus, session } = soundBus();
    stopBus = startBus(bus);
    attachListen('old', LENGTH_MS);
    expect(listenHeld()).toBe(false);

    playListen(12_000);
    await vi.advanceTimersByTimeAsync(LISTEN_TICK_MS);
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'playing', at: 12_000 });
    expect(out.seen.started).toBe(1);

    session(OTHER);
    await vi.advanceTimersByTimeAsync(SIGNAL_FRAME_MS);
    expect(sessionSource.getSnapshot()?.id).toBe('now-recording');
    expect(listenHeld()).toBe(true);
    expect(listenSource.getSnapshot()).toMatchObject({ id: 'old', status: 'paused', at: 12_000 });
    expect(out.seen.stopped).toBe(1);
    expect(out.seen.resting).toBe(true);

    playListen();
    toggleListen();
    playListen(30_000);
    await vi.advanceTimersByTimeAsync(LISTEN_TICK_MS * 3);
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'paused', at: 12_000 });
    expect(out.seen.started).toBe(1);

    seekListen(20_000);
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'paused', at: 20_000 });
    expect(out.seen.started).toBe(1);

    session({ ...OTHER, status: { is: 'Paused' } });
    await vi.advanceTimersByTimeAsync(SIGNAL_FRAME_MS);
    playListen();
    expect(listenSource.getSnapshot().status).toBe('paused');

    session(null);
    await vi.advanceTimersByTimeAsync(SIGNAL_FRAME_MS);
    expect(listenHeld()).toBe(false);
    expect(listenSource.getSnapshot().status).toBe('paused');
    playListen();
    await vi.advanceTimersByTimeAsync(LISTEN_TICK_MS);
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'playing', at: 20_000 });
    expect(out.seen.started).toBe(2);
  });

  it('a recording that starts while a stretch is still loading leaves nothing to sound later', async () => {
    vi.useFakeTimers();
    const out = fakeOut();
    setAudioOut(out.open);
    let arrive: () => void = () => {};
    const { bus, session } = soundBus(new Promise<void>((resolve) => (arrive = resolve)));
    stopBus = startBus(bus);
    attachListen('old', LENGTH_MS);
    playListen();
    expect(listenSource.getSnapshot().status).toBe('loading');
    session(OTHER);
    await vi.advanceTimersByTimeAsync(SIGNAL_FRAME_MS);
    expect(listenSource.getSnapshot().status).toBe('paused');
    arrive();
    await vi.advanceTimersByTimeAsync(LISTEN_TICK_MS * 5);
    expect(listenSource.getSnapshot().status).toBe('paused');
    expect(out.seen.started).toBe(0);
  });

  it('disables the play button in the reader and says why, in every language', async () => {
    const out = fakeOut();
    setAudioOut(out.open);
    const { bus, session } = readerBus();
    stopBus = startBus(bus);
    session(OTHER);
    const { container } = render(<ReaderPage id="r2" />);
    const play = await screen.findByRole<HTMLButtonElement>('button', { name: 'Play' });
    await waitFor(() => expect(screen.getByRole<HTMLButtonElement>('button', { name: 'Play' }).disabled).toBe(true));
    const why = 'Recording in progress. Play this back after it ends, so the playback is not recorded';
    const held = screen.getByRole<HTMLButtonElement>('button', { name: 'Play' });
    expect(held.getAttribute('title')).toBe(why);
    expect(container.querySelector('.overview-play')?.getAttribute('data-state')).toBe('held');
    expect(screen.getByRole('note').textContent).toBe(why);
    expect(document.getElementById(held.getAttribute('aria-describedby') ?? '')?.textContent).toBe(why);
    expect(play.isConnected || held.isConnected).toBe(true);

    fireEvent.click(held);
    fireEvent.keyDown(document.body, { key: ' ' });
    fireEvent.keyDown(document.body, { key: 'ArrowRight' });
    const stamp = container.querySelector<HTMLButtonElement>('button.line-time');
    expect(stamp).toBeTruthy();
    expect(stamp!.getAttribute('title')).not.toBe('Play from here');
    fireEvent.click(stamp!);
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 30));
    });
    expect(listenSource.getSnapshot()).toMatchObject({ id: null, status: 'idle' });
    expect(out.seen.opened).toBe(0);

    for (const lang of LANGS) {
      expect(wordsIn(lang, 'listen.recording').length).toBeGreaterThan(8);
    }
    expect(new Set(LANGS.map((lang) => wordsIn(lang, 'listen.recording'))).size).toBe(LANGS.length);
  });

  it('stops the reader’s playback the moment a recording starts and offers it again when it ends', async () => {
    const out = fakeOut();
    setAudioOut(out.open);
    const { bus, session } = readerBus();
    stopBus = startBus(bus);
    render(<ReaderPage id="r2" />);
    fireEvent.click(await screen.findByRole('button', { name: 'Play' }));
    await waitFor(() => expect(listenSource.getSnapshot().status).toBe('playing'));

    act(() => session(OTHER));
    await waitFor(() => expect(sessionSource.getSnapshot()).not.toBeNull());
    expect(out.seen.stopped).toBeGreaterThan(0);
    expect(['paused', 'idle']).toContain(listenSource.getSnapshot().status);
    await waitFor(() =>
      expect(screen.getByRole<HTMLButtonElement>('button', { name: 'Play' }).disabled).toBe(true));
    expect(listenSource.getSnapshot().status).toBe('idle');
    expect(screen.queryByRole('button', { name: 'Pause' })).toBeNull();

    act(() => session(null));
    await waitFor(() =>
      expect(screen.getByRole<HTMLButtonElement>('button', { name: 'Play' }).disabled).toBe(false));
    expect(screen.queryByRole('note')).toBeNull();
  });
});
