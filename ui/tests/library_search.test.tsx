/** @vitest-environment jsdom */
export const LIBRARY_SEARCH_SUITE = true;

import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { LibraryFilter } from '$proto/LibraryFilter';
import type { LibraryRow } from '$proto/LibraryRow';
import type { LibrarySummary } from '$proto/LibrarySummary';
import type { Query } from '$proto/Query';
import type { QueryReply } from '$proto/QueryReply';
import type { SearchHit } from '$proto/SearchHit';
import type { SearchResult } from '$proto/SearchResult';
import { EMPTY } from '../dev/mock';
import { mockSearch, type MockSearchRecording } from '../dev/search';
import { type Bus, resetChannel, setTheme, startBus } from '../src/bus/channel';
import { routeSource } from '../src/bus/route';
import { ui, when } from '../src/bus/words';
import { LibraryPage, LibraryView, searchHitText } from '../src/pages/LibraryPage';
import { installDomMocks } from './dom';

let restoreDom: () => void = () => {};
let stopBus: () => void = () => {};

const NO_FILTER: LibraryFilter = {
  draft_only: false,
  audio_only: false,
  filed_only: false,
  language: null,
  tag: null,
};

const JAN_1_EVENING = Date.UTC(2027, 0, 1, 20, 0);
const DEC_31_LATE = Date.UTC(2026, 11, 31, 23, 30);
const JAN_2_2025 = Date.UTC(2025, 0, 2, 5, 0);

function hit(over: Partial<SearchHit>): SearchHit {
  return {
    recording_id: 'rec-a',
    kind: 'Line',
    key: 'k1',
    lang: 'en',
    snippet: 'We agreed on the budget',
    title: 'Budget review',
    started: JAN_1_EVENING,
    ...over,
  };
}

function row(id: string, started: number): LibraryRow {
  return {
    id,
    started,
    length_ms: 60_000,
    title: 'Budget review',
    title_by: 'Ai',
    tags: [],
    topics: [],
    preview: '',
    spoken: ['en'],
    draft: false,
    audio: true,
    filed: false,
    refine_failed: null,
  };
}

function view(over: Partial<Parameters<typeof LibraryView>[0]>) {
  return (
    <LibraryView
      summary={{ total: 3, months: [{ month: '2027-01', count: 3 }] }}
      activeMonth="2027-01"
      rows={[]}
      hasMore={false}
      loading={false}
      filter={NO_FILTER}
      languages={['en']}
      searchText=""
      searchHits={null}
      tzOffsetMin={0}
      onSearchChange={vi.fn()}
      onFilterChange={vi.fn()}
      onSelectMonth={vi.fn()}
      onLoadMore={vi.fn()}
      onOpenRecording={vi.fn()}
      onRemoveRecording={vi.fn()}
      {...over}
    />
  );
}

beforeEach(() => {
  restoreDom = installDomMocks({ viewportWidth: 800, viewportHeight: 600, reducedMotion: true });
  resetChannel();
  setTheme('light');
  ui.lang = 'en';
});

afterEach(() => {
  stopBus();
  stopBus = () => {};
  cleanup();
  resetChannel();
  restoreDom();
});

