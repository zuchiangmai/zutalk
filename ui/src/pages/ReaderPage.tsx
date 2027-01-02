import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent,
  type ReactNode,
} from 'react';
import type { ContentTag } from '$proto/ContentTag';
import type { HostEvent } from '$proto/HostEvent';
import type { Note } from '$proto/Note';
import type { OverviewAnchor } from '$proto/OverviewAnchor';
import type { RecordingView } from '$proto/RecordingView';
import type { Said } from '$proto/Said';
import type { TitleBy } from '$proto/TitleBy';
import type { TopicSummary } from '$proto/TopicSummary';
import type { Writing } from '$proto/Writing';
import {
  clock,
  checkQuota,
  go,
  langName,
  langSource,
  overviewSource,
  progressSource,
  removeWithUndo,
  send,
  sessionSource,
  stateSource,
  t,
  useQuery,
  useSource,
  when,
  word,
} from '../bus';
import { Icon } from '../ds/icons';
import { VoiceWave } from '../ds/VoiceWave';
import { InlineConfirm, Pill, Seg, Tag, type SegOption } from '../ds/primitives';
import { findWriting, refineStatusView, titleModelInstalled } from '../ds/stateView';
import { quotaLimit } from '../bus/quota';
import {
  attachListen,
  LISTEN_SKIP_MS,
  listenSource,
  playListen,
  releaseListen,
  skipListen,
  toggleListen,
} from '../bus/listen';
import { FileArchiveCard } from './FileArchiveCard';
import { FindBar, markFound, useReaderFind } from './ReaderFind';
import { RecordingOverview } from './RecordingOverview';
import type { Overview } from '../bus/monitor';
import { TranscriptList } from './TranscriptList';
import { exportLabel, exportersFor } from './exports';
import { exportRecording, renameRecording } from './recordingActions';

/** Ordered pipeline stages of post-recording refinement (`core/src/record/`). */
export const REFINE_STEPS = ['closing', 'uploading', 'transcribing', 'translating', 'signing'] as const;

/** Maps a refine step code to 0..4, or -1 for transient retry codes like `offline`. */
export function refineStepIndex(step: string): number {
  return (REFINE_STEPS as readonly string[]).indexOf(step);
}

/** Max timestamp distance (ms) to accept an already-loaded line for a tag jump before fetching the target chunk. */
const TAG_JUMP_TOLERANCE_MS = 30_000;

const READER_FONT_MIN_PX = 15;
const READER_FONT_MAX_PX = 30;
const READER_FONT_DEFAULT_PX = 17;
const READER_FONT_STEP_PX = 2;
/** Persistence key for ReaderView transcript font size (px). */
export const READER_FONT_STORAGE_KEY = 'zutalk.reader.fontPx';

function clampReaderFontPx(px: number): number {
  return Math.min(READER_FONT_MAX_PX, Math.max(READER_FONT_MIN_PX, Math.round(px)));
}

function readStoredReaderFontPx(): number {
  try {
    const raw = globalThis.localStorage?.getItem(READER_FONT_STORAGE_KEY);
    if (!raw) return READER_FONT_DEFAULT_PX;
    const parsed = Number(raw);
    return Number.isFinite(parsed) ? clampReaderFontPx(parsed) : READER_FONT_DEFAULT_PX;
  } catch {
    return READER_FONT_DEFAULT_PX;
  }
}

function isKeyError(code?: string): boolean {
  if (!code) return false;
  return code.startsWith('keys.') || code.startsWith('quota') || code === 'key';
}

/** Extracts a 0-based line index from a transcript line key (`k12` or `<id>.<take>.<n>`), else null. */
export function parseLineIndex(key: string | null | undefined): number | null {
  if (!key) return null;
  const match = /(?:^|\.|k)(\d+)$/.exec(key);
  return match ? Number(match[1]) : null;
}

/** Pure helper finding the transcript line index containing or closest to `atMs` (Titles.dc.html tag jump). */
export function findLineIndexForTime(lines: readonly [string, Said][], atMs: number): number | null {
  if (lines.length === 0) return null;
  for (let i = 0; i < lines.length; i++) {
    const { t0, t1 } = lines[i][1];
    if (atMs >= t0 && atMs <= t1) return i;
  }
  let bestIdx = 0;
  let bestDist = Math.abs(lines[0][1].t0 - atMs);
  for (let i = 1; i < lines.length; i++) {
    const dist = Math.abs(lines[i][1].t0 - atMs);
    if (dist < bestDist) {
      bestDist = dist;
      bestIdx = i;
    }
  }
  return bestIdx;
}

const HEARD_LINGERS_INTO_PAUSE_MS = 1_500;

const LISTEN_ARROW_SKIP =
  'input,textarea,select,[contenteditable=""],[contenteditable=true],[role=slider],[role=radiogroup],[role=tablist],[role=menu],[role=dialog],[role=search]';
const LISTEN_SPACE_SKIP = `${LISTEN_ARROW_SKIP},button,a,summary,[role=button],[role=menuitem]`;

/** The transcript line being heard at `at` ms: a loaded line when one covers it, else the waveform's anchor there. */
export function heardLineAt(
  lines: readonly [string, Said][],
  timeline: { width: number; bins: readonly { anchor?: OverviewAnchor | null }[] } | null,
  at: number,
): OverviewAnchor | null {
  let found: [string, Said] | null = null;
  for (const line of lines) {
    if (line[1].t0 <= at && (!found || line[1].t0 >= found[1].t0)) found = line;
  }
  if (found && at <= found[1].t1 + HEARD_LINGERS_INTO_PAUSE_MS) {
    const seq = parseLineIndex(found[0]);
    if (seq !== null) return { seq, key: found[0] };
  }
  return timeline && timeline.width > 0 ? timeline.bins[Math.floor(at / timeline.width)]?.anchor ?? null : null;
}

