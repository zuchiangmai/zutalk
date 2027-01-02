import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { VList, type VListHandle } from 'virtua';
import type { FindHit } from '$proto/FindHit';
import type { Note } from '$proto/Note';
import type { Query } from '$proto/Query';
import type { Said } from '$proto/Said';
import type { TopicSummary } from '$proto/TopicSummary';
import type { TranscriptChunk } from '$proto/TranscriptChunk';
import { clock, t, useQueries, word } from '../bus';
import { Icon } from '../ds/icons';
import { Pill, Tag } from '../ds/primitives';
import { markFound } from './ReaderFind';

/** Matches core/src/view/transcript.rs chunk size (64 lines per chunk). */
export const TRANSCRIPT_CHUNK_LINES = 64;

/** Prefetch one chunk before and after the visible range so scrolling does not flash blank. */
export const TRANSCRIPT_PREFETCH_CHUNKS = 1;

/** Initial item height estimate (px) passed to virtua VList for unmeasured transcript rows. */
export const TRANSCRIPT_ROW_ESTIMATE_PX = 84;

/** Fallback viewport height (px) used before VList reports its first layout measurement. */
export const DEFAULT_VIEWPORT_FALLBACK_PX = 600;

const INITIAL_VISIBLE_ROWS = 12;
const USER_SCROLL_KEYS = new Set(['ArrowUp', 'ArrowDown', 'PageUp', 'PageDown', 'Home', 'End']);
const POPOVER_EDGE_PAD_PX = 96;
const POPOVER_TOP_MIN_PX = 56;
const ALWAYS_TOPIC_ID = 'always';

/** Longest term (characters) a selection prefills; a longer selection is a passage, not a term. */
export const REMEMBER_TERM_MAX_CHARS = 80;

/** A selection as a term to remember: one line, single spaces, no longer than a term. */
export function termFromSelection(text: string): string {
  return text.replace(/\s+/g, ' ').trim().slice(0, REMEMBER_TERM_MAX_CHARS).trim();
}

/** The topic a remembered term goes to unless changed: the recording's first topic still kept, else the pinned one. */
export function defaultRememberTopic(recordingTopics: readonly string[], known: readonly string[]): string {
  return recordingTopics.find((id) => known.includes(id)) ?? ALWAYS_TOPIC_ID;
}

/** Pure mapping from visible row range [startIndex, endIndex] to bounded chunk indices to fetch. */
export function chunksForRange(startIndex: number, endIndex: number, totalChunks: number): number[] {
  if (totalChunks <= 0) return [];
  const safeStart = Math.max(0, Math.floor(startIndex));
  const safeEnd = Math.max(safeStart, Math.floor(endIndex));
  const firstChunk = Math.max(0, Math.floor(safeStart / TRANSCRIPT_CHUNK_LINES) - TRANSCRIPT_PREFETCH_CHUNKS);
  const lastChunk = Math.min(
    totalChunks - 1,
    Math.floor(safeEnd / TRANSCRIPT_CHUNK_LINES) + TRANSCRIPT_PREFETCH_CHUNKS,
  );
  const result: number[] = [];
  for (let c = firstChunk; c <= lastChunk; c++) result.push(c);
  return result;
}

/** One highlighted span candidate for inline `<mark>` rendering inside a transcript line. */
export type HighlightSpan = {
  noteKey: string;
  quote: string;
  noted: boolean;
};

/** One text segment returned by `splitHighlightedText`. */
export type TextSegment = {
  text: string;
  noteKey: string | null;
  noted: boolean;
};

/** Pure non-overlapping split of `text` into plain runs and highlighted quote runs. */
export function splitHighlightedText(text: string, spans: readonly HighlightSpan[]): TextSegment[] {
  if (!text || spans.length === 0) return [{ text, noteKey: null, noted: false }];
  const candidates: { start: number; end: number; noteKey: string; noted: boolean }[] = [];
  for (const span of spans) {
    const pieces = span.quote.includes('\n')
      ? span.quote
          .split(/\n+/)
          .map((s) => s.trim())
          .filter((s) => s.length >= 2)
      : [span.quote.trim()];
    for (const piece of pieces) {
      if (!piece) continue;
      const idx = text.indexOf(piece);
      if (idx !== -1) {
        candidates.push({ start: idx, end: idx + piece.length, noteKey: span.noteKey, noted: span.noted });
      }
    }
  }
  if (candidates.length === 0) return [{ text, noteKey: null, noted: false }];

  candidates.sort((a, b) => a.start - b.start || b.end - a.end);
  const chosen: typeof candidates = [];
  let cursor = 0;
  for (const c of candidates) {
    if (c.start < cursor) continue;
    chosen.push(c);
    cursor = c.end;
  }

  const out: TextSegment[] = [];
  let pos = 0;
  for (const c of chosen) {
    if (c.start > pos) {
      out.push({ text: text.slice(pos, c.start), noteKey: null, noted: false });
    }
    out.push({ text: text.slice(c.start, c.end), noteKey: c.noteKey, noted: c.noted });
    pos = c.end;
  }
  if (pos < text.length) {
    out.push({ text: text.slice(pos), noteKey: null, noted: false });
  }
  return out;
}

function isImeComposing(e: KeyboardEvent): boolean {
  return Boolean(e.nativeEvent.isComposing || e.keyCode === 229);
}

function hasActiveTextSelection(): boolean {
  const sel = globalThis.window?.getSelection?.();
  return Boolean(sel && sel.toString().length > 0);
}

