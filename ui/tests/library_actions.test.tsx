/** @vitest-environment jsdom */
export const LIBRARY_ACTIONS_SUITE = true;

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Command } from '$proto/Command';
import type { LibraryFilter } from '$proto/LibraryFilter';
import type { LibraryRow } from '$proto/LibraryRow';
import type { LibrarySort } from '$proto/LibrarySort';
import type { Query } from '$proto/Query';
import type { QueryReply } from '$proto/QueryReply';
import type { RecordingView } from '$proto/RecordingView';
import { mockLibraryOrder } from '../dev/find';
import { EMPTY } from '../dev/mock';
import { type Bus, noticesSource, resetChannel, startBus } from '../src/bus/channel';
import { queryCache } from '../src/bus/query';
import { ui } from '../src/bus/words';
import {
  filterWithSort,
  LIBRARY_PAGE_ROWS,
  LIBRARY_SORTS,
  LibraryPage,
  LibraryView,
  sortKeepsMonths,
} from '../src/pages/LibraryPage';
import { exportRecording, renameRecording } from '../src/pages/recordingActions';
import { installDomMocks } from './dom';

const DAY_MS = 86_400_000;
const NOV = Date.UTC(2026, 10, 10, 9, 0);
const DEC = Date.UTC(2026, 11, 10, 9, 0);
const NO_FILTER: LibraryFilter = {
  draft_only: false,
  audio_only: false,
  filed_only: false,
  language: null,
  tag: null,
};

function row(id: string, started: number, length_ms: number, title: string, over: Partial<LibraryRow> = {}): LibraryRow {
  return {
    id,
    started,
    length_ms,
    title,
    title_by: 'Hand',
    tags: [],
    topics: [],
    preview: '',
    spoken: ['en'],
    draft: false,
    audio: true,
    filed: false,
    refine_failed: null,
    ...over,
  };
}

const ROWS: LibraryRow[] = [
  row('a', NOV, 90_000, 'delta'),
  row('b', NOV + DAY_MS, 30_000, 'Alpha', { draft: true }),
  row('c', NOV + 2 * DAY_MS, 90_000, ''),
  row('d', DEC, 600_000, 'charlie', { draft: true }),
  row('e', DEC + DAY_MS, 5_000, 'Bravo', { audio: false }),
];

function detail(of: LibraryRow): RecordingView {
  return {
    row: of,
    shown: ['en', 'zh'],
    source: 'mic',
    take: 1,
    takes: [],
    speakers: {},
    notes: [],
    note: '',
    filed: null,
    refine: { is: 'Refined', take: 1 },
    topics: [],
    title_candidates: [],
    audio_ext: of.audio ? 'opus' : null,
  };
}

function month(ms: number): string {
  const at = new Date(ms);
  return `${at.getUTCFullYear()}-${String(at.getUTCMonth() + 1).padStart(2, '0')}`;
}

