import type { ListenChunk } from '$proto/ListenChunk';
import { getBus, sessionSource } from './channel';
import { createCell, type Source } from './source';

/** Matches core/src/record/listen.rs STRETCH_MS: one query carries this much audio, never more. */
export const LISTEN_STRETCH_MS = 10_000;

/** Decoded stretches kept at once (the one playing, the next, the one before): about 2 MB however long the recording. */
export const LISTEN_KEPT_STRETCHES = 3;

/** How often (ms) the playing position is published and the next stretch is looked after. */
export const LISTEN_TICK_MS = 100;

const START_LEAD_S = 0.06;
const HAND_OVER_AHEAD_MS = 2_000;

/** Keyboard step (ms) for the left and right arrow keys. */
export const LISTEN_SKIP_MS = 5_000;

const UPSAMPLE_16K_TO_48K = 3;

type Sound = { stop(): void };

/** The audio output port: production is Web Audio, tests use a clock they drive by hand. A started sound stops idempotently. */
export type AudioOut = {
  now(): number;
  start(pcm: Float32Array, rateHz: number, whenS: number, offsetS: number): Sound;
  wake(): void;
  rest(): void;
  close(): void;
};

type ListenStatus = 'idle' | 'loading' | 'playing' | 'paused' | 'error';

type Listening = {
  id: string | null;
  status: ListenStatus;
  at: number;
  duration: number;
  error: string | null;
};

const IDLE: Listening = { id: null, status: 'idle', at: 0, duration: 0, error: null };

const cell = createCell<Listening>(IDLE);

/** Playback state of the one recording that may be heard at a time. */
export const listenSource: Source<Listening> = cell;

type Kept = { pcm: Float32Array; rateHz: number };

let opener: () => AudioOut = webAudio;
let out: AudioOut | null = null;
let kept = new Map<number, Kept>();
let sounds: Sound[] = [];
let anchor: { clock: number; at: number } | null = null;
let next = 0;
let wanted: number | null = null;
let generation = 0;
let timer: ReturnType<typeof setInterval> | null = null;

/** Replaces the audio output (tests, and the browser mock); `null` restores Web Audio. */
export function setAudioOut(open: (() => AudioOut) | null): void {
  releaseListen();
  opener = open ?? webAudio;
}

function upsample(pcm: Float32Array): Float32Array {
  const wide = new Float32Array(pcm.length * UPSAMPLE_16K_TO_48K);
  for (let i = 0; i < pcm.length; i++) {
    const a = pcm[i];
    const b = pcm[Math.min(pcm.length - 1, i + 1)];
    for (let k = 0; k < UPSAMPLE_16K_TO_48K; k++) {
      wide[i * UPSAMPLE_16K_TO_48K + k] = a + ((b - a) * k) / UPSAMPLE_16K_TO_48K;
    }
  }
  return wide;
}

function webAudio(): AudioOut {
  const scope = globalThis as typeof globalThis & { webkitAudioContext?: typeof AudioContext };
  const Context = scope.AudioContext ?? scope.webkitAudioContext;
  if (!Context) throw new Error('listen.output');
  const context = new Context();
  const quiet = () => undefined;
  const buffer = (pcm: Float32Array, rateHz: number): AudioBuffer => {
    try {
      const made = context.createBuffer(1, pcm.length, rateHz);
      made.getChannelData(0).set(pcm);
      return made;
    } catch {
      const wide = upsample(pcm);
      const made = context.createBuffer(1, wide.length, rateHz * UPSAMPLE_16K_TO_48K);
      made.getChannelData(0).set(wide);
      return made;
    }
  };
  return {
    now: () => context.currentTime,
    start(pcm, rateHz, whenS, offsetS) {
      const node = context.createBufferSource();
      node.buffer = buffer(pcm, rateHz);
      node.connect(context.destination);
      node.start(Math.max(whenS, context.currentTime), offsetS);
      let live = true;
      return {
        stop() {
          if (!live) return;
          live = false;
          try {
            node.stop();
          } catch {
            quiet();
          }
          node.disconnect();
        },
      };
    },
    wake: () => void context.resume().catch(quiet),
    rest: () => void context.suspend().catch(quiet),
    close: () => void context.close().catch(quiet),
  };
}

/** Decodes a stretch's base64 16-bit little-endian samples to the floats an output plays. */
export function decodePcm(base64: string): Float32Array {
  const raw = atob(base64);
  const pcm = new Float32Array(raw.length >> 1);
  for (let i = 0; i < pcm.length; i++) {
    const value = raw.charCodeAt(i * 2) | (raw.charCodeAt(i * 2 + 1) << 8);
    pcm[i] = (value >= 0x8000 ? value - 0x10000 : value) / 0x8000;
  }
  return pcm;
}

function errorCode(err: unknown): string {
  if (typeof err === 'string') return err;
  if (err instanceof Error && err.message) return err.message;
  return 'listen.read';
}

function position(): number {
  const state = cell.getSnapshot();
  if (!anchor || !out || state.status !== 'playing') return state.at;
  const heard = anchor.at + Math.max(0, out.now() - anchor.clock) * 1000;
  return Math.min(state.duration, heard);
}

function hush(): void {
  for (const sound of sounds) sound.stop();
  sounds = [];
  anchor = null;
}

function halt(): void {
  if (timer !== null) clearInterval(timer);
  timer = null;
  wanted = null;
  generation++;
  hush();
}

function fail(code: string): void {
  const at = position();
  halt();
  out?.rest();
  cell.update(state => ({ ...state, status: 'error', at, error: code }));
}

function keep(stretch: number, sound: Kept): void {
  kept.set(stretch, sound);
  while (kept.size > LISTEN_KEPT_STRETCHES) {
    let far = stretch;
    for (const have of kept.keys()) {
      if (Math.abs(have - next) > Math.abs(far - next)) far = have;
    }
    kept.delete(far);
  }
}