describe('library search results', () => {
  it('names the recording and the time it started on every hit', async () => {
    const date = when(JAN_1_EVENING);
    expect(searchHitText(hit({}))).toEqual({
      main: 'We agreed on the budget',
      from: `Budget review · ${date}`,
    });
    expect(searchHitText(hit({ title: '' }))).toEqual({ main: 'We agreed on the budget', from: date });
    expect(searchHitText(hit({ kind: 'Title', snippet: 'Budget review' }))).toEqual({
      main: 'Budget review',
      from: date,
    });
    expect(searchHitText(hit({ kind: 'Title', snippet: '', title: '' }))).toEqual({
      main: date,
      from: null,
    });

    render(
      view({
        searchText: 'budget',
        searchHits: [
          hit({}),
          hit({ recording_id: 'rec-b', kind: 'Title', key: 'rec-b', lang: '', snippet: '', title: '', started: DEC_31_LATE }),
        ],
      }),
    );

    await waitFor(() => expect(screen.getByText('We agreed on the budget')).toBeTruthy());
    expect(screen.getByText(`Budget review · ${date}`)).toBeTruthy();
    expect(screen.getByText(when(DEC_31_LATE))).toBeTruthy();
  });

  it('opens a note hit on the notes tab and a line hit at its line', async () => {
    const onOpenRecording = vi.fn();
    render(
      view({
        searchText: 'budget',
        onOpenRecording,
        searchHits: [
          hit({}),
          hit({ recording_id: 'rec-n', kind: 'Note', key: 'n1', snippet: 'Ask about the budget' }),
        ],
      }),
    );

    await waitFor(() => expect(screen.getByText('Ask about the budget')).toBeTruthy());
    fireEvent.click(screen.getByText('Ask about the budget'));
    expect(onOpenRecording).toHaveBeenLastCalledWith('rec-n', undefined, 'notes');
    fireEvent.click(screen.getByText('We agreed on the budget'));
    expect(onOpenRecording).toHaveBeenLastCalledWith('rec-a', 'k1', undefined);
  });

  it('says it is loading while a search is pending and keeps the last results meanwhile', async () => {
    const { rerender } = render(view({ searchText: 'bud', searchHits: null, searchPending: true }));
    expect(screen.getByRole('status').textContent).toBe('Loading…');
    expect(screen.queryByText('No matching recordings')).toBeNull();

    rerender(view({ searchText: 'budg', searchHits: [hit({})], searchPending: true }));
    await waitFor(() => expect(screen.getByText('We agreed on the budget')).toBeTruthy());
    expect(screen.queryByText('No matching recordings')).toBeNull();

    rerender(view({ searchText: 'budgie', searchHits: [], searchPending: false }));
    expect(screen.getByText('No matching recordings')).toBeTruthy();
  });

  it('tells an empty library apart from a month or a search with no match', () => {
    const empty: LibrarySummary = { total: 0, months: [] };
    const { rerender } = render(view({ summary: empty, activeMonth: null }));
    expect(screen.getByText('No recordings yet')).toBeTruthy();
    expect(screen.queryByText('No matching recordings')).toBeNull();

    rerender(view({ summary: empty, activeMonth: null, searchText: 'budget', searchHits: [] }));
    expect(screen.getByText('No recordings yet')).toBeTruthy();

    rerender(view({ filter: { ...NO_FILTER, draft_only: true } }));
    expect(screen.getByText('No matching recordings')).toBeTruthy();
    expect(screen.queryByText('No recordings yet')).toBeNull();
  });
});

describe('LibraryPage search', () => {
  it('sends the local zone, shows loading until the reply, keeps results while typing on, and opens notes', async () => {
    const asked: Extract<Query, { view: 'Search' }>[] = [];
    const replies = new Map<string, (data: SearchResult) => void>();
    const bus: Bus = {
      async send() {},
      async query(q): Promise<QueryReply> {
        if (q.view === 'LibrarySummary') {
          return {
            version: 1,
            value: { view: 'LibrarySummary', data: { total: 1, months: [{ month: '2027-01', count: 1 }] } },
          };
        }
        if (q.view === 'Search') {
          asked.push(q);
          const data = await new Promise<SearchResult>((resolve) => replies.set(q.query, resolve));
          return { version: 1, value: { view: 'Search', data } };
        }
        return {
          version: 1,
          value: {
            view: 'LibraryPage',
            data: { total: 1, rows: [row('rec-a', JAN_1_EVENING)], has_more: false },
          },
        };
      },
      listen(on) {
        on({ kind: 'State', is: EMPTY });
        return () => {};
      },
    };
    stopBus = startBus(bus);
    render(<LibraryPage />);
    await waitFor(() => expect(screen.getByText('Budget review')).toBeTruthy());

    const input = screen.getByRole('searchbox', { name: 'Search recordings' });
    fireEvent.change(input, { target: { value: '2027' } });
    expect(screen.getByRole('status').textContent).toBe('Loading…');
    expect(screen.queryByText('No matching recordings')).toBeNull();

    await waitFor(() => expect(replies.has('2027')).toBe(true), { timeout: 1000 });
    expect(asked[0]).toEqual({
      view: 'Search',
      query: '2027',
      limit: 100,
      tz_offset_min: -new Date().getTimezoneOffset() || 0,
    });
    expect(screen.getByRole('status').textContent).toBe('Loading…');

    replies.get('2027')!({
      hits: [hit({ recording_id: 'rec-n', kind: 'Note', key: 'n1', snippet: 'Plan for 2027' })],
      truncated: false,
    });
    await waitFor(() => expect(screen.getByText('Plan for 2027')).toBeTruthy());
    expect(screen.queryByRole('status')).toBeNull();

    fireEvent.change(input, { target: { value: '2027 plan' } });
    expect(screen.getByText('Plan for 2027')).toBeTruthy();
    await waitFor(() => expect(replies.has('2027 plan')).toBe(true), { timeout: 1000 });
    expect(screen.getByText('Plan for 2027')).toBeTruthy();
    expect(screen.queryByText('No matching recordings')).toBeNull();

    replies.get('2027 plan')!({ hits: [], truncated: false });
    await waitFor(() => expect(screen.getByText('No matching recordings')).toBeTruthy());

    fireEvent.change(input, { target: { value: '2027' } });
    await waitFor(() => expect(screen.getByText('Plan for 2027')).toBeTruthy());
    fireEvent.click(screen.getByText('Plan for 2027'));
    expect(routeSource.getSnapshot()).toEqual({ page: 'reader', id: 'rec-n', tab: 'notes' });
  });
});

