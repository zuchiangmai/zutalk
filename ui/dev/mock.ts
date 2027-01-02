// A scripted core covering all 10 L3 queries and all commands for browser dev and tests.
import pkg from '../package.json';
import { TITLE_MODEL_BYTES } from '../src/ds/stateView';
import type { Calendar } from '$proto/Calendar';
import type { Column } from '$proto/Column';
import type { Command } from '$proto/Command';
import type { Event } from '$proto/Event';
import type { Filing } from '$proto/Filing';
import type { Level } from '$proto/Level';
import type { LibraryFilter } from '$proto/LibraryFilter';
import type { LibraryRow } from '$proto/LibraryRow';
import type { MonthCount } from '$proto/MonthCount';
import type { Note } from '$proto/Note';
import type { OutboundRow } from '$proto/OutboundRow';
import type { Progress } from '$proto/Progress';
import type { Query } from '$proto/Query';
import type { QueryReply } from '$proto/QueryReply';
import type { RefineStatus } from '$proto/RefineStatus';
import type { Said } from '$proto/Said';
import type { Session } from '$proto/Session';
import type { State } from '$proto/State';
import type { TakeInfo } from '$proto/TakeInfo';
import type { Tally } from '$proto/Tally';
import type { Term } from '$proto/Term';
import type { TitleBy } from '$proto/TitleBy';
import type { TitleCandidate } from '$proto/TitleCandidate';
import type { Topic } from '$proto/Topic';
import type { TopicSummary } from '$proto/TopicSummary';
import type { ViewKind } from '$proto/ViewKind';
import type { Water } from '$proto/Water';
import type { Writing } from '$proto/Writing';
import type { Bus } from '../src/bus/channel';
import { KEY } from './key';
import { mockFind, mockLibraryOrder } from './find';
import { mockSearch } from './search';
import { SCRIPT, talk } from './talk';

/** Matches core/src/view/transcript.rs chunk size so pagination behaves identically in dev. */
const MOCK_CHUNK_LINES = 64;
const HOUR_MS = 3_600_000;
const DAY_MS = 24 * HOUR_MS;
const IMPORT_AT_ONCE_JOBS = 2;
const REFINE_AT_ONCE_JOBS = 5;
const FILE_AT_ONCE_JOBS = 4;
const IMPORT_BATCH_MAX_FILES = 64;

/** The bounded state before anything has happened. */
export const DEFAULT_CAPTION_PREFS = {
  scene: 'SelfView' as const,
  scenes: {
    self_view: {
      lines: 2,
      size: 'Auto' as const,
      font_px: null,
      bg: 'Half' as const,
      opacity: null,
      light: false,
      sans: false,
      top: false,
      always_on_top: false,
      click_through: false,
      auto_hide: false,
      fullscreen: false,
      geometry: null,
    },
    band: {
      lines: 2,
      size: 'Auto' as const,
      font_px: null,
      bg: 'Solid' as const,
      opacity: null,
      light: false,
      sans: false,
      top: true,
      always_on_top: true,
      click_through: false,
      auto_hide: false,
      fullscreen: false,
      geometry: null,
    },
    stage: {
      lines: 3,
      size: 'Auto' as const,
      font_px: null,
      bg: 'Solid' as const,
      opacity: null,
      light: false,
      sans: false,
      top: false,
      always_on_top: false,
      click_through: false,
      auto_hide: false,
      fullscreen: true,
      geometry: null,
    },
  },
};

export const EMPTY: State = {
  version: '0.9.5',
  restart_busy: false,
  me: null,
  auth: { is: 'Idle' },
  handle: null,
  rotation_unsaved: false,
  update: null,
  diagnostics: { is: 'Idle' },
  feedback: { is: 'Idle' },
  update_status: { is: 'Idle' },
  title_model: 'Missing',
  keys: [
    ['soniox', 'Nowhere'],
    ['openrouter', 'Nowhere'],
  ],
  left: null,
  quota: null,
  setup: {
    spoken: [],
    shown: [],
    record_only: false,
    sound: 'Mic',
    device: null,
    mode: 'Audience',
    language: null,
    keep: null,
    quality: 'Meeting',
    caption: DEFAULT_CAPTION_PREFS,
    city: null,
    topics: [],
    venue: {
      enabled: false,
      city: '',
      space: '',
      space_name: '',
      quiet_hours_on: true,
      quiet_start_min: 23 * 60 + 30,
      quiet_end_min: 7 * 60 + 30,
      live_captions: false,
      stage_view: false,
      tz_offset_min: 0,
    },
  },
  devices: [],
  system_audio: true,
  languages: [
    'en', 'fr', 'es', 'de', 'zh', 'ja', 'ko', 'th', 'vi', 'id', 'ms', 'pt', 'it', 'nl', 'ru', 'uk', 'pl', 'tr', 'ar', 'he', 'hi',
  ],
  exporters: ['markdown', 'srt', 'vtt', 'audio'],
  host: { is: 'Idle' },
  unmoved: [],
  local_shelf: { recordings: 0, adopted: false },
  captions: false,
  venue: {
    phase: 'Off',
    space: '',
    space_name: '',
    reel_started_ms: null,
    elapsed_ms: 0,
    paused_until_ms: null,
    queued_segments: 0,
    queued_bytes: 0,
    synced_reels: 0,
    offline: false,
    last_error: null,
    spaces: [],
    transfers: [],
  },
};

function monthBucket(ms: number, tzOffsetMin: number): string {
  // Shift timestamp by local offset (minutes east of UTC) before reading UTC year/month.
  const shifted = new Date(ms + tzOffsetMin * 60_000);
  const y = shifted.getUTCFullYear();
  const m = String(shifted.getUTCMonth() + 1).padStart(2, '0');
  return `${y}-${m}`;
}

function matchesFilter(r: LibraryRow, filter: LibraryFilter): boolean {
  if (filter.draft_only && !r.draft) return false;
  if (filter.audio_only && !r.audio) return false;
  if (filter.filed_only && !r.filed) return false;
  if (filter.language && !r.spoken.includes(filter.language)) return false;
  if (filter.tag && !r.tags.some((t) => t.label === filter.tag)) return false;
  return true;
}

const sayScript = (lang: string) => SCRIPT[lang] ?? SCRIPT.en;

function makeLines(spoken: string[], refined: boolean): [string, Said][] {
  const [lang, ...others] = spoken.length > 1 ? spoken : [spoken[0] ?? 'en', spoken[0] === 'en' ? 'zh' : 'en'];
  const base = sayScript(lang);
  return base.concat(base).map((rawText, i) => {
    const text = refined ? rawText : i % 2 === 0 ? rawText.replace(/[。.]$/, '') : rawText;
    const translations = Object.fromEntries(others.map((o) => [o, sayScript(o)[i % 4]]));
    const via: Record<string, string> = {
      text: refined ? 'stt-async-v6' : 'stt-rt-v4',
      ...Object.fromEntries(others.map((o) => [o, refined ? 'deepseek-v4' : 'stt-rt-v4'])),
    };
    if (refined && i === 2) via.text = 'hand';
    if (refined && i === 5 && others[0]) {
      via[others[0]] = 'unclear';
      translations[others[0]] = '';
    }
    const said: Said = {
      t0: i * 4_200,
      t1: i * 4_200 + 3_800,
      speaker: String(1 + (i % 2)),
      language: lang,
      text,
      translations,
      via,
      incomplete: !refined && i === 7,
    };
    return [`k${i}`, said];
  });
}

type MockRec = {
  row: LibraryRow;
  shown: string[];
  source: string;
  currentTake: number;
  takes: Map<number, { lines: [string, Said][]; is_live: boolean; written_at: number }>;
  speakers: Record<string, string>;
  notes: Note[];
  note: string;
  filed: Filing | null;
  refine: RefineStatus;
  title_candidates: TitleCandidate[];
};

function makeTakeInfos(rec: MockRec): TakeInfo[] {
  return [...rec.takes.entries()]
    .sort(([a], [b]) => a - b)
    .map(([take, info]) => ({
      take,
      lines: info.lines.length,
      is_live: info.is_live,
      is_current: take === rec.currentTake,
      written_at: info.written_at,
    }));
}

/**
 * Stand-in city faults chosen by address prefix, so the filing flow can be walked without a
 * network: `load` refuses the calendar, `file` ends a filing with that code, and `wait` keeps a
 * filing waiting to try again with that code until `RetryFile` gets it through.
 */
export const MOCK_CITY_FAULTS: readonly { prefix: string; load?: string; file?: string; wait?: string }[] = [
  { prefix: 'offline.', load: 'city.unreachable' },
  { prefix: 'missing.', load: 'city.unknown' },
  { prefix: 'busy.', load: 'city.busy' },
  { prefix: 'full.', file: 'city.full' },
  { prefix: 'flaky.', wait: 'city.unreachable' },
];

