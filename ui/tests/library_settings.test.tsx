// @vitest-environment jsdom
import userEvent from '@testing-library/user-event';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { DiagnosticFile } from '$proto/DiagnosticFile';
import { handoff, importableDrops } from '../src/bus/diagnostics';
import { NoticeToast } from '../src/shell/NoticeToast';
import { HealthOverlay } from '../src/shell/HealthOverlay';
import type { Command } from '$proto/Command';
import type { Event } from '$proto/Event';
import type { LibraryRow } from '$proto/LibraryRow';
import type { Query } from '$proto/Query';
import type { QueryReply } from '$proto/QueryReply';
import type { State } from '$proto/State';
import { EMPTY } from '../dev/mock';
import {
  type Bus,
  EMPTY_PROGRESS,
  flushPendingSignals,
  noticesSource,
  resetChannel,
  resolvedThemeSource,
  setTheme,
  startBus,
  take,
  themeSource,
} from '../src/bus/channel';
import { identitySheetSource } from '../src/bus/identity';
import { routeSource } from '../src/bus/route';
import { ui } from '../src/bus/words';
import {
  buildMonthHeatmap,
  LibraryPage,
  LibraryView,
} from '../src/pages/LibraryPage';
import { SettingsPage } from '../src/pages/SettingsPage';
import { captionLanesFor, quotaRemainingMs } from '../src/bus/quota';
import { installDomMocks } from './dom';

let restoreDom: () => void = () => {};
let stopBus: () => void = () => {};

function makeRow(i: number, started = Date.UTC(2026, 10, 1 + (i % 20), 10, 0)): LibraryRow {
  return {
    id: `rec-${i}`,
    started,
    length_ms: 60_000 + i * 1_000,
    title: `Recording session #${i}`,
    title_by: 'Ai',
    tags: [],
    topics: [],
    preview: `Preview text ${i}`,
    spoken: i % 2 === 0 ? ['zh', 'en'] : ['th'],
    draft: i % 5 === 0,
    audio: i % 3 !== 0,
    filed: i % 7 === 0,
    refine_failed: null,
  };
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
  vi.useRealTimers();
});

describe('buildMonthHeatmap', () => {
  it('pads month start to Monday and clamps daily counts to 0..3', () => {
    // 2026-11-01 is a Sunday -> 6 leading padding cells (Mon..Sat), 30 days in November.
    const rows: LibraryRow[] = [
      makeRow(1, Date.UTC(2026, 10, 1, 9, 0)),
      makeRow(2, Date.UTC(2026, 10, 5, 9, 0)),
      makeRow(3, Date.UTC(2026, 10, 5, 11, 0)),
      makeRow(4, Date.UTC(2026, 10, 5, 14, 0)),
      makeRow(5, Date.UTC(2026, 10, 5, 18, 0)),
      makeRow(6, Date.UTC(2026, 10, 20, 12, 0)),
      makeRow(7, Date.UTC(2026, 10, 20, 15, 0)),
    ];
    const cells = buildMonthHeatmap('2026-11', rows, 0);
    expect(cells).toHaveLength(6 + 30);
    expect(cells.slice(0, 6).every((c) => c.day === null)).toBe(true);
    expect(cells[6]).toEqual({ day: 1, level: 1 });
    expect(cells[6 + 4]).toEqual({ day: 5, level: 3 }); // 4 recordings clamped to 3
    expect(cells[6 + 19]).toEqual({ day: 20, level: 2 });
    expect(cells[6 + 10]).toEqual({ day: 11, level: 0 });
  });
});

describe('LibraryView virtualization (I8)', () => {
  it('renders bounded DOM rows (<= 40) when given 500 monthly recordings', async () => {
    const rows = Array.from({ length: 500 }, (_, i) => makeRow(i));
    rows[0] = { ...makeRow(0), length_ms: 0 };

    const { container } = render(
      <LibraryView
        summary={{ total: 500, months: [{ month: '2026-11', count: 500 }] }}
        activeMonth="2026-11"
        rows={rows}
        hasMore={false}
        loading={false}
        filter={{ draft_only: false, audio_only: false, filed_only: false, language: null, tag: null }}
        languages={['zh', 'en', 'th']}
        searchText=""
        searchHits={null}
        tzOffsetMin={0}
        onSearchChange={vi.fn()}
        onFilterChange={vi.fn()}
        onSelectMonth={vi.fn()}
        onLoadMore={vi.fn()}
        onOpenRecording={vi.fn()}
        onRemoveRecording={vi.fn()}
      />,
    );

    await waitFor(() => {
      expect(container.querySelectorAll('[data-lib-row-index]').length).toBeGreaterThan(0);
    });

    const mounted = container.querySelectorAll('[data-lib-row-index]').length;
    expect(mounted).toBeLessThanOrEqual(40);
    expect(screen.getByText('Recording session #0')).toBeTruthy();
    expect(screen.queryByText('0:00')).toBeNull();
    expect(screen.getByText('1:01')).toBeTruthy();
  });
});

