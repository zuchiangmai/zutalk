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
import type { Note } from '$proto/Note';
import type { RecordingView } from '$proto/RecordingView';
import type { Said } from '$proto/Said';
import type { TitleBy } from '$proto/TitleBy';
import type { Writing } from '$proto/Writing';
import {
  clock,
  go,
  langName,
  langSource,
  pick,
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
import { InlineConfirm, Pill, Seg, Tag, type SegOption } from '../ds/primitives';
import { findWriting, refineStatusView } from '../ds/stateView';
import { FileArchiveCard } from './FileArchiveCard';
import { REFINE_STEPS, refineStepIndex } from './ResultPage';
import { RecordingOverview } from './RecordingOverview';
import type { Overview } from '../bus/monitor';
import { TranscriptList } from './TranscriptList';
import { exportExtension, exportLabel, exportersFor } from './exports';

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

export type ReaderViewProps = {
  recording: RecordingView;
  overview?: Overview | null;
  progressRefine?: Writing | null;
  progressRefines?: readonly Writing[];
  progressImports?: readonly Writing[];
  progressTitle?: Writing | null;
  exporters: readonly string[];
  isRecordingThis: boolean;
  initialTab?: 'transcript' | 'notes';
  initialTake?: number;
  highlightLineKey?: string | null;
  onChangeTitle: (text: string) => void;
  onPickTitle?: (title: string, by: TitleBy) => void;
  onGenerateTitle?: () => void;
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
  progressRefine = null,
  progressRefines = [],
  progressImports = [],
  progressTitle = null,
  exporters,
  isRecordingThis,
  initialTab = 'transcript',
  initialTake,
  highlightLineKey = null,
  onChangeTitle,
  onPickTitle,
  onGenerateTitle,
  onEditLine,
  onEditSpeaker,
  onAddNote,
  onEditNote,
  onRemoveNote,
  onRefine,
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
  const [titleDraft, setTitleDraft] = useState(row.title);
  const [openMenu, setOpenMenu] = useState<'more' | 'title' | 'export' | null>(null);
  const [fontPx, setFontPx] = useState<number>(() => readStoredReaderFontPx());
  const moreMenuRef = useRef<HTMLDivElement>(null);
  const titleMenuRef = useRef<HTMLDivElement>(null);
  const exportMenuRef = useRef<HTMLDivElement>(null);
  const [activeTag, setActiveTag] = useState<string | null>(null);
  const pendingTagAtMsRef = useRef<number | null>(null);
  const [activeLangs, setActiveLangs] = useState<string[]>(recording.shown);
  const [focusLineKey, setFocusLineKey] = useState<string | null>(highlightLineKey);
  const [scrollRevision, setScrollRevision] = useState(0);
  const [scrollToIndex, setScrollToIndex] = useState<number | null>(() =>
    parseLineIndex(highlightLineKey),
  );
  const loadedLinesRef = useRef<[string, Said][]>([]);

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
    setActiveLangs(recording.shown);
  }, [row.id, recording.shown]);

  useEffect(() => {
    setTab(initialTab);
  }, [row.id, initialTab]);

  useEffect(() => {
    setFocusLineKey(highlightLineKey);
    setScrollToIndex(parseLineIndex(highlightLineKey));
  }, [row.id, highlightLineKey]);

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
      setScrollToIndex(null);
      return;
    }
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
    <article className="doc" style={{ '--reader-font-px': `${fontPx}px` } as CSSProperties}>
      <div className="doc-head-bar">
        <span className="spacer" />
        <Seg options={tabOptions} value={tab} onChange={setTab} ariaLabel={t('notes')} />
        {!isRecordingThis && (
          <div ref={moreMenuRef} style={{ position: 'relative' }}>
            <button
              type="button"
              className="icon-btn"
              aria-label={t('reader.more')}
              aria-expanded={openMenu === 'more'}
              onClick={() => setOpenMenu((prev) => (prev === 'more' ? null : 'more'))}
            >
              <Icon name="more" filled />
            </button>
            {openMenu === 'more' && (
              <div className="pop pop-right menu" role="menu">
                {exportersFor(exporters, recording.audio_ext).map((exp) => (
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
                {exportersFor(exporters, recording.audio_ext).length > 0 && <hr />}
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
      </div>

      <div className="title-row" ref={titleMenuRef}>
        <input
          className={row.title_by === 'Hand' ? 'title' : 'title auto'}
          type="text"
          aria-label={t('title')}
          placeholder={row.preview || t('untitled')}
          value={titleDraft}
          onChange={(e) => setTitleDraft(e.target.value)}
          onBlur={commitTitle}
          onKeyDown={onTitleKeyDown}
        />
        {isTitling && <Tag>{t('step.titling')}</Tag>}
        {!isRecordingThis && (onPickTitle || onGenerateTitle) && (
          <button
            type="button"
            className="icon-btn"
            aria-label={t('titles.pick')}
            aria-expanded={openMenu === 'title'}
            onClick={() => setOpenMenu((prev) => (prev === 'title' ? null : 'title'))}
          >
            <Icon name="refresh" />
          </button>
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
              {onGenerateTitle && (
                <>
                  <hr />
                  <button
                    type="button"
                    role="menuitem"
                    className="menu-i"
                    disabled={isTitling}
                    onClick={() => {
                      setOpenMenu(null);
                      onGenerateTitle();
                    }}
                  >
                    <Icon name="sparkles" size="s" />
                    {isTitling ? t('step.titling') : t('titles.regenerate')}
                  </button>
                </>
              )}
            </div>
          </div>
        )}
      </div>

      <div className="meta">
        <span>{when(row.started)}</span>
        <span className="num recording-duration" title={row.audio ? t('audio.tip') : undefined}>
          {row.audio && <Icon name="waveform" size="s" label={t('audio')} />}
          {clock(row.length_ms)}
        </span>
        {langsLabel && <span>{langsLabel}</span>}
        {row.draft && <Tag title={t('draft.tip')}>{t('draft')}</Tag>}
        {row.filed && <Tag tone="out">{t('code.city.filed')}</Tag>}
      </div>

      {!isRecordingThis && overview?.id === row.id && overview.take === activeTake && (
        <RecordingOverview key={activeTake} data={overview} onJump={line => {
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
                aria-pressed={on}
                onClick={() => handleTagClick(tag)}
              >
                <span>{tag.label}</span>
                <span className="num">{clock(tag.at_ms)}</span>
              </button>
            );
          })}
        </div>
      )}

      {refineView.kind === 'refining' && (
        <div className="acts" role="status">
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
              : stepIdx >= 0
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

      {refineView.kind === 'draft' && (!row.audio || !!refineView.detailCode) && (
        <div className="acts" role="status">
          {row.audio ? (
            <>
              <Pill active onClick={onRefine}>
                {t('refine.action')}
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

      {refineView.kind === 'failed' && (
        <div className="acts" role="status">
          <Tag tone="warn">{t('refine.failed')}</Tag>
          {refineView.detailCode && (
            <span className="k">{word('code', refineView.detailCode)}</span>
          )}
          {row.audio && <Pill onClick={onRefine}>{t('refine.retry')}</Pill>}
          {isKeyError(refineView.detailCode) && (
            <Pill quiet onClick={onOpenSettings}>
              {t('refine.open_settings')}
            </Pill>
          )}
        </div>
      )}

      <div className="acts reader-actions">
        {tab === 'transcript' && (
          <>
            {!isRecordingThis && row.audio && refineView.kind === 'draft' && !refineView.detailCode && (
              <Pill active onClick={onRefine}><Icon name="sparkles" size="s" />{t('refine.action')}</Pill>
            )}
            {!isRecordingThis && row.audio && refineView.kind === 'refined' && (
              <button type="button" className="icon-btn" title={t('refine.regenerate')}
                aria-label={t('refine.regenerate')} onClick={onRefine}><Icon name="sparkles" /></button>
            )}
            <button type="button" className="icon-btn" title={t('act.copy')} aria-label={t('act.copy')}
              onClick={() => onCopy(activeLangs, activeTake)}><Icon name="copy" /></button>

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

            <span className="spacer" />

            <div className="reader-font-ctrl" role="group" aria-label={t('captions.size')}>
              <Pill
                quiet
                aria-label={t('captions.font_smaller')}
                title={t('captions.font_smaller')}
                disabled={fontPx <= READER_FONT_MIN_PX}
                onClick={() => updateFontPx(fontPx - READER_FONT_STEP_PX)}
              >
                A-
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
                A+
              </Pill>
            </div>

            <div ref={exportMenuRef} style={{ position: 'relative' }}>
              <button type="button" className="icon-btn" aria-label={t('act.export')} title={t('act.export')}
                aria-expanded={openMenu === 'export'}
                onClick={() => setOpenMenu((prev) => (prev === 'export' ? null : 'export'))}
              >
                <Icon name="download" />
              </button>
              {openMenu === 'export' && (
                <div className="pop pop-right menu" role="menu">
                  {exportersFor(exporters, recording.audio_ext).map((exp) => (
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
          </>
        )}
        {!isRecordingThis && archiveSlot}
      </div>

      {tab === 'transcript' ? (
        <>
          <TranscriptList
            id={row.id}
            take={activeTake}
            speakers={recording.speakers}
            notes={recording.notes}
            activeLangs={activeLangs}
            highlightLineKey={focusLineKey}
            scrollToIndex={scrollToIndex}
            scrollRevision={scrollRevision}
            onEditLine={onEditLine}
            onEditSpeaker={onEditSpeaker}
            onAddNote={onAddNote}
            onEditNote={onEditNote}
            onRemoveNote={onRemoveNote}
            onLoadedLinesChange={handleLoadedLines}
          />
        </>
      ) : (
        <section className="notes-panel" aria-label={t('notes')}>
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
                <div key={note.key} className="note-card">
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
                        {displayQuote}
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
                          {note.text}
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
};

/** Bus-connected Reader page. */
export function ReaderPage({ id, tab, take, lineKey }: ReaderPageProps) {
  const state = useSource(stateSource);
  const session = useSource(sessionSource);
  const progress = useSource(progressSource);
  useSource(langSource);
  const recQuery = useQuery({ view: 'Recording', id });

  const recording = recQuery.data;
  const overview = useQuery(recording?.row?.length_ms && session?.id !== id
    ? { view: 'Overview', id, take: take ?? recording.take } : null);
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
    const base = (recording.row.title || recording.row.id).replace(/[\\/:*?"<>|]/g, '_');
    void pick(`${base}.${exportExtension(exporter, recording.audio_ext)}`).then((to) => {
      if (to) {
        void send({ do: 'Export', id: recording.row.id, exporter, languages, to });
      }
    });
  };

  return (
    <ReaderView
      key={recording.row.id}
      recording={recording}
      overview={overview.data}
      progressRefine={progress.refine}
      progressRefines={progress.refines}
      progressImports={progress.imports}
      progressTitle={progress.title}
      exporters={state?.exporters ?? ['markdown', 'srt', 'vtt', 'audio']}
      isRecordingThis={session?.id === id}
      initialTab={tab}
      initialTake={take}
      highlightLineKey={lineKey ?? null}
      onChangeTitle={(text) => void send({ do: 'Change', id, change: { what: 'Title', text } })}
      onPickTitle={(title, by) => void send({ do: 'PickTitle', id, title, by })}
      onGenerateTitle={() => void send({ do: 'GenerateTitle', id })}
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
      onOpenSettings={() => go({ page: 'settings', section: 'quota' })}
      onCopy={handleCopy}
      onExport={handleExport}
      onDestroyAudio={() => void send({ do: 'DestroyAudio', id })}
      onRemove={() => void removeWithUndo(id)}
      archiveSlot={<FileArchiveCard key={recording.row.id} recording={recording} defaultOpen={false} />}
    />
  );
}