function findCoveredRowKeys(container: HTMLElement, selection: Selection): string[] {
  if (selection.rangeCount === 0) return [];
  const rows = Array.from(container.querySelectorAll<HTMLElement>('li[data-line-key]'));
  const range = selection.getRangeAt(0);
  const startEl =
    range.startContainer instanceof Element ? range.startContainer : range.startContainer.parentElement;
  const endEl = range.endContainer instanceof Element ? range.endContainer : range.endContainer.parentElement;
  const startRow = startEl?.closest<HTMLElement>('li[data-line-key]') ?? null;
  const endRow = endEl?.closest<HTMLElement>('li[data-line-key]') ?? null;
  if (startRow && endRow) {
    const startIdx = rows.indexOf(startRow);
    const endIdx = rows.indexOf(endRow);
    if (startIdx >= 0 && endIdx >= 0) {
      const lo = Math.min(startIdx, endIdx);
      const hi = Math.max(startIdx, endIdx);
      const keys: string[] = [];
      for (let i = lo; i <= hi; i++) {
        const key = rows[i].dataset.lineKey;
        if (key) keys.push(key);
      }
      return keys;
    }
  }
  const keys: string[] = [];
  if (typeof range.intersectsNode === 'function') {
    for (const row of rows) {
      if (range.intersectsNode(row)) {
        const key = row.dataset.lineKey;
        if (key) keys.push(key);
      }
    }
  }
  return keys;
}

type LineEditTarget = {
  lineKey: string;
  language: string;
  original: string;
  draft: string;
};

type SpeakerEditTarget = {
  lineKey: string;
  label: string;
  original: string;
  draft: string;
};

type NoteComposerTarget = {
  renderUnderKey: string;
  atMs: number;
  anchor: string;
  quote?: string;
  anchors?: string[];
  existingKey?: string;
};

type SelectionPopoverState = {
  text: string;
  rowKeys: string[];
  x: number;
  y: number;
};

type MultiRangeState = {
  start: number;
  end: number;
};

type RememberState = {
  said: string;
  topicId: string;
  x: number;
  y: number;
  saving: boolean;
};

export type TranscriptListProps = {
  id: string;
  take: number;
  speakers: Record<string, string>;
  notes: readonly Note[];
  activeLangs: readonly string[];
  highlightLineKey?: string | null;
  scrollToIndex?: number | null;
  scrollRevision?: number;
  heardLineKey?: string | null;
  followIndex?: number | null;
  followRevision?: number;
  locateTitle?: string;
  onLocate?: (time: number, key: string) => void;
  onEditLine?: (key: string, language: string, text: string) => void;
  onEditSpeaker?: (label: string, name: string) => void;
  onAddNote?: (
    at_ms: number,
    text: string,
    anchor: string | null,
    quote?: string,
    anchors?: string[],
  ) => void;
  onEditNote?: (key: string, text: string) => void;
  onRemoveNote?: (key: string) => void;
  onLoadedLinesChange?: (lines: [string, Said][]) => void;
  findText?: string | null;
  findHit?: FindHit | null;
  topics?: readonly TopicSummary[];
  recordingTopics?: readonly string[];
  onRememberTerm?: (topicId: string, said: string) => Promise<boolean>;
};