function HeardFollower({ id, onAt }: { id: string; onAt: (at: number | null) => void }) {
  const heard = useSource(listenSource);
  const at = heard.id === id && heard.status !== 'idle' ? heard.at : null;
  useEffect(() => onAt(at), [at, onAt]);
  return null;
}

export type ReaderViewProps = {
  recording: RecordingView;
  overview?: Overview | null;
  justSaved?: boolean;
  progressRefine?: Writing | null;
  progressRefines?: readonly Writing[];
  progressImports?: readonly Writing[];
  progressTitle?: Writing | null;
  exporters: readonly string[];
  isRecordingThis: boolean;
  listenHeld?: boolean;
  topics?: readonly TopicSummary[];
  onRememberTerm?: (topicId: string, said: string) => Promise<boolean>;
  initialTab?: 'transcript' | 'notes';
  initialTake?: number;
  highlightLineKey?: string | null;
  onChangeTitle: (text: string) => void;
  onPickTitle?: (title: string, by: TitleBy) => void;
  onGenerateTitle?: () => void;
  onOpenTitleSettings?: () => void;
  onEditLine: (key: string, language: string, text: string) => void;
  onEditSpeaker: (label: string, name: string) => void;
  onAddNote: (
    at_ms: number,
    text: string,
    anchor: string | null,
    quote?: string,
    anchors?: string[],
  ) => void;
  onEditNote: (key: string, text: string) => void;
  onRemoveNote: (key: string) => void;
  onRefine: () => void;
  onCheckQuota?: () => void;
  onOpenSettings: () => void;
  onCopy: (langs: string[], take: number) => void;
  onExport: (exporter: string, languages: string[]) => void;
  onDestroyAudio: () => void;
  onRemove: () => void;
  onLoadedLinesChange?: (lines: [string, Said][]) => void;
  archiveSlot?: ReactNode;
};

