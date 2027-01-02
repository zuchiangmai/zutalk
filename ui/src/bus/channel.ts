import type { Command } from '$proto/Command';
import type { Event } from '$proto/Event';
import type { Frame } from '$proto/Frame';
import type { HostEvent } from '$proto/HostEvent';
import type { Level } from '$proto/Level';
import type { Setup } from '$proto/Setup';
import type { Progress } from '$proto/Progress';
import type { Query } from '$proto/Query';
import type { QueryReply } from '$proto/QueryReply';
import type { Session } from '$proto/Session';
import type { Signal } from '$proto/Signal';
import type { State } from '$proto/State';
import type { Tally } from '$proto/Tally';
import type { Water } from '$proto/Water';
import { filingOutcomeShown, resetFilingOutcomes } from './filing';
import { dispatchIdentityEvent, resetIdentitySheet } from './identity';
import { InputMonitor, type MeterReading, type Overview } from './monitor';
import { queryCache } from './query';
import { navigate, resetRoute, setLeaveHostArmHook } from './route';
import { createCell, type Source } from './source';
import { emptyVitals, frame as stepVitalsFrame, report as reportVitals } from './vitals';
import { setLang, system } from './words';

/** Ordinary notices auto-dismiss after 5 s so the status bar stays quiet (P3.md §3.4). */
export const NOTICE_AUTO_DISMISS_MS = 5_000;

/** Undo notices (e.g. recording removal) stay visible 8 s to give a safe grace window (P3.md §3.4). */
export const NOTICE_UNDO_DISMISS_MS = 8_000;

/** Maximum concurrent notices retained; oldest is dropped on overflow (P3.md §3.4). */
export const NOTICE_MAX_ITEMS = 8;

/** Local WebView storage key for UI theme preference without altering core Setup (P3.md §3.4). */
export const THEME_STORAGE_KEY = 'zutalk.theme';

/** Fallback timer (ms) to commit buffered signals when an occluded window pauses rAF. */
const HIDDEN_SIGNAL_FLUSH_MS = 16;

/** Consecutive quiet idle frames (~200 ms) before parking the vitals rAF loop at 0 Hz. */
const IDLE_VITALS_QUIET_FRAMES = 12;

export type NoticeItem = {
  n: number;
  code: string;
  undo?: Command;
  rec?: string;
  at: number;
};

export type ThemePref = 'system' | 'light' | 'dark';
export type ResolvedTheme = 'light' | 'dark';

/** Inline loading/error state for city calendar fetches (`Command::City`). */
export type CityLoadState = {
  status: 'idle' | 'loading' | 'error';
  address: string | null;
  error: string | null;
};

const IDLE_CITY_LOAD: CityLoadState = { status: 'idle', address: null, error: null };

const CITY_CALENDAR_ERROR_CODES = new Set([
  'city.address',
  'city.unknown',
  'city.unreachable',
  'city.busy',
  'city.deny',
]);

export type Bus = {
  send(command: Command): Promise<void>;
  query?(query: Query): Promise<QueryReply>;
  listen(on: (event: Event) => void): () => void;
  drawn?: (seq: number, gap_ms: number, gaps: number) => void;
};

const EMPTY_LEVEL: Level = { peak: 0, rms: 0 };

/** Empty bounded multi-slot progress snapshot (`docs/PARALLEL.md` §2 I-P4). */
export const EMPTY_PROGRESS: Progress = {
  imports: [],
  refines: [],
  files: [],
  queued_imports: 0,
  queued_refines: 0,
  queued_files: 0,
  move_old: null,
  title: null,
  refine: null,
  file: null,
};

function loadThemePref(): ThemePref {
  try {
    const raw = globalThis.localStorage?.getItem(THEME_STORAGE_KEY);
    if (raw === 'light' || raw === 'dark' || raw === 'system') return raw;
  } catch {
    // Storage unavailable in restricted/node contexts; default to system.
  }
  return 'system';
}

function resolveTheme(pref: ThemePref): ResolvedTheme {
  if (pref === 'light' || pref === 'dark') return pref;
  try {
    if (typeof globalThis.matchMedia === 'function' && globalThis.matchMedia('(prefers-color-scheme: dark)').matches) {
      return 'dark';
    }
  } catch {
    // Fallback to light when matchMedia is absent or throws.
  }
  return 'light';
}