/** Virtualized 64-line chunked transcript viewer with text-selection popover and left gutter rail (I8). */
export function TranscriptList({
  id,
  take,
  speakers,
  notes,
  activeLangs,
  highlightLineKey = null,
  scrollToIndex = null,
  scrollRevision = 0,
  heardLineKey = null,
  followIndex = null,
  followRevision = 0,
  locateTitle,
  onLocate,
  onEditLine,
  onEditSpeaker,
  onAddNote,
  onEditNote,
  onRemoveNote,
  onLoadedLinesChange,
  findText = null,
  findHit = null,
  topics = [],
  recordingTopics = [],
  onRememberTerm,
}: TranscriptListProps) {
  const scopeKey = `${id}:${take}`;
  const wrapRef = useRef<HTMLDivElement | null>(null);
  const popoverRef = useRef<HTMLDivElement | null>(null);
  const vlistRef = useRef<VListHandle | null>(null);
  const [rangeState, setRangeState] = useState<{
    scope: string;
    start: number;
    end: number;
    totalChunks: number;
  }>({
    scope: scopeKey,
    start: 0,
    end: INITIAL_VISIBLE_ROWS,
    totalChunks: 1,
  });
  const visibleRange =
    rangeState.scope === scopeKey
      ? { start: rangeState.start, end: rangeState.end }
      : { start: 0, end: INITIAL_VISIBLE_ROWS };
  const totalChunksKnown = rangeState.scope === scopeKey ? rangeState.totalChunks : 1;
  const [editingLine, setEditingLine] = useState<LineEditTarget | null>(null);
  const [editingSpeaker, setEditingSpeaker] = useState<SpeakerEditTarget | null>(null);
  const [composer, setComposer] = useState<NoteComposerTarget | null>(null);
  const [noteDraft, setNoteDraft] = useState('');
  const [selectionPop, setSelectionPop] = useState<SelectionPopoverState | null>(null);
  const [multiRange, setMultiRange] = useState<MultiRangeState | null>(null);
  const [remember, setRemember] = useState<RememberState | null>(null);
  const rememberRef = useRef<HTMLFormElement | null>(null);
  const draggingRef = useRef<{ start: number; current: number; moved: boolean } | null>(null);
  const skipLineBlurRef = useRef(false);
  const skipSpeakerBlurRef = useRef(false);
  const heldByReaderRef = useRef(false);
  const holdFollow = useCallback(() => {
    heldByReaderRef.current = true;
  }, []);

  useEffect(() => {
    setRangeState((prev) =>
      prev.scope === scopeKey
        ? prev
        : { scope: scopeKey, start: 0, end: INITIAL_VISIBLE_ROWS, totalChunks: 1 },
    );
    setEditingLine(null);
    setEditingSpeaker(null);
    setComposer(null);
    setNoteDraft('');
    setSelectionPop(null);
    setMultiRange(null);
    setRemember(null);
    draggingRef.current = null;
  }, [scopeKey]);

  const topicOptions = useMemo(() => {
    const list = topics.map((topic) => ({
      id: topic.id,
      label: topic.name || (topic.pinned ? t('knowledge.always_name') : topic.id),
    }));
    return list.some((option) => option.id === ALWAYS_TOPIC_ID)
      ? list
      : [{ id: ALWAYS_TOPIC_ID, label: t('knowledge.always_name') }, ...list];
  }, [topics]);

  const neededChunks = useMemo(() => {
    const chunks = chunksForRange(visibleRange.start, visibleRange.end, totalChunksKnown);
    if (chunks.length === 0) return [0];
    return chunks.includes(0) ? chunks : [0, ...chunks];
  }, [visibleRange.start, visibleRange.end, totalChunksKnown]);

  const transcriptQueries = useMemo<readonly Extract<Query, { view: 'Transcript' }>[]>(
    () => neededChunks.map((chunk) => ({ view: 'Transcript', id, take, chunk })),
    [neededChunks, id, take],
  );

  const transcriptStates = useQueries(transcriptQueries);

  const transcriptMap = useMemo(() => {
    const map = new Map<number, TranscriptChunk>();
    for (let i = 0; i < transcriptQueries.length; i++) {
      const data = transcriptStates[i]?.data;
      if (data) map.set(transcriptQueries[i].chunk, data);
    }
    return map;
  }, [transcriptQueries, transcriptStates]);

  const chunkErrorMap = useMemo(() => {
    const map = new Map<number, string>();
    for (let i = 0; i < transcriptQueries.length; i++) {
      const st = transcriptStates[i];
      if (st?.status === 'error' && st.error) {
        map.set(transcriptQueries[i].chunk, st.error);
      }
    }
    return map;
  }, [transcriptQueries, transcriptStates]);

  const chunk0Transcript = transcriptMap.get(0) ?? null;
  const actualTotalChunks = chunk0Transcript?.total_chunks ?? 0;

  useEffect(() => {
    if (actualTotalChunks > 0 && actualTotalChunks !== totalChunksKnown) {
      setRangeState((prev) =>
        prev.scope === scopeKey
          ? { ...prev, totalChunks: actualTotalChunks }
          : { scope: scopeKey, start: 0, end: INITIAL_VISIBLE_ROWS, totalChunks: actualTotalChunks },
      );
    }
  }, [actualTotalChunks, totalChunksKnown, scopeKey]);

  const totalLines = chunk0Transcript?.total_lines ?? 0;

  const lineByKey = useMemo(() => {
    const map = new Map<string, Said>();
    for (const chunk of transcriptMap.values()) {
      for (const [k, s] of chunk.lines) {
        map.set(k, s);
      }
    }
    return map;
  }, [transcriptMap]);

  const lineEntryAt = useCallback(
    (index: number): [string, Said] | null => {
      const chunkIdx = Math.floor(index / TRANSCRIPT_CHUNK_LINES);
      const offset = index % TRANSCRIPT_CHUNK_LINES;
      return transcriptMap.get(chunkIdx)?.lines[offset] ?? null;
    },
    [transcriptMap],
  );

  useEffect(() => {
    if (!onLoadedLinesChange) return;
    const loaded: [string, Said][] = [];
    const sortedChunks = [...transcriptMap.keys()].sort((a, b) => a - b);
    for (const c of sortedChunks) {
      const chunk = transcriptMap.get(c);
      if (chunk) loaded.push(...chunk.lines);
    }
    onLoadedLinesChange(loaded);
  }, [transcriptMap, onLoadedLinesChange]);

  useEffect(() => {
    if (scrollToIndex === null || scrollToIndex < 0 || totalLines === 0) return;
    const target = Math.min(totalLines - 1, scrollToIndex);
    vlistRef.current?.scrollToIndex(target, { align: 'center' });
    heldByReaderRef.current = true;
    setRangeState((prev) => ({
      scope: scopeKey,
      start: Math.max(0, target - INITIAL_VISIBLE_ROWS),
      end: Math.min(totalLines - 1, target + INITIAL_VISIBLE_ROWS),
      totalChunks:
        actualTotalChunks > 0
          ? actualTotalChunks
          : prev.scope === scopeKey
            ? prev.totalChunks
            : 1,
    }));
  }, [scrollToIndex, scrollRevision, totalLines, scopeKey, actualTotalChunks]);

  useEffect(() => {
    heldByReaderRef.current = false;
  }, [followRevision, scopeKey]);

  useEffect(() => {
    const handle = vlistRef.current;
    if (followIndex === null || followIndex < 0 || totalLines === 0 || !handle) return;
    const target = Math.min(totalLines - 1, followIndex);
    const viewport = handle.viewportSize || DEFAULT_VIEWPORT_FALLBACK_PX;
    const first = handle.findItemIndex(handle.scrollOffset);
    const last = handle.findItemIndex(handle.scrollOffset + viewport);
    if (target >= first && target < Math.max(last, first + 1)) {
      heldByReaderRef.current = false;
      return;
    }
    if (heldByReaderRef.current) return;
    const calm = globalThis.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? false;
    handle.scrollToIndex(target, { align: 'center', smooth: !calm });
  }, [followIndex, followRevision, totalLines]);

  const notesByLine = useMemo(() => {
    const map = new Map<string, Note[]>();
    const addKey = (key: string, note: Note) => {
      const list = map.get(key);
      if (list) {
        if (!list.includes(note)) list.push(note);
      } else {
        map.set(key, [note]);
      }
    };
    for (const note of notes) {
      if (note.anchor) addKey(note.anchor, note);
      if (note.anchors) {
        for (const a of note.anchors) addKey(a, note);
      }
    }
    return map;
  }, [notes]);

  const noteByKey = useMemo(() => {
    const map = new Map<string, Note>();
    for (const note of notes) map.set(note.key, note);
    return map;
  }, [notes]);

  const openNoteEdit = useCallback((note: Note, fallbackLineKey: string) => {
    setSelectionPop(null);
    setMultiRange(null);
    setComposer({
      renderUnderKey: note.anchor ?? fallbackLineKey,
      atMs: note.at_ms,
      anchor: note.anchor ?? fallbackLineKey,
      quote: note.quote,
      anchors: note.anchors,
      existingKey: note.key,
    });
    setNoteDraft(note.text);
  }, []);

  const handleGutterClick = useCallback(
    (index: number) => {
      const entry = lineEntryAt(index);
      if (!entry) return;
      const [lineKey, said] = entry;
      const rowNotes = notesByLine.get(lineKey) ?? [];
      const wholeHighlight = rowNotes.find(
        (n) => !n.text && !n.quote && (!n.anchors || n.anchors.length <= 1) && n.anchor === lineKey,
      );
      if (wholeHighlight) {
        onRemoveNote?.(wholeHighlight.key);
        return;
      }
      const existingNote = rowNotes.find((n) => Boolean(n.text));
      if (existingNote && onEditNote) {
        openNoteEdit(existingNote, lineKey);
        return;
      }
      onAddNote?.(said.t0, '', lineKey);
    },
    [lineEntryAt, notesByLine, onAddNote, onEditNote, onRemoveNote, openNoteEdit],
  );

  useEffect(() => {
    const onDocMouseDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (rememberRef.current && target && rememberRef.current.contains(target)) return;
      setRemember(null);
      if (popoverRef.current && target && popoverRef.current.contains(target)) return;
      setSelectionPop(null);
    };

    const onDocMouseUp = (e: MouseEvent) => {
      if (rememberRef.current && e.target instanceof Node && rememberRef.current.contains(e.target)) return;
      const drag = draggingRef.current;
      if (drag) {
        draggingRef.current = null;
        if (!drag.moved || drag.start === drag.current) {
          setMultiRange(null);
          handleGutterClick(drag.start);
        } else {
          setMultiRange({ start: Math.min(drag.start, drag.current), end: Math.max(drag.start, drag.current) });
        }
        return;
      }

      if (!onAddNote) return;
      const container = wrapRef.current;
      const sel = globalThis.window?.getSelection?.();
      if (!container || !sel || sel.isCollapsed) {
        setSelectionPop(null);
        return;
      }
      const text = sel.toString().trim();
      if (text.length < 1 || sel.rangeCount === 0) {
        setSelectionPop(null);
        return;
      }
      const range = sel.getRangeAt(0);
      if (!container.contains(range.commonAncestorContainer)) {
        setSelectionPop(null);
        return;
      }
      const rowKeys = findCoveredRowKeys(container, sel);
      if (rowKeys.length === 0) {
        setSelectionPop(null);
        return;
      }
      const rect =
        typeof range.getBoundingClientRect === 'function' ? range.getBoundingClientRect() : null;
      const vw = globalThis.window?.innerWidth ?? 800;
      const box = container.getBoundingClientRect();
      const rawX = rect && rect.width > 0 ? rect.left + rect.width / 2 : box.left + 160;
      const rawY = rect && rect.top > 0 ? rect.top : box.top + POPOVER_TOP_MIN_PX;
      const x = Math.max(POPOVER_EDGE_PAD_PX, Math.min(vw - POPOVER_EDGE_PAD_PX, rawX));
      const y = Math.max(POPOVER_TOP_MIN_PX, rawY);
      setSelectionPop({ text, rowKeys, x, y });
    };

    document.addEventListener('mousedown', onDocMouseDown);
    document.addEventListener('mouseup', onDocMouseUp);
    return () => {
      document.removeEventListener('mousedown', onDocMouseDown);
      document.removeEventListener('mouseup', onDocMouseUp);
    };
  }, [handleGutterClick, onAddNote]);

  const syncVisibleRange = useCallback(() => {
    const handle = vlistRef.current;
    if (!handle || totalLines === 0) return;
    setSelectionPop(null); setRemember(null);
    const offset = handle.scrollOffset;
    const viewport = handle.viewportSize || DEFAULT_VIEWPORT_FALLBACK_PX;
    const start = Math.max(0, handle.findItemIndex(offset));
    const end = Math.min(totalLines - 1, Math.max(start, handle.findItemIndex(offset + viewport)));
    setRangeState((prev) => {
      const nextTotal =
        actualTotalChunks > 0
          ? actualTotalChunks
          : prev.scope === scopeKey
            ? prev.totalChunks
            : 1;
      if (
        prev.scope === scopeKey &&
        prev.start === start &&
        prev.end === end &&
        prev.totalChunks === nextTotal
      ) {
        return prev;
      }
      return { scope: scopeKey, start, end, totalChunks: nextTotal };
    });
  }, [totalLines, scopeKey, actualTotalChunks]);

  const indexData = useMemo<ArrayLike<undefined>>(() => ({ length: totalLines }), [totalLines]);

  const speakerLabel = (rawSpeaker: string): string => {
    if (!rawSpeaker) return '';
    return speakers[rawSpeaker] || t('speaker', rawSpeaker);
  };

  const commitLineEdit = () => {
    if (!editingLine) return;
    const trimmed = editingLine.draft.trim();
    if (trimmed && trimmed !== editingLine.original) {
      onEditLine?.(editingLine.lineKey, editingLine.language, trimmed);
    }
    setEditingLine(null);
  };

  const commitSpeakerEdit = () => {
    if (!editingSpeaker) return;
    const trimmed = editingSpeaker.draft.trim();
    if (trimmed !== editingSpeaker.original) {
      onEditSpeaker?.(editingSpeaker.label, trimmed);
    }
    setEditingSpeaker(null);
  };

  const handleSelectionHighlight = () => {
    if (!selectionPop || !onAddNote) return;
    const firstKey = selectionPop.rowKeys[0];
    const firstLine = lineByKey.get(firstKey);
    const anchors = selectionPop.rowKeys.length > 1 ? selectionPop.rowKeys : undefined;
    onAddNote(firstLine?.t0 ?? 0, '', firstKey, selectionPop.text, anchors);
    globalThis.window?.getSelection?.()?.removeAllRanges();
    setSelectionPop(null);
  };

  const handleSelectionNote = () => {
    if (!selectionPop || !onAddNote) return;
    const firstKey = selectionPop.rowKeys[0];
    const lastKey = selectionPop.rowKeys[selectionPop.rowKeys.length - 1];
    const firstLine = lineByKey.get(firstKey);
    const anchors = selectionPop.rowKeys.length > 1 ? selectionPop.rowKeys : undefined;
    setComposer({
      renderUnderKey: lastKey,
      atMs: firstLine?.t0 ?? 0,
      anchor: firstKey,
      quote: selectionPop.text,
      anchors,
    });
    setNoteDraft('');
    globalThis.window?.getSelection?.()?.removeAllRanges();
    setSelectionPop(null);
  };

  const handleSelectionRemember = () => {
    if (!selectionPop || !onRememberTerm) return;
    const rect = wrapRef.current?.getBoundingClientRect(), vw = globalThis.window?.innerWidth ?? 800;
    const half = Math.min(265, Math.max(120, Math.floor(vw / 2) - 12));
    const minX = rect ? Math.max(half + 12, rect.left + half) : half + 12;
    const maxX = rect ? Math.min(vw - half - 12, rect.right - half) : vw - half - 12;
    const x = maxX >= minX ? Math.min(Math.max(selectionPop.x, minX), maxX) : Math.floor(vw / 2);
    setRemember({ said: termFromSelection(selectionPop.text), topicId: defaultRememberTopic(recordingTopics, topicOptions.map((o) => o.id)), x, y: Math.max(80, selectionPop.y), saving: false });
    globalThis.window?.getSelection?.()?.removeAllRanges(); setSelectionPop(null);
  };

  const submitRemember = () => {
    if (!remember || remember.saving || !onRememberTerm) return;
    const said = remember.said.trim();
    if (!said) return;
    setRemember({ ...remember, saving: true });
    void onRememberTerm(remember.topicId, said).then((saved) => {
      setRemember((prev) => (prev === null ? null : saved ? null : { ...prev, saving: false }));
    });
  };

  const collectMultiRangePayload = (): {
    atMs: number;
    firstKey: string;
    lastKey: string;
    anchors: string[];
    quote: string;
  } | null => {
    if (!multiRange) return null;
    const picked: [string, Said][] = [];
    for (let i = multiRange.start; i <= multiRange.end; i++) {
      const entry = lineEntryAt(i);
      if (entry) picked.push(entry);
    }
    if (picked.length === 0) return null;
    const anchors = picked.map(([k]) => k);
    const quote = picked.map(([, s]) => s.text).join('\n');
    return {
      atMs: picked[0][1].t0,
      firstKey: anchors[0],
      lastKey: anchors[anchors.length - 1],
      anchors,
      quote,
    };
  };

  const handleMultiAction = (mode: 'highlight' | 'note') => {
    const payload = collectMultiRangePayload();
    setMultiRange(null);
    if (!payload || !onAddNote) return;
    if (mode === 'highlight') {
      onAddNote(payload.atMs, '', payload.firstKey, payload.quote, payload.anchors);
      return;
    }
    setComposer({
      renderUnderKey: payload.lastKey,
      atMs: payload.atMs,
      anchor: payload.firstKey,
      quote: payload.quote,
      anchors: payload.anchors,
    });
    setNoteDraft('');
  };

  const renderSegments = (
    text: string,
    spans: readonly HighlightSpan[],
    lineKey: string,
    foundNow = false,
  ): ReactNode => {
    const segments = splitHighlightedText(text, spans);
    if (segments.length === 1 && segments[0].noteKey === null) return markFound(text, findText, foundNow);
    return segments.map((seg, idx) => {
      if (!seg.noteKey) return <span key={idx}>{markFound(seg.text, findText, foundNow)}</span>;
      const targetKey = seg.noteKey;
      return (
        <mark
          key={`${targetKey}-${idx}`}
          className={seg.noted ? 'hl-noted' : 'hl-mark'}
          onClick={(e) => {
            if (hasActiveTextSelection()) return;
            e.stopPropagation();
            const target = noteByKey.get(targetKey);
            if (target && onEditNote) openNoteEdit(target, lineKey);
          }}
        >
          {markFound(seg.text, findText, foundNow)}
        </mark>
      );
    });
  };

  const initialState = transcriptStates[0];
  const hasChunk0 = chunk0Transcript !== null;

  if (!hasChunk0) {
    if (initialState?.status === 'error') {
      return (
        <p className="k" role="status">
          {word('code', initialState.error ?? 'busy')}
        </p>
      );
    }
    if (!initialState || initialState.status === 'idle' || initialState.status === 'loading') {
      return <p className="k">{t('reader.loading')}</p>;
    }
  }

  if (totalLines === 0) {
    return <p className="k">{t('notranscript')}</p>;
  }

  const multiCount = multiRange ? multiRange.end - multiRange.start + 1 : 0;

  return (
    <div ref={wrapRef} className="tl-wrap" onWheel={holdFollow} onTouchMove={holdFollow}
      onKeyDown={(e) => {
        if (USER_SCROLL_KEYS.has(e.key)) holdFollow();
      }}>
      {multiRange && multiCount > 1 && onAddNote && (
        <div className="multi-bar" role="region" aria-label={t('reader.selected_lines', multiCount)}>
          <span>{t('reader.selected_lines', multiCount)}</span>
          <div className="multi-bar-acts">
            <button type="button" className="multi-bar-btn" onClick={() => handleMultiAction('highlight')}>
              <span className="sel-pop-dot" aria-hidden="true" />
              {t('reader.highlight')}
            </button>
            <button type="button" className="multi-bar-btn" onClick={() => handleMultiAction('note')}>
              <Icon name="notes" size="s" />
              {t('reader.add_note')}
            </button>
            <button type="button" className="multi-bar-btn ghost" onClick={() => setMultiRange(null)}>
              {t('reader.cancel')}
            </button>
          </div>
        </div>
      )}

      {selectionPop && onAddNote && (
        <div
          ref={popoverRef}
          className="sel-pop"
          role="toolbar"
          aria-label={t('notes')}
          style={{ left: selectionPop.x, top: selectionPop.y }}
        >
          <button
            type="button"
            className="sel-pop-btn"
            onMouseDown={(e) => e.preventDefault()}
            onClick={handleSelectionHighlight}
          >
            <span className="sel-pop-dot" aria-hidden="true" />
            {t('reader.highlight')}
          </button>
          <span className="sel-pop-sep" aria-hidden="true" />
          <button
            type="button"
            className="sel-pop-btn note-btn"
            onMouseDown={(e) => e.preventDefault()}
            onClick={handleSelectionNote}
          >
            <Icon name="notes" size="s" />
            {t('reader.add_note')}
          </button>
          {onRememberTerm && (
            <>
              <span className="sel-pop-sep" aria-hidden="true" />
              <button
                type="button"
                className="sel-pop-btn"
                onMouseDown={(e) => e.preventDefault()}
                onClick={handleSelectionRemember}
              >
                <Icon name="book" size="s" />
                {t('reader.remember_term')}
              </button>
            </>
          )}
        </div>
      )}

      {remember && onRememberTerm && (
        <form
          ref={rememberRef}
          className="sel-pop remember-form remember-pop"
          aria-label={t('reader.remember_term')}
          style={{ left: remember.x, top: remember.y }}
          onSubmit={(e) => {
            e.preventDefault();
            submitRemember();
          }}
          onKeyDown={(e) => {
            if (isImeComposing(e)) return;
            if (e.key === 'Escape') {
              e.preventDefault();
              e.stopPropagation();
              setRemember(null);
            }
          }}
        >
          <input
            className="field"
            type="text"
            aria-label={t('term')}
            placeholder={t('knowledge.term_said_placeholder')}
            value={remember.said}
            maxLength={REMEMBER_TERM_MAX_CHARS}
            autoFocus
            onChange={(e) => setRemember((prev) => (prev ? { ...prev, said: e.target.value } : null))}
          />
          <select
            className="field"
            aria-label={t('reader.remember_target')}
            value={remember.topicId}
            onChange={(e) => setRemember((prev) => (prev ? { ...prev, topicId: e.target.value } : null))}
          >
            {topicOptions.map((option) => (
              <option key={option.id} value={option.id}>
                {option.label}
              </option>
            ))}
          </select>
          <Pill type="submit" active disabled={!remember.said.trim() || remember.saving} aria-busy={remember.saving}>
            {t('reader.remember_submit')}
          </Pill>
          <Pill quiet onClick={() => setRemember(null)}>
            {t('reader.cancel')}
          </Pill>
        </form>
      )}

      <VList
        key={scopeKey}
        ref={vlistRef}
        className="tl-vlist"
        style={{ height: undefined }}
        data={indexData}
        itemSize={TRANSCRIPT_ROW_ESTIMATE_PX}
        onScroll={syncVisibleRange}
        onResize={syncVisibleRange}
      >
        {(_, index) => {
          const chunkIdx = Math.floor(index / TRANSCRIPT_CHUNK_LINES);
          const offset = index % TRANSCRIPT_CHUNK_LINES;

          const entry = transcriptMap.get(chunkIdx)?.lines[offset];
          if (!entry) {
            const errCode = chunkErrorMap.get(chunkIdx);
            return (
              <li key={index} data-row-index={index} className="tl-row">
                <div className="who">
                  <div className="who-meta">
                    <span className="num">…</span>
                  </div>
                </div>
                <div>
                  <p className="k" role={errCode ? 'status' : undefined}>
                    {errCode ? word('code', errCode) : t('reader.loading')}
                  </p>
                </div>
              </li>
            );
          }

          const [lineKey, said] = entry;
          const isHit = highlightLineKey !== null && highlightLineKey === lineKey;
          const rowNotes = notesByLine.get(lineKey) ?? [];
          const hasNote = rowNotes.some((n) => Boolean(n.text));
          const hasHighlight = rowNotes.length > 0;
          const isWholeHighlight = rowNotes.some((n) => !n.quote);
          const isDragPicked =
            multiRange !== null && index >= multiRange.start && index <= multiRange.end;
          const isEditingOriginal =
            editingLine?.lineKey === lineKey && editingLine.language === said.language;
          const isEditingThisSpeaker =
            editingSpeaker !== null &&
            editingSpeaker.lineKey === lineKey &&
            editingSpeaker.label === said.speaker &&
            editingSpeaker.label !== '';
          const visibleTranslations = activeLangs.filter(
            (lang) => lang !== said.language && Boolean(said.translations[lang]),
          );
          const showOriginal =
            activeLangs.includes(said.language) || visibleTranslations.length === 0;
          const rowSpans: HighlightSpan[] = rowNotes
            .filter((n): n is Note & { quote: string } => Boolean(n.quote))
            .map((n) => ({ noteKey: n.key, quote: n.quote, noted: Boolean(n.text) }));
          const writtenRowNotes = rowNotes.filter(
            (n) => Boolean(n.text) && (n.anchor === lineKey || !n.anchor),
          );

          const foundHere = findHit !== null && findHit.key === lineKey ? findHit : null;
          const rowClasses = [
            'tl-row',
            isHit ? 'hit' : '',
            foundHere ? 'find-now' : '',
            heardLineKey !== null && heardLineKey === lineKey ? 'heard' : '',
            hasNote ? 'is-noted' : hasHighlight ? 'is-hl' : '',
            isWholeHighlight ? 'is-whole-hl' : '',
            isDragPicked ? 'drag-picked' : '',
          ]
            .filter(Boolean)
            .join(' ');

          return (
            <li
              key={index}
              data-row-index={index}
              data-line-key={lineKey}
              className={rowClasses}
              onMouseEnter={() => {
                const drag = draggingRef.current;
                if (!drag) return;
                if (index !== drag.start) drag.moved = true;
                drag.current = index;
                if (drag.moved) {
                  setMultiRange({ start: Math.min(drag.start, index), end: Math.max(drag.start, index) });
                }
              }}
            >
              <div className="who">
                <div className="who-meta">
                  {said.speaker &&
                    (isEditingThisSpeaker ? (
                      <input
                        className="field"
                        type="text"
                        aria-label={t('reader.edit_speaker')}
                        value={editingSpeaker.draft}
                        autoFocus
                        onChange={(e) =>
                          setEditingSpeaker((prev) => (prev ? { ...prev, draft: e.target.value } : null))
                        }
                        onKeyDown={(e) => {
                          if (isImeComposing(e)) return;
                          if (e.key === 'Enter') {
                            e.preventDefault();
                            skipSpeakerBlurRef.current = true;
                            commitSpeakerEdit();
                          } else if (e.key === 'Escape') {
                            e.preventDefault();
                            skipSpeakerBlurRef.current = true;
                            setEditingSpeaker(null);
                          }
                        }}
                        onBlur={() => {
                          if (skipSpeakerBlurRef.current) {
                            skipSpeakerBlurRef.current = false;
                            return;
                          }
                          commitSpeakerEdit();
                        }}
                      />
                    ) : (
                      <button
                        type="button"
                        className="who-btn"
                        title={t('reader.edit_speaker')}
                        onClick={() => {
                          if (!onEditSpeaker) return;
                          const current = speakers[said.speaker] ?? '';
                          setEditingSpeaker({ lineKey, label: said.speaker, original: current, draft: current });
                        }}
                      >
                        {speakerLabel(said.speaker)}
                      </button>
                    ))}
                  {onLocate ? (
                    <button type="button" className="num line-time" title={locateTitle ?? t('overview.locate')}
                      onClick={() => onLocate(said.t0, lineKey)}>{clock(said.t0)}</button>
                  ) : <span className="num">{clock(said.t0)}</span>}
                </div>

                {onAddNote && (
                  <button
                    type="button"
                    className="tl-gutter"
                    aria-label={t('reader.highlight')}
                    title={t('reader.gutter_tip')}
                    onMouseDown={(e) => {
                      e.preventDefault();
                      setSelectionPop(null);
                      draggingRef.current = { start: index, current: index, moved: false };
                    }}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        handleGutterClick(index);
                      }
                    }}
                  >
                    <span className="gutter-rail" aria-hidden="true" />
                  </button>
                )}
              </div>

              <div>
                {showOriginal &&
                  (isEditingOriginal ? (
                    <textarea
                      className="editing"
                      aria-label={t('correct')}
                      rows={2}
                      value={editingLine.draft}
                      autoFocus
                      onChange={(e) =>
                        setEditingLine((prev) => (prev ? { ...prev, draft: e.target.value } : null))
                      }
                      onKeyDown={(e) => {
                        if (isImeComposing(e)) return;
                        if (e.key === 'Enter' && !e.shiftKey) {
                          e.preventDefault();
                          skipLineBlurRef.current = true;
                          commitLineEdit();
                        } else if (e.key === 'Escape') {
                          e.preventDefault();
                          skipLineBlurRef.current = true;
                          setEditingLine(null);
                        }
                      }}
                      onBlur={() => {
                        if (skipLineBlurRef.current) {
                          skipLineBlurRef.current = false;
                          return;
                        }
                        commitLineEdit();
                      }}
                    />
                  ) : (
                    <p
                      className="said"
                      lang={said.language}
                      dir="auto"
                      tabIndex={onEditLine ? 0 : undefined}
                      title={onEditLine ? t('correct') : undefined}
                      onClick={() => {
                        if (!onEditLine || hasActiveTextSelection()) return;
                        setEditingLine({
                          lineKey,
                          language: said.language,
                          original: said.text,
                          draft: said.text,
                        });
                      }}
                      onKeyDown={(e) => {
                        if (!onEditLine || isImeComposing(e)) return;
                        if (e.key === 'Enter') {
                          if (hasActiveTextSelection()) return;
                          e.preventDefault();
                          setEditingLine({
                            lineKey,
                            language: said.language,
                            original: said.text,
                            draft: said.text,
                          });
                        }
                      }}
                    >
                      <span className={said.via.text === 'unclear' ? 'unclear' : undefined}>
                        {renderSegments(said.text, rowSpans, lineKey, foundHere?.kind === 'Line')}
                      </span>
                      {said.via.text === 'hand' && <Tag className="tag-inline">{t('via.hand')}</Tag>}
                      {said.via.text === 'unclear' && (
                        <Tag tone="warn" className="tag-inline">
                          {t('via.unclear')}
                        </Tag>
                      )}
                      {said.incomplete && (
                        <Tag tone="warn" className="tag-inline">
                          {t('via.incomplete')}
                        </Tag>
                      )}
                    </p>
                  ))}

                {visibleTranslations.map((trLang, trIdx) => {
                  const trText = said.translations[trLang] ?? '';
                  const trVia = said.via[trLang];
                  const isEditingTr =
                    editingLine?.lineKey === lineKey && editingLine.language === trLang;

                  if (isEditingTr) {
                    return (
                      <textarea
                        key={trLang}
                        className="editing"
                        aria-label={t('correct')}
                        rows={2}
                        value={editingLine.draft}
                        autoFocus
                        onChange={(e) =>
                          setEditingLine((prev) => (prev ? { ...prev, draft: e.target.value } : null))
                        }
                        onKeyDown={(e) => {
                          if (isImeComposing(e)) return;
                          if (e.key === 'Enter' && !e.shiftKey) {
                            e.preventDefault();
                            skipLineBlurRef.current = true;
                            commitLineEdit();
                          } else if (e.key === 'Escape') {
                            e.preventDefault();
                            skipLineBlurRef.current = true;
                            setEditingLine(null);
                          }
                        }}
                        onBlur={() => {
                          if (skipLineBlurRef.current) {
                            skipLineBlurRef.current = false;
                            return;
                          }
                          commitLineEdit();
                        }}
                      />
                    );
                  }

                  return (
                    <p
                      key={trLang}
                      className="tr"
                      lang={trLang}
                      dir="auto"
                      tabIndex={onEditLine ? 0 : undefined}
                      title={onEditLine ? t('correct') : undefined}
                      onClick={() => {
                        if (!onEditLine || hasActiveTextSelection()) return;
                        setEditingLine({
                          lineKey,
                          language: trLang,
                          original: trText,
                          draft: trText,
                        });
                      }}
                      onKeyDown={(e) => {
                        if (!onEditLine || isImeComposing(e)) return;
                        if (e.key === 'Enter') {
                          if (hasActiveTextSelection()) return;
                          e.preventDefault();
                          setEditingLine({
                            lineKey,
                            language: trLang,
                            original: trText,
                            draft: trText,
                          });
                        }
                      }}
                    >
                      <span className={trVia === 'unclear' ? 'unclear' : undefined}>
                        {renderSegments(
                          trText,
                          rowSpans,
                          lineKey,
                          foundHere?.kind === 'Translation' && foundHere.lang === trLang,
                        )}
                      </span>
                      {trVia === 'hand' && <Tag className="tag-inline">{t('via.hand')}</Tag>}
                      {trVia === 'unclear' && <Tag tone="warn">{t('via.unclear')}</Tag>}
                      {!showOriginal && trIdx === 0 && said.incomplete && (
                        <Tag tone="warn" className="tag-inline">
                          {t('via.incomplete')}
                        </Tag>
                      )}
                    </p>
                  );
                })}

                {writtenRowNotes.map((note) => (
                  <p key={note.key} className="note">
                    <Icon name="notes" size="s" />
                    {onEditNote ? (
                      <button
                        type="button"
                        className="note-inline-btn"
                        onClick={() => openNoteEdit(note, lineKey)}
                      >
                        {note.text}
                      </button>
                    ) : (
                      <span>{note.text}</span>
                    )}
                  </p>
                ))}

                {composer && composer.renderUnderKey === lineKey && (
                  <div className="composer-wrap">
                    {composer.quote && <blockquote className="composer-quote">{composer.quote}</blockquote>}
                    <form
                      className="composer"
                      onSubmit={(e) => {
                        e.preventDefault();
                        const trimmed = noteDraft.trim();
                        if (composer.existingKey) {
                          onEditNote?.(composer.existingKey, trimmed);
                        } else {
                          onAddNote?.(
                            composer.atMs,
                            trimmed,
                            composer.anchor,
                            composer.quote,
                            composer.anchors,
                          );
                        }
                        setNoteDraft('');
                        setComposer(null);
                      }}
                    >
                      <input
                        type="text"
                        aria-label={t('notes.placeholder')}
                        placeholder={t('notes.placeholder')}
                        value={noteDraft}
                        autoFocus
                        onChange={(e) => setNoteDraft(e.target.value)}
                        onKeyDown={(e) => {
                          if (isImeComposing(e)) return;
                          if (e.key === 'Escape') {
                            setComposer(null);
                            setNoteDraft('');
                          }
                        }}
                      />
                      <Pill type="submit">{t('notes.submit')}</Pill>
                      <Pill
                        quiet
                        onClick={() => {
                          setComposer(null);
                          setNoteDraft('');
                        }}
                      >
                        {t('reader.cancel')}
                      </Pill>
                    </form>
                  </div>
                )}
              </div>
            </li>
          );
        }}
      </VList>
    </div>
  );
}
