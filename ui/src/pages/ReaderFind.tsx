import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode, type RefObject } from 'react';
import type { FindHit } from '$proto/FindHit';
import type { Note } from '$proto/Note';
import { t, useQuery } from '../bus';
import { Icon } from '../ds/icons';

const FIND_DEBOUNCE_MS = 150;

/** Hits held at once: one range of the recording's hits, however many there are in all. */
export const FIND_PAGE_HITS = 100;

type FoundSegment = { text: string; found: boolean };

/**
 * Splits `text` at every occurrence of `needle`, letter case apart. Done only for rows on
 * screen: which lines match at all is the core's answer, this marks where inside them.
 */
export function splitFound(text: string, needle: string): FoundSegment[] {
  const want = needle.trim().toLowerCase();
  const hay = text.toLowerCase();
  if (!want || !text || hay.length !== text.length) return [{ text, found: false }];
  const out: FoundSegment[] = [];
  let pos = 0;
  for (let at = hay.indexOf(want); at !== -1; at = hay.indexOf(want, pos)) {
    if (at > pos) out.push({ text: text.slice(pos, at), found: false });
    pos = at + want.length;
    out.push({ text: text.slice(at, pos), found: true });
  }
  if (out.length === 0) return [{ text, found: false }];
  if (pos < text.length) out.push({ text: text.slice(pos), found: false });
  return out;
}

/** `text` with every occurrence of `needle` marked; `now` marks them as the current hit. */
export function markFound(text: string, needle: string | null, now: boolean): ReactNode {
  if (!needle) return text;
  const parts = splitFound(text, needle);
  if (parts.length === 1 && !parts[0].found) return text;
  return parts.map((part, index) =>
    part.found ? (
      <mark key={index} className={now ? 'find-mark now' : 'find-mark'}>
        {part.text}
      </mark>
    ) : (
      <span key={index}>{part.text}</span>
    ),
  );
}

/** The text a note card shows that a find can match: what was written and what was quoted. */
export function noteFound(note: Note, needle: string): boolean {
  const want = needle.trim().toLowerCase();
  if (!want) return false;
  return note.text.toLowerCase().includes(want) || (note.quote ?? '').toLowerCase().includes(want);
}

type ReaderFind = {
  open: boolean;
  text: string;
  needle: string | null;
  total: number | null;
  at: number;
  pending: boolean;
  hit: FindHit | null;
  noteKey: string | null;
  inputRef: RefObject<HTMLInputElement | null>;
  show: () => void;
  close: () => void;
  type: (text: string) => void;
  step: (by: number) => void;
};

/**
 * Find within one recording. The transcript is asked of the core one range of hits at a time,
 * so a hit in a line never loaded is found and only the range around the current hit is held;
 * notes are already whole in the recording view and are matched here.
 */
export function useReaderFind(
  id: string,
  take: number,
  part: 'transcript' | 'notes',
  notes: readonly Note[],
): ReaderFind {
  const [open, setOpen] = useState(false);
  const [text, setText] = useState('');
  const [asked, setAsked] = useState('');
  const [at, setAt] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    const trimmed = text.trim();
    if (!open || !trimmed) {
      setAsked('');
      setAt(0);
      return;
    }
    const timer = setTimeout(() => {
      setAsked(trimmed);
      setAt(0);
    }, FIND_DEBOUNCE_MS);
    return () => clearTimeout(timer);
  }, [open, text]);

  useEffect(() => setAt(0), [part, id, take]);

  const offset = Math.floor(at / FIND_PAGE_HITS) * FIND_PAGE_HITS;
  const page = useQuery(
    asked && part === 'transcript'
      ? { view: 'Find', id, take, query: asked, limit: FIND_PAGE_HITS, offset }
      : null,
  );
  const known = useRef<{ asked: string; total: number } | null>(null);
  if (page.data) known.current = { asked, total: page.data.total };

  const noteKeys = useMemo(
    () => (asked && part === 'notes' ? notes.filter((note) => noteFound(note, asked)).map((note) => note.key) : []),
    [asked, part, notes],
  );

  const typing = open && text.trim() !== asked;
  let total: number | null = null;
  if (asked && !typing) {
    if (part === 'notes') total = noteKeys.length;
    else if (page.data) total = page.data.total;
    else if (page.status === 'error') total = 0;
    else if (known.current?.asked === asked) total = known.current.total;
  }

  useEffect(() => {
    if (total !== null && total > 0 && at >= total) setAt(total - 1);
  }, [total, at]);

  const hit =
    asked && !typing && part === 'transcript' && page.data?.offset === offset
      ? (page.data.hits[at - offset] ?? null)
      : null;
  const noteKey = asked && !typing && part === 'notes' ? (noteKeys[at] ?? null) : null;

  const show = useCallback(() => {
    setOpen(true);
    const input = inputRef.current;
    if (input) {
      input.focus();
      input.select();
    }
  }, []);

  const close = useCallback(() => {
    setOpen(false);
    setText('');
    setAsked('');
    setAt(0);
  }, []);

  const step = useCallback(
    (by: number) => {
      if (total === null || total <= 0) return;
      setAt((prev) => (((prev + by) % total) + total) % total);
    },
    [total],
  );

  return {
    open,
    text,
    needle: open && asked && !typing ? asked : null,
    total,
    at,
    pending: open && text.trim().length > 0 && total === null,
    hit,
    noteKey,
    inputRef,
    show,
    close,
    type: setText,
    step,
  };
}

/** The find bar: type to look, Enter and Shift+Enter or the arrows to move, Escape to leave. */
export function FindBar({ find, onClose }: { find: ReaderFind; onClose: () => void }) {
  const { inputRef } = find;
  useEffect(() => {
    const input = inputRef.current;
    if (!input) return;
    input.focus();
    input.select();
  }, [inputRef]);

  const count =
    find.total === null
      ? find.pending
        ? t('reader.loading')
        : ''
      : find.total === 0
        ? t('find.none')
        : t('find.count', find.at + 1, find.total);
  const still = find.total === null || find.total === 0;

  return (
    <div
      className="find-bar"
      role="search"
      aria-label={t('find.open')}
      onKeyDown={(e) => {
        if (e.nativeEvent.isComposing || e.keyCode === 229) return;
        if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          onClose();
        }
      }}
    >
      <Icon name="search" size="s" />
      <input
        ref={inputRef}
        type="search"
        aria-label={t('find.open')}
        placeholder={t('find.placeholder')}
        value={find.text}
        onChange={(e) => find.type(e.target.value)}
        onKeyDown={(e) => {
          if (e.nativeEvent.isComposing || e.keyCode === 229) return;
          if (e.key === 'Enter') {
            e.preventDefault();
            find.step(e.shiftKey ? -1 : 1);
          }
        }}
      />
      <span className="find-count num" role="status" aria-live="polite">
        {count}
      </span>
      <button
        type="button"
        className="icon-btn find-prev"
        aria-label={t('find.prev')}
        title={t('find.prev')}
        disabled={still}
        onClick={() => find.step(-1)}
      >
        <Icon name="chevron-down" size="s" />
      </button>
      <button
        type="button"
        className="icon-btn"
        aria-label={t('find.next')}
        title={t('find.next')}
        disabled={still}
        onClick={() => find.step(1)}
      >
        <Icon name="chevron-down" size="s" />
      </button>
      <button
        type="button"
        className="icon-btn"
        aria-label={t('find.close')}
        title={t('find.close')}
        onClick={onClose}
      >
        <Icon name="x" size="s" />
      </button>
    </div>
  );
}