const stateCell = createCell<State | null>(null);
const frameCell = createCell<Frame | null>(null);
const sessionCell = createCell<Session | null>(null);
const levelCell = createCell<Level>(EMPTY_LEVEL);
let monitor: InputMonitor | null = null;
const meterCell = createCell<MeterReading | null>(null);
const recordingInputCell = createCell<RecordingInput | null>(null);
const elapsedCell = createCell(0);
const overviewCell = createCell<Overview | null>(null);
const progressCell = createCell<Progress>(EMPTY_PROGRESS);
const waterCell = createCell<Water | null>(null);
const statsCell = createCell<Tally | null>(null);
const noticesCell = createCell<NoticeItem[]>([]);
const initialThemePref = loadThemePref();
const themeCell = createCell<ThemePref>(initialThemePref);
const resolvedThemeCell = createCell<ResolvedTheme>(resolveTheme(initialThemePref));
const overlayCell = createCell<boolean>(false);
const cityLoadCell = createCell<CityLoadState>(IDLE_CITY_LOAD);
const calendarVersionCell = createCell(-1);

export const stateSource: Source<State | null> = stateCell;
export const frameSource: Source<Frame | null> = frameCell;
export const sessionSource: Source<Session | null> = sessionCell;
export const levelSource: Source<Level> = levelCell;
export const meterSource: Source<MeterReading | null> = meterCell;
/** The input the running recording hears: the sound it started with, and the microphone of the setup for as long as the setup keeps that sound. */
export type RecordingInput = Pick<Setup, 'sound' | 'device'>;

/** What a recording hears once the core holds `setup`: it follows the microphone of a setup with its own sound at once, and a setup with another sound is for the next recording. */
export function followInput(hearing: RecordingInput | null, setup: Setup): RecordingInput {
  if (hearing && (hearing.sound !== setup.sound || hearing.device === setup.device)) return hearing;
  return { sound: setup.sound, device: setup.device };
}

/** The input of the recording under way, null when none runs. */
export const recordingInputSource: Source<RecordingInput | null> = recordingInputCell;
export const elapsedSource: Source<number> = elapsedCell;
export const overviewSource: Source<Overview | null> = overviewCell;
export const progressSource: Source<Progress> = progressCell;
export const waterSource: Source<Water | null> = waterCell;
export const statsSource: Source<Tally | null> = statsCell;
export const noticesSource: Source<NoticeItem[]> = noticesCell;
export const themeSource: Source<ThemePref> = themeCell;
export const resolvedThemeSource: Source<ResolvedTheme> = resolvedThemeCell;
export const overlaySource: Source<boolean> = overlayCell;
export const cityLoadSource: Source<CityLoadState> = cityLoadCell;
export const calendarVersionSource: Source<number> = calendarVersionCell;

export function beginCityLoad(address: string): void {
  cityLoadCell.set({ status: 'loading', address: address.trim(), error: null });
}

export function failCityLoad(address: string, error: string): void {
  cityLoadCell.set({ status: 'error', address: address.trim(), error });
}

let noticeSeq = 0;

/** Appends a notice, dropping the oldest if NOTICE_MAX_ITEMS is exceeded; `rec` is the recording it is about. */
export function say(code: string, undo?: Command, rec?: string): number {
  if (code === 'sign_in.first') {
    dispatchIdentityEvent({ is: 'SignInRequired' });
  }
  const id = ++noticeSeq;
  const item: NoticeItem = { n: id, code, undo, rec, at: Date.now() };
  noticesCell.update((prev) => {
    const next = [...prev, item];
    return next.length > NOTICE_MAX_ITEMS ? next.slice(next.length - NOTICE_MAX_ITEMS) : next;
  });
  return id;
}

export function seen(gone: number): void {
  noticesCell.update((prev) => prev.filter((item) => item.n !== gone));
}

export function clearNotices(): void {
  noticesCell.set([]);
}

export function setTheme(pref: ThemePref): void {
  try {
    globalThis.localStorage?.setItem(THEME_STORAGE_KEY, pref);
  } catch {
    // Ignore storage quota / privacy mode failures; memory cell remains authoritative.
  }
  themeCell.set(pref);
  resolvedThemeCell.set(resolveTheme(pref));
}

export function setOverlay(open: boolean): void {
  overlayCell.set(open);
}

export function toggleOverlay(): void {
  overlayCell.update((prev) => !prev);
}