/** First wait of a stand-in filing before it tries again, doubling like the core's `AGAIN_MS`. */
export const MOCK_FILE_AGAIN_MS = 60_000;

/** Delay between two steps of a stand-in filing. */
export const MOCK_FILE_STEP_MS = 700;

/** Recordings whose playback fails in the mock, by id, with the code the core would give. */
export const MOCK_LISTEN_FAULTS: readonly { id: string; code: string }[] = [
  { id: 'r4', code: 'listen.read' },
];

const MOCK_LISTEN_STRETCH_MS = 10_000;
const MOCK_LISTEN_RATE_HZ = 16_000;

function mockPcm(fromMs: number, toMs: number): string {
  const frames = Math.max(0, Math.round(((toMs - fromMs) * MOCK_LISTEN_RATE_HZ) / 1000));
  let raw = '';
  for (let i = 0; i < frames; i++) {
    const seconds = fromMs / 1000 + i / MOCK_LISTEN_RATE_HZ;
    const swell = 0.25 + 0.55 * Math.abs(Math.sin(seconds * 0.9));
    const value = Math.round(Math.sin(2 * Math.PI * 220 * seconds) * swell * 6_000) & 0xffff;
    raw += String.fromCharCode(value & 0xff, value >> 8);
  }
  return btoa(raw);
}

const MOCK_CITY_ADDRESS = /^(?:https:\/\/)?[a-z0-9-]+(?:\.[a-z0-9-]+)+$|^http:\/\/(?:localhost|127\.0\.0\.1):\d+$/i;