describe('LibraryPage month rail, filters, debounced search, and undo remove', () => {
  it('queries selected month, applies filters, debounces Search, opens reader, and removes with undo', async () => {
    const sent: Command[] = [];
    const queried: Query[] = [];
    const novRows = [makeRow(0), makeRow(1)];
    const octRows = [makeRow(2, Date.UTC(2026, 9, 15, 10, 0))];

    const bus: Bus = {
      async send(cmd) {
        sent.push(cmd);
      },
      async query(q): Promise<QueryReply> {
        queried.push(q);
        if (q.view === 'LibrarySummary') {
          return {
            version: 1,
            value: {
              view: 'LibrarySummary',
              data: {
                total: 3,
                months: [
                  { month: '2026-11', count: 2 },
                  { month: '2026-10', count: 1 },
                ],
              },
            },
          };
        }
        if (q.view === 'LibraryMonth') {
          const rows = q.month === '2026-10' ? octRows : novRows;
          return {
            version: 1,
            value: { view: 'LibraryPage', data: { total: rows.length, rows, has_more: false } },
          };
        }
        if (q.view === 'Search') {
          return {
            version: 1,
            value: {
              view: 'Search',
              data: {
                hits: [
                  {
                    recording_id: 'rec-0',
                    kind: 'Line',
                    key: 'k3',
                    lang: 'en',
                    snippet: 'Matched search phrase in chapter three',
                    title: 'Recording session #0',
                    started: Date.UTC(2026, 10, 20, 9, 30),
                  },
                ],
                truncated: false,
              },
            },
          };
        }
        return { version: 1, value: { view: 'Glossary', data: [] } };
      },
      listen(on) {
        on({ kind: 'State', is: EMPTY });
        return () => {};
      },
    };

    stopBus = startBus(bus);
    render(<LibraryPage />);

    // Wait for initial summary & month rows
    await waitFor(() => expect(screen.getByText('Recording session #0')).toBeTruthy());

    // Click October in month rail -> triggers Query::LibraryMonth for 2026-10
    fireEvent.click(screen.getByRole('button', { name: /October 2026/i }));
    await waitFor(() => {
      expect(
        queried.some((q) => q.view === 'LibraryMonth' && q.month === '2026-10'),
      ).toBe(true);
    });

    // Toggle Draft and Has audio filters -> updates LibraryFilter
    fireEvent.click(screen.getByRole('button', { name: 'Draft' }));
    fireEvent.click(screen.getByRole('button', { name: 'Has audio' }));
    await waitFor(() => {
      expect(
        queried.some(
          (q) =>
            q.view === 'LibraryMonth' &&
            q.filter.draft_only === true &&
            q.filter.audio_only === true,
        ),
      ).toBe(true);
    });

    // Inline remove button -> Command::Remove + Undo notice
    fireEvent.click(screen.getAllByRole('button', { name: 'More' })[0]);
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: 'Delete' }));
    });
    expect(sent).toContainEqual({ do: 'Remove', id: 'rec-2' });
    expect(noticesSource.getSnapshot().some((n) => n.code === 'remove' && n.undo?.do === 'Restore')).toBe(
      true,
    );

    // Search input debounces 120 ms -> Query::Search -> click hit navigates to reader
    const searchInput = screen.getByRole('searchbox', { name: 'Search recordings' });
    fireEvent.change(searchInput, { target: { value: 'chapter' } });
    await waitFor(
      () => {
        expect(queried.some((q) => q.view === 'Search' && q.query === 'chapter')).toBe(true);
        expect(screen.getByText('Matched search phrase in chapter three')).toBeTruthy();
      },
      { timeout: 1000 },
    );

    fireEvent.click(screen.getByText('Matched search phrase in chapter three'));
    expect(routeSource.getSnapshot()).toEqual({ page: 'reader', id: 'rec-0', lineKey: 'k3' });
  });

  it('surfaces LibraryMonth and Search query errors instead of showing No matching recordings', async () => {
    const bus: Bus = {
      async send() {},
      async query(q): Promise<QueryReply> {
        if (q.view === 'LibrarySummary') {
          return {
            version: 1,
            value: { view: 'LibrarySummary', data: { total: 2, months: [{ month: '2026-11', count: 2 }] } },
          };
        }
        throw 'index';
      },
      listen(on) {
        on({ kind: 'State', is: EMPTY });
        return () => {};
      },
    };

    stopBus = startBus(bus);
    render(<LibraryPage />);

    // Browse mode error (LibraryMonth rejected with 'index')
    await waitFor(() => {
      expect(screen.getByRole('status').textContent).toContain('Local index could not be read or updated');
    });
    expect(screen.queryByText('No matching recordings')).toBeNull();

    // Search mode error (Search rejected with 'index')
    const searchInput = screen.getByRole('searchbox', { name: 'Search recordings' });
    fireEvent.change(searchInput, { target: { value: 'hello' } });
    await waitFor(
      () => {
        expect(screen.getByRole('status').textContent).toContain('Local index could not be read or updated');
        expect(screen.queryByText('No matching recordings')).toBeNull();
      },
      { timeout: 1000 },
    );
  });

  it('refreshes all loaded pages on Invalidate(Library) after loading page 2 and resets month when initialMonth returns to null', async () => {
    let version = 1;
    let novRows = Array.from({ length: 60 }, (_, i) => makeRow(i));
    const octRows = [makeRow(900, Date.UTC(2026, 9, 15, 10, 0))];
    let emit: (e: Event) => void = () => {};

    const bus: Bus = {
      async send() {},
      async query(q): Promise<QueryReply> {
        if (q.view === 'LibrarySummary') {
          return {
            version,
            value: {
              view: 'LibrarySummary',
              data: {
                total: novRows.length + octRows.length,
                months: [
                  { month: '2026-11', count: novRows.length },
                  { month: '2026-10', count: octRows.length },
                ],
              },
            },
          };
        }
        if (q.view === 'LibraryMonth') {
          const all = q.month === '2026-10' ? octRows : novRows;
          const slice = all.slice(q.offset, q.offset + q.limit);
          return {
            version,
            value: {
              view: 'LibraryPage',
              data: {
                total: all.length,
                rows: slice,
                has_more: q.offset + slice.length < all.length,
              },
            },
          };
        }
        return { version, value: { view: 'Glossary', data: [] } };
      },
      listen(on) {
        emit = on;
        on({ kind: 'State', is: EMPTY });
        return () => {};
      },
    };

    stopBus = startBus(bus);
    const { rerender } = render(<LibraryPage initialMonth="2026-11" />);

    await waitFor(() => expect(screen.getByText('Recording session #0')).toBeTruthy());
    expect(screen.getByRole('button', { name: 'Load more' })).toBeTruthy();

    // Load page 2 (rows 50..59)
    fireEvent.click(screen.getByRole('button', { name: 'Load more' }));
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Load more' })).toBeNull());

    // Delete row 0 and rename row 1 in backing store, then emit Invalidate('Library')
    novRows = novRows.slice(1).map((r) => (r.id === 'rec-1' ? { ...r, title: 'Renamed session #1' } : r));
    version = 2;
    act(() => {
      emit({ kind: 'Invalidate', is: { view: 'Library', key: null, version: 2 } });
    });

    await waitFor(() => {
      expect(screen.queryByText('Recording session #0')).toBeNull();
      expect(screen.getByText('Renamed session #1')).toBeTruthy();
    });

    // Switch to October, then reset initialMonth back to null -> must jump back to latest month (2026-11)
    rerender(<LibraryPage initialMonth="2026-10" />);
    await waitFor(() => expect(screen.getByText('Recording session #900')).toBeTruthy());

    rerender(<LibraryPage initialMonth={null} />);
    await waitFor(() => expect(screen.getByText('Renamed session #1')).toBeTruthy());
  });
});