let activeBus: Bus | null = null;
let lastLiveHostEvent: HostEvent | null = null;
let detachedSession: string | null = null;
const seenSeq: Partial<Record<Signal['of'], number>> = {};
const pendingSignals: Partial<Record<Signal['of'], Signal>> = {};
let flushRaf = 0;
let flushTimer: ReturnType<typeof setTimeout> | null = null;
let vitalsRaf = 0;
let wakeVitals: (() => void) | null = null;

setLeaveHostArmHook(() => {
  const current = stateCell.getSnapshot();
  if (current && current.host.is !== 'Idle' && activeBus) {
    void activeBus.send({ do: 'HostCancel' }).catch(() => {
      // dropped: best-effort cleanup when leaving the pre-session Host screen
    });
  }
});

export function getBus(): Bus | null {
  return activeBus;
}

function applySignal(signal: Signal): void {
  switch (signal.of) {
    case 'Frame':
      if (detachedSession) break;
      if (signal.is && monitor) monitor.frame(signal.is);
      frameCell.set(signal.is);
      break;
    case 'Session': {
      const prev = sessionCell.getSnapshot();
      if (signal.is?.id !== prev?.id) {
        overviewCell.set(!signal.is && monitor ? monitor.finish() : null);
        monitor = signal.is ? new InputMonitor(signal.is.id) : null;
        meterCell.set(null);
        const setup = signal.is && stateCell.getSnapshot()?.setup;
        recordingInputCell.set(setup ? followInput(null, setup) : null);
        if (signal.is) waterCell.set(null);
        elapsedCell.set(0);
      } else if (signal.is?.status.is === 'Paused' && monitor) {
        monitor.pause();
        meterCell.set(monitor.read());
      }
      sessionCell.set(signal.is);
      if (!prev && signal.is) {
        const host = stateCell.getSnapshot()?.host;
        lastLiveHostEvent =
          host && (host.is === 'Live' || host.is === 'Armed' || host.is === 'Arming')
            ? host.event
            : null;
        navigate({ is: 'SessionStarted' });
      } else if (prev && !signal.is) {
        const host = stateCell.getSnapshot()?.host;
        const hostEvent =
          (host && host.is === 'Live' ? host.event : null) ?? lastLiveHostEvent ?? undefined;
        lastLiveHostEvent = null;
        if (detachedSession === prev.id) {
          detachedSession = null;
          overviewCell.set(null);
          resetRoute();
        } else {
          navigate({ is: 'SessionStopped', id: prev.id, hostEvent });
        }
      }
      break;
    }
    case 'Level': {
      const session = sessionCell.getSnapshot();
      if (session && monitor && signal.is.at_ms && session.status.is !== 'Paused') {
        monitor.level(signal.is, session.status);
        const reading = monitor.read();
        meterCell.set(reading);
        elapsedCell.set(Math.floor(reading.at / 1000) * 1000);
      }
      levelCell.set(signal.is);
      break;
    }
    case 'Progress':
      progressCell.set(signal.is);
      break;
    case 'Water':
      waterCell.set(signal.is);
      break;
    case 'Stats':
      statsCell.set(signal.is);
      break;
  }
}

/** Commits all buffered per-kind latest signals once per animation frame. */
export function flushPendingSignals(): void {
  flushRaf = 0;
  if (flushTimer !== null) {
    clearTimeout(flushTimer);
    flushTimer = null;
  }
  const keys = Object.keys(pendingSignals) as Signal['of'][];
  if (keys.length === 0) return;
  const batch: Signal[] = [];
  for (const key of keys) {
    const sig = pendingSignals[key];
    if (sig) batch.push(sig);
    delete pendingSignals[key];
  }
  for (const sig of batch) {
    applySignal(sig);
  }
}

function scheduleSignalFlush(): void {
  const hidden = typeof document !== 'undefined' && Boolean(document.hidden);
  if (hidden) {
    if (flushTimer === null) {
      flushTimer = setTimeout(() => {
        flushTimer = null;
        flushPendingSignals();
      }, HIDDEN_SIGNAL_FLUSH_MS);
    }
    return;
  }
  if (flushRaf || vitalsRaf) return;
  if (typeof globalThis.requestAnimationFrame === 'function') {
    flushRaf = globalThis.requestAnimationFrame(() => {
      flushPendingSignals();
    });
  }
}