function mockCityFault(address: string) {
  const host = address.trim().replace(/^https:\/\//, '');
  return MOCK_CITY_FAULTS.find(fault => host.startsWith(fault.prefix));
}

const PCM_PEAK = 32768;
const SPEECH_RMS = 6500;
const SPEECH_CREST = 4;

export function mockBus(recording = false, preview = false): Bus {
  const now = Date.now();
  const makeDemoQuota = () => ({
    resets_at: Date.now() + 12 * HOUR_MS,
    services: [
      { service: 'soniox', used: 6, limit: 40, remaining: 34 },
      { service: 'openrouter', used: 4, limit: 30, remaining: 26 },
    ],
    max_async_per_user: 5,
  });

  const s: State = structuredClone({
    ...EMPTY,
    me: 'did:zu:z6Mkq3demo8Fh2',
    handle: 'demo.zuzalu.ink',
    keys: [
      ['soniox', 'Granted'],
      ['openrouter', 'Own'],
    ],
    left: 12_400_000,
    quota: makeDemoQuota(),
    local_shelf: { recordings: 2, adopted: true },
    update: '0.9.1',
    update_status: { is: 'Ready', version: '0.9.1' },
    setup: {
      spoken: ['zh', 'th'],
      shown: ['zh', 'th', 'en'],
      record_only: false,
      sound: 'Mic',
      device: null,
      mode: 'Audience',
      language: null,
      keep: 30,
      quality: 'Meeting',
      caption: structuredClone(DEFAULT_CAPTION_PREFS),
      city: 'demo.city.local',
      topics: [],
      venue: structuredClone(EMPTY.setup.venue),
    },
    devices: [
      { id: 'mbp', name: 'MacBook Pro Microphone', default: true },
      { id: 'usb', name: 'USB Microphone', default: false },
    ],
    unmoved: preview ? [] : ([['Board call', 'migrate.audio'] as [string, string]]),
  });

  if (preview) {
    s.version = pkg.version;
    s.handle = 'recorder.zuchiangmai.com';
    s.update = null;
    s.update_status = { is: 'Idle' };
    s.setup.language = 'zh-Hans';
    s.setup.spoken = ['zh'];
    s.setup.shown = ['zh', 'en'];
    s.setup.keep = null;
    s.setup.city = 'zuchiangmai.com';
    s.setup.venue = {
      enabled: true,
      city: 'zuchiangmai.com',
      space: 'zu://did:zu:zcm/space/item/main-stage',
      space_name: 'Main Stage',
      quiet_hours_on: true,
      quiet_start_min: 23 * 60 + 30,
      quiet_end_min: 7 * 60 + 30,
      live_captions: true,
      stage_view: false,
      tz_offset_min: 480,
    };
    s.venue = {
      phase: 'Off',
      space: 'zu://did:zu:zcm/space/item/main-stage',
      space_name: 'Main Stage',
      reel_started_ms: null,
      elapsed_ms: 0,
      paused_until_ms: null,
      queued_segments: 0,
      queued_bytes: 0,
      synced_reels: 3,
      offline: false,
      last_error: null,
      spaces: [
        { path: 'zu://did:zu:zcm/space/item/main-stage', name: 'Main Stage', place: '1F Hall' },
        { path: 'zu://did:zu:zcm/space/item/workshop-b', name: 'Workshop B', place: '2F Studio' },
        { path: 'zu://did:zu:zcm/space/item/garden-pavilion', name: 'Garden Pavilion', place: 'Courtyard' },
      ],
      transfers: [
        {
          reel_key: 'reel-prev-2',
          space: 'zu://did:zu:zcm/space/item/main-stage',
          space_name: 'Main Stage',
          start: now - 50 * 60_000,
          end: now - 15 * 60_000,
          parts_done: 7,
          parts_total: 7,
          bytes_queued: 0,
          state: 'Synced',
          error: null,
        },
        {
          reel_key: 'reel-prev-1',
          space: 'zu://did:zu:zcm/space/item/workshop-b',
          space_name: 'Workshop B',
          start: now - 110 * 60_000,
          end: now - 70 * 60_000,
          parts_done: 8,
          parts_total: 8,
          bytes_queued: 0,
          state: 'Synced',
          error: null,
        },
      ],
    };
  }

  const makeRow = (
    id: string,
    started: number,
    length_ms: number,
    title: string,
    spoken: string[],
    opts: {
      draft?: boolean;
      audio?: boolean;
      filed?: boolean;
      refine_failed?: string | null;
      title_by?: TitleBy;
      tags?: { label: string; at_ms: number }[];
      topics?: string[];
    } = {},
  ): LibraryRow => ({
    id,
    started,
    length_ms,
    title,
    title_by: opts.title_by ?? (title ? 'Ai' : 'None'),
    tags: opts.tags ?? [],
    topics: opts.topics ?? [],
    preview: sayScript(spoken[0])[0],
    spoken,
    draft: opts.draft ?? false,
    audio: opts.audio ?? true,
    filed: opts.filed ?? false,
    refine_failed: opts.refine_failed ?? null,
  });

  const buildRec = (
    r: LibraryRow,
    opts: {
      refined: boolean;
      notes?: Note[];
      speakers?: Record<string, string>;
      filed?: Filing | null;
      refine?: RefineStatus;
      title_candidates?: TitleCandidate[];
    },
  ): MockRec => {
    const takes = new Map<number, { lines: [string, Said][]; is_live: boolean; written_at: number }>();
    takes.set(0, { lines: makeLines(r.spoken, false), is_live: true, written_at: r.started + r.length_ms });
    if (opts.refined) {
      takes.set(1, { lines: makeLines(r.spoken, true), is_live: false, written_at: r.started + r.length_ms + 30_000 });
    }
    return {
      row: r,
      shown: [...r.spoken, ...(r.spoken.includes('en') ? [] : ['en'])],
      source: 'mic',
      currentTake: opts.refined ? 1 : 0,
      takes,
      speakers: opts.speakers ?? { '1': '' },
      notes: opts.notes ?? [],
      note: '',
      filed: opts.filed ?? null,
      refine: opts.refine ?? (opts.refined ? { is: 'Refined', take: 1 } : { is: 'Draft', why: null }),
      title_candidates: opts.title_candidates ?? (r.title ? [{ by: r.title_by, text: r.title }] : []),
    };
  };

  const filingR3: Filing = {
    city: 'demo.city.local',
    did: 'did:zu:citydemo',
    event: 'zu://did:zu:organizer/ev/event/k1',
    title: 'Community kitchen sharing',
    audio: false,
    key: 'f1',
    state: 'city.filed',
  };

  const bookTopicId = 'b00c10b0000000000000000000000001';
  const kitchenTopicId = 'c0000000000000000000000000000002';
  s.setup.topics = [bookTopicId];

  let recs: MockRec[] = [
    buildRec(
      makeRow('r1', now - 2 * HOUR_MS, 1_820_000, 'Book club: Invisible Cities night three', ['zh', 'th'], {
        title_by: 'Ai',
        topics: [bookTopicId],
        tags: [
          { label: 'Cities of memory', at_ms: 4_200 },
          { label: 'Valdrada', at_ms: 12_600 },
          { label: 'Reading aloud', at_ms: 25_200 },
        ],
      }),
      {
        refined: true,
        speakers: { '1': 'Host', '2': 'Reader' },
        notes: [
          { key: 'n1', at_ms: 4_200, text: 'Save this Thailand reading chapter for the final night', anchor: 'k1' },
          { key: 'n2', at_ms: 12_600, text: '', anchor: 'k3' },
        ],
        title_candidates: [
          { by: 'Ai', text: 'Book club: Invisible Cities night three' },
          { by: 'Ai', text: 'Cities of memory and Valdrada' },
          { by: 'Opening', text: sayScript('zh')[0] },
        ],
      },
    ),
    buildRec(makeRow('r2', now - 26 * HOUR_MS, 312_000, '', ['en'], { draft: true }), {
      refined: false,
    }),
    buildRec(
      makeRow('r3', now - 3 * DAY_MS, 2_700_000, 'Community kitchen sharing', ['th', 'en'], {
        filed: true,
        title_by: 'Hand',
        topics: [kitchenTopicId],
        tags: [
          { label: 'Shift schedule', at_ms: 4_200 },
          { label: 'Pantry budget', at_ms: 16_800 },
        ],
      }),
      { refined: true, filed: filingR3 },
    ),
    buildRec(
      makeRow('r4', now - 35 * DAY_MS, 1_140_000, 'Field interview · woodshop', ['zh', 'en'], {
        draft: true,
        refine_failed: 'keys.async_refused',
        tags: [{ label: 'Safety briefing', at_ms: 0 }],
      }),
      {
        refined: false,
        refine: { is: 'Failed', code: 'keys.async_refused', at: now - 35 * DAY_MS + 1_200_000 },
      },
    ),
    buildRec(makeRow('r5', now - 70 * DAY_MS, 950_000, 'Design review archive', ['zh'], { audio: false }), {
      refined: true,
    }),
  ];

  const gone = new Map<string, MockRec>();
  let terms: Term[] = [
    { said: 'Chiang Mai', written: { zh: '清迈', th: 'เชียงใหม่' } },
    { said: 'Shared kitchen', written: { zh: '共享厨房', th: 'ครัวรวม' } },
  ];
  let topics: Topic[] = [
    {
      id: 'always',
      name: '',
      domain: '',
      facts: [],
      background: 'Words used in every session: local places and community spaces.',
      terms: structuredClone(terms),
      translation_terms: [],
      source_file: null,
      suggested_terms: [],
      pinned: true,
      updated_at: now - DAY_MS,
    },
    {
      id: bookTopicId,
      name: 'Book club · Invisible Cities',
      domain: 'Literature',
      facts: [
        { key: 'Work', value: 'Invisible Cities' },
        { key: 'Location', value: 'Chiang Mai' },
      ],
      background: 'Weekly reading group reading chapters aloud and discussing imaginary cities in Chinese and English.',
      terms: [
        { said: 'Kublai Khan', written: { zh: '忽必烈', th: 'กุบไลข่าน' } },
        { said: 'Venice', written: { zh: '威尼斯' } },
      ],
      translation_terms: [{ source: 'Invisible Cities', target: '看不见的城市' }],
      source_file: 'night-three-handout.md',
      suggested_terms: ['Valdrada', 'Isidora', 'Zenobia'],
      pinned: false,
      updated_at: now - 3 * HOUR_MS,
    },
    {
      id: kitchenTopicId,
      name: 'Community weekly sync',
      domain: 'Community',
      facts: [{ key: 'Focus', value: 'Kitchen & woodshop' }],
      background: 'Weekly community sync covering kitchen shifts, pantry shopping, and woodshop maintenance.',
      terms: [{ said: 'Woodshop', written: { zh: '木工坊' } }],
      translation_terms: [],
      source_file: null,
      suggested_terms: [],
      pinned: false,
      updated_at: now - 2 * DAY_MS,
    },
  ];
  const topicSizeChars = (t: Topic): number =>
    t.name.length +
    t.domain.length +
    t.facts.reduce((n, f) => n + f.key.length + f.value.length, 0) +
    t.background.length +
    t.terms.reduce(
      (n, term) =>
        n +
        term.said.length +
        Object.values(term.written).reduce((m, v) => m + (v?.length ?? 0), 0),
      0,
    ) +
    t.translation_terms.reduce((n, p) => n + p.source.length + p.target.length, 0);
  let city: Calendar | null = null;
  let noteSeq = 10;
  let importSeq = 0;
  const cancelledIds = new Set<string>();
  const importQueue: string[] = [];
  const refineQueue: string[] = [];
  const fileQueue: Array<{ id: string; event: string; audio: boolean }> = [];
  const fileRuns = new Map<string, { run: number; at: number; tries: number; job: { id: string; event: string; audio: boolean } }>();
  let fileRunSeq = 0;
  const progress: Progress = {
    imports: [],
    refines: [],
    files: [],
    queued_imports: 0,
    queued_refines: 0,
    queued_files: 0,
    refine: null,
    file: null,
    move_old: preview ? null : { id: 'r4', step: 'moving', done: 41, of: 175 },
    title: null,
  };
  let session: Session | null = null;
  let version = 1;
  const seq = { Frame: 0, Session: 0, Level: 0, Progress: 0, Water: 0, Stats: 0 };
  let on: (e: Event) => void = () => {};

  const syncLegacyProgress = () => {
    progress.refine = progress.refines[0] ?? null;
    progress.file = progress.files[0] ?? null;
    progress.queued_imports = importQueue.length;
    progress.queued_refines = refineQueue.length;
    progress.queued_files = fileQueue.length;
  };

  const setLaneWriting = (lane: Writing[], id: string, next: Writing | null) => {
    const idx = lane.findIndex((w) => w.id === id);
    if (next === null) {
      if (idx >= 0) lane.splice(idx, 1);
    } else if (idx >= 0) {
      lane[idx] = next;
    } else if (lane.length < 16) {
      lane.push(next);
    }
    syncLegacyProgress();
  };

  const emit = () => on({ kind: 'State', is: structuredClone(s) });
  const emitSession = () =>
    on({ kind: 'Signal', is: { seq: ++seq.Session, signal: { of: 'Session', is: structuredClone(session) } } });
  const emitProgress = () =>
    on({ kind: 'Signal', is: { seq: ++seq.Progress, signal: { of: 'Progress', is: structuredClone(progress) } } });
  const emitLevel = (level: Level) =>
    on({ kind: 'Signal', is: { seq: ++seq.Level, signal: { of: 'Level', is: level } } });
  const emitWater = (water: Water) =>
    on({ kind: 'Signal', is: { seq: ++seq.Water, signal: { of: 'Water', is: water } } });
  const emitStats = (stats: Tally) =>
    on({ kind: 'Signal', is: { seq: ++seq.Stats, signal: { of: 'Stats', is: stats } } });
  const emitInvalidate = (view: ViewKind, key: string | null = null) =>
    on({ kind: 'Invalidate', is: { view, key, version: ++version } });
  const emitFrame = (columns: Column[]) =>
    on({
      kind: 'Signal',
      is: {
        seq: ++seq.Frame,
        signal: { of: 'Frame', is: { t_audio: session ? Date.now() - session.started : 0, columns } },
      },
    });

  const later = (ms: number, f: () => void) => setTimeout(() => (f(), emit()), ms);
  const laterSession = (ms: number, f: () => void) => setTimeout(() => (f(), emitSession()), ms);

  const pumpRefines = (): void => {
    while (progress.refines.length < REFINE_AT_ONCE_JOBS && refineQueue.length > 0) {
      const nextId = refineQueue.shift()!;
      if (cancelledIds.has(nextId) || !recs.some((x) => x.row.id === nextId)) continue;
      stepRefine(nextId);
    }
    syncLegacyProgress();
  };

  const stepRefine = (
    id: string,
    steps = ['closing', 'uploading', 'transcribing', 'translating', 'signing'],
    done = 0,
  ): void => {
    if (cancelledIds.has(id) || !recs.some((x) => x.row.id === id)) {
      setLaneWriting(progress.refines, id, null);
      pumpRefines();
      emitProgress();
      return;
    }
    const [step] = steps;
    const total = 5;
    setLaneWriting(progress.refines, id, step ? { id, step, done, of: total } : null);
    if (!step) pumpRefines();
    emitProgress();
    const rec = recs.find((x) => x.row.id === id);
    if (rec && step) {
      rec.refine = { is: 'Refining', step, done, of: total };
      emitInvalidate('Recording', id);
    }
    if (!step && rec) {
      rec.row.draft = false;
      rec.row.refine_failed = null;
      rec.takes.set(1, { lines: makeLines(rec.row.spoken, true), is_live: false, written_at: Date.now() });
      rec.currentTake = 1;
      rec.refine = { is: 'Refined', take: 1 };
      emitInvalidate('Library');
      emitInvalidate('Recording', id);
      emitInvalidate('Transcript', id);
      emitInvalidate('Search');
    }
    if (step) {
      setTimeout(() => stepRefine(id, steps.slice(1), done + 1), 350);
    }
  };

  const runRefine = (id: string): void => {
    cancelledIds.delete(id);
    if (progress.refines.some((w) => w.id === id) || refineQueue.includes(id)) return;
    if (progress.refines.length >= REFINE_AT_ONCE_JOBS) {
      refineQueue.push(id);
      syncLegacyProgress();
      emitProgress();
      return;
    }
    stepRefine(id);
  };

  const pumpImports = (): void => {
    while (progress.imports.length < IMPORT_AT_ONCE_JOBS && importQueue.length > 0) {
      const nextId = importQueue.shift()!;
      if (cancelledIds.has(nextId) || !recs.some((x) => x.row.id === nextId)) continue;
      stepImport(nextId);
    }
    syncLegacyProgress();
  };

  const stepImport = (id: string, steps = ['decoding', 'sealing'], done = 0): void => {
    if (cancelledIds.has(id) || !recs.some((x) => x.row.id === id)) {
      setLaneWriting(progress.imports, id, null);
      pumpImports();
      emitProgress();
      return;
    }
    const [step] = steps;
    setLaneWriting(progress.imports, id, step ? { id, step, done, of: 2 } : null);
    if (!step) {
      pumpImports();
      emitProgress();
      runRefine(id);
      return;
    }
    emitProgress();
    setTimeout(() => stepImport(id, steps.slice(1), done + 1), 250);
  };

  const pumpFiles = (): void => {
    while (progress.files.length < FILE_AT_ONCE_JOBS && fileQueue.length > 0) {
      const job = fileQueue.shift()!;
      if (cancelledIds.has(job.id) || !recs.some((x) => x.row.id === job.id)) continue;
      stepFile(job);
    }
    syncLegacyProgress();
  };

  const stepFile = (job: { id: string; event: string; audio: boolean }, n = 0, run = 0, hurried = false): void => {
    if (run === 0) {
      fileRunSeq += 1;
      run = fileRunSeq;
      fileRuns.set(job.id, { run, at: 0, tries: 0, job });
    }
    const going = fileRuns.get(job.id);
    if (!going || going.run !== run) return;
    going.at = n;
    if (cancelledIds.has(job.id) || !recs.some((x) => x.row.id === job.id)) {
      fileRuns.delete(job.id);
      setLaneWriting(progress.files, job.id, null);
      pumpFiles();
      emitProgress();
      return;
    }
    const waitsFor = n === 0 && !hurried ? mockCityFault(city?.address ?? '')?.wait : undefined;
    if (waitsFor) {
      going.tries += 1;
      const waitMs = MOCK_FILE_AGAIN_MS * 2 ** (going.tries - 1);
      const pending = recs.find((r) => r.row.id === job.id);
      if (pending && pending.filed?.state !== '') {
        const title = city?.events.find((e) => e.path === job.event)?.title ?? '';
        pending.filed = { city: city?.address ?? '', did: city?.did ?? '', event: job.event, title, audio: job.audio, key: 'f', state: '' };
        emitInvalidate('Recording', job.id);
        emitInvalidate('Outbound');
      }
      setLaneWriting(progress.files, job.id, { id: job.id, step: waitsFor, done: 0, of: 0, retry_at_ms: Date.now() + waitMs });
      emitProgress();
      setTimeout(() => stepFile(job, 0, run), waitMs);
      return;
    }
    const title = city?.events.find((e) => e.path === job.event)?.title ?? '';
    const filed: Filing = {
      city: city?.address ?? '',
      did: city?.did ?? '',
      event: job.event,
      title,
      audio: job.audio,
      key: 'f',
      state: '',
    };
    setLaneWriting(
      progress.files,
      job.id,
      n < 4 ? { id: job.id, step: n ? 'audio' : 'filing', done: n, of: 3 } : null,
    );
    if (n >= 4) pumpFiles();
    emitProgress();
    const rec = recs.find((r) => r.row.id === job.id);
    const refused = n === 1 ? mockCityFault(filed.city)?.file : undefined;
    if (refused) {
      fileRuns.delete(job.id);
      setLaneWriting(progress.files, job.id, null);
      pumpFiles();
      emitProgress();
      if (rec) {
        rec.filed = { ...filed, state: refused };
        emitInvalidate('Recording', job.id);
        emitInvalidate('Outbound');
      }
      on({ kind: 'About', is: { code: refused, id: job.id } });
      return;
    }
    if (rec) {
      rec.filed = { ...filed, state: n < 4 ? '' : 'city.filed' };
      rec.row.filed = n === 4;
      emitInvalidate('Recording', job.id);
      emitInvalidate('Outbound');
      if (n === 4) emitInvalidate('Library');
    }
    if (n === 4) {
      fileRuns.delete(job.id);
      on({ kind: 'About', is: { code: 'city.filed', id: job.id } });
    }
    if (n < 4) setTimeout(() => stepFile(job, n + 1, run), MOCK_FILE_STEP_MS);
  };

  const withdrawFile = (id: string, reached: boolean): void => {
    const code = reached ? 'city.cancelled.sent' : 'city.cancelled';
    const rec = recs.find((r) => r.row.id === id);
    if (rec?.filed) {
      rec.filed = { ...rec.filed, audio: false, state: code };
      emitInvalidate('Recording', id);
      emitInvalidate('Outbound');
    }
    on({ kind: 'About', is: { code, id } });
  };

  let titleDownload = 0;
  const handlers: { [D in Command['do']]: (c: Extract<Command, { do: D }>) => void } = {
    MicCheck: ({ on }) => {
      s.mic_check = on ? 'checking' : undefined;
      emit();
    },
    Start: () => {
      if (session || s.venue.phase !== 'Off') {
        on({ kind: 'Notice', is: 'recording.under_way' });
        return;
      }
      const id = `s${Date.now()}`;
      const outbound = s.host.is === 'Armed' && s.host.captions && s.host.link !== null;
      const viewers = s.host.is === 'Armed' && outbound ? s.host.viewers : 0;
      const eventTitle = s.host.is === 'Armed' ? (s.host.event?.title ?? null) : null;
      if (s.host.is === 'Armed') {
        s.host = {
          is: 'Live',
          event: s.host.event,
          outbound,
          link: outbound ? s.host.link : null,
          viewers,
        };
      }
      session = {
        id,
        started: Date.now(),
        status: s.setup.record_only ? { is: 'AudioOnly', why: 'captions.off' } : { is: 'Connecting' },
        outbound,
        viewers,
        event_title: eventTitle,
      };
      // Create live placeholder recording so live notes can persist against session.id.
      const liveRow = makeRow(id, session.started, 0, '', s.setup.spoken.length ? s.setup.spoken : ['en'], {
        draft: true,
      });
      recs.unshift(buildRec(liveRow, { refined: false }));
      emitSession();
      emitInvalidate('Library');
      emitInvalidate('Recording', id);
      if (!s.setup.record_only) laterSession(800, () => session && (session.status = { is: 'Recording' }));
    },
    Import: ({ paths }) => {
      if (paths.length === 0) return;
      if (paths.length > IMPORT_BATCH_MAX_FILES) {
        on({ kind: 'Notice', is: 'import.too_many' });
        return;
      }
      if (paths.some((p) => !p.trim())) {
        on({ kind: 'Notice', is: 'audio.file.open' });
        return;
      }
      const spoken = s.setup.spoken.length ? s.setup.spoken : ['en'];
      const createdIds: string[] = [];
      for (const rawPath of paths) {
        const id = `imp${Date.now()}_${++importSeq}`;
        const leaf = rawPath.split(/[\\/]/).pop() ?? rawPath;
        const stem = leaf.replace(/\.[^.]+$/, '').trim();
        const row = makeRow(id, Date.now(), 90_000, stem, spoken, {
          draft: true,
          title_by: stem ? 'File' : 'None',
        });
        recs.unshift(buildRec(row, { refined: false }));
        createdIds.push(id);
      }
      emitInvalidate('Library');
      for (const id of createdIds) {
        emitInvalidate('Recording', id);
        if (progress.imports.length < IMPORT_AT_ONCE_JOBS) {
          stepImport(id);
        } else {
          importQueue.push(id);
          syncLegacyProgress();
          emitProgress();
        }
      }
    },
    Pause: () => session && ((session.status = { is: 'Paused' }), emitSession()),
    Resume: () => session && ((session.status = { is: 'Recording' }), emitSession()),
    Stop: () => {
      if (!session) return;
      const id = session.id;
      const elapsed = Math.max(1_000, Date.now() - session.started);
      const existing = recs.find((r) => r.row.id === id);
      if (existing) {
        existing.row.length_ms = elapsed;
      } else {
        const r = makeRow(id, session.started, elapsed, '', s.setup.spoken, { draft: true });
        recs.unshift(buildRec(r, { refined: false }));
      }
      session = null;
      if (s.host.is !== 'Idle') s.host = { is: 'Idle' };
      emitSession();
      emitFrame([]);
      emitLevel({ rms: 0, peak: 0 });
      emitInvalidate('Library');
      emitInvalidate('Recording', id);
      runRefine(id);
    },
    Reconnect: () => {
      if (!session) return;
      session.status = { is: 'Connecting' };
      emitSession();
      laterSession(600, () => session && (session.status = { is: 'Recording' }));
    },
    Setup: (c) => {
      s.setup = c.setup;
      if (!c.setup.venue.enabled) {
        s.venue.phase = 'Off';
        s.venue.reel_started_ms = null;
        s.venue.elapsed_ms = 0;
        s.venue.paused_until_ms = null;
        s.captions = false;
        if (s.host.is !== 'Idle') {
          s.host = { is: 'Idle' };
        }
      }
    },
    Change: ({ id, change: c }) => {
      const rec = recs.find((r) => r.row.id === id);
      if (!rec) return;
      if (c.what === 'Title') {
        rec.row.title = c.text;
        emitInvalidate('Library');
        emitInvalidate('Search');
      }
      if (c.what === 'Note') rec.note = c.text;
      if (c.what === 'Speaker') rec.speakers[c.label] = c.name;
      if (c.what === 'Line') {
        const currentLines = rec.takes.get(rec.currentTake)?.lines ?? [];
        const line = currentLines.find(([k]) => k === c.key)?.[1];
        if (line) {
          if (line.language === c.language) line.text = c.text;
          else line.translations[c.language] = c.text;
          line.via[line.language === c.language ? 'text' : c.language] = 'hand';
          emitInvalidate('Transcript', id);
          emitInvalidate('Search');
        }
      }
      emitInvalidate('Recording', id);
    },
    Note: ({ id, op }) => {
      const rec = recs.find((r) => r.row.id === id);
      if (!rec) return;
      if (op.op === 'Add') {
        rec.notes.push({
          key: `n${++noteSeq}`,
          at_ms: op.at_ms,
          text: op.text,
          anchor: op.anchor,
          ...(op.quote ? { quote: op.quote } : {}),
          ...(op.anchors && op.anchors.length > 0 ? { anchors: op.anchors } : {}),
        });
      } else if (op.op === 'Edit') {
        const target = rec.notes.find((n) => n.key === op.key);
        if (target) target.text = op.text;
      } else if (op.op === 'Remove') {
        rec.notes = rec.notes.filter((n) => n.key !== op.key);
      }
      emitInvalidate('Recording', id);
      emitInvalidate('Search');
    },
    Refine: (c) => runRefine(c.id),
    Remove: (c) => {
      cancelledIds.add(c.id);
      const target = recs.find((r) => r.row.id === c.id);
      if (target) gone.set(c.id, target);
      recs = recs.filter((r) => r.row.id !== c.id);
      const removeQueued = (q: string[]) => {
        for (let i = q.length - 1; i >= 0; i--) {
          if (q[i] === c.id) q.splice(i, 1);
        }
      };
      removeQueued(importQueue);
      removeQueued(refineQueue);
      for (let i = fileQueue.length - 1; i >= 0; i--) {
        if (fileQueue[i].id === c.id) fileQueue.splice(i, 1);
      }
      setLaneWriting(progress.imports, c.id, null);
      setLaneWriting(progress.refines, c.id, null);
      setLaneWriting(progress.files, c.id, null);
      pumpImports();
      pumpRefines();
      pumpFiles();
      emitProgress();
      emitInvalidate('Library');
      emitInvalidate('Recording', c.id);
      emitInvalidate('Search');
    },
    Restore: (c) => {
      cancelledIds.delete(c.id);
      const prev = gone.get(c.id);
      if (prev) {
        recs.push(prev);
        recs.sort((a, b) => b.row.started - a.row.started);
        gone.delete(c.id);
        emitInvalidate('Library');
        emitInvalidate('Recording', c.id);
        emitInvalidate('Search');
      }
    },
    Export: () => on({ kind: 'Notice', is: 'copied' }),
    CopyTranscript: () => on({ kind: 'Notice', is: 'copied' }),
    HostArm: (c) => {
      if (!s.me) {
        on({ kind: 'Notice', is: 'sign_in.first' });
        return;
      }
      if (session || (s.venue.phase !== 'Off' && (c.event !== null || !c.captions))) {
        on({ kind: 'Notice', is: 'recording.under_way' });
        return;
      }
      if (!c.captions) {
        s.host = { is: 'Armed', event: c.event, captions: false, link: null, viewers: 0 };
        return;
      }
      s.host = { is: 'Arming', event: c.event, captions: true };
      later(400, () => {
        if (s.host.is === 'Arming') {
          const roomLink = `${globalThis.location?.origin ?? 'http://localhost'}/r/live#${KEY}`;
          s.host =
            s.venue.phase !== 'Off'
              ? { is: 'Live', event: null, outbound: true, link: roomLink, viewers: 2 }
              : {
                  is: 'Armed',
                  event: s.host.event,
                  captions: true,
                  link: roomLink,
                  viewers: 2,
                };
        }
      });
    },
    HostCancel: () => {
      s.host = { is: 'Idle' };
      if (session) {
        session.outbound = false;
        session.viewers = 0;
        emitSession();
      }
    },
    StopOutbound: () => {
      if (s.host.is === 'Live') {
        s.host = { is: 'Live', event: s.host.event, outbound: false, link: null, viewers: 0 };
      } else if (s.host.is === 'Armed' || s.host.is === 'Arming') {
        s.host = { is: 'Armed', event: s.host.event, captions: false, link: null, viewers: 0 };
      }
      if (session) {
        session.outbound = false;
        session.viewers = 0;
        emitSession();
      }
      on({ kind: 'Notice', is: 'host.stopped' });
    },
    SignIn: () => {
      s.auth = {
        is: 'Scanning',
        url: 'https://zu.example/.well-known/zu-relay/00000000000000000000000000000000#demo',
        expires_at: Date.now() + 300_000,
      };
      later(2_500, () => {
        if (s.auth.is === 'Scanning') {
          s.auth = { is: 'Confirm', did: 'did:zu:z6Mkq3demo8Fh2', handle: 'demo.zuzalu.ink', code: null };
        }
      });
    },
    ConfirmSignIn: () => {
      if (s.auth.is !== 'Confirm') {
        on({ kind: 'Notice', is: 'id.no_pending' });
        return;
      }
      s.me = s.auth.did;
      s.handle = s.auth.handle;
      s.auth = { is: 'Idle' };
      s.left = 12_400_000;
      s.quota = makeDemoQuota();
      s.local_shelf = { recordings: 2, adopted: true };
    },
    CancelSignIn: () => {
      s.auth = { is: 'Idle' };
    },
    CreateIdentity: (c) => {
      s.auth = { is: 'Idle' };
      s.me = 'did:zu:z6Mkq3demo8Fh2';
      s.handle = c.handle ? (c.handle.includes('.') ? c.handle : `${c.handle}.zuzalu.ink`) : null;
      s.rotation_unsaved = true;
      s.left = 12_400_000;
      s.quota = makeDemoQuota();
    },
    RecoverIdentity: (c) => {
      s.auth = { is: 'Idle' };
      s.me = c.did.trim() || 'did:zu:z6Mkq3demo8Fh2';
      s.handle = 'demo.zuzalu.ink';
      s.rotation_unsaved = false;
      s.left = 12_400_000;
      s.quota = makeDemoQuota();
    },
    RefreshQuota: () => {
      s.left = s.left ?? 12_400_000;
      s.quota = makeDemoQuota();
      on({ kind: 'Notice', is: 'quota.refreshed' });
    },
    RefreshDevices: () => {},
    DiscardLocal: () => {
      if (session || progress.imports.length > 0 || importQueue.length > 0) {
        on({ kind: 'Notice', is: 'discard.busy' });
        return;
      }
      s.local_shelf = { recordings: 0, adopted: s.local_shelf.adopted };
      on({ kind: 'Notice', is: 'local.discarded' });
    },
    SignOut: () => {
      s.me = null;
      s.handle = null;
      s.left = null;
      s.quota = null;
      s.auth = { is: 'Idle' };
    },
    RotationSaved: () => {
      s.rotation_unsaved = false;
    },
    CopyRotation: () => on({ kind: 'Notice', is: 'copied' }),
    CheckUpdate: () => {
      if (s.update) {
        s.update_status = { is: 'Ready', version: s.update };
        on({ kind: 'Notice', is: 'update.ready' });
        return;
      }
      s.update_status = { is: 'Checking' };
      later(400, () => {
        s.update_status = { is: 'UpToDate' };
        on({ kind: 'Notice', is: 'update.none' });
      });
    },
    Update: () => {
      if (session || progress.imports.length > 0 || importQueue.length > 0) {
        on({ kind: 'Notice', is: 'update.recording' });
        return;
      }
      globalThis.location?.reload();
    },
    OwnKey: (c) => {
      s.keys = s.keys.map(([k, f]) => [k, k === c.service ? (c.key ? 'Own' : 'Nowhere') : f]);
    },
    Captions: (c) => {
      s.captions = c.show;
      if (c.show && typeof globalThis.window?.open === 'function') {
        globalThis.window.open('/captions.html', 'captions', 'width=960,height=280');
      }
    },
    CaptionLock: (c) => {
      s.setup.caption.scenes.self_view.click_through = c.locked;
    },
    CaptionGeometry: (c) => {
      const key =
        c.scene === 'SelfView' ? 'self_view' : c.scene === 'Band' ? 'band' : 'stage';
      s.setup.caption.scenes[key].geometry = c.rect;
    },
    DestroyAudio: (c) => {
      for (const r of recs) {
        if (r.row.id === c.id) r.row.audio = false;
      }
      emitInvalidate('Library');
      emitInvalidate('Recording', c.id);
    },
    Term: (c) => {
      terms = terms.filter((x) => x.said.toLowerCase() !== c.said.toLowerCase());
      if (c.written) terms = [...terms, { said: c.said, written: c.written }].sort((a, b) => (a.said < b.said ? -1 : 1));
      const always = topics.find((t) => t.id === 'always');
      if (always) always.terms = structuredClone(terms);
      emitInvalidate('Glossary');
      emitInvalidate('Knowledge');
    },
    SaveTopic: (c) => {
      const id = c.topic.id.trim() || `t${Date.now().toString(16)}`;
      const pinned = id === 'always';
      const saved: Topic = { ...structuredClone(c.topic), id, pinned, updated_at: Date.now() };
      topics = [saved, ...topics.filter((t) => t.id !== id)];
      if (pinned) terms = structuredClone(saved.terms);
      emitInvalidate('Knowledge');
      if (pinned) emitInvalidate('Glossary');
    },
    RemoveTopic: (c) => {
      if (c.id === 'always') {
        on({ kind: 'Notice', is: 'topic.pinned' });
        return;
      }
      topics = topics.filter((t) => t.id !== c.id);
      s.setup.topics = s.setup.topics.filter((id) => id !== c.id);
      emitInvalidate('Knowledge');
    },
    ImportTopicFile: (c) => {
      const target = topics.find((t) => t.id === (c.id || 'always'));
      if (!target) {
        on({ kind: 'Notice', is: 'topic.missing' });
        return;
      }
      const name = c.path.split(/[\\/]/).pop() || c.path;
      target.source_file = name;
      if (!target.suggested_terms.includes('Valdrada')) {
        target.suggested_terms = [...target.suggested_terms, 'Valdrada', 'Armilla'];
      }
      target.updated_at = Date.now();
      emitInvalidate('Knowledge');
    },
    RememberTerm: (c) => {
      const target = topics.find((t) => t.id === (c.topic_id || 'always'));
      if (!target) {
        on({ kind: 'Notice', is: 'topic.missing' });
        return;
      }
      const existing = target.terms.find((t) => t.said.toLowerCase() === c.said.trim().toLowerCase());
      if (existing) {
        existing.written = { ...existing.written, ...c.written };
      } else {
        target.terms.push({ said: c.said.trim(), written: { ...c.written } });
      }
      target.suggested_terms = target.suggested_terms.filter(
        (cand) => cand.toLowerCase() !== c.said.trim().toLowerCase(),
      );
      if (target.pinned) terms = structuredClone(target.terms);
      emitInvalidate('Knowledge');
      if (target.pinned) emitInvalidate('Glossary');
      on({ kind: 'Notice', is: 'topic.remembered' });
    },
    DownloadTitleModel: () => {
      const request = ++titleDownload;
      s.title_model = 'Downloading';
      s.title_download_bytes = 0;
      for (const [i, percent] of [16, 43, 67, 91, 100].entries()) {
        later((i + 1) * 550, () => {
          if (request === titleDownload) s.title_download_bytes = Math.ceil(TITLE_MODEL_BYTES * percent / 100);
        });
      }
      later(3_300, () => {
        if (request !== titleDownload) return;
        s.title_model = 'Manual';
        delete s.title_download_bytes;
      });
    },
    CancelTitleDownload: () => {
      if (s.title_model !== 'Downloading') return;
      titleDownload++;
      delete s.title_download_bytes;
      s.title_model = 'Missing';
    },
    RemoveTitleModel: () => {
      s.title_model = 'Missing';
    },
    SetAutoTitles: (c) => {
      s.title_model = c.enabled ? 'Ready' : 'Manual';
    },
    GenerateTitle: (c) => {
      if (s.title_model !== 'Manual' && s.title_model !== 'Ready') return;
      const rec = recs.find((r) => r.row.id === c.id);
      if (!rec) return;
      progress.title = { id: c.id, step: 'titling', done: 0, of: 1 };
      emitProgress();
      setTimeout(() => {
        progress.title = null;
        emitProgress();
        if (rec.row.title_by !== 'Hand') {
          rec.row.title = rec.row.title || 'Generated title';
          rec.row.title_by = 'Ai';
        }
        rec.title_candidates = [
          { by: 'Ai' as const, text: rec.row.title || 'Generated title' },
          ...rec.title_candidates.filter((x) => x.text !== (rec.row.title || 'Generated title')),
        ].slice(0, 4);
        emitInvalidate('Library');
        emitInvalidate('Search');
        emitInvalidate('Recording', c.id);
      }, 300);
    },
    PickTitle: (c) => {
      const rec = recs.find((r) => r.row.id === c.id);
      if (!rec) return;
      rec.row.title = c.title.trim();
      rec.row.title_by = rec.row.title ? c.by : 'None';
      emitInvalidate('Library');
      emitInvalidate('Search');
      emitInvalidate('Recording', c.id);
    },
    City: (c) => {
      const ev = (key: string, title: string, offsetMs: number) => ({
        path: `zu://did:zu:organizer/ev/event/${key}`,
        title,
        start: Date.now() + offsetMs,
      });
      const refused = MOCK_CITY_ADDRESS.test(c.address.trim())
        ? mockCityFault(c.address)?.load
        : 'city.address';
      setTimeout(() => {
        if (refused) {
          on({ kind: 'Notice', is: refused });
          return;
        }
        city = {
          address: c.address,
          did: 'did:zu:cityexample',
          events: [
            ev('k0', 'Town hall: next season plan', 26 * HOUR_MS),
            ev('k1', 'Open mic: multilingual salon', HOUR_MS),
            ev('k2', 'Community kitchen sync', -2 * HOUR_MS),
            ev('k3', 'Quarterly review', -30 * HOUR_MS),
            ev('k4', 'Reading circle: urban commons', -76 * HOUR_MS),
          ],
        };
        emitInvalidate('Calendar');
      }, 300);
    },
    File: (c) => {
      cancelledIds.delete(c.id);
      if (progress.files.some((w) => w.id === c.id) || fileQueue.some((j) => j.id === c.id)) return;
      const job = { id: c.id, event: c.event, audio: c.audio };
      if (progress.files.length >= FILE_AT_ONCE_JOBS) {
        const rec = recs.find((r) => r.row.id === c.id);
        if (rec) {
          const title = city?.events.find((e) => e.path === c.event)?.title ?? '';
          rec.filed = {
            city: city?.address ?? '',
            did: city?.did ?? '',
            event: c.event,
            title,
            audio: c.audio,
            key: 'f',
            state: '',
          };
          emitInvalidate('Recording', c.id);
          emitInvalidate('Outbound');
        }
        fileQueue.push(job);
        syncLegacyProgress();
        emitProgress();
        return;
      }
      stepFile(job);
    },
    CancelFile: (c) => {
      const queued = fileQueue.findIndex((j) => j.id === c.id);
      const going = fileRuns.get(c.id);
      if (queued >= 0) {
        fileQueue.splice(queued, 1);
        syncLegacyProgress();
        emitProgress();
        withdrawFile(c.id, false);
        return;
      }
      if (!going) throw 'city.file.none';
      fileRuns.delete(c.id);
      setLaneWriting(progress.files, c.id, null);
      pumpFiles();
      emitProgress();
      withdrawFile(c.id, going.at >= 1);
    },
    RetryFile: (c) => {
      const going = fileRuns.get(c.id);
      if (!going) throw 'city.file.none';
      if (!progress.files.some((w) => w.id === c.id && w.retry_at_ms !== undefined)) return;
      fileRunSeq += 1;
      going.run = fileRunSeq;
      stepFile(going.job, 0, going.run, true);
    },
    VenueSpaces: ({ address }) => {
      const clean = address.trim();
      if (!clean) {
        on({ kind: 'Notice', is: 'city.address' });
        return;
      }
      s.venue.spaces = [
        { path: 'zu://did:zu:zcm/space/item/main-stage', name: 'Main Stage', place: '1F Hall' },
        { path: 'zu://did:zu:zcm/space/item/workshop-b', name: 'Workshop B', place: '2F Studio' },
        { path: 'zu://did:zu:zcm/space/item/garden-pavilion', name: 'Garden Pavilion', place: 'Courtyard' },
      ];
      if (!s.setup.venue.space && s.venue.spaces[0]) {
        s.setup.venue.space = s.venue.spaces[0].path;
        s.setup.venue.space_name = s.venue.spaces[0].name;
        s.venue.space = s.venue.spaces[0].path;
        s.venue.space_name = s.venue.spaces[0].name;
      }
    },
    VenueSwitchSpace: ({ space, space_name }) => {
      s.setup.venue.space = space;
      s.setup.venue.space_name = space_name;
      s.venue.space = space;
      s.venue.space_name = space_name;
    },
    VenueStart: () => {
      if (!s.me) {
        on({ kind: 'Notice', is: 'sign_in.first' });
        return;
      }
      if (session) {
        on({ kind: 'Notice', is: 'recording.under_way' });
        return;
      }
      const space = s.setup.venue.space.trim() || s.venue.space.trim();
      const spaceName = s.setup.venue.space_name.trim() || s.venue.space_name.trim() || space;
      if (!s.setup.venue.city.trim() || !space) {
        on({ kind: 'Notice', is: 'city.none' });
        return;
      }
      s.setup.venue.enabled = true;
      s.setup.venue.space = space;
      s.setup.venue.space_name = spaceName;
      s.venue.space = space;
      s.venue.space_name = spaceName;
      s.venue.paused_until_ms = null;
      const started = Date.now();
      s.venue.phase = 'Capturing';
      s.venue.reel_started_ms = started - 42_000;
      s.venue.elapsed_ms = 42_000;
      s.venue.transfers = [
        {
          reel_key: `reel-live-${started}`,
          space,
          space_name: spaceName,
          start: started - 42_000,
          end: started,
          parts_done: 1,
          parts_total: 2,
          bytes_queued: 184_320,
          state: 'Uploading',
          error: null,
        },
        ...s.venue.transfers.filter((tr) => tr.state === 'Synced').slice(0, 4),
      ];
      emitLevel({ peak: 0.68, rms: 0.42 });
      const langs = s.setup.shown.filter((l) => l in SCRIPT);
      emitFrame(talk(42_000, langs.length ? langs : ['zh', 'en']));
    },
    VenueStop: () => {
      if (s.venue.phase !== 'Off') {
        s.venue.synced_reels += 1;
      }
      s.venue.phase = 'Off';
      s.venue.reel_started_ms = null;
      s.venue.elapsed_ms = 0;
      s.venue.paused_until_ms = null;
      s.captions = false;
      if (s.host.is !== 'Idle') {
        s.host = { is: 'Idle' };
      }
      s.venue.transfers = s.venue.transfers.map((tr) =>
        tr.state === 'Synced' ? tr : { ...tr, parts_done: tr.parts_total, bytes_queued: 0, state: 'Synced' },
      );
      emitLevel({ peak: 0, rms: 0 });
      emitFrame([]);
    },
    VenuePause: ({ minutes }) => {
      s.venue.phase = 'Paused';
      s.venue.paused_until_ms = Date.now() + minutes * 60_000;
      emitLevel({ peak: 0, rms: 0 });
    },
    VenueResume: () => {
      s.venue.paused_until_ms = null;
      s.venue.phase = 'Capturing';
      s.venue.reel_started_ms = Date.now() - Math.max(12_000, s.venue.elapsed_ms);
      emitLevel({ peak: 0.62, rms: 0.38 });
    },
    VenueSeal: () => {
      if (s.venue.phase === 'Capturing') {
        s.venue.phase = 'Armed';
        s.venue.synced_reels += 1;
        s.venue.elapsed_ms = 0;
        s.venue.reel_started_ms = null;
      }
    },
    Diagnose: () => {
      const stamp = Date.now();
      const name = new Date(stamp).toISOString().replaceAll('-', '').replaceAll(':', '').replace('T', '-').replace('.', '-');
      s.diagnostics = { is: 'Preparing' };
      emit();
      s.diagnostics = {
        is: 'Ready',
        file: {
          name: `ZuTalk-${name}.zip`,
          bytes: 124800,
          report: {
            created_ms: stamp, log_files: 1, first_ms: stamp - HOUR_MS, last_ms: stamp, events: 128,
            skipped: 0, incomplete: false, link_changes: 3, caption_gaps: 1, refine_failures: 1,
            timeline: {
              included: 12, omitted: 0,
              recent: [
                { t_ms: stamp - 62800, kind: 'Reconnecting', lane: 0, why: 'offline', gap_ms: null },
                { t_ms: stamp - 58400, kind: 'Gap', lane: 0, why: 'offline', gap_ms: 4400 },
                { t_ms: stamp - 58400, kind: 'Restored', lane: 0, why: null, gap_ms: null },
                { t_ms: stamp - 15000, kind: 'RefineFailed', lane: null, why: 'keys.async_refused', gap_ms: null },
              ],
            },
          },
        },
      };
      on({ kind: 'Notice', is: 'diagnose.done' });
    },
    SendFeedback: ({ note }) => {
      s.feedback = { is: 'Sending' };
      emit();
      if (note.includes('__fail__')) {
        s.feedback = { is: 'Failed', code: 'feedback.network' };
      } else {
        s.feedback = { is: 'Sent', receipt: '7K3P9W2M' };
      }
    },
    ClearFeedback: () => {
      s.feedback = { is: 'Idle' };
    },
    CopyFeedbackReceipt: () => {
      on({ kind: 'Notice', is: 'copied' });
    },
    ResetTelemetryId: () => {
      on({ kind: 'Notice', is: 'telemetry.reset' });
    },
  };

  if (recording) handlers.Start({ do: 'Start' });
  if (preview) {
    const params = new URLSearchParams(globalThis.location?.search ?? '');
    const view = params.get('view');
    const opt = params.get('opt');
    if (view === 'venue-live' || (view === 'venue' && opt !== '3')) {
      handlers.VenueStart({ do: 'VenueStart' });
    }
  }

  return {
    async send(c) {
      (handlers[c.do] as (cmd: Command) => void)(c);
      emit();
    },
    async query(q): Promise<QueryReply> {
      if (q.view === 'LibrarySummary') {
        const counts = new Map<string, number>();
        for (const rec of recs) {
          const ym = monthBucket(rec.row.started, q.tz_offset_min);
          counts.set(ym, (counts.get(ym) ?? 0) + 1);
        }
        const months: MonthCount[] = [...counts.entries()]
          .sort(([a], [b]) => (a < b ? 1 : -1))
          .map(([month, count]) => ({ month, count }));
        return { version, value: { view: 'LibrarySummary', data: { total: recs.length, months } } };
      }

      if (q.view === 'LibraryMonth' || q.view === 'LibraryRecent') {
        const matched = recs
          .map((r) => r.row)
          .filter((r) => (q.view === 'LibraryMonth' ? monthBucket(r.started, q.tz_offset_min) === q.month : true))
          .filter((r) => matchesFilter(r, q.filter))
          .sort(mockLibraryOrder(q.filter.sort));
        const slice = matched.slice(q.offset, q.offset + q.limit);
        return {
          version,
          value: {
            view: 'LibraryPage',
            data: {
              total: matched.length,
              rows: structuredClone(slice),
              has_more: q.offset + slice.length < matched.length,
            },
          },
        };
      }

      if (q.view === 'Search') {
        const searchable = recs.map((rec) => ({
          id: rec.row.id,
          title: rec.row.title,
          started: rec.row.started,
          docs: [
            { kind: 'Title' as const, key: rec.row.id, lang: '', text: rec.row.title },
            ...rec.row.tags.map((tag) => ({
              kind: 'Tag' as const,
              key: String(tag.at_ms),
              lang: '',
              text: tag.label,
            })),
            ...(rec.takes.get(rec.currentTake)?.lines ?? []).flatMap(([k, l]) => [
              { kind: 'Line' as const, key: k, lang: l.language, text: l.text },
              ...Object.entries(l.translations).map(([tl, tx]) => ({
                kind: 'Translation' as const,
                key: k,
                lang: tl,
                text: tx ?? '',
              })),
            ]),
            ...rec.notes.map((note) => ({
              kind: 'Note' as const,
              key: note.key,
              lang: rec.row.spoken[0] ?? 'en',
              text: note.text,
            })),
          ],
        }));
        return {
          version,
          value: { view: 'Search', data: mockSearch(searchable, q.query, q.limit, q.tz_offset_min) },
        };
      }

      if (q.view === 'Find') {
        const rec = recs.find((r) => r.row.id === q.id);
        const lines = rec && rec.currentTake === q.take ? (rec.takes.get(q.take)?.lines ?? []) : [];
        return { version, value: { view: 'Find', data: mockFind(lines, q.query, q.limit, q.offset) } };
      }

      if (q.view === 'Recording') {
        const rec = recs.find((r) => r.row.id === q.id);
        return {
          version,
          value: {
            view: 'Recording',
            data: rec
              ? structuredClone({
                  row: rec.row,
                  shown: rec.shown,
                  source: rec.source,
                  take: rec.currentTake,
                  takes: makeTakeInfos(rec),
                  speakers: rec.speakers,
                  notes: rec.notes,
                  note: rec.note,
                  filed: rec.filed,
                  refine: rec.refine,
                  topics: rec.row.topics,
                  title_candidates: rec.title_candidates,
                  audio_ext: rec.row.audio ? 'opus' : null,
                })
              : null,
          },
        };
      }

      if (q.view === 'Overview') {
        const rec = recs.find(r => r.row.id === q.id);
        const duration = rec?.row.length_ms ?? 0;
        if (!rec || !duration || session?.id === q.id) {
          return { version, value: { view: 'Overview', data: null } };
        }
        const lines = rec.takes.get(q.take)?.lines ?? [];
        const last_text_ms = lines.reduce<number | null>((last, [, line]) => {
          const text = line.text.trim();
          if (!text || (line.incomplete && text === '…') || line.t0 >= duration || line.t1 <= line.t0) return last;
          return Math.max(last ?? 0, Math.min(duration, line.t1));
        }, null);
        const tail_needs_review = last_text_ms != null && lines.some(([, line]) =>
          line.incomplete && line.text.trim() === '…' && line.t0 < duration && line.t1 > line.t0
          && Math.min(duration, line.t1) > last_text_ms);
        const width = Math.max(100, Math.ceil(duration / 180));
        const bins = Array.from({ length: Math.ceil(duration / width) }, (_, i) => {
          const seq = lines.findIndex(([, v]) => v.t0 < (i + 1) * width && v.t1 > i * width);
          const anchor = seq < 0 ? null : { seq, key: lines[seq][0] };
          const lost = !!anchor && lines[seq][1].incomplete && lines[seq][1].text === '…';
          const wave = 0.25 + 0.55 * Math.abs(Math.sin(i * 0.45));
          return {
            rms: rec.row.audio && anchor ? Math.round(32768 * wave ** 4) : 0,
            seen: rec.row.audio, words: !!anchor && !lost, lost, review: false, anchor,
          };
        });
        return { version, value: { view: 'Overview', data: {
          id: q.id, take: q.take, duration, width, pending: false, last_text_ms, tail_needs_review, bins,
        } } };
      }

      if (q.view === 'Listen') {
        const rec = recs.find(r => r.row.id === q.id);
        if (session?.id === q.id) throw 'listen.under_way';
        if (!rec?.row.audio) throw 'listen.no_audio';
        const fault = MOCK_LISTEN_FAULTS.find(f => f.id === q.id);
        if (fault) throw fault.code;
        const length_ms = rec.row.length_ms;
        const from_ms = Math.min(length_ms, q.stretch * MOCK_LISTEN_STRETCH_MS);
        const pcm = mockPcm(from_ms, Math.min(length_ms, from_ms + MOCK_LISTEN_STRETCH_MS));
        return { version, value: { view: 'Listen', data: {
          id: q.id, stretch: q.stretch, from_ms, length_ms, rate_hz: MOCK_LISTEN_RATE_HZ, pcm,
        } } };
      }

      if (q.view === 'Transcript') {
        const rec = recs.find((r) => r.row.id === q.id);
        const take = q.take ?? rec?.currentTake ?? 0;
        const all = rec?.takes.get(take)?.lines ?? [];
        const totalChunks = all.length === 0 ? 0 : Math.ceil(all.length / MOCK_CHUNK_LINES);
        const start = q.chunk * MOCK_CHUNK_LINES;
        const slice = all.slice(start, start + MOCK_CHUNK_LINES);
        return {
          version,
          value: {
            view: 'Transcript',
            data: {
              id: q.id,
              take,
              chunk: q.chunk,
              total_lines: all.length,
              total_chunks: totalChunks,
              lines: structuredClone(slice),
            },
          },
        };
      }

      if (q.view === 'Glossary') return { version, value: { view: 'Glossary', data: structuredClone(terms) } };
      if (q.view === 'Topics') {
        const ordered = [...topics].sort((a, b) =>
          a.pinned !== b.pinned ? (a.pinned ? -1 : 1) : b.updated_at - a.updated_at,
        );
        const list: TopicSummary[] = ordered.map((t) => ({
          id: t.id,
          name: t.name,
          domain: t.domain,
          pinned: t.pinned,
          terms_count: t.terms.length,
          size_chars: topicSizeChars(t),
          updated_at: t.updated_at,
        }));
        return { version, value: { view: 'Topics', data: list } };
      }
      if (q.view === 'Topic') {
        const found = topics.find((t) => t.id === q.id) ?? null;
        return { version, value: { view: 'Topic', data: structuredClone(found) } };
      }
      if (q.view === 'Calendar') return { version, value: { view: 'Calendar', data: structuredClone(city) } };

      const outbound: OutboundRow[] = recs
        .filter((r) => r.filed !== null)
        .map((r) => ({ id: r.row.id, title: r.row.title, started: r.row.started, filing: structuredClone(r.filed!) }))
        .sort((a, b) => b.started - a.started || a.id.localeCompare(b.id));
      const limit = q.limit > 0 ? q.limit : outbound.length;
      const rows = outbound.slice(q.offset, q.offset + limit);
      return { version, value: { view: 'Outbound', data: { rows, total: outbound.length } } };
    },
    listen(f) {
      on = f;
      emit();
      emitProgress();
      if (session) emitSession();
      if (s.venue.phase === 'Capturing') {
        const langs = s.setup.shown.filter((l) => l in SCRIPT);
        emitFrame(talk(42_000, langs.length ? langs : ['zh', 'en']));
        emitLevel({ rms: 0.42, peak: 0.68 });
      }
      let tick = 0;
      const id = setInterval(() => {
        tick++;
        const live = session && session.status.is !== 'Paused';
        const venueLive = s.venue.phase === 'Capturing' && s.venue.reel_started_ms !== null;
        if (live || venueLive) {
          const elapsed = live
            ? Date.now() - session!.started
            : Date.now() - (s.venue.reel_started_ms ?? Date.now());
          const langs = s.setup.shown.filter((l) => l in SCRIPT);
          if (live ? session?.status.is !== 'AudioOnly' : s.setup.venue.live_captions) {
            emitFrame(talk(elapsed, langs.length ? langs : ['zh', 'en']));
          }
          const subRms: [number, number, number, number, number] = [0, 1, 2, 3, 4].map((slot) => {
            const subWave = 0.25 + 0.55 * Math.abs(Math.sin((tick + slot * 0.2) * 0.45));
            return Math.round(SPEECH_RMS * subWave ** 3);
          }) as [number, number, number, number, number];
          const rms = Math.round(
            Math.sqrt(subRms.reduce((sum, value) => sum + value * value, 0) / subRms.length),
          );
          emitLevel({
            at_ms: elapsed,
            rms,
            peak: Math.min(PCM_PEAK, rms * SPEECH_CREST),
            sub_rms: subRms,
          });
          if (tick % 10 === 0) {
            const nowMs = Date.now();
            emitWater({
              now_ms: nowMs,
              clock_ms: elapsed,
              paused: false,
              marks: [
                { stage: 'Capture', at: elapsed, moved_ms: nowMs - 20, why: '', ended: null },
                { stage: 'Tape', at: elapsed, moved_ms: nowMs - 40, why: '', ended: null },
                { stage: 'Frame', at: elapsed, moved_ms: nowMs - 60, why: '', ended: null },
                { stage: 'Screen', at: seq.Frame, moved_ms: nowMs - 80, why: '', ended: null },
              ],
              health: [
                ['Capture', { is: 'Live' }],
                ['Tape', { is: 'Live' }],
                ['Frame', { is: 'Live' }],
                ['Screen', { is: 'Live' }],
              ],
            });
            emitStats({
              counts: [
                { name: 'frame.made', n: seq.Frame },
                { name: 'audio.block', n: tick * 5 },
              ],
              peaks: [{ name: 'view.cache', now: recs.length, most: recs.length }],
              spreads: [{ name: 'frame.draw_ms', n: tick, p50: 4, p99: 14, most: 18 }],
              queues: [
                { name: 'audio.tape', capacity: 64, depth: 1, deepest: 4, sent: tick * 5, full: 0, lost: 0 },
                { name: 'shell.events', capacity: 32, depth: 0, deepest: 2, sent: seq.Frame, full: 0, lost: 0 },
              ],
            });
          }
        }
      }, 100);
      return () => clearInterval(id);
    },
  };
}