describe('mock search follows core', () => {
  const recordings: MockSearchRecording[] = [
    { id: 'untitled', title: '', started: JAN_1_EVENING, docs: [{ kind: 'Title', key: 'untitled', lang: '', text: '' }] },
    {
      id: 'budget',
      title: 'Budget 2027 plan',
      started: DEC_31_LATE,
      docs: [
        { kind: 'Title', key: 'budget', lang: '', text: 'Budget 2027 plan' },
        { kind: 'Line', key: 'b1', lang: 'en', text: 'We discuss the budget today.' },
        { kind: 'Translation', key: 'b1', lang: 'zh', text: '今天讨论预算。' },
      ],
    },
    {
      id: 'ship',
      title: 'Ship list',
      started: JAN_2_2025,
      docs: [
        { kind: 'Title', key: 'ship', lang: '', text: 'Ship list' },
        { kind: 'Line', key: 's1', lang: 'en', text: 'We ship 2027 units in spring.' },
      ],
    },
  ];
  const ids = (query: string, tz = 0) => [
    ...new Set(mockSearch(recordings, query, 50, tz).hits.map((h) => h.recording_id)),
  ];

  it('finds recordings by date in the given zone and intersects terms', () => {
    const year = mockSearch(recordings, '2027', 50, 0).hits;
    expect(year.map((h) => [h.recording_id, h.kind])).toEqual([
      ['untitled', 'Title'],
      ['budget', 'Title'],
      ['ship', 'Line'],
    ]);
    expect(year[0]).toMatchObject({ snippet: '', title: '', started: JAN_1_EVENING, key: 'untitled' });

    for (const typed of ['2027-01', '2027/1', '2027年1月', '２０２７年１月']) {
      expect(ids(typed)).toEqual(['untitled']);
      expect(ids(typed, 480)).toEqual(['untitled', 'budget']);
    }
    expect(ids('2027-01-02')).toEqual([]);
    expect(ids('2027年1月2日', 480)).toEqual(['untitled']);
    expect(ids('1月2日')).toEqual(['ship']);
    expect(ids('1/2', 480)).toEqual(['untitled', 'ship']);
    expect(ids('1月')).toEqual(['untitled', 'ship']);
    expect(ids('2027-13')).toEqual([]);
    expect(ids('1/2/2027')).toEqual([]);

    expect(ids('ship 2027')).toEqual(['ship']);
    expect(ids('ship 2025')).toEqual(['ship']);
    expect(ids('讨论 预算')).toEqual(['budget']);
    expect(ids('budget ship')).toEqual([]);
    expect(ids('   ')).toEqual([]);

    expect(mockSearch(recordings, 'budget', 50, 0).hits.map((h) => h.key)).toEqual(['budget', 'b1']);
    const capped = mockSearch(recordings, '1月', 1, 0);
    expect(capped.hits).toHaveLength(1);
    expect(capped.truncated).toBe(true);
  });
});