/** Processes one core Event: State/Invalidate/Notice apply immediately; Signals coalesce per rAF. */
export function take(event: Event): void {
  if (event.kind === 'State') {
    const owner = stateCell.getSnapshot()?.me;
    if (owner && owner !== event.is.me) {
      lastLiveHostEvent = null;
      overviewCell.set(null);
      frameCell.set(null);
      detachedSession = sessionCell.getSnapshot()?.id ?? null;
      resetRoute();
      if (detachedSession) navigate({ is: 'SessionStarted' });
    }
    stateCell.set(event.is);
    if (sessionCell.getSnapshot()) recordingInputCell.set(followInput(recordingInputCell.getSnapshot(), event.is.setup));
    queryCache.retryPending();
    if (event.is.captions) {
      wakeVitals?.();
    }
    if (event.is.host.is === 'Live' && event.is.host.event) {
      lastLiveHostEvent = event.is.host.event;
    }
    setLang(event.is.setup.language ?? system);
    dispatchIdentityEvent({
      is: 'AuthChanged',
      auth: event.is.auth,
      signedIn: event.is.me !== null,
      rotationUnsaved: event.is.rotation_unsaved,
    });
  } else if (event.kind === 'Signal') {
    const { seq, signal } = event.is;
    if (seq <= (seenSeq[signal.of] ?? 0)) return;
    seenSeq[signal.of] = seq;
    if (signal.of === 'Session' || signal.of === 'Frame') {
      wakeVitals?.();
    }
    if (typeof globalThis.requestAnimationFrame === 'function') {
      pendingSignals[signal.of] = signal;
      scheduleSignalFlush();
    } else {
      applySignal(signal);
    }
  } else if (event.kind === 'Invalidate') {
    if (event.is.view === 'Calendar') {
      calendarVersionCell.update(previous => Math.max(previous, event.is.version));
      cityLoadCell.set(IDLE_CITY_LOAD);
    }
    queryCache.invalidate(event.is);
  } else if (event.kind === 'Notice') {
    const load = cityLoadCell.getSnapshot();
    if (load.status === 'loading' && CITY_CALENDAR_ERROR_CODES.has(event.is)) {
      cityLoadCell.set({ status: 'error', address: load.address, error: event.is });
      return;
    }
    say(event.is);
  } else if (event.kind === 'About') {
    if (!filingOutcomeShown(event.is.id)) say(event.is.code, undefined, event.is.id);
  }
}