/** Pure presentational Reader page with virtualized chunked transcript, titles/tags, and Notes (Reader.dc.html + Titles.dc.html + Refine.dc.html). */
export function ReaderView({
  recording,
  overview,
  justSaved = false,
  progressRefine = null,
  progressRefines = [],
  progressImports = [],
  progressTitle = null,
  exporters,
  isRecordingThis,
  listenHeld = false,
  topics,
  onRememberTerm,
  initialTab = 'transcript',
  initialTake,
  highlightLineKey = null,
  onChangeTitle,
  onPickTitle,
  onGenerateTitle,
  onOpenTitleSettings,
  onEditLine,
  onEditSpeaker,
  onAddNote,
  onEditNote,
  onRemoveNote,
  onRefine,
  onCheckQuota,
  onOpenSettings,
  onCopy,
  onExport,
  onDestroyAudio,
  onRemove,
  onLoadedLinesChange,
  archiveSlot,
}: ReaderViewProps) {
  const { row } = recording;
  const [tab, setTab] = useState<'transcript' | 'notes'>(initialTab);
  const activeTake = initialTake ?? recording.take;
  const timeline = !isRecordingThis && overview?.id === row.id && (overview.take ?? 0) === activeTake
    && overview.duration > 0 && overview.width > 0 && overview.bins.length > 0
    && (overview.pending || overview.bins.some(bin => bin.seen || bin.words || bin.lost)) ? overview : null;
  const [titleDraft, setTitleDraft] = useState(row.title);
  const lastText = timeline?.last_text_ms;
  const hasText = lastText === undefined
    ? recording.takes.some(take => take.take === activeTake && take.lines > 0)
    : lastText !== null;
  const draftAction = t(hasText ? 'refine.action' : 'transcription.action');
  const showLastCaption = activeTake === 0 && lastText != null && timeline?.tail_needs_review;
  const soundWithoutText = activeTake === 0 && lastText === null && timeline?.bins.some(bin => bin.review);
  const [openMenu, setOpenMenu] = useState<'more' | 'title' | 'export' | 'options' | null>(null);
  const [fontPx, setFontPx] = useState<number>(() => readStoredReaderFontPx());
  const moreMenuRef = useRef<HTMLDivElement>(null);
  const titleMenuRef = useRef<HTMLDivElement>(null);
  const optionsRef = useRef<HTMLDivElement>(null);
  const exportMenuRef = useRef<HTMLDivElement>(null);
  const [activeTag, setActiveTag] = useState<string | null>(null);
  const pendingTagAtMsRef = useRef<number | null>(null);
  const [activeLangs, setActiveLangs] = useState<string[]>(recording.shown);
  const [focusLineKey, setFocusLineKey] = useState<string | null>(highlightLineKey);
  const [selectedMs, setSelectedMs] = useState<number | null>(null);
  const [scrollRevision, setScrollRevision] = useState(0);
  const [scrollToIndex, setScrollToIndex] = useState<number | null>(() =>
    parseLineIndex(highlightLineKey),
  );
  const loadedLinesRef = useRef<[string, Said][]>([]);
  const [heardLine, setHeardLine] = useState<OverviewAnchor | null>(null);
  const [followRevision, setFollowRevision] = useState(0);
  const timelineRef = useRef(timeline);
  timelineRef.current = timeline;
  const trackHeard = useCallback((at: number | null) => {
    const found = at === null ? null : heardLineAt(loadedLinesRef.current, timelineRef.current, at);
    setHeardLine(prev => (prev?.key === found?.key ? prev : found));
  }, []);

  const find = useReaderFind(row.id, activeTake, tab, recording.notes);
  const findButtonRef = useRef<HTMLButtonElement>(null);
  const notesRef = useRef<HTMLElement>(null);
  const showFind = find.show;
  const closeFind = () => {
    find.close();
    findButtonRef.current?.focus();
  };
  const foundSeq = find.hit?.seq ?? null;
  const foundAt = find.at;
  const foundNeedle = find.needle;
  const foundNote = find.noteKey;

  useEffect(() => {
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.defaultPrevented || e.altKey || e.shiftKey || !(e.metaKey || e.ctrlKey)) return;
      if (e.key.toLowerCase() !== 'f') return;
      e.preventDefault();
      showFind();
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [showFind]);

  useEffect(() => {
    if (foundSeq === null) return;
    setScrollToIndex(foundSeq);
    setScrollRevision(prev => prev + 1);
  }, [foundSeq, foundAt, foundNeedle]);

  useEffect(() => {
    if (foundNote === null) return;
    const cards = notesRef.current?.querySelectorAll<HTMLElement>('[data-note-key]') ?? [];
    for (const card of cards) {
      if (card.dataset.noteKey === foundNote && typeof card.scrollIntoView === 'function') {
        card.scrollIntoView({ block: 'center' });
      }
    }
  }, [foundNote, foundAt, foundNeedle]);

  const [editingNoteKey, setEditingNoteKey] = useState<string | null>(null);
  const [editingNoteDraft, setEditingNoteDraft] = useState('');
  const [newNoteDraft, setNewNoteDraft] = useState('');
  const skipNoteBlurRef = useRef(false);

  useEffect(() => {
    setTitleDraft(row.title);
  }, [row.id, row.title]);

  useEffect(() => {
    setOpenMenu(null);
    setActiveTag(null);
    pendingTagAtMsRef.current = null;
  }, [row.id]);

  useEffect(() => {
    if (openMenu === null) return;
    const activeContainer = () => {
      if (openMenu === 'more') return moreMenuRef.current;
      if (openMenu === 'title') return titleMenuRef.current;
      if (openMenu === 'options') return optionsRef.current;
      return exportMenuRef.current;
    };
    const onPointerDown = (e: Event) => {
      const target = e.target;
      const box = activeContainer();
      if (box && target instanceof Node && !box.contains(target)) {
        setOpenMenu(null);
      }
    };
    const onDocKeyDown = (e: globalThis.KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        activeContainer()?.querySelector<HTMLButtonElement>('button[aria-expanded=true]')?.focus();
        setOpenMenu(null);
      }
    };
    document.addEventListener('pointerdown', onPointerDown);
    document.addEventListener('mousedown', onPointerDown);
    document.addEventListener('keydown', onDocKeyDown, true);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown);
      document.removeEventListener('mousedown', onPointerDown);
      document.removeEventListener('keydown', onDocKeyDown, true);
    };
  }, [openMenu]);

  useEffect(() => {
    setActiveLangs(previous => {
      const retained = previous.filter(lang => recording.shown.includes(lang));
      return retained.length ? retained : recording.shown;
    });
  }, [row.id, recording.shown]);

  useEffect(() => {
    setTab(initialTab);
  }, [row.id, initialTab]);

  useEffect(() => {
    setSelectedMs(null);
    setFocusLineKey(highlightLineKey);
    setScrollToIndex(parseLineIndex(highlightLineKey));
  }, [row.id, activeTake, highlightLineKey]);

  const activeImport = findWriting(progressImports, null, row.id);
  const activeRefine = findWriting(progressRefines, progressRefine, row.id);
  const activeWork = activeImport ?? activeRefine;
  const refineView = activeWork
    ? {
        kind: 'refining' as const,
        labelKey: 'refine.refining' as const,
        stepCode: activeWork.step,
        done: activeWork.done,
        of: activeWork.of,
        canRefine: false,
      }
    : refineStatusView(recording.refine, row.audio);
  const limit = quotaLimit(refineView.detailCode);
  const checkOnly = refineView.detailCode === 'transcription.uncertain';
  const pendingDuration = justSaved && !isRecordingThis && row.length_ms === 0 && refineView.kind === 'draft';
  const canManage = !isRecordingThis && !pendingDuration;
  const listenMs = timeline?.duration ?? 0;
  const hasAudio = canManage && row.audio && listenMs > 0;
  const playable = hasAudio && !listenHeld;

  useEffect(() => {
    if (!playable) {
      releaseListen(row.id);
      return;
    }
    attachListen(row.id, listenMs);
    return () => releaseListen(row.id);
  }, [playable, row.id, listenMs]);

  useEffect(() => {
    if (!playable) return;
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing || e.metaKey || e.ctrlKey || e.altKey || e.shiftKey) return;
      const target = e.target instanceof Element ? e.target : null;
      if (e.key === ' ') {
        if (target?.closest(LISTEN_SPACE_SKIP)) return;
        e.preventDefault();
        toggleListen();
      } else if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
        if (target?.closest(LISTEN_ARROW_SKIP)) return;
        e.preventDefault();
        skipListen(e.key === 'ArrowLeft' ? -LISTEN_SKIP_MS : LISTEN_SKIP_MS);
      }
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [playable]);

  const lastStepRef = useRef<{ id: string; idx: number }>({ id: row.id, idx: 0 });
  if (lastStepRef.current.id !== row.id) {
    lastStepRef.current = { id: row.id, idx: 0 };
  }
  const stepIdx = refineView.stepCode ? refineStepIndex(refineView.stepCode) : -1;
  if (stepIdx >= 0) {
    lastStepRef.current.idx = stepIdx;
  } else if (refineView.kind !== 'refining') {
    lastStepRef.current.idx = 0;
  }
  const fallbackStepIdx = typeof refineView.of === 'number' && refineView.of > 0 ? 3 : 0;
  const displayStepIdx =
    stepIdx >= 0 ? stepIdx : Math.max(lastStepRef.current.idx, fallbackStepIdx);
  const langsLabel = row.spoken.map((l) => langName(l, l)).join(' · ');

  const tabOptions: SegOption<'transcript' | 'notes'>[] = [
    { value: 'transcript', label: t('reader.tab.transcript') },
    { value: 'notes', label: t('reader.tab.notes') },
  ];

  const sortedNotes = useMemo(
    () => [...recording.notes].sort((a, b) => a.at_ms - b.at_ms),
    [recording.notes],
  );

  const commitTitle = () => {
    const trimmed = titleDraft.trim();
    if (trimmed !== row.title) onChangeTitle(trimmed);
  };

  const onTitleKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.nativeEvent.isComposing || e.keyCode === 229) return;
    if (e.key === 'Enter') {
      e.preventDefault();
      e.currentTarget.blur();
    } else if (e.key === 'Escape') {
      setTitleDraft(row.title);
      e.currentTarget.blur();
    }
  };

  const toggleLang = (lang: string) => {
    setActiveLangs((prev) => {
      if (prev.includes(lang)) {
        return prev.length <= 1 ? prev : prev.filter((x) => x !== lang);
      }
      const next = [...prev, lang];
      return recording.shown
        .filter((x) => next.includes(x))
        .concat(next.filter((x) => !recording.shown.includes(x)));
    });
  };

  const updateFontPx = (next: number) => {
    const clamped = clampReaderFontPx(next);
    setFontPx(clamped);
    try {
      globalThis.localStorage?.setItem(READER_FONT_STORAGE_KEY, String(clamped));
    } catch {
      return;
    }
  };

  const commitNoteEdit = (note: Note) => {
    const trimmed = editingNoteDraft.trim();
    if (trimmed !== note.text) {
      onEditNote(note.key, trimmed);
    }
    setEditingNoteKey(null);
  };

  const isTitling = progressTitle?.id === row.id;
  const titleAction = onGenerateTitle ?? onOpenTitleSettings;

  const handleLoadedLines = useCallback(
    (lines: [string, Said][]) => {
      loadedLinesRef.current = lines;
      onLoadedLinesChange?.(lines);
      const targetAtMs = pendingTagAtMsRef.current;
      if (targetAtMs !== null && lines.length > 0) {
        const idx = findLineIndexForTime(lines, targetAtMs);
        const totalTakeLines =
          recording.takes.find((tk) => tk.take === activeTake)?.lines ?? lines.length;
        if (
          idx !== null &&
          (Math.abs(lines[idx][1].t0 - targetAtMs) <= TAG_JUMP_TOLERANCE_MS ||
            lines.length >= totalTakeLines)
        ) {
          setFocusLineKey(lines[idx][0]);
          pendingTagAtMsRef.current = null;
        }
      }
    },
    [onLoadedLinesChange, recording.takes, activeTake],
  );

  const handleTagClick = (tag: ContentTag) => {
    if (activeTag === tag.label) {
      setActiveTag(null);
      pendingTagAtMsRef.current = null;
      setFocusLineKey(null);
      setSelectedMs(null);
      setScrollToIndex(null);
      return;
    }
    setSelectedMs(tag.at_ms);
    setActiveTag(tag.label);
    setTab('transcript');
    const loaded = loadedLinesRef.current;
    const idx = findLineIndexForTime(loaded, tag.at_ms);
    if (idx !== null) {
      const [lineKey, said] = loaded[idx];
      const totalTakeLines = recording.takes.find((tk) => tk.take === activeTake)?.lines ?? loaded.length;
      if (
        loaded.length < totalTakeLines &&
        row.length_ms > 0 &&
        Math.abs(said.t0 - tag.at_ms) > TAG_JUMP_TOLERANCE_MS
      ) {
        const est = Math.min(totalTakeLines - 1, Math.max(0, Math.floor((tag.at_ms / row.length_ms) * totalTakeLines)));
        setScrollToIndex(est);
        pendingTagAtMsRef.current = tag.at_ms;
      } else {
        setFocusLineKey(lineKey);
        setScrollToIndex(parseLineIndex(lineKey) ?? idx);
        pendingTagAtMsRef.current = null;
      }
    } else if (row.length_ms > 0) {
      const totalTakeLines = recording.takes.find((tk) => tk.take === activeTake)?.lines ?? 0;
      if (totalTakeLines > 0) {
        const est = Math.min(totalTakeLines - 1, Math.max(0, Math.floor((tag.at_ms / row.length_ms) * totalTakeLines)));
        setScrollToIndex(est);
        pendingTagAtMsRef.current = tag.at_ms;
      }
    }
  };

  const jumpToNote = (note: Note) => {
    setSelectedMs(note.at_ms);
    setTab('transcript');
    setActiveTag(null);
    pendingTagAtMsRef.current = null;
    const loaded = loadedLinesRef.current;
    const exact = note.anchor ? loaded.find(([k]) => k === note.anchor) : undefined;
    if (exact) {
      setFocusLineKey(exact[0]);
      setScrollToIndex(parseLineIndex(exact[0]));
      return;
    }
    const byTime = findLineIndexForTime(loaded, note.at_ms);
    if (byTime !== null) {
      const [fallbackKey] = loaded[byTime];
      setFocusLineKey(fallbackKey);
      setScrollToIndex(parseLineIndex(fallbackKey) ?? byTime);
      return;
    }
    setFocusLineKey(note.anchor);
    setScrollToIndex(parseLineIndex(note.anchor));
  };

  return (
    <article className="doc recording-reader" style={{ '--reader-font-px': `${fontPx}px` } as CSSProperties}>
      <div className="title-row" ref={titleMenuRef}>
        <input
          className={row.title_by === 'Hand' ? 'title' : 'title auto'}
          type="text"
          aria-label={t('title')}
          placeholder={when(row.started)}
          value={titleDraft}
          onChange={(e) => setTitleDraft(e.target.value)}
          onBlur={commitTitle}
          onKeyDown={onTitleKeyDown}
        />
        {isTitling && <Tag>{t('step.titling')}</Tag>}
        {canManage && onOpenTitleSettings && recording.title_candidates.length === 0 ? (
          <button type="button" className="pill title-setup" onClick={onOpenTitleSettings}>
            <Icon name="sparkles" size="s" />
            <span>{t('titles.settings')}</span>
          </button>
        ) : canManage && (titleAction || (onPickTitle && recording.title_candidates.length > 0)) && (
          <button
            type="button"
            className="icon-btn"
            aria-label={t('titles.pick')}
            title={t('titles.pick')}
            aria-expanded={openMenu === 'title'}
            onClick={() => setOpenMenu((prev) => (prev === 'title' ? null : 'title'))}
          >
            <Icon name="refresh" />
          </button>
        )}
        {canManage && (
          <div ref={moreMenuRef} style={{ position: 'relative' }}>
            <button
              type="button"
              className="icon-btn"
              aria-label={t('reader.more')}
              title={t('reader.more')}
              aria-expanded={openMenu === 'more'}
              onClick={() => setOpenMenu((prev) => (prev === 'more' ? null : 'more'))}
            >
              <Icon name="more" />
            </button>
            {openMenu === 'more' && (
              <div className="pop pop-right menu" role="menu">
                {row.audio && refineView.kind === 'refined' && (
                  <button type="button" role="menuitem" className="menu-i" onClick={() => {
                    setOpenMenu(null);
                    onRefine();
                  }}>
                    <Icon name="sparkles" size="s" />
                    {t('refine.regenerate')}
                  </button>
                )}
                {row.audio && (
                  <div style={{ padding: '6px 8px', display: 'flex', flexDirection: 'column', gap: 6 }}>
                    <InlineConfirm
                      label={t('act.destroy')}
                      confirmLabel={t('confirm.destroy')}
                      disabled={Boolean(activeWork)}
                      onConfirm={() => {
                        setOpenMenu(null);
                        onDestroyAudio();
                      }}
                    />
                    <span className="k">{t('destroy.tip')}</span>
                  </div>
                )}
                {row.audio && <hr />}
                <button
                  type="button"
                  role="menuitem"
                  className="menu-i danger"
                  onClick={() => {
                    setOpenMenu(null);
                    onRemove();
                  }}
                >
                  <Icon name="trash" size="s" />
                  {t('act.remove')}
                </button>
              </div>
            )}
          </div>
        )}
        {openMenu === 'title' && (
          <div className="pop pop-right title-pop" role="menu">
            <div className="menu" style={{ minWidth: 0, padding: 0 }}>
              {recording.title_candidates.length > 0 ? (
                recording.title_candidates.map((cand, idx) => (
                  <button
                    key={`${cand.by}:${cand.text}:${idx}`}
                    type="button"
                    role="menuitem"
                    className="menu-i title-cand"
                    onClick={() => {
                      setOpenMenu(null);
                      onPickTitle?.(cand.text, cand.by);
                    }}
                  >
                    <Tag>{t(`titles.source.${cand.by}`)}</Tag>
                    <span className="read" style={{ flex: 1, fontSize: 15, lineHeight: 1.4 }}>
                      {cand.text}
                    </span>
                    {cand.text === row.title && <Icon name="check" size="s" />}
                  </button>
                ))
              ) : (
                <div className="k" style={{ padding: '8px 10px' }}>
                  {t('titles.empty_candidates')}
                </div>
              )}
              {titleAction && (
                <>
                  <hr />
                  <button
                    type="button"
                    role="menuitem"
                    className="menu-i"
                    disabled={isTitling}
                    onClick={() => {
                      setOpenMenu(null);
                      titleAction();
                    }}
                  >
                    <Icon name={onGenerateTitle ? 'sparkles' : 'settings'} size="s" />
                    {isTitling ? t('step.titling') : onGenerateTitle ? t('titles.regenerate') : t('titles.settings')}
                  </button>
                </>
              )}
            </div>
          </div>
        )}
      </div>

      <div className="meta">
        {justSaved && !isRecordingThis && row.audio && row.length_ms > 0 && (
          <span className="result-saved" role="status" aria-label={t('result.done')}>
            <Icon name="check" size="s" />{t('result.done')}
          </span>
        )}
        <span>{when(row.started)}</span>
        {pendingDuration ? (
          <span role="status">{t('result.duration_pending')}</span>
        ) : row.length_ms > 0 && (
          <span className="num recording-duration" title={row.audio ? t('audio.tip') : undefined}>
            {row.audio && <Icon name="waveform" size="s" label={t('audio')} />}
            {clock(row.length_ms)}
          </span>
        )}
        {langsLabel && <span>{langsLabel}</span>}
        {!timeline && canManage && !row.audio && row.length_ms > 0 && <span>{t('listen.none')}</span>}
        {showLastCaption ? (
          <span className="last-caption num">{t('overview.last_caption', clock(lastText))}</span>
        ) : row.draft && hasText && <Tag title={t('draft.tip')}>{t('draft')}</Tag>}
        {soundWithoutText && <span className="last-caption" role="status">{t('overview.review')}</span>}
        {row.filed && <Tag tone="out">{t('code.city.filed')}</Tag>}
      </div>

      {timeline && (
        <RecordingOverview key={activeTake} data={timeline} selectedMs={selectedMs}
          listen={playable ? 'ready' : hasAudio ? 'held' : canManage && !row.audio ? 'none' : undefined} onJump={(at, line) => {
          setSelectedMs(at);
          if (playable) {
            playListen(at);
            setFollowRevision(prev => prev + 1);
          }
          if (!line) return;
          setTab('transcript');
          pendingTagAtMsRef.current = null;
          setActiveTag(null);
          setFocusLineKey(line.key);
          setScrollToIndex(line.seq);
          setScrollRevision(prev => prev + 1);
        }} />
      )}

      {row.tags.length > 0 && (
        <div className="topics" aria-label={t('tags.label')}>
          {row.tags.map((tag, idx) => {
            const on = activeTag === tag.label;
            return (
              <button
                key={`${tag.label}:${tag.at_ms}:${idx}`}
                type="button"
                className={`topic${on ? ' on' : ''}`}
                title={clock(tag.at_ms)}
                aria-pressed={on}
                onClick={() => handleTagClick(tag)}
              >
                <span>{tag.label}</span>
                <span className="num record-sr">{clock(tag.at_ms)}</span>
              </button>
            );
          })}
        </div>
      )}

      {refineView.kind === 'refining' && (
        <div className="acts" role="status">
          <VoiceWave className="refine-wave" stage="processing" />
          <span className="steps" aria-hidden="true">
            {REFINE_STEPS.map((s, i) => (
              <i
                key={s}
                className={
                  i < displayStepIdx ? 'done' : i === displayStepIdx ? 'now' : ''
                }
              />
            ))}
          </span>
          <span className="shimmer">
            {activeImport
              ? `${t('import.active')} · ${word('step code', activeImport.step)}`
              : hasText && stepIdx >= 0
                ? t('result.refining', word('step code', refineView.stepCode ?? 'closing'))
                : word('step code', refineView.stepCode ?? 'closing')}
          </span>
          {typeof refineView.of === 'number' && refineView.of > 0 && (
            <span className="num k">
              {refineView.done ?? 0} / {refineView.of}
            </span>
          )}
          {refineView.stepCode === 'quota.held' && (
            <Pill quiet onClick={onOpenSettings}>
              {t('refine.open_settings')}
            </Pill>
          )}
        </div>
      )}

      {canManage && limit && row.audio && (
        <div className="acts refine-limit">
          <span role="status">{hasText
            ? t(limit === 'daily' ? 'refine.daily' : 'refine.quota')
            : t(limit === 'daily' ? 'code.quota.daily' : 'code.quota')}</span>
          <div className="refine-actions">
            <Pill active onClick={onCheckQuota ?? onOpenSettings}>{t('quota.check')}</Pill>
            <Pill quiet onClick={onRefine}>{t('refine.retry')}</Pill>
          </div>
        </div>
      )}

      {canManage && refineView.kind === 'draft' && (!row.audio || (!!refineView.detailCode && !limit)) && (
        <div className="acts" role="status">
          {row.audio ? (
            <>
              <Pill active onClick={onRefine}>
                {draftAction}
              </Pill>
              {refineView.detailCode && (
                <span className="k">{word('code', refineView.detailCode)}</span>
              )}
              {isKeyError(refineView.detailCode) && (
                <Pill quiet onClick={onOpenSettings}>
                  {t('refine.open_settings')}
                </Pill>
              )}
            </>
          ) : (
            <span className="k">{t('refine.no_audio_detail')}</span>
          )}
        </div>
      )}

      {refineView.kind === 'failed' && (!limit || !row.audio) && (
        <div className="acts" role="status">
          {hasText && !checkOnly && <Tag tone="warn">{t('refine.failed')}</Tag>}
          {refineView.detailCode && (
            <span className="k">{word('code', refineView.detailCode)}</span>
          )}
          {canManage && row.audio && (
            <Pill onClick={onRefine}>{t(checkOnly ? 'transcription.check' : 'refine.retry')}</Pill>
          )}
          {isKeyError(refineView.detailCode) && (
            <Pill quiet onClick={onOpenSettings}>
              {t('refine.open_settings')}
            </Pill>
          )}
        </div>
      )}

      <div className="acts reader-actions">
        <Seg options={tabOptions} value={tab} onChange={setTab} ariaLabel={t('notes')} />
        <span className="spacer" />
        {tab === 'transcript' && (
          <>
            {canManage && row.audio && refineView.kind === 'draft' && !refineView.detailCode && (
              <Pill active className="reader-refine" title={draftAction} aria-label={draftAction} onClick={onRefine}>
                <Icon name="sparkles" size="s" /><span>{draftAction}</span>
              </Pill>
            )}
            <div className="reader-options" ref={optionsRef}>
              <button type="button" className="icon-btn" aria-label={t('reader.options')}
                title={t('reader.options')} aria-expanded={openMenu === 'options'}
                onClick={() => setOpenMenu(prev => prev === 'options' ? null : 'options')}><Icon name="text-size" /></button>
              {openMenu === 'options' && (
                <div className="pop pop-right reader-format" role="group" aria-label={t('reader.options')}>
                  <div className="reader-font-ctrl" role="group" aria-label={t('captions.size')}>
                    <Pill
                      quiet
                      aria-label={t('captions.font_smaller')}
                      title={t('captions.font_smaller')}
                      disabled={fontPx <= READER_FONT_MIN_PX}
                      onClick={() => updateFontPx(fontPx - READER_FONT_STEP_PX)}
                    >
                      <Icon name="text-smaller" />
                    </Pill>
                    <span className="num k" aria-hidden="true">
                      {fontPx}
                    </span>
                    <Pill
                      quiet
                      aria-label={t('captions.font_larger')}
                      title={t('captions.font_larger')}
                      disabled={fontPx >= READER_FONT_MAX_PX}
                      onClick={() => updateFontPx(fontPx + READER_FONT_STEP_PX)}
                    >
                      <Icon name="text-larger" />
                    </Pill>
                  </div>
                  {recording.shown.length > 1 && recording.shown.map((lang) => {
                    const on = activeLangs.includes(lang);
                    const isLastActive = on && activeLangs.length <= 1;
                    return (
                      <Pill
                        key={lang}
                        active={on}
                        aria-pressed={on}
                        disabled={isLastActive}
                        onClick={() => toggleLang(lang)}
                      >
                        {langName(lang, lang)}
                      </Pill>
                    );
                  })}
                </div>
              )}
            </div>
            <button type="button" className="icon-btn" title={t('act.copy')} aria-label={t('act.copy')}
              onClick={() => onCopy(activeLangs, activeTake)}><Icon name="copy" /></button>
          </>
        )}
        <button ref={findButtonRef} type="button" className="icon-btn" aria-label={t('find.open')}
          title={t('find.open')} aria-pressed={find.open}
          onClick={() => (find.open ? closeFind() : showFind())}><Icon name="search" /></button>
        <div ref={exportMenuRef} style={{ position: 'relative' }}>
          <button type="button" className="icon-btn" aria-label={t('act.export')} title={t('act.export')}
            aria-expanded={openMenu === 'export'}
            onClick={() => setOpenMenu((prev) => (prev === 'export' ? null : 'export'))}
          >
            <Icon name="export" />
          </button>
          {openMenu === 'export' && (
            <div className="pop pop-right menu" role="menu">
              {exportersFor(exporters, pendingDuration ? null : recording.audio_ext).map((exp) => (
                <button
                  key={exp}
                  type="button"
                  role="menuitem"
                  className="menu-i"
                  onClick={() => {
                    setOpenMenu(null);
                    onExport(exp, activeLangs);
                  }}
                >
                  {exportLabel(exp, recording.audio_ext)}
                </button>
              ))}
            </div>
          )}
        </div>
        {canManage && archiveSlot}
      </div>

      {find.open && <FindBar find={find} onClose={closeFind} />}
      {playable && <HeardFollower id={row.id} onAt={trackHeard} />}
      {tab === 'transcript' ? (
        <>
          <TranscriptList
            id={row.id}
            take={activeTake}
            speakers={recording.speakers}
            notes={recording.notes}
            activeLangs={activeLangs}
            highlightLineKey={focusLineKey}
            onLocate={timeline ? (time, lineKey) => {
              setActiveTag(null);
              pendingTagAtMsRef.current = null;
              setSelectedMs(time);
              setFocusLineKey(lineKey);
              if (playable) {
                playListen(time);
                setFollowRevision(prev => prev + 1);
              }
            } : undefined}
            locateTitle={playable ? t('listen.from_here') : undefined}
            heardLineKey={heardLine?.key ?? null}
            followIndex={heardLine?.seq ?? null}
            followRevision={followRevision}
            scrollToIndex={scrollToIndex}
            scrollRevision={scrollRevision}
            onEditLine={onEditLine}
            onEditSpeaker={onEditSpeaker}
            onAddNote={onAddNote}
            onEditNote={onEditNote}
            onRemoveNote={onRemoveNote}
            onLoadedLinesChange={handleLoadedLines}
            findText={find.needle}
            findHit={find.hit}
            topics={topics}
            recordingTopics={recording.topics}
            onRememberTerm={canManage ? onRememberTerm : undefined}
          />
        </>
      ) : (
        <section ref={notesRef} className="notes-panel" aria-label={t('notes')}>
          {sortedNotes.length === 0 ? (
            <p className="k">{t('reader.notes_empty')}</p>
          ) : (
            sortedNotes.map((note) => {
              const isEditing = editingNoteKey === note.key;
              const loaded = loadedLinesRef.current;
              const exactAnchor = note.anchor
                ? loaded.find(([k]) => k === note.anchor)?.[1]
                : undefined;
              const fallbackIdx =
                !exactAnchor && loaded.length > 0 ? findLineIndexForTime(loaded, note.at_ms) : null;
              const anchorLine = exactAnchor ?? (fallbackIdx !== null ? loaded[fallbackIdx][1] : undefined);
              const displayQuote = note.quote || (!note.text ? anchorLine?.text : undefined);
              const multiCount = note.anchors && note.anchors.length > 1 ? note.anchors.length : 0;
              return (
                <div key={note.key} data-note-key={note.key}
                  className={foundNote === note.key ? 'note-card find-now' : 'note-card'}>
                  <button
                    type="button"
                    className="pill on num"
                    onClick={() => jumpToNote(note)}
                  >
                    {clock(note.at_ms)}
                  </button>

                  <div className="note-card-main">
                    {(displayQuote || multiCount > 0 || !note.text) && (
                      <div className="note-card-meta">
                        {!note.text && <Tag>{t('reader.highlight')}</Tag>}
                        {multiCount > 0 && <Tag>{t('reader.multi_lines', multiCount)}</Tag>}
                      </div>
                    )}

                    {displayQuote && (
                      <blockquote className={`note-quote${note.text ? ' noted' : ''}`}>
                        {markFound(displayQuote, foundNeedle, foundNote === note.key)}
                      </blockquote>
                    )}

                    {isEditing ? (
                      <input
                        className="field"
                        type="text"
                        aria-label={t('notes.placeholder')}
                        placeholder={t('notes.placeholder')}
                        value={editingNoteDraft}
                        autoFocus
                        onChange={(e) => setEditingNoteDraft(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.nativeEvent.isComposing || e.keyCode === 229) return;
                          if (e.key === 'Enter') {
                            e.preventDefault();
                            skipNoteBlurRef.current = true;
                            commitNoteEdit(note);
                          } else if (e.key === 'Escape') {
                            e.preventDefault();
                            skipNoteBlurRef.current = true;
                            setEditingNoteKey(null);
                          }
                        }}
                        onBlur={() => {
                          if (skipNoteBlurRef.current) {
                            skipNoteBlurRef.current = false;
                            return;
                          }
                          commitNoteEdit(note);
                        }}
                      />
                    ) : note.text ? (
                      <button
                        type="button"
                        className="lrow-main"
                        onClick={() => {
                          setEditingNoteKey(note.key);
                          setEditingNoteDraft(note.text);
                        }}
                      >
                        <span className="read" style={{ fontSize: 15 }}>
                          {markFound(note.text, foundNeedle, foundNote === note.key)}
                        </span>
                      </button>
                    ) : (
                      <div>
                        <Pill
                          quiet
                          onClick={() => {
                            setEditingNoteKey(note.key);
                            setEditingNoteDraft('');
                          }}
                        >
                          <Icon name="notes" size="s" />
                          {t('reader.add_note')}
                        </Pill>
                      </div>
                    )}
                  </div>

                  <div className="note-card-acts">
                    <Pill quiet onClick={() => onRemoveNote(note.key)}>
                      {t('remove')}
                    </Pill>
                  </div>
                </div>
              );
            })
          )}

          <form
            className="composer"
            onSubmit={(e) => {
              e.preventDefault();
              const trimmed = newNoteDraft.trim();
              if (!trimmed) return;
              onAddNote(row.length_ms, trimmed, null);
              setNewNoteDraft('');
            }}
          >
            <input
              type="text"
              aria-label={t('notes.placeholder')}
              placeholder={t('notes.placeholder')}
              value={newNoteDraft}
              onChange={(e) => setNewNoteDraft(e.target.value)}
            />
            <Pill type="submit">{t('notes.submit')}</Pill>
          </form>
        </section>
      )}
    </article>
  );
}