describe('SettingsPage', () => {
  it('manages local titles without signing in, including cancellation, retry and confirmed removal', () => {
    const sent: Command[] = [];
    stopBus = startBus({
      async send(command) {
        sent.push(command);
      },
      listen(on) {
        on({ kind: 'State', is: { ...EMPTY, title_model: 'Missing' } });
        return () => {};
      },
    });
    const model = (title_model: State['title_model'], bytes = 0) => {
      act(() => { take({ kind: 'State', is: { ...EMPTY, title_model, title_download_bytes: bytes } }); });
    };
    const press = (name: string) => fireEvent.click(screen.getByRole('button', { name }));
    render(<SettingsPage section="general" />);
    expect(screen.getByText('Qwen3-0.6B')).toBeTruthy();
    expect(document.querySelector('.title-model-icon .model-mark[data-model="qwen"]')).toBeTruthy();
    expect(document.querySelector('.title-model-icon .tabler-icon-sparkles')).toBeNull();
    expect(screen.getByText(/Hugging Face.*347 MB/)).toBeTruthy();
    expect(screen.getByText('Titles use transcript excerpts on this Mac only.')).toBeTruthy();
    expect(screen.getByText('Manual by default')).toBeTruthy();
    expect(sent).toEqual([]);
    press('Download Model');
    expect(sent.pop()).toEqual({ do: 'DownloadTitleModel' });
    model('Downloading');
    expect(screen.getByText('Connecting…')).toBeTruthy();
    const bar = screen.getByRole('progressbar', { name: 'Downloading…' });
    expect(bar.hasAttribute('value')).toBe(false);
    model('Downloading', 173_437_088);
    expect(bar.getAttribute('value')).toBe('173437088');
    expect(bar.getAttribute('max')).toBe('346874175');
    expect(screen.getByText(/50%/)).toBeTruthy();
    model('Downloading', 346_874_174);
    expect(screen.getByText(/99%/)).toBeTruthy();
    model('Downloading', 346_874_175);
    expect(screen.getByText('Preparing model…')).toBeTruthy();
    expect(screen.queryByRole('group', { name: 'Automatic titles' })).toBeNull();
    press('Cancel');
    expect(sent.pop()).toEqual({ do: 'CancelTitleDownload' });
    model('Failed');
    expect(screen.getByText('Couldn’t download the model.')).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Remove Model' })).toBeNull();
    press('Clear Files');
    expect(sent).toEqual([]);
    press('Confirm Removal');
    expect(sent.pop()).toEqual({ do: 'RemoveTitleModel' });
    press('Retry');
    expect(sent.pop()).toEqual({ do: 'DownloadTitleModel' });
    model('Downloading');
    expect(screen.getByText('Connecting…')).toBeTruthy();
    model('Manual');
    expect(screen.getByText('Installed')).toBeTruthy();
    expect(screen.queryByRole('progressbar')).toBeNull();
    expect(screen.queryByText(/Hugging Face/)).toBeNull();
    expect(sent).toEqual([]);
    const auto = within(screen.getByRole('group', { name: 'Automatic titles' }));
    expect(auto.getByRole('button', { name: 'Off' }).getAttribute('aria-pressed')).toBe('true');
    model('Ready');
    expect(auto.getByRole('button', { name: 'On' }).getAttribute('aria-pressed')).toBe('true');
    press('Off');
    expect(sent.pop()).toEqual({ do: 'SetAutoTitles', enabled: false });
    model('Manual');
    expect(auto.getByRole('button', { name: 'Off' }).getAttribute('aria-pressed')).toBe('true');
    press('On');
    expect(sent.pop()).toEqual({ do: 'SetAutoTitles', enabled: true });
    press('Remove Model');
    expect(sent).toEqual([]);
    press('Confirm Removal');
    expect(sent.pop()).toEqual({ do: 'RemoveTitleModel' });
    model('Missing');
    expect(screen.queryByRole('group', { name: 'Automatic titles' })).toBeNull();
    model('Unsupported');
    expect(screen.queryByRole('button', { name: 'Download Model' })).toBeNull();
    expect(screen.getByText('Requires a Mac with Apple silicon and macOS 14 or later.')).toBeTruthy();
  });

  it('keeps the ZIP available after the notice and warns when logs are missing', () => {
    const file = {
      name: 'ZuTalk-20261212-172500-000Z.zip',
      bytes: 12345,
      report: {
        created_ms: 1797067500000, log_files: 0, first_ms: null, last_ms: null, events: 0,
        skipped: 0, incomplete: false, link_changes: 0, caption_gaps: 0, refine_failures: 0, timeline: null,
      },
    };
    const state: State = { ...EMPTY, diagnostics: { is: 'Ready', file } };
    take({ kind: 'State', is: state });
    const { rerender } = render(<SettingsPage section="system" />);
    expect(screen.getByText(file.name)).toBeTruthy();
    expect(screen.getByText('No logs in this file.')).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Copy File' })).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Save As…' })).toBeTruthy();
    rerender(<SettingsPage section="account" />);
    rerender(<SettingsPage section="system" />);
    expect(screen.getByText(file.name)).toBeTruthy();
    act(() => take({ kind: 'State', is: { ...state, diagnostics: { is: 'Preparing' } } }));
    expect(screen.queryByText(file.name)).toBeNull();
    expect(screen.getByRole('button', { name: 'Preparing…' }).hasAttribute('disabled')).toBe(true);
    act(() => take({ kind: 'State', is: { ...state, diagnostics: { is: 'Failed' } } }));
    expect(screen.getByRole('button', { name: 'Try Again' })).toBeTruthy();
  });

  it('submits and clears OwnKey immediately, sets 30-day retention, switches theme/language, exports diagnostics, and opts out of error reporting', async () => {
    const sent: Command[] = [];
    const state: State = {
      ...EMPTY,
      keys: [
        ['soniox', 'Nowhere'],
        ['openrouter', 'Granted'],
      ],
      left: 3_600_000,
      update: '0.9.5',
      setup: { ...EMPTY.setup, keep: null, language: 'en' },
    };

    const bus: Bus = {
      async send(cmd) {
        sent.push(cmd);
      },
      async query(q): Promise<QueryReply> {
        if (q.view === 'Topics') {
          return {
            version: 1,
            value: {
              view: 'Topics',
              data: [
                {
                  id: 'always',
                  name: '',
                  domain: '',
                  pinned: true,
                  terms_count: 2,
                  size_chars: 40,
                  updated_at: 1_760_000_000_000,
                },
                {
                  id: 'b00c10b0',
                  name: 'Book club',
                  domain: 'Literature',
                  pinned: false,
                  terms_count: 3,
                  size_chars: 180,
                  updated_at: 1_760_001_000_000,
                },
              ],
            },
          };
        }
        return { version: 1, value: { view: 'Outbound', data: { rows: [], total: 0 } } };
      },
      listen(on: (e: Event) => void) {
        on({ kind: 'State', is: state });
        return () => {};
      },
    };

    stopBus = startBus(bus);
    render(<SettingsPage />);

    const sonioxInput = screen.getByLabelText('Soniox key') as HTMLInputElement;
    fireEvent.change(sonioxInput, { target: { value: 'sk-secret-test-key' } });
    expect(sonioxInput.value).toBe('sk-secret-test-key');
    fireEvent.submit(sonioxInput.closest('form')!);
    expect(sent).toContainEqual({ do: 'OwnKey', service: 'soniox', key: 'sk-secret-test-key' });
    expect(sonioxInput.value).toBe('');

    // 4-option retention: click 30 days -> confirms shortening -> Command::Setup with keep: 30
    fireEvent.click(screen.getByRole('button', { name: '30 days' }));
    fireEvent.click(screen.getByRole('button', { name: 'Audio retention?' }));
    expect(sent).toContainEqual({
      do: 'Setup',
      setup: expect.objectContaining({ keep: 30 }),
    });

    const quality = screen.getByRole('group', { name: 'Recording quality' });
    expect(within(quality).getByRole('button', { name: 'Meeting' }).getAttribute('aria-pressed')).toBe('true');
    expect(screen.getByText(/Suited to transcription, about 15 MB an hour\. Applies from the next recording/)).toBeTruthy();
    fireEvent.click(within(quality).getByRole('button', { name: 'Master' }));
    expect(sent).toContainEqual({ do: 'Setup', setup: expect.objectContaining({ quality: 'Master' }) });

    // Switch theme to dark -> updates themeSource & resolvedThemeSource
    fireEvent.click(screen.getByRole('button', { name: 'Dark' }));
    expect(themeSource.getSnapshot()).toBe('dark');
    expect(resolvedThemeSource.getSnapshot()).toBe('dark');

    // Switch UI language -> Command::Setup with language: 'zh-Hans'
    const langSelect = screen.getByRole('combobox', { name: 'App language' });
    const user = userEvent.setup();
    langSelect.focus();
    await user.keyboard('{ArrowDown}');
    expect(screen.getByRole('listbox')).toBeTruthy();
    await user.keyboard('{End}{Escape}');
    await waitFor(() => expect(screen.queryByRole('listbox')).toBeNull());
    await waitFor(() => expect(document.activeElement).toBe(langSelect));
    await user.keyboard('{Enter}');
    await screen.findByRole('listbox');
    await waitFor(() => expect(document.activeElement?.getAttribute('role')).toBe('option'));
    await user.keyboard('{Home}');
    await waitFor(() => expect(document.activeElement?.textContent).toContain('System language'));
    await user.keyboard('{End}');
    await waitFor(() => expect(document.activeElement?.textContent).toContain('中文'));
    await user.keyboard('{Enter}');
    expect(sent).toContainEqual({
      do: 'Setup',
      setup: expect.objectContaining({ language: 'zh-Hans' }),
    });

    // Export diagnostics -> Command::Diagnose
    fireEvent.click(screen.getByRole('button', { name: 'Export diagnostics' }));
    expect(sent).toContainEqual({ do: 'Diagnose' });

    expect(screen.queryByText('Runtime health overlay')).toBeNull();
    const reporting = screen.getByRole('switch', { name: 'Help improve ZuTalk' });
    expect(reporting.getAttribute('aria-checked')).toBe('true');
    fireEvent.click(reporting);
    expect(sent).toContainEqual({
      do: 'Setup',
      setup: expect.objectContaining({ error_reporting: false, telemetry_consent_v: 2 }),
    });

    // Knowledge base entry card shows topic count and navigates to Knowledge page
    await waitFor(() => expect(screen.getByText('2 topics')).toBeTruthy());
    fireEvent.click(screen.getByRole('button', { name: 'Open knowledge base' }));
    expect(routeSource.getSnapshot()).toEqual({ page: 'knowledge' });
  });

  it('settings_shows_balance_and_daily_service_counts_and_refreshes', () => {
    const sent: Command[] = [];
    const state: State = {
      ...EMPTY,
      me: 'did:zu:7kq2mxw4abcdef1234f9a',
      handle: 'demo.zuzalu.ink',
      left: 3_600_000,
      setup: { ...EMPTY.setup, shown: ['zh', 'en'] },
      quota: {
        resets_at: Date.UTC(2036, 10, 27, 0, 0, 0),
        services: [
          { service: 'soniox', used: 6, limit: 40, remaining: 34 },
          { service: 'soniox', used: 1, limit: 1_000_001, remaining: 1_000_000 },
          { service: 'openrouter', used: 4, limit: 30, remaining: 26 },
        ],
      },
    };
    const bus: Bus = {
      async send(cmd) {
        sent.push(cmd);
      },
      async query(): Promise<QueryReply> {
        return { version: 1, value: { view: 'Glossary', data: [] } };
      },
      listen(on) {
        on({ kind: 'State', is: state });
        return () => {};
      },
    };

    stopBus = startBus(bus);
    const { container } = render(<SettingsPage />);

    expect(screen.getByText('@demo.zuzalu.ink')).toBeTruthy();
    expect(screen.getByText('did:zu:7kq2mxw4…f9a')).toBeTruthy();
    expect(screen.getByText('Resets monthly')).toBeTruthy();
    expect(screen.getByText('1 caption stream')).toBeTruthy();
    expect(screen.getByText('20:00:00 left')).toBeTruthy();
    expect(container.querySelector('.quota-grid')).toBeNull();
    expect(screen.getByText('Used today: 6 · Remaining: 34')).toBeTruthy();
    expect(screen.getByText('Used today: 4 · Remaining: 26')).toBeTruthy();
    expect(screen.queryByText(/Remaining: 1000000/)).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
    expect(sent).toContainEqual({ do: 'RefreshQuota' });

    fireEvent.click(screen.getByRole('button', { name: 'Sign out' }));
    expect(sent).not.toContainEqual({ do: 'SignOut' });
    fireEvent.click(screen.getByRole('button', { name: 'Sign out?' }));
    expect(sent).toContainEqual({ do: 'SignOut' });
  });

  it('distinguishes a timed grant and a temporary hold from the monthly balance', () => {
    const state: State = {
      ...EMPTY, me: 'did:zu:test', left: 360_000,
      setup: { ...EMPTY.setup, shown: ['en'] },
      quota: { resets_at: 1, services: [], monthly_left: 180_000, grant_left: 180_000, held_micros: 90_000, grant_expires_at: Date.UTC(2036, 1, 1) },
    };
    stopBus = startBus({
      async send() {},
      async query(): Promise<QueryReply> { return { version: 1, value: { view: 'Glossary', data: [] } }; },
      listen(on) { on({ kind: 'State', is: state }); return () => {}; },
    });
    render(<SettingsPage />);
    expect(screen.getByText(/Monthly.*1:00:00.*Extra.*1:00:00/)).toBeTruthy();
    expect(screen.getByText(/Next grant expiry/)).toBeTruthy();
    expect(screen.getByText(/Reserved.*30:00/)).toBeTruthy();
    expect(screen.queryByText('Resets monthly')).toBeNull();
  });

  it('settings_shows_loading_when_balance_is_null_even_if_quota_snapshot_arrives', () => {
    const state: State = {
      ...EMPTY,
      me: 'did:zu:7kq2mxw4abcdef1234f9a',
      handle: 'demo.zuzalu.ink',
      left: null,
      quota: {
        resets_at: Date.UTC(2026, 10, 27, 0, 0, 0),
        services: [
          { service: 'soniox', used: 40, limit: 40, remaining: 0 },
          { service: 'openrouter', used: 2, limit: 30, remaining: 28 },
        ],
      },
    };
    const bus: Bus = {
      async send() {},
      async query(): Promise<QueryReply> {
        return { version: 1, value: { view: 'Glossary', data: [] } };
      },
      listen(on) {
        on({ kind: 'State', is: state });
        return () => {};
      },
    };

    stopBus = startBus(bus);
    const { container } = render(<SettingsPage />);

    expect(container.querySelector('.quota-grid')).toBeNull();
    expect(screen.queryByText(/Used up today/i)).toBeNull();
    expect(screen.getByText(/Community quota not loaded yet/i)).toBeTruthy();
  });

  it('reports an exhausted balance once and leaves advanced keys behind one disclosure', () => {
    const state: State = {
      ...EMPTY,
      me: 'did:zu:7kq2mxw4abcdef1234f9a',
      handle: 'demo.zuzalu.ink',
      left: 0,
      quota: null,
      keys: [
        ['soniox', 'Granted'],
        ['openrouter', 'Granted'],
      ],
    };
    const bus: Bus = {
      async send() {},
      async query(): Promise<QueryReply> {
        return { version: 1, value: { view: 'Glossary', data: [] } };
      },
      listen(on) {
        on({ kind: 'State', is: state });
        return () => {};
      },
    };

    stopBus = startBus(bus);
    render(<SettingsPage section="quota" />);

    expect(screen.queryByText(/not loaded yet/i)).toBeNull();
    expect(screen.getAllByText('No caption quota available')).toHaveLength(1);
    expect(screen.queryByText('Quota used up')).toBeNull();
    expect(screen.queryByText('0:00 left')).toBeNull();
    const keys = screen.getByText('API keys').closest('details');
    expect(keys?.open).toBe(false);
    fireEvent.click(screen.getByText('API keys'));
    expect(keys?.open).toBe(true);
    expect(screen.getByLabelText('Soniox key')).toBeTruthy();
    expect(screen.queryByText('Granted')).toBeNull();
    expect(screen.getAllByText('Not set')).toHaveLength(2);
  });

  it('hides Granted own-key badges when balance is unloaded or a service hits its daily cap', () => {
    const resetsAt = Date.UTC(2026, 10, 27, 0, 0, 0);
    const nowMs = resetsAt - 3_600_000;
    const baseState: State = {
      ...EMPTY,
      me: 'did:zu:7kq2mxw4abcdef1234f9a',
      handle: 'demo.zuzalu.ink',
      left: null,
      quota: null,
      keys: [
        ['soniox', 'Granted'],
        ['openrouter', 'Granted'],
      ],
    };
    stopBus = startBus({
      async send() {},
      listen(on) {
        on({ kind: 'State', is: baseState });
        return () => {};
      },
    });

    render(<SettingsPage section="quota" nowMs={nowMs} />);
    fireEvent.click(screen.getByText('API keys'));

    const sonioxRow = screen.getByLabelText('Soniox key').closest('form')!;
    const openRouterRow = screen.getByLabelText('OpenRouter key').closest('form')!;
    expect(sonioxRow.querySelector('.key-provider [data-model="soniox"]')).toBeTruthy();
    expect(sonioxRow.querySelector('.key-provider .tabler-icon-waveform')).toBeNull();
    expect(within(sonioxRow).getByText('Soniox')).toBeTruthy();
    expect(openRouterRow.querySelector('.key-provider [data-model="openrouter"]')).toBeTruthy();
    expect(screen.queryByText('Granted')).toBeNull();
    expect(within(sonioxRow).getByText('Waiting for quota')).toBeTruthy();
    expect(within(openRouterRow).getByText('Waiting for quota')).toBeTruthy();
    expect(screen.queryByText('Not set')).toBeNull();

    act(() => {
      take({
        kind: 'State',
        is: {
          ...baseState,
          left: 3_600_000,
          quota: {
            resets_at: resetsAt,
            services: [
              { service: 'soniox', used: 40, limit: 40, remaining: 0 },
              { service: 'openrouter', used: 2, limit: 30, remaining: 28 },
            ],
          },
        },
      });
    });

    expect(within(sonioxRow).getByText('Not set')).toBeTruthy();
    expect(within(sonioxRow).queryByText('Granted')).toBeNull();
    expect(within(openRouterRow).getByText('Granted')).toBeTruthy();
    expect(within(openRouterRow).queryByText('Not set')).toBeNull();
  });

  it('settings_highlights_low_community_quota_under_30_minutes_as_warn_tag', () => {
    const state: State = {
      ...EMPTY,
      me: 'did:zu:7kq2mxw4abcdef1234f9a',
      left: 18 * 60 * 50,
      keys: [
        ['soniox', 'Granted'],
        ['openrouter', 'Granted'],
      ],
    };
    const bus: Bus = {
      async send() {},
      async query(): Promise<QueryReply> {
        return { version: 1, value: { view: 'Glossary', data: [] } };
      },
      listen(on) {
        on({ kind: 'State', is: state });
        return () => {};
      },
    };

    stopBus = startBus(bus);
    render(<SettingsPage />);

    const badge = screen.getByText('18m left');
    expect(badge.className).toContain('warn');
  });

  it('settings_shows_local_adoption_banner_and_two_step_discard', () => {
    const sent: Command[] = [];
    const state: State = {
      ...EMPTY,
      me: 'did:zu:7kq2mxw4abcdef1234f9a',
      handle: 'demo.zuzalu.ink',
      local_shelf: { recordings: 3, adopted: true },
    };
    const bus: Bus = {
      async send(cmd) {
        sent.push(cmd);
      },
      async query(): Promise<QueryReply> {
        return { version: 1, value: { view: 'Glossary', data: [] } };
      },
      listen(on) {
        on({ kind: 'State', is: state });
        return () => {};
      },
    };

    stopBus = startBus(bus);
    render(<SettingsPage />);

    expect(screen.getByText(/3 local recordings were copied to your identity/i)).toBeTruthy();

    // First click arms InlineConfirm without dispatching DiscardLocal yet.
    fireEvent.click(screen.getByRole('button', { name: 'Remove local backup' }));
    expect(sent).toHaveLength(0);
    const confirmBtn = screen.getByRole('button', { name: 'Confirm remove backup' });
    expect(confirmBtn).toBeTruthy();

    // Second click dispatches DiscardLocal.
    fireEvent.click(confirmBtn);
    expect(sent).toContainEqual({ do: 'DiscardLocal' });
  });

  it('settings_signed_out_offers_on_demand_identity_and_quota_prompt', () => {
    const sent: Command[] = [];
    const state: State = {
      ...EMPTY,
      me: null,
      keys: [
        ['soniox', 'Own'],
        ['openrouter', 'Nowhere'],
      ],
    };
    const bus: Bus = {
      async send(cmd) {
        sent.push(cmd);
      },
      async query(): Promise<QueryReply> {
        return { version: 1, value: { view: 'Glossary', data: [] } };
      },
      listen(on) {
        on({ kind: 'State', is: state });
        return () => {};
      },
    };

    stopBus = startBus(bus);
    render(<SettingsPage />);

    expect(screen.getByText('Local only')).toBeTruthy();
    expect(screen.getByText('Sign in to view and use your community quota.')).toBeTruthy();
    expect(screen.getByText('Saved keys take priority over community credit.')).toBeTruthy();

    // Clicking identity entry opens IdentitySheet on demand.
    fireEvent.click(screen.getByRole('button', { name: 'Create identity' }));
    expect(identitySheetSource.getSnapshot()).toBe('create');

    // Own keys still work while signed out: save clears input, remove clears key.
    const openrouterInput = screen.getByLabelText('OpenRouter key') as HTMLInputElement;
    fireEvent.change(openrouterInput, { target: { value: 'or-test-key' } });
    fireEvent.submit(openrouterInput.closest('form')!);
    expect(sent).toContainEqual({ do: 'OwnKey', service: 'openrouter', key: 'or-test-key' });
    expect(openrouterInput.value).toBe('');

    fireEvent.click(screen.getByRole('button', { name: 'Remove' }));
    expect(sent).toContainEqual({ do: 'OwnKey', service: 'soniox', key: null });
  });

  it('settings_always_shows_version_manual_check_downloading_and_recording_guard', () => {
    const sent: Command[] = [];
    let emit: (e: Event) => void = () => {};
    const initial: State = {
      ...EMPTY,
      version: '0.9.5',
      update: null,
      update_status: { is: 'Idle' },
    };
    const bus: Bus = {
      async send(cmd) {
        sent.push(cmd);
      },
      async query(): Promise<QueryReply> {
        return { version: 1, value: { view: 'Glossary', data: [] } };
      },
      listen(on) {
        emit = on;
        on({ kind: 'State', is: initial });
        return () => {};
      },
    };

    stopBus = startBus(bus);
    render(<SettingsPage />);

    // Always visible even when no update is available
    expect(screen.getByText('Version & updates')).toBeTruthy();
    expect(screen.getByText('Current version v0.9.5')).toBeTruthy();
    const checkBtn = screen.getByRole('button', { name: 'Check for updates' }) as HTMLButtonElement;
    expect(checkBtn.disabled).toBe(false);
    fireEvent.click(checkBtn);
    expect(sent).toContainEqual({ do: 'CheckUpdate' });

    // Checking -> button disabled with progress label
    act(() => {
      emit({
        kind: 'State',
        is: { ...initial, update_status: { is: 'Checking' } },
      });
    });
    expect(
      (screen.getByRole('button', { name: 'Checking for updates…' }) as HTMLButtonElement).disabled,
    ).toBe(true);

    // Downloading -> shows incoming version and progress
    act(() => {
      emit({
        kind: 'State',
        is: { ...initial, update_status: { is: 'Downloading', version: '0.9.6' } },
      });
    });
    expect(screen.getByText('Downloading version 0.9.6…')).toBeTruthy();
    expect(screen.getByRole('progressbar')).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Checking for updates…' })).toBeNull();

    // UpToDate -> shows confirmation and re-enables Check for updates
    act(() => {
      emit({
        kind: 'State',
        is: { ...initial, update_status: { is: 'UpToDate' } },
      });
    });
    expect(screen.getByText('Up to date')).toBeTruthy();
    expect(
      (screen.getByRole('button', { name: 'Check for updates' }) as HTMLButtonElement).disabled,
    ).toBe(false);

    // Ready while recording -> section stays visible, Update button is disabled with clear copy
    act(() => {
      emit({
        kind: 'Signal',
        is: {
          seq: 1,
          signal: {
            of: 'Session',
            is: {
              id: 'rec-live',
              started: Date.now(),
              status: { is: 'Recording' },
              outbound: false,
              viewers: 0,
              event_title: null,
            },
          },
        },
      });
      emit({
        kind: 'State',
        is: {
          ...initial,
          update: '0.9.6',
          update_status: { is: 'Ready', version: '0.9.6' },
        },
      });
      flushPendingSignals();
    });
    expect(screen.getByText('Current version v0.9.5')).toBeTruthy();
    expect(screen.getByText('Version 0.9.6 is ready — finish recording to update')).toBeTruthy();
    const updateWhileRec = screen.getByRole('button', { name: 'Restart to update to 0.9.6' }) as HTMLButtonElement;
    expect(updateWhileRec.disabled).toBe(true);

    // Once recording stops -> Update button enables and dispatches Command::Update
    act(() => {
      emit({
        kind: 'Signal',
        is: { seq: 2, signal: { of: 'Session', is: null } },
      });
      flushPendingSignals();
    });
    expect(screen.getByText('Version 0.9.6 is ready')).toBeTruthy();
    const updateReady = screen.getByRole('button', { name: 'Restart to update to 0.9.6' }) as HTMLButtonElement;
    expect(updateReady.disabled).toBe(false);

    act(() => {
      emit({
        kind: 'Signal',
        is: {
          seq: 3,
          signal: {
            of: 'Progress',
            is: {
              ...EMPTY_PROGRESS,
              imports: [{ id: 'imp-1', step: 'decoding', done: 1, of: 2 }],
            },
          },
        },
      });
      flushPendingSignals();
    });
    expect(screen.getByText('Version 0.9.6 is ready — finish importing to update')).toBeTruthy();
    expect((screen.getByRole('button', { name: 'Restart to update to 0.9.6' }) as HTMLButtonElement).disabled).toBe(true);

    act(() => {
      emit({
        kind: 'Signal',
        is: { seq: 4, signal: { of: 'Progress', is: EMPTY_PROGRESS } },
      });
      flushPendingSignals();
    });
    const ready = { ...initial, update: '0.9.6', update_status: { is: 'Ready' as const, version: '0.9.6' } };
    act(() => emit({ kind: 'State', is: { ...ready, restart_busy: true } }));
    expect(screen.getByText('Finish hosting and background tasks before updating.')).toBeTruthy();
    expect((screen.getByRole('button', { name: 'Restart to update to 0.9.6' }) as HTMLButtonElement).disabled).toBe(true);
    act(() => emit({ kind: 'State', is: ready }));
    const updateUnblocked = screen.getByRole('button', { name: 'Restart to update to 0.9.6' }) as HTMLButtonElement;
    expect(updateUnblocked.disabled).toBe(false);
    fireEvent.click(updateUnblocked);
    expect(sent).toContainEqual({ do: 'Update' });
    act(() => emit({ kind: 'State', is: { ...ready, update_status: { is: 'Installing' } } }));
    const installing = screen.getByRole('button', { name: 'Installing an update' }) as HTMLButtonElement;
    expect(installing.disabled).toBe(true);
    fireEvent.click(installing);
    expect(sent.filter(c => c.do === 'Update')).toHaveLength(1);
  });

  it('library_renders_import_pill_and_multi_slot_importing_refining_row_tags', async () => {
    const onImport = vi.fn();
    const rows: LibraryRow[] = [
      { ...makeRow(1), id: 'imp-a', draft: true },
      { ...makeRow(2), id: 'ref-b', draft: true },
      { ...makeRow(3), id: 'done-c', draft: false },
      { ...makeRow(4), id: 'check-d', draft: true, refine_failed: 'transcription.uncertain' },
    ];
    render(
      <LibraryView
        summary={{ total: 4, months: [{ month: '2026-11', count: 4 }] }}
        activeMonth="2026-11"
        rows={rows}
        progress={{
          ...EMPTY_PROGRESS,
          imports: [{ id: 'imp-a', step: 'decoding', done: 1, of: 2 }],
          refines: [{ id: 'ref-b', step: 'transcribing', done: 2, of: 5 }],
        }}
        hasMore={false}
        loading={false}
        filter={{ draft_only: false, audio_only: false, filed_only: false, language: null, tag: null }}
        languages={['en', 'zh']}
        searchText=""
        searchHits={null}
        tzOffsetMin={0}
        onImport={onImport}
        onSearchChange={vi.fn()}
        onFilterChange={vi.fn()}
        onSelectMonth={vi.fn()}
        onLoadMore={vi.fn()}
        onOpenRecording={vi.fn()}
        onRemoveRecording={vi.fn()}
      />,
    );

    const importPill = screen.getByRole('button', { name: 'Import' }) as HTMLButtonElement;
    expect(importPill.disabled).toBe(false);
    fireEvent.click(importPill);
    expect(onImport).toHaveBeenCalledTimes(1);

    await waitFor(() => {
      expect(screen.getByText('Importing')).toBeTruthy();
      expect(screen.getByText('Refining')).toBeTruthy();
      expect(screen.getByText('Unconfirmed')).toBeTruthy();
    });
  });

  it('settings_converts_micro_dollar_balance_dynamically_between_one_and_three_lanes', () => {
    expect(captionLanesFor(['zh'])).toBe(1);
    expect(captionLanesFor(['zh', 'en'])).toBe(1);
    expect(captionLanesFor(['zh', 'en', 'th'])).toBe(3);
    expect(captionLanesFor(['zh', 'en', 'th', 'ja'])).toBe(3);
    expect(quotaRemainingMs(3_600_000, ['zh', 'en'])).toBe(72_000_000);
    expect(quotaRemainingMs(3_600_000, ['zh', 'en'], 125)).toBe(28_800_000);
    expect(quotaRemainingMs(3_600_000, ['zh', 'en', 'th'], 125)).toBe(9_600_000);
    expect(quotaRemainingMs(374, ['zh', 'en', 'th', 'de'], 125)).toBe(0);
    expect(quotaRemainingMs(3_600_000, ['zh', 'en', 'th'])).toBe(24_000_000);
    let emit: (e: Event) => void = () => {};
    const initial: State = {
      ...EMPTY,
      me: 'did:zu:7kq2mxw4abcdef1234f9a',
      handle: 'demo.zuzalu.ink',
      left: 3_600_000,
      setup: {
        ...EMPTY.setup,
        shown: ['zh', 'en'],
      },
      quota: {
        resets_at: Date.UTC(2026, 11, 4, 0, 0, 0),
        services: [
          { service: 'soniox', used: 0, limit: 40, remaining: 40 },
          { service: 'openrouter', used: 0, limit: 120, remaining: 120 },
        ],
      },
    };
    const bus: Bus = {
      async send() {},
      async query(): Promise<QueryReply> {
        return { version: 1, value: { view: 'Glossary', data: [] } };
      },
      listen(on) {
        emit = on;
        on({ kind: 'State', is: initial });
        return () => {};
      },
    };

    stopBus = startBus(bus);
    render(<SettingsPage section="quota" />);

    expect(screen.getByText('Resets monthly')).toBeTruthy();
    expect(screen.getByText('1 caption stream')).toBeTruthy();
    expect(screen.getByText('20:00:00 left')).toBeTruthy();

    act(() => {
      emit({
        kind: 'State',
        is: {
          ...initial,
          setup: {
            ...initial.setup,
            shown: ['zh', 'en', 'th'],
          },
        },
      });
    });

    expect(screen.getByText('3 caption streams')).toBeTruthy();
    expect(screen.getByText('6:40:00 left')).toBeTruthy();

    act(() => {
      emit({
        kind: 'State',
        is: {
          ...initial,
          setup: {
            ...initial.setup,
            shown: ['zh', 'en', 'th', 'ja'],
          },
        },
      });
    });

    expect(screen.getByText('3 caption streams')).toBeTruthy();
    expect(screen.getByText('6:40:00 left')).toBeTruthy();
  });

  it('allows filtering LibraryView by any language via searchable LanguagePickerMenu with keyboard nav and Escape dismissal', () => {
    const onFilterChange = vi.fn();
    render(
      <LibraryView
        summary={{ total: 1, months: [{ month: '2026-11', count: 1 }] }}
        activeMonth="2026-11"
        rows={[makeRow(0)]}
        hasMore={false}
        loading={false}
        filter={{ draft_only: false, audio_only: false, filed_only: false, language: null, tag: null }}
        languages={['zh', 'en', 'th', 'fr', 'de', 'es', 'ja', 'ko', 'vi', 'ar', 'ru']}
        searchText=""
        searchHits={null}
        tzOffsetMin={0}
        onSearchChange={vi.fn()}
        onFilterChange={onFilterChange}
        onSelectMonth={vi.fn()}
        onLoadMore={vi.fn()}
        onOpenRecording={vi.fn()}
        onRemoveRecording={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: 'Add to Language' }));
    const searchInput = screen.getByRole('combobox', { name: 'Language' });
    expect(document.activeElement).toBe(searchInput);

    fireEvent.keyDown(searchInput, { key: 'Escape', isComposing: true });
    expect(screen.getByRole('listbox')).toBeTruthy();
    fireEvent.change(searchInput, { target: { value: 'zzzzzz' } });
    expect(screen.getByText('No matching languages')).toBeTruthy();
    expect(searchInput.hasAttribute('aria-activedescendant')).toBe(false);
    fireEvent.change(searchInput, { target: { value: '' } });
    fireEvent.keyDown(searchInput, { key: 'ArrowDown' });
    expect(searchInput.getAttribute('aria-activedescendant')).toBe(screen.getAllByRole('option')[1]!.id);
    fireEvent.change(searchInput, { target: { value: 'ja' } });
    fireEvent.keyDown(searchInput, { key: 'Enter' });
    expect(onFilterChange).toHaveBeenCalledWith(expect.objectContaining({ language: 'ja' }));

    fireEvent.click(screen.getByRole('button', { name: 'Add to Language' }));
    expect(screen.getByRole('listbox')).toBeTruthy();
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByRole('listbox')).toBeNull();
    expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Add to Language' }));
  });
});