function libraryBus(rows: LibraryRow[] = ROWS.map((r) => ({ ...r }))) {
  const asked: Query[] = [];
  const sent: Command[] = [];
  const refuse = { code: null as string | null };
  let emit: Parameters<Bus['listen']>[0] = () => {};
  let version = 1;
  const bus: Bus = {
    async send(command) {
      if (refuse.code) throw refuse.code;
      sent.push(command);
      if (command.do === 'Change' && command.change.what === 'Title') {
        const found = rows.find((r) => r.id === command.id);
        if (found) found.title = command.change.text;
        emit({ kind: 'Invalidate', is: { view: 'Library', key: null, version: ++version } });
      }
      if (command.do === 'Remove') {
        rows.splice(rows.findIndex((r) => r.id === command.id), 1);
        emit({ kind: 'Invalidate', is: { view: 'Library', key: null, version: ++version } });
      }
    },
    async query(q: Query): Promise<QueryReply> {
      asked.push(q);
      if (q.view === 'LibrarySummary') {
        const counts = new Map<string, number>();
        for (const r of rows) counts.set(month(r.started), (counts.get(month(r.started)) ?? 0) + 1);
        const months = [...counts].sort(([a], [b]) => (a < b ? 1 : -1)).map(([m, count]) => ({ month: m, count }));
        return { version, value: { view: 'LibrarySummary', data: { total: rows.length, months } } };
      }
      if (q.view === 'LibraryMonth' || q.view === 'LibraryRecent') {
        const matched = rows
          .filter((r) => (q.view === 'LibraryMonth' ? month(r.started) === q.month : true))
          .filter((r) => !q.filter.draft_only || r.draft)
          .sort(mockLibraryOrder(q.filter.sort));
        const slice = matched.slice(q.offset, q.offset + q.limit);
        return { version, value: { view: 'LibraryPage', data: {
          rows: structuredClone(slice), total: matched.length, has_more: q.offset + slice.length < matched.length,
        } } };
      }
      if (q.view === 'Recording') {
        const found = rows.find((r) => r.id === q.id);
        return { version, value: { view: 'Recording', data: found ? detail(found) : null } };
      }
      return { version, value: { view: 'Glossary', data: [] } };
    },
    listen(on) {
      emit = on;
      on({ kind: 'State', is: { ...EMPTY, exporters: ['markdown', 'srt', 'audio'] } });
      return () => {};
    },
  };
  return { asked, sent, refuse, rows, bus };
}

const shownIds = () =>
  [...document.querySelectorAll<HTMLElement>('[data-lib-row-index]')].map(
    (el) => el.querySelector('.lrow-t')?.textContent ?? el.querySelector('input')?.getAttribute('value') ?? '',
  );

function rowOf(title: string): HTMLElement {
  const found = [...document.querySelectorAll<HTMLElement>('[data-lib-row-index]')].find(
    (el) => el.querySelector('.lrow-t')?.textContent === title,
  );
  if (!found) throw new Error(`no library row titled ${title}`);
  return found;
}

function openMenu(title: string) {
  fireEvent.click(within(rowOf(title)).getByRole('button', { name: 'More' }));
  return screen.getByRole('menu', { name: 'More' });
}

function sortBy(sort: LibrarySort) {
  fireEvent.change(screen.getByRole('combobox', { name: 'Sort' }), { target: { value: sort } });
}

type Dialogs = { invoke: (command: string, args?: unknown) => Promise<unknown> };
const scope = globalThis as typeof globalThis & { __TAURI_INTERNALS__?: Dialogs };

function saveDialog(answer: string | null) {
  const offered: unknown[] = [];
  scope.__TAURI_INTERNALS__ = {
    async invoke(command, args) {
      if (command !== 'plugin:dialog|save') return null;
      offered.push(args);
      return answer;
    },
  };
  return offered;
}

let restoreDom: () => void = () => {};
let stopBus: () => void = () => {};

beforeEach(() => {
  restoreDom = installDomMocks({ viewportWidth: 800, viewportHeight: 600, reducedMotion: true });
  resetChannel();
  queryCache.clear();
  ui.lang = 'en';
});

afterEach(() => {
  delete scope.__TAURI_INTERNALS__;
  stopBus();
  stopBus = () => {};
  cleanup();
  resetChannel();
  queryCache.clear();
  restoreDom();
});