async function fetchStretch(id: string, stretch: number, mine: number): Promise<void> {
  const bus = getBus();
  try {
    if (!bus?.query) throw new Error('listen.read');
    const reply = await bus.query({ view: 'Listen', id, stretch });
    if (mine !== generation) return;
    wanted = null;
    if (reply.value.view !== 'Listen') throw new Error('listen.read');
    const chunk: ListenChunk = reply.value.data;
    const duration = Math.min(cell.getSnapshot().duration, chunk.length_ms);
    cell.update(state => (state.duration === duration ? state : { ...state, duration }));
    keep(stretch, { pcm: decodePcm(chunk.pcm), rateHz: chunk.rate_hz });
    pump();
  } catch (err) {
    if (mine !== generation) return;
    wanted = null;
    const code = errorCode(err);
    if (code === 'query.cancelled' || code === 'starting') return;
    fail(code);
  }
}

function finish(): void {
  halt();
  out?.rest();
  cell.update(state => ({ ...state, status: 'paused', at: state.duration }));
}

function pump(): void {
  const state = cell.getSnapshot();
  if (!state.id || !out || (state.status !== 'playing' && state.status !== 'loading')) return;
  let at = position();
  if (at >= state.duration) {
    finish();
    return;
  }
  const due = next * LISTEN_STRETCH_MS;
  if (anchor && at >= due && !kept.has(next)) {
    hush();
    at = due;
    cell.update(prev => ({ ...prev, status: 'loading', at }));
  }
  const ready = kept.get(next);
  if (ready && (!anchor || due - at <= HAND_OVER_AHEAD_MS)) {
    if (ready.pcm.length === 0) {
      cell.update(prev => ({ ...prev, duration: Math.min(prev.duration, Math.max(at, due)) }));
    } else {
      if (!anchor) anchor = { clock: out.now() + START_LEAD_S, at };
      const offsetMs = Math.max(0, anchor.at - due);
      const whenS = anchor.clock + (due + offsetMs - anchor.at) / 1000;
      if ((offsetMs / 1000) * ready.rateHz < ready.pcm.length) {
        try {
          sounds.push(out.start(ready.pcm, ready.rateHz, whenS, offsetMs / 1000));
        } catch {
          fail('listen.output');
          return;
        }
        if (sounds.length > LISTEN_KEPT_STRETCHES) sounds.shift()?.stop();
      }
      next++;
    }
  }
  const later = next * LISTEN_STRETCH_MS;
  if (wanted === null && !kept.has(next) && later < cell.getSnapshot().duration
    && (!anchor || later - at <= LISTEN_STRETCH_MS)) {
    wanted = next;
    void fetchStretch(state.id, next, generation);
  }
  cell.update(prev => {
    const status = anchor ? 'playing' : 'loading';
    return prev.status === status && prev.at === at ? prev : { ...prev, status, at };
  });
}

/** Names the recording that may be played; another recording's playback stops and is released. */
export function attachListen(id: string, duration: number): void {
  const state = cell.getSnapshot();
  if (state.id === id) {
    if (state.duration !== duration && state.status === 'idle') cell.set({ ...state, duration });
    return;
  }
  releaseListen();
  cell.set({ id, status: 'idle', at: 0, duration, error: null });
}

/** Stops playback and gives the output and every decoded stretch back. With `id`, only if it is that recording. */
export function releaseListen(id?: string): void {
  if (id !== undefined && cell.getSnapshot().id !== id) return;
  halt();
  out?.close();
  out = null;
  kept = new Map();
  cell.set(IDLE);
}

/** Whether a recording is under way: its microphone would take a playback in, so nothing may sound. */
export function listenHeld(): boolean {
  return sessionSource.getSnapshot() !== null;
}

/** Plays from `at` (ms), or from where it stood; at the end it starts over. Nothing plays while a recording is under way. */
export function playListen(at?: number): void {
  const state = cell.getSnapshot();
  if (!state.id || state.duration <= 0 || listenHeld()) return;
  let from = Math.max(0, Math.min(state.duration, at ?? position()));
  if (from >= state.duration) from = 0;
  halt();
  try {
    out ??= opener();
  } catch (err) {
    cell.set({ ...state, status: 'error', at: from, error: errorCode(err) });
    return;
  }
  out.wake();
  next = Math.floor(from / LISTEN_STRETCH_MS);
  cell.set({ ...state, status: 'loading', at: from, error: null });
  timer = setInterval(pump, LISTEN_TICK_MS);
  pump();
}

/** Stops the sound and keeps the place. */
export function pauseListen(): void {
  const state = cell.getSnapshot();
  if (state.status !== 'playing' && state.status !== 'loading') return;
  const at = position();
  halt();
  out?.rest();
  cell.set({ ...state, status: 'paused', at });
}

/** Play when silent, pause when sounding. */
export function toggleListen(): void {
  const { status } = cell.getSnapshot();
  if (status === 'playing' || status === 'loading') pauseListen();
  else playListen();
}

/** Moves the place to `at` (ms): playing goes on from there, a pause stays paused. */
export function seekListen(at: number): void {
  const state = cell.getSnapshot();
  if (!state.id) return;
  const to = Math.max(0, Math.min(state.duration, at));
  if (state.status === 'playing' || state.status === 'loading') playListen(to);
  else cell.set({ ...state, status: state.status === 'error' ? 'paused' : state.status, at: to, error: null });
}

/** Moves the place by `delta` ms from where it is now. */
export function skipListen(delta: number): void {
  if (cell.getSnapshot().id) seekListen(position() + delta);
}

sessionSource.subscribe(() => {
  if (listenHeld()) pauseListen();
});