describe('diagnostic file handoff', () => {
  const file: DiagnosticFile = {
    name: 'ZuTalk-20261212-172500-000Z.zip',
    bytes: 4321,
    report: {
      created_ms: 1797096300000, log_files: 2, first_ms: 1500, last_ms: 7000, events: 16,
      skipped: 1, incomplete: true, link_changes: 7, caption_gaps: 2, refine_failures: 3,
      timeline: {
        included: 16, omitted: 7,
        recent: [
          { t_ms: 2000, lane: 0, kind: 'Reconnecting', why: 'offline', gap_ms: null },
          { t_ms: 4200, lane: 0, kind: 'Gap', why: 'offline', gap_ms: 2200 },
          { t_ms: 4200, lane: 0, kind: 'Restored', why: null, gap_ms: null },
          { t_ms: 6900, lane: null, kind: 'RefineFailed', why: 'keys.async_refused', gap_ms: null },
        ],
      },
    },
  };

  function overlay() {
    return render(<HealthOverlay open diagnostics={{ is: 'Ready', file }} water={null} stats={null}
      onClose={vi.fn()} onDiagnose={vi.fn()} />);
  }

  const invoke = vi.fn();

  beforeEach(() => {
    invoke.mockReset().mockResolvedValue(true);
    vi.stubGlobal('__TAURI_INTERNALS__', { invoke });
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('previews recent faults and recoveries in order with times and the archive limit', () => {
    overlay();
    fireEvent.click(screen.getByText('View Contents'));
    const rows = within(screen.getByRole('list', { name: 'Recent events' })).getAllByRole('listitem');
    expect(rows.map((r) => r.querySelector('time')?.dateTime)).toEqual(
      [2000, 4200, 4200, 6900].map((ms) => new Date(ms).toISOString()),
    );
    expect(rows[0].textContent).toContain('Reconnecting');
    expect(rows[0].textContent?.match(/offline/gi)).toHaveLength(1);
    expect(rows[1].textContent).toContain('2.2 sec');
    expect(rows[2].textContent).toContain('Connection restored');
    expect(rows[3].textContent).toContain('keys.async_refused');
    expect(screen.getByText(/7 earlier events omitted/)).toBeTruthy();
  });

  it('starts a single native drag only after a primary pointer crosses the threshold', async () => {
    overlay();
    const drag = screen.getByText(file.name).closest('.diagnostic-drag') as HTMLElement;
    drag.setPointerCapture = vi.fn();
    drag.releasePointerCapture = vi.fn();
    function pointer(type: string, clientX: number) {
      const event = new MouseEvent(type, { bubbles: true, cancelable: true, buttons: 1, clientX });
      fireEvent(drag, Object.assign(event, { pointerId: 1, isPrimary: true }));
    }
    pointer('pointerdown', 0);
    pointer('pointermove', 3);
    pointer('pointercancel', 3);
    pointer('pointermove', 30);
    expect(invoke).not.toHaveBeenCalled();
    pointer('pointerdown', 0);
    pointer('pointermove', 6);
    pointer('pointermove', 24);
    expect(invoke.mock.calls).toEqual([['diagnostic_file', { stamp: file.report.created_ms, action: 'drag' }, undefined]]);
    await waitFor(() => expect(screen.getByText('Copy File').closest('button')?.disabled).toBe(false));
  });

  it('shows the actual counts, copies a file reference and handles a missing file', async () => {
    overlay();
    expect(screen.getByText('Some log entries are missing.')).toBeTruthy();
    fireEvent.click(screen.getByText('View Contents'));
    expect(screen.getByText('Connection changes 7 · Caption gaps 2 · Refinement failures 3')).toBeTruthy();
    fireEvent.click(screen.getByText('Copy File'));
    expect(await screen.findByText('Copied')).toBeTruthy();
    expect(invoke).toHaveBeenCalledWith('diagnostic_file', { stamp: file.report.created_ms, action: 'copy' }, undefined);
    invoke.mockRejectedValueOnce('diagnose.missing');
    fireEvent.click(screen.getByText('Save As…'));
    expect((await screen.findByRole('alert')).textContent).toContain('Export diagnostics again');
    expect(screen.queryByText(file.name)).toBeNull();
    expect(screen.getByText('Export diagnostics')).toBeTruthy();
  });

  it('treats dialog cancellation as neutral and reports actual handoff failures', async () => {
    invoke.mockResolvedValueOnce(false);
    expect(await handoff(file, 'save')).toBeNull();
    expect(await handoff(file, 'save')).toBe('diagnostics.saved');
    for (const action of ['drag', 'copy', 'save'] as const) {
      invoke.mockRejectedValueOnce('diagnose.' + action);
      expect(await handoff(file, action)).toBe('code.diagnose.' + action);
    }
    vi.unstubAllGlobals();
    expect(await handoff(file, 'copy')).toBe('diagnostics.desktop');
  });

  it('keeps actions above the expanded timeline and dismisses duplicate success notices', () => {
    const onDismiss = vi.fn();
    overlay();
    render(<NoticeToast notices={[{ n: 5, at: 0, code: 'diagnose.done' }]} onUndo={vi.fn()}
      onDismiss={onDismiss} />);
    expect(screen.getAllByText('Diagnostics ready')).toHaveLength(1);
    expect(onDismiss).toHaveBeenCalledWith(5);
    const control = screen.getByRole('button', { name: 'View Contents' });
    fireEvent.click(control);
    expect(control.getAttribute('aria-expanded')).toBe('true');
    const list = screen.getByRole('list', { name: 'Recent events' });
    const copy = screen.getByRole('button', { name: 'Copy File' });
    expect(copy.compareDocumentPosition(list) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    fireEvent.click(control);
    expect(screen.queryByRole('list')).toBeNull();
  });

  it('returns to the file from a notice when the export finishes on another page', () => {
    const onShowDiagnostics = vi.fn();
    const onDismiss = vi.fn();
    render(<NoticeToast notices={[{ n: 5, at: 0, code: 'diagnose.done' }]} onUndo={vi.fn()}
      onDismiss={onDismiss} onShowDiagnostics={onShowDiagnostics} />);
    fireEvent.click(screen.getByRole('button', { name: 'Diagnostics' }));
    expect(onDismiss).toHaveBeenCalledWith(5);
    expect(onShowDiagnostics).toHaveBeenCalledOnce();
  });

  it('omits the diagnostic ZIP in native and web drops without dropping accompanying recordings', () => {
    expect(importableDrops([file.name, 'tmp/' + file.name, 'C:\\Temp\\' + file.name, 'audio.wav'])).toEqual(['audio.wav']);
    expect(importableDrops([file.name])).toEqual([]);
  });
});