describe('shared recording actions', () => {
  it('renames only when the trimmed title changed, and an empty title clears it', async () => {
    const { sent, refuse, bus } = libraryBus();
    stopBus = startBus(bus);
    expect(await renameRecording('a', 'delta', '  delta ')).toBe(true);
    expect(sent).toHaveLength(0);
    expect(await renameRecording('a', 'delta', ' Delta two ')).toBe(true);
    expect(await renameRecording('a', 'Delta two', '   ')).toBe(true);
    expect(sent).toEqual([
      { do: 'Change', id: 'a', change: { what: 'Title', text: 'Delta two' } },
      { do: 'Change', id: 'a', change: { what: 'Title', text: '' } },
    ]);
    refuse.code = 'recording.writing';
    expect(await renameRecording('a', '', 'Again')).toBe(false);
    expect(noticesSource.getSnapshot().map((notice) => notice.code)).toEqual(['recording.writing']);
  });

  it('exports to the picked place with a safe file name, sends nothing when no place is picked, and says a refusal', async () => {
    const { sent, refuse, bus } = libraryBus();
    stopBus = startBus(bus);
    const target = { id: 'a', title: 'Q3: plans/ideas?', audio_ext: 'opus' };

    expect(await exportRecording(target, 'markdown', ['en'])).toBe(false);
    const offered = saveDialog('/out/notes.md');
    expect(await exportRecording(target, 'markdown', ['en'])).toBe(true);
    expect(JSON.stringify(offered[0])).toContain('Q3_ plans_ideas_.md');
    expect(await exportRecording({ ...target, title: '' }, 'audio', [])).toBe(true);
    expect(JSON.stringify(offered[1])).toContain('a.opus');
    expect(sent).toEqual([
      { do: 'Export', id: 'a', exporter: 'markdown', languages: ['en'], to: '/out/notes.md' },
      { do: 'Export', id: 'a', exporter: 'audio', languages: [], to: '/out/notes.md' },
    ]);

    saveDialog(null);
    expect(await exportRecording(target, 'srt', ['en'])).toBe(false);
    expect(sent).toHaveLength(2);

    saveDialog('/out/locked.md');
    refuse.code = 'export.write';
    expect(await exportRecording(target, 'markdown', ['en'])).toBe(false);
    expect(sent).toHaveLength(2);
    expect(noticesSource.getSnapshot().map((notice) => notice.code)).toEqual(['export.write']);
  });
});

