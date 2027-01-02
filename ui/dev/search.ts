import type { SearchHit } from '$proto/SearchHit';
import type { SearchHitKind } from '$proto/SearchHitKind';
import type { SearchResult } from '$proto/SearchResult';

/** One searchable text of a mock recording, in the order core indexes them. */
export type MockSearchDoc = { kind: SearchHitKind; key: string; lang: string; text: string };

/** What the mock search reads of one recording. */
export type MockSearchRecording = {
  id: string;
  title: string;
  started: number;
  docs: readonly MockSearchDoc[];
};

type DateAsk = { year: number | null; month: number | null; day: number | null };
type Field = { value: number; digits: number; mark: string };

const SEARCH_MAX_PARTS = 8;
const YEAR_DIGITS = 4;
const FIELD_MAX_DIGITS = 2;
const DATE_MAX_FIELDS = 3;
const LEAP_YEAR = 2024;
const MS_PER_MIN = 60_000;

const MARKS: Readonly<Record<string, string>> = {
  年: 'year',
  년: 'year',
  月: 'month',
  월: 'month',
  日: 'day',
  号: 'day',
  號: 'day',
  일: 'day',
  '-': '-',
  '/': '/',
  '.': '.',
};

function fold(text: string): string {
  return text.normalize('NFKC').toLowerCase();
}

function fields(term: string): Field[] | null {
  const out: Field[] = [];
  let value = 0;
  let digits = 0;
  for (const c of term) {
    if (c >= '0' && c <= '9') {
      if (digits === YEAR_DIGITS) return null;
      value = value * 10 + Number(c);
      digits += 1;
      continue;
    }
    const mark = MARKS[c];
    if (!mark || digits === 0 || out.length === DATE_MAX_FIELDS) return null;
    out.push({ value, digits, mark });
    value = 0;
    digits = 0;
  }
  if (digits > 0) {
    if (out.length === DATE_MAX_FIELDS) return null;
    out.push({ value, digits, mark: '' });
  }
  return out;
}

function daysInMonth(year: number, month: number): number {
  return new Date(Date.UTC(year, month, 0)).getUTCDate();
}

function parseDate(term: string): DateAsk | null {
  const parts = fields(term);
  if (!parts) return null;
  const isYear = (f: Field) => f.digits === YEAR_DIGITS && f.value > 0;
  const isShort = (f: Field) => f.digits <= FIELD_MAX_DIGITS;
  const isPunct = (mark: string) => mark === '-' || mark === '/' || mark === '.';
  let ask: DateAsk | null = null;
  if (parts.length === 1) {
    const [a] = parts;
    if (isYear(a) && (a.mark === '' || a.mark === 'year')) {
      ask = { year: a.value, month: null, day: null };
    } else if (isShort(a) && a.mark === 'month') {
      ask = { year: null, month: a.value, day: null };
    }
  } else if (parts.length === 2) {
    const [a, b] = parts;
    if (
      isYear(a) &&
      isShort(b) &&
      ((a.mark === 'year' && (b.mark === 'month' || b.mark === '')) || (isPunct(a.mark) && b.mark === ''))
    ) {
      ask = { year: a.value, month: b.value, day: null };
    } else if (
      isShort(a) &&
      isShort(b) &&
      ((a.mark === 'month' && (b.mark === 'day' || b.mark === '')) ||
        ((a.mark === '-' || a.mark === '/') && b.mark === ''))
    ) {
      ask = { year: null, month: a.value, day: b.value };
    }
  } else if (parts.length === 3) {
    const [a, b, c] = parts;
    if (
      isYear(a) &&
      isShort(b) &&
      isShort(c) &&
      ((a.mark === 'year' && b.mark === 'month' && (c.mark === 'day' || c.mark === '')) ||
        (isPunct(a.mark) && b.mark === a.mark && c.mark === ''))
    ) {
      ask = { year: a.value, month: b.value, day: c.value };
    }
  }
  if (!ask) return null;
  if (ask.month !== null && (ask.month < 1 || ask.month > 12)) return null;
  if (ask.day !== null && ask.month !== null) {
    if (ask.day < 1 || ask.day > daysInMonth(ask.year ?? LEAP_YEAR, ask.month)) return null;
  }
  return ask;
}

function startedWithin(started: number, ask: DateAsk, tzOffsetMin: number): boolean {
  const local = new Date(started + tzOffsetMin * MS_PER_MIN);
  return (
    (ask.year === null || local.getUTCFullYear() === ask.year) &&
    (ask.month === null || local.getUTCMonth() + 1 === ask.month) &&
    (ask.day === null || local.getUTCDate() === ask.day)
  );
}

/**
 * The search core runs (`core/src/view/index.rs::query_search`), over mock recordings: terms are
 * split at white space, a recording must answer every term by text or by the local date it
 * started, each text that answers any term is a hit, and a recording found by its date is a
 * Title hit. Newest recording first.
 */
export function mockSearch(
  recordings: readonly MockSearchRecording[],
  query: string,
  limit: number,
  tzOffsetMin: number,
): SearchResult {
  const terms = fold(query)
    .split(/\s+/)
    .filter(Boolean)
    .slice(0, SEARCH_MAX_PARTS)
    .map((text) => ({ text, date: parseDate(text) }));
  const hits: SearchHit[] = [];
  if (terms.length > 0) {
    const newestFirst = [...recordings].sort((a, b) => b.started - a.started);
    for (const rec of newestFirst) {
      const folded = rec.docs.map((doc) => fold(doc.text));
      const dated = terms.map((term) => term.date !== null && startedWithin(rec.started, term.date, tzOffsetMin));
      const answersAll = terms.every(
        (term, n) => dated[n] || folded.some((text) => text.includes(term.text)),
      );
      if (!answersAll) continue;
      const own: SearchHit[] = [];
      rec.docs.forEach((doc, n) => {
        if (doc.text.trim() && terms.some((term) => folded[n].includes(term.text))) {
          own.push({
            recording_id: rec.id,
            kind: doc.kind,
            key: doc.key,
            lang: doc.lang,
            snippet: doc.text,
            title: rec.title,
            started: rec.started,
          });
        }
      });
      if (dated.some(Boolean) && !own.some((hit) => hit.kind === 'Title')) {
        own.unshift({
          recording_id: rec.id,
          kind: 'Title',
          key: rec.id,
          lang: '',
          snippet: rec.title,
          title: rec.title,
          started: rec.started,
        });
      }
      hits.push(...own);
    }
  }
  const cap = Math.max(0, limit);
  return { hits: hits.slice(0, cap), truncated: hits.length > cap };
}