export type ReaderPageProps = {
  id: string;
  tab?: 'transcript' | 'notes';
  take?: number;
  lineKey?: string;
  justSaved?: boolean;
  hostEvent?: HostEvent;
};

/** Bus-connected Reader page. */
export function ReaderPage({ id, tab, take, lineKey, justSaved, hostEvent }: ReaderPageProps) {
  const state = useSource(stateSource);
  const session = useSource(sessionSource);
  const progress = useSource(progressSource);
  useSource(langSource);
  const recent = useSource(overviewSource);
  const recQuery = useQuery({ view: 'Recording', id });
  const topicsQuery = useQuery({ view: 'Topics' });

  const recording = recQuery.data;
  const emptyResult = justSaved && recQuery.status === 'ready' && !recording?.row;
  useEffect(() => {
    if (emptyResult) go({ page: 'home' });
  }, [emptyResult]);
  const model = state?.title_model ?? 'Unsupported';
  const installed = titleModelInstalled(model);
  const overview = useQuery(recording?.row?.length_ms && session?.id !== id
    ? { view: 'Overview', id, take: take ?? recording.take } : null);
  if (emptyResult) return null;
  if (!recording || !recording.row) {
    if (recQuery.status === 'error') {
      return (
        <section className="doc">
          <p className="k" role="status">
            {word('code', recQuery.error ?? 'busy')}
          </p>
        </section>
      );
    }
    if (recQuery.status === 'idle' || recQuery.status === 'loading') {
      return (
        <section className="doc">
          <p className="k">{t('reader.loading')}</p>
        </section>
      );
    }
    return (
      <section className="doc">
        <p className="k">{t('code.recording.gone')}</p>
      </section>
    );
  }

  const handleCopy = (langs: string[], selectedTake: number) => {
    void send({ do: 'CopyTranscript', id, take: selectedTake, languages: langs });
  };

  const handleExport = (exporter: string, languages: string[]) => {
    void exportRecording(
      { id: recording.row.id, title: recording.row.title, audio_ext: recording.audio_ext },
      exporter,
      languages,
    );
  };

  return (
    <ReaderView
      key={recording.row.id}
      recording={recording}
      justSaved={justSaved || (recording.row.length_ms === 0 && recent?.id === id)}
      overview={overview.status === 'error' && recording.row.audio && (take ?? recording.take) === 0 && recent?.id === id
        ? recent : overview.data}
      progressRefine={progress.refine}
      progressRefines={progress.refines}
      progressImports={progress.imports}
      progressTitle={progress.title}
      exporters={state?.exporters ?? ['markdown', 'srt', 'vtt', 'audio']}
      isRecordingThis={session?.id === id}
      listenHeld={session !== null && session.id !== id}
      topics={topicsQuery.data ?? undefined}
      onRememberTerm={(topic_id, said) => send({ do: 'RememberTerm', topic_id, said, written: {} })}
      initialTab={tab}
      initialTake={take}
      highlightLineKey={lineKey ?? null}
      onChangeTitle={(text) => void renameRecording(id, recording.row.title, text)}
      onPickTitle={(title, by) => void send({ do: 'PickTitle', id, title, by })}
      onGenerateTitle={installed && !session ? () => void send({ do: 'GenerateTitle', id }) : undefined}
      onOpenTitleSettings={!installed && model !== 'Unsupported'
        ? () => go({ page: 'settings', section: 'general' })
        : undefined}
      onEditLine={(key, language, text) =>
        void send({ do: 'Change', id, change: { what: 'Line', key, language, text } })
      }
      onEditSpeaker={(label, name) =>
        void send({ do: 'Change', id, change: { what: 'Speaker', label, name } })
      }
      onAddNote={(at_ms, text, anchor, quote, anchors) =>
        void send({ do: 'Note', id, op: { op: 'Add', at_ms, text, anchor, quote, anchors } })
      }
      onEditNote={(key, text) =>
        void send({ do: 'Note', id, op: { op: 'Edit', key, text } })
      }
      onRemoveNote={(key) =>
        void send({ do: 'Note', id, op: { op: 'Remove', key } })
      }
      onRefine={() => void send({ do: 'Refine', id })}
      onCheckQuota={checkQuota}
      onOpenSettings={() => go({ page: 'settings', section: 'quota' })}
      onCopy={handleCopy}
      onExport={handleExport}
      onDestroyAudio={() => void send({ do: 'DestroyAudio', id })}
      onRemove={() => void removeWithUndo(id)}
      archiveSlot={<FileArchiveCard key={recording.row.id} recording={recording} hostEvent={hostEvent} defaultOpen={!!hostEvent} />}
    />
  );
}