describe('library sort', () => {
  it('names which sorts keep the month rail and leaves the default order out of the query', () => {
    expect(LIBRARY_SORTS).toEqual(['Newest', 'Oldest', 'Longest', 'Title']);
    expect(LIBRARY_SORTS.map(sortKeepsMonths)).toEqual([true, true, false, false]);
    expect(filterWithSort(NO_FILTER, 'Newest')).toBe(NO_FILTER);
    expect(filterWithSort(NO_FILTER, 'Title')).toEqual({ ...NO_FILTER, sort: 'Title' });
    expect([...ROWS].sort(mockLibraryOrder('Title')).map((r) => r.id).join('')).toBe('bedac');
    expect([...ROWS].sort(mockLibraryOrder('Longest')).map((r) => r.id).join('')).toBe('dcabe');
    expect([...ROWS].sort(mockLibraryOrder(undefined)).map((r) => r.id).join('')).toBe('edcba');
  });

  it('asks the core for each order by range: months for the two by time, one flat list for the others', async () => {
    const { asked, bus } = libraryBus();
    stopBus = startBus(bus);
    render(<LibraryPage />);
    await waitFor(() => expect(shownIds()).toEqual(['Bravo', 'charlie']));
    expect(screen.getByRole('navigation', { name: 'All months' })).toBeTruthy();
    const first = asked.find((q) => q.view === 'LibraryMonth');
    expect(first).toMatchObject({ month: '2026-12', limit: LIBRARY_PAGE_ROWS, offset: 0 });
    expect(first && 'filter' in first && first.filter.sort).toBeUndefined();

    sortBy('Oldest');
    await waitFor(() => expect(shownIds().slice(0, 2)).toEqual(['delta', 'Alpha']));
    expect(shownIds()).toHaveLength(3);
    const months = within(screen.getByRole('navigation', { name: 'All months' })).getAllByRole('button');
    expect(months[0].getAttribute('aria-current')).toBe('true');
    expect(asked.at(-1)).toMatchObject({ view: 'LibraryMonth', month: '2026-11', filter: { sort: 'Oldest' } });

    sortBy('Longest');
    await waitFor(() => expect(shownIds()).toHaveLength(5));
    expect(shownIds()[0]).toBe('charlie');
    expect(shownIds()[1]).not.toBe('');
    expect(shownIds().slice(2)).toEqual(['delta', 'Alpha', 'Bravo']);
    expect(screen.queryByRole('navigation', { name: 'All months' })).toBeNull();
    expect(asked.at(-1)).toEqual({
      view: 'LibraryRecent',
      filter: { ...NO_FILTER, sort: 'Longest' },
      limit: LIBRARY_PAGE_ROWS,
      offset: 0,
    });
    expect(rowOf('charlie').classList.contains('flat')).toBe(true);
    expect(rowOf('charlie').querySelector('.num')?.textContent).toBe('2026-12-10');

    sortBy('Title');
    await waitFor(() => expect(shownIds().slice(0, 4)).toEqual(['Alpha', 'Bravo', 'charlie', 'delta']));

    fireEvent.click(screen.getByRole('button', { name: 'Draft' }));
    await waitFor(() => expect(shownIds()).toEqual(['Alpha', 'charlie']));
    expect(asked.at(-1)).toMatchObject({
      view: 'LibraryRecent',
      filter: { draft_only: true, sort: 'Title' },
      offset: 0,
    });

    sortBy('Newest');
    await waitFor(() => expect(shownIds()).toEqual(['charlie']));
    expect(screen.getByRole('navigation', { name: 'All months' })).toBeTruthy();
  });

  it('pages a sorted flat list by range and starts over from the first range when the sort changes', async () => {
    const many = Array.from({ length: 120 }, (_, n) =>
      row(`m${n}`, NOV + n * 60_000, (n + 1) * 1_000, `Talk ${String(n).padStart(3, '0')}`));
    const { asked, bus } = libraryBus(many);
    stopBus = startBus(bus);
    render(<LibraryPage />);
    await waitFor(() => expect(shownIds()[0]).toBe('Talk 119'));

    sortBy('Longest');
    await waitFor(() => expect(asked.at(-1)).toMatchObject({ view: 'LibraryRecent', offset: 0 }));
    await waitFor(() => expect(shownIds()[0]).toBe('Talk 119'));
    expect(document.querySelectorAll('[data-lib-row-index]').length).toBeLessThan(LIBRARY_PAGE_ROWS);

    fireEvent.click(await screen.findByRole('button', { name: 'Load more' }));
    await waitFor(() =>
      expect(asked.at(-1)).toMatchObject({ view: 'LibraryRecent', filter: { sort: 'Longest' }, offset: LIBRARY_PAGE_ROWS }));
    fireEvent.click(await screen.findByRole('button', { name: 'Load more' }));
    await waitFor(() => expect(asked.at(-1)).toMatchObject({ offset: 2 * LIBRARY_PAGE_ROWS }));
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Load more' })).toBeNull());

    sortBy('Title');
    await waitFor(() =>
      expect(asked.at(-1)).toMatchObject({ view: 'LibraryRecent', filter: { sort: 'Title' }, offset: 0 }));
    await waitFor(() => expect(shownIds()[0]).toBe('Talk 000'));
    expect(asked.filter((q) => q.view === 'LibraryRecent' && q.filter.sort === 'Title')).toHaveLength(1);
  });

  it('shows the empty library in every order without asking for rows it cannot have', async () => {
    const { asked, bus } = libraryBus([]);
    stopBus = startBus(bus);
    render(<LibraryPage />);
    expect(await screen.findByText('No recordings yet')).toBeTruthy();
    expect(asked.some((q) => q.view === 'LibraryMonth')).toBe(false);
    for (const sort of ['Oldest', 'Longest', 'Title'] as const) {
      sortBy(sort);
      expect(await screen.findByText('No recordings yet')).toBeTruthy();
    }
    expect(document.querySelectorAll('[data-lib-row-index]')).toHaveLength(0);
  });
});

