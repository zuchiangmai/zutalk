import type { FindHit } from '$proto/FindHit';
import type { FindPage } from '$proto/FindPage';
import type { LibraryRow } from '$proto/LibraryRow';
import type { LibrarySort } from '$proto/LibrarySort';
import type { Said } from '$proto/Said';

const FIND_PAGE_DEFAULT_HITS = 100;
const FIND_PAGE_MAX_HITS = 200;

function fold(text: string): string {
  return text.normalize('NFKC').toLowerCase();
}

/** The mock's answer to `Query::Find`: the whole text as one phrase, in transcript order, by range. */
export function mockFind(
  lines: readonly [string, Said][],
  text: string,
  limit: number,
  offset: number,
): FindPage {
  const want = fold(text.trim());
  if (!want) return { total: 0, offset: 0, hits: [] };
  const found: FindHit[] = [];
  lines.forEach(([key, said], seq) => {
    if (fold(said.text).includes(want)) found.push({ seq, kind: 'Line', key, lang: said.language });
    for (const lang of Object.keys(said.translations).sort()) {
      if (fold(said.translations[lang] ?? '').includes(want)) {
        found.push({ seq, kind: 'Translation', key, lang });
      }
    }
  });
  const cap = limit === 0 ? FIND_PAGE_DEFAULT_HITS : Math.min(limit, FIND_PAGE_MAX_HITS);
  return { total: found.length, offset, hits: found.slice(offset, offset + cap) };
}

const ORDERS: Readonly<Record<LibrarySort, (a: LibraryRow, b: LibraryRow) => number>> = {
  Newest: (a, b) => b.started - a.started,
  Oldest: (a, b) => a.started - b.started,
  Longest: (a, b) => b.length_ms - a.length_ms || b.started - a.started,
  Title: (a, b) =>
    Number(a.title === '') - Number(b.title === '') ||
    a.title.toLowerCase().localeCompare(b.title.toLowerCase(), 'en') ||
    b.started - a.started,
};

/** The mock's library order for a sort, matching core's: equal rows fall back to their id. */
export function mockLibraryOrder(sort: LibrarySort | undefined): (a: LibraryRow, b: LibraryRow) => number {
  const order = ORDERS[sort ?? 'Newest'];
  return (a, b) => order(a, b) || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
}