/** Attaches a Bus, connects QueryCache, and starts the demand-driven rAF signal + vitals loop. */
export function startBus(bus: Bus): () => void {
  activeBus = bus;
  calendarVersionCell.set(-1);
  // Reset per-signal sequence watermarks and buffered frames so a fresh bus starts cleanly from seq 1.
  if (flushRaf && typeof globalThis.cancelAnimationFrame === 'function') {
    globalThis.cancelAnimationFrame(flushRaf);
  }
  flushRaf = 0;
  if (flushTimer !== null) {
    clearTimeout(flushTimer);
    flushTimer = null;
  }
  wakeVitals = null;
  for (const k of Object.keys(seenSeq) as Signal['of'][]) delete seenSeq[k];
  for (const k of Object.keys(pendingSignals) as Signal['of'][]) delete pendingSignals[k];
  queryCache.clear();
  queryCache.setExecutor(bus.query ? (q) => bus.query!(q) : null);

  const stopListen = bus.listen(take);
  let alive = true;
  let onVisibility: (() => void) | null = null;
  let onColorScheme: (() => void) | null = null;
  let colorMedia: MediaQueryList | null = null;

  if (typeof globalThis.matchMedia === 'function') {
    try {
      colorMedia = globalThis.matchMedia('(prefers-color-scheme: dark)');
      onColorScheme = () => {
        if (themeCell.getSnapshot() === 'system') {
          resolvedThemeCell.set(resolveTheme('system'));
        }
      };
      colorMedia.addEventListener?.('change', onColorScheme);
    } catch {
      colorMedia = null;
    }
  }

  if (bus.drawn && typeof globalThis.requestAnimationFrame === 'function') {
    const reportDrawn = bus.drawn;
    let vitals = emptyVitals();
    let quietFrames = 0;

    const scheduleVitals = () => {
      if (!alive || vitalsRaf) return;
      if (typeof document !== 'undefined' && document.hidden) return;
      vitalsRaf = globalThis.requestAnimationFrame(step);
    };

    const step = (now: number) => {
      vitalsRaf = 0;
      if (!alive) return;
      flushPendingSignals();
      const hidden = typeof document !== 'undefined' && Boolean(document.hidden);
      vitals = stepVitalsFrame(vitals, now, hidden);
      const frameSeq = seenSeq.Frame ?? 0;
      const [next, due] = reportVitals(vitals, frameSeq, now);
      vitals = next;
      if (due) reportDrawn(due.seq, due.gap_ms, due.gaps);
      if (hidden) return;
      const active =
        sessionCell.getSnapshot() !== null || frameSeq > vitals.reported || vitals.gaps > 0;
      if (active) {
        quietFrames = 0;
        vitalsRaf = globalThis.requestAnimationFrame(step);
      } else if (quietFrames < IDLE_VITALS_QUIET_FRAMES) {
        quietFrames++;
        vitalsRaf = globalThis.requestAnimationFrame(step);
      } else {
        // Parked at 0 Hz while idle: reset `last` so waking later reports no false frame gap.
        vitals = stepVitalsFrame(vitals, 0, true);
      }
    };

    wakeVitals = () => {
      quietFrames = 0;
      scheduleVitals();
    };

    if (typeof document !== 'undefined' && typeof document.addEventListener === 'function') {
      onVisibility = () => {
        if (document.hidden) {
          if (vitalsRaf && typeof globalThis.cancelAnimationFrame === 'function') {
            globalThis.cancelAnimationFrame(vitalsRaf);
          }
          vitalsRaf = 0;
          vitals = stepVitalsFrame(vitals, 0, true);
        } else {
          quietFrames = 0;
          scheduleVitals();
        }
      };
      document.addEventListener('visibilitychange', onVisibility);
    }
    scheduleVitals();
  }

  return () => {
    alive = false;
    wakeVitals = null;
    if (onVisibility && typeof document !== 'undefined' && typeof document.removeEventListener === 'function') {
      document.removeEventListener('visibilitychange', onVisibility);
    }
    if (colorMedia && onColorScheme) {
      colorMedia.removeEventListener?.('change', onColorScheme);
    }
    if (vitalsRaf && typeof globalThis.cancelAnimationFrame === 'function') {
      globalThis.cancelAnimationFrame(vitalsRaf);
    }
    vitalsRaf = 0;
    if (flushRaf && typeof globalThis.cancelAnimationFrame === 'function') {
      globalThis.cancelAnimationFrame(flushRaf);
    }
    flushRaf = 0;
    if (flushTimer !== null) {
      clearTimeout(flushTimer);
      flushTimer = null;
    }
    for (const k of Object.keys(pendingSignals) as Signal['of'][]) {
      delete pendingSignals[k];
    }
    stopListen();
    if (activeBus === bus) {
      activeBus = null;
      queryCache.setExecutor(null);
    }
  };
}

/** Resets all bus cells, sequence watermarks, cache, and route (for deterministic unit tests). */
export function resetChannel(): void {
  wakeVitals = null;
  if (flushRaf && typeof globalThis.cancelAnimationFrame === 'function') {
    globalThis.cancelAnimationFrame(flushRaf);
  }
  flushRaf = 0;
  if (flushTimer !== null) {
    clearTimeout(flushTimer);
    flushTimer = null;
  }
  if (vitalsRaf && typeof globalThis.cancelAnimationFrame === 'function') {
    globalThis.cancelAnimationFrame(vitalsRaf);
  }
  vitalsRaf = 0;
  for (const k of Object.keys(seenSeq) as Signal['of'][]) delete seenSeq[k];
  for (const k of Object.keys(pendingSignals) as Signal['of'][]) delete pendingSignals[k];
  lastLiveHostEvent = null;
  detachedSession = null;
  resetFilingOutcomes();
  stateCell.set(null);
  frameCell.set(null);
  sessionCell.set(null);
  levelCell.set(EMPTY_LEVEL);
  monitor = null;
  meterCell.set(null);
  recordingInputCell.set(null);
  elapsedCell.set(0);
  overviewCell.set(null);
  progressCell.set(EMPTY_PROGRESS);
  waterCell.set(null);
  statsCell.set(null);
  noticesCell.set([]);
  overlayCell.set(false);
  cityLoadCell.set(IDLE_CITY_LOAD);
  calendarVersionCell.set(-1);
  queryCache.clear();
  resetIdentitySheet();
  resetRoute();
}