describe('library row menu', () => {
  it('opens from the keyboard, moves with the arrows, and Escape gives the focus back', async () => {
    const { asked, bus } = libraryBus();
    stopBus = startBus(bus);
    render(<LibraryPage />);
    await waitFor(() => expect(shownIds()).toEqual(['Bravo', 'charlie']));
    expect(asked.some((q) => q.view === 'Recording')).toBe(false);
    expect(screen.queryByRole('button', { name: 'Delete' })).toBeNull();

    const more = within(rowOf('charlie')).getByRole('button', { name: 'More' });
    more.focus();
    fireEvent.click(more);
    const menu = screen.getByRole('menu', { name: 'More' });
    expect(more.getAttribute('aria-expanded')).toBe('true');
    expect(document.querySelector('.lib-vlist')?.contains(menu)).toBe(false);
    await waitFor(() => expect(document.activeElement?.textContent).toBe('Rename'));
    await waitFor(() =>
      expect(within(menu).getAllByRole('menuitem').map((item) => item.textContent)).toEqual([
        'Rename', 'Markdown (.md)', 'SRT (.srt)', 'Audio (.opus)', 'Delete',
      ]));
    expect(asked.filter((q) => q.view === 'Recording')).toEqual([{ view: 'Recording', id: 'd' }]);

    fireEvent.keyDown(document.activeElement!, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(within(menu).getAllByRole('menuitem')[1]);
    fireEvent.keyDown(document.activeElement!, { key: 'End' });
    expect(document.activeElement?.textContent).toBe('Delete');
    fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
    expect(screen.queryByRole('menu')).toBeNull();
    expect(document.activeElement).toBe(more);
  });

  it('leaves audio out of a recording that keeps none, and exports with the languages the recording shows', async () => {
    const { sent, bus } = libraryBus();
    stopBus = startBus(bus);
    const offered = saveDialog('/out/bravo.srt');
    render(<LibraryPage />);
    await waitFor(() => expect(shownIds()).toEqual(['Bravo', 'charlie']));

    const menu = openMenu('Bravo');
    const srt = await within(menu).findByRole('menuitem', { name: 'SRT (.srt)' });
    expect(within(menu).queryByRole('menuitem', { name: /Audio/ })).toBeNull();
    await act(async () => {
      fireEvent.click(srt);
    });
    await waitFor(() =>
      expect(sent).toEqual([{ do: 'Export', id: 'e', exporter: 'srt', languages: ['en', 'zh'], to: '/out/bravo.srt' }]));
    expect(JSON.stringify(offered[0])).toContain('Bravo.srt');
    expect(screen.queryByRole('menu')).toBeNull();
  });

  it('says why an export failed and sends nothing when the save dialog is dismissed', async () => {
    const { sent, refuse, bus } = libraryBus();
    stopBus = startBus(bus);
    render(<LibraryPage />);
    await waitFor(() => expect(shownIds()).toEqual(['Bravo', 'charlie']));

    saveDialog(null);
    let markdown = await within(openMenu('charlie')).findByRole('menuitem', { name: 'Markdown (.md)' });
    await act(async () => {
      fireEvent.click(markdown);
    });
    expect(sent).toHaveLength(0);
    expect(noticesSource.getSnapshot()).toHaveLength(0);

    saveDialog('/out/charlie.md');
    refuse.code = 'export.write';
    markdown = await within(openMenu('charlie')).findByRole('menuitem', { name: 'Markdown (.md)' });
    await act(async () => {
      fireEvent.click(markdown);
    });
    await waitFor(() => expect(noticesSource.getSnapshot().map((notice) => notice.code)).toEqual(['export.write']));
    expect(sent).toHaveLength(0);
  });

  it('renames in place, clears the title when left empty, and Escape changes nothing', async () => {
    const { sent, bus } = libraryBus();
    stopBus = startBus(bus);
    render(<LibraryPage />);
    await waitFor(() => expect(shownIds()).toEqual(['Bravo', 'charlie']));

    fireEvent.click(within(openMenu('charlie')).getByRole('menuitem', { name: 'Rename' }));
    let input = screen.getByRole<HTMLInputElement>('textbox', { name: 'Title' });
    expect(input.value).toBe('charlie');
    expect(document.activeElement).toBe(input);
    fireEvent.change(input, { target: { value: 'Changed' } });
    fireEvent.keyDown(input, { key: 'Escape' });
    expect(screen.queryByRole('textbox', { name: 'Title' })).toBeNull();
    expect(sent).toHaveLength(0);

    fireEvent.click(within(openMenu('charlie')).getByRole('menuitem', { name: 'Rename' }));
    input = screen.getByRole<HTMLInputElement>('textbox', { name: 'Title' });
    fireEvent.change(input, { target: { value: '  Charlie renamed ' } });
    fireEvent.keyDown(input, { key: 'Enter', keyCode: 229 });
    expect(sent).toHaveLength(0);
    await act(async () => {
      fireEvent.keyDown(input, { key: 'Enter' });
    });
    expect(sent).toEqual([{ do: 'Change', id: 'd', change: { what: 'Title', text: 'Charlie renamed' } }]);
    await waitFor(() => expect(shownIds()).toEqual(['Bravo', 'Charlie renamed']));

    fireEvent.click(within(openMenu('Charlie renamed')).getByRole('menuitem', { name: 'Rename' }));
    input = screen.getByRole<HTMLInputElement>('textbox', { name: 'Title' });
    fireEvent.change(input, { target: { value: '   ' } });
    await act(async () => {
      fireEvent.blur(input);
    });
    expect(sent.at(-1)).toEqual({ do: 'Change', id: 'd', change: { what: 'Title', text: '' } });
    await waitFor(() => expect(shownIds()[0]).toBe('Bravo'));
    await waitFor(() => expect(shownIds()[1]).not.toBe('Charlie renamed'));
    expect(shownIds()[1].length).toBeGreaterThan(0);

    fireEvent.click(within(openMenu('Bravo')).getByRole('menuitem', { name: 'Rename' }));
    input = screen.getByRole<HTMLInputElement>('textbox', { name: 'Title' });
    const before = sent.length;
    await act(async () => {
      fireEvent.keyDown(input, { key: 'Enter' });
    });
    expect(sent).toHaveLength(before);
  });

  it('deletes with the undo notice the reader uses', async () => {
    const { sent, bus } = libraryBus();
    stopBus = startBus(bus);
    render(<LibraryPage />);
    await waitFor(() => expect(shownIds()).toEqual(['Bravo', 'charlie']));
    const remove = within(openMenu('Bravo')).getByRole('menuitem', { name: 'Delete' });
    await act(async () => {
      fireEvent.click(remove);
    });
    expect(sent).toEqual([{ do: 'Remove', id: 'e' }]);
    expect(noticesSource.getSnapshot()).toMatchObject([{ code: 'remove', undo: { do: 'Restore', id: 'e' } }]);
    await waitFor(() => expect(shownIds()).toEqual(['charlie']));
  });

  it('shows no sort control or row rename for a view given neither', () => {
    render(
      <LibraryView summary={{ total: 1, months: [{ month: '2026-12', count: 1 }] }} activeMonth="2026-12"
        rows={[ROWS[3]]} hasMore={false} loading={false} filter={NO_FILTER} languages={['en']} searchText=""
        searchHits={null} tzOffsetMin={0} onSearchChange={vi.fn()} onFilterChange={vi.fn()}
        onSelectMonth={vi.fn()} onLoadMore={vi.fn()} onOpenRecording={vi.fn()} onRemoveRecording={vi.fn()} />,
    );
    expect(screen.queryByRole('combobox', { name: 'Sort' })).toBeNull();
  });
});
