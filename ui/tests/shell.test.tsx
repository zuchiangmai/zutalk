// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { emit } from '@tauri-apps/api/event';
import { clearMocks, mockIPC } from '@tauri-apps/api/mocks';
import type { Command } from '$proto/Command';
import type { From } from '$proto/From';
import type { Health } from '$proto/Health';
import type { LibraryRow } from '$proto/LibraryRow';
import type { LibrarySummary } from '$proto/LibrarySummary';
import type { Query } from '$proto/Query';
import type { QueryReply } from '$proto/QueryReply';
import type { RefineStatus } from '$proto/RefineStatus';
import type { Setup } from '$proto/Setup';
import type { Status } from '$proto/Status';
import type { Tally } from '$proto/Tally';
import type { Water } from '$proto/Water';
import { DEFAULT_CAPTION_PREFS, EMPTY } from '../dev/mock';
import {
  EMPTY_PROGRESS,
  flushPendingSignals,
  NOTICE_AUTO_DISMISS_MS,
  resetChannel,
  startBus,
  type NoticeItem,
} from '../src/bus/channel';
import { captionOutputsSource, connectCaptionOutputs } from '../src/bus/captionOutputs';
import { go, routeSource, type Route } from '../src/bus/route';
import { ui } from '../src/bus/words';
import { CONFIRM_ARM_TIMEOUT_MS, confirmStep, InlineConfirm } from '../src/ds/primitives';
import { healthView, keyFromView, refineStatusView, sessionStatusView } from '../src/ds/stateView';
import { SEARCH_DEBOUNCE_MS } from '../src/shell/CommandPalette';
import { CaptionScenesView } from '../src/pages/CaptionScenesPanel';
import { HealthOverlay } from '../src/shell/HealthOverlay';
import { NoticeToast } from '../src/shell/NoticeToast';
import { Shell } from '../src/shell/Shell';
import { groupRecentByDay, Sidebar } from '../src/shell/Sidebar';
import { installDomMocks } from './dom';

let restoreDom: () => void = () => {};

beforeEach(() => {
  restoreDom = installDomMocks();
  resetChannel();
  ui.lang = 'en';
});

afterEach(() => {
  cleanup();
  resetChannel();
  restoreDom();
  vi.useRealTimers();
});

describe('stateView exhaustive mappings', () => {
  it('maps all 5 Session Status variants cleanly', () => {
    const cases: [Status, string, string | undefined][] = [
      [{ is: 'Recording' }, 'status.Recording', undefined],
      [{ is: 'Paused' }, 'status.Paused', undefined],
      [{ is: 'AudioOnly', why: 'captions.no_key' }, 'status.AudioOnly', 'captions.no_key'],
      [{ is: 'Connecting' }, 'status.Connecting', undefined],
      [{ is: 'Behind' }, 'status.Behind', undefined],
    ];
    for (const [status, key, detail] of cases) {
      const view = sessionStatusView(status);
      expect(view.labelKey).toBe(key);
      expect(view.detailCode).toBe(detail);
    }
  });

  it('maps all 4 Health variants including reconnect affordance on Dead', () => {
    const cases: [Health, boolean, string | undefined][] = [
      [{ is: 'Live' }, false, undefined],
      [{ is: 'Slow' }, false, undefined],
      [{ is: 'Stalled', why: 'silent' }, false, 'silent'],
      [{ is: 'Dead', why: 'offline' }, true, 'offline'],
    ];
    for (const [h, canReconnect, whyCode] of cases) {
      const view = healthView(h);
      expect(view.canReconnect).toBe(canReconnect);
      expect(view.whyCode).toBe(whyCode);
    }
  });

  it('maps all 4 RefineStatus variants and respects audio availability', () => {
    const draftAudio = refineStatusView({ is: 'Draft', why: null }, true);
    expect(draftAudio).toMatchObject({ kind: 'draft', labelKey: 'refine.draft', canRefine: true });

    const draftNoAudio = refineStatusView({ is: 'Draft', why: null }, false);
    expect(draftNoAudio).toMatchObject({ kind: 'draft', labelKey: 'refine.no_audio', canRefine: false });

    const refining = refineStatusView({ is: 'Refining', step: 'translating', done: 2, of: 5 }, true);
    expect(refining).toMatchObject({ kind: 'refining', stepCode: 'translating', canRefine: false });

    const refined = refineStatusView({ is: 'Refined', take: 1 }, true);
    expect(refined).toMatchObject({ kind: 'refined', canRefine: false });

    const failed = refineStatusView({ is: 'Failed', code: 'keys.async_refused', at: 100 }, true);
    expect(failed).toMatchObject({
      kind: 'failed',
      detailCode: 'keys.async_refused',
      canRefine: true,
    });
  });

  it('maps all 3 From key provenance variants', () => {
    const all: From[] = ['Nowhere', 'Own', 'Granted'];
    expect(all.map((f) => keyFromView(f).labelKey)).toEqual(['from.Nowhere', 'from.Own', 'from.Granted']);
  });
});

describe('InlineConfirm state machine', () => {
  it('follows idle -> armed -> confirmed and resets on timeout or cancel', () => {
    const s1 = confirmStep({ is: 'idle' }, { is: 'Press' }, 1_000);
    expect(s1).toEqual({ next: { is: 'armed', since: 1_000 }, confirmed: false });

    // Second press within CONFIRM_ARM_TIMEOUT_MS confirms and resets.
    const s2 = confirmStep(s1.next, { is: 'Press' }, 2_500);
    expect(s2).toEqual({ next: { is: 'idle' }, confirmed: true });

    // Press after timeout re-arms instead of firing.
    const late = confirmStep(s1.next, { is: 'Press' }, 1_000 + CONFIRM_ARM_TIMEOUT_MS);
    expect(late).toEqual({ next: { is: 'armed', since: 1_000 + CONFIRM_ARM_TIMEOUT_MS }, confirmed: false });

    // Timeout and Cancel both return to idle.
    expect(confirmStep(s1.next, { is: 'Timeout' }, 5_000)).toEqual({ next: { is: 'idle' }, confirmed: false });
    expect(confirmStep(s1.next, { is: 'Cancel' }, 1_500)).toEqual({ next: { is: 'idle' }, confirmed: false });
  });

  it('requires two clicks in place to confirm in DOM', () => {
    const onConfirm = vi.fn();
    render(
      <InlineConfirm label="Destroy audio" confirmLabel="Confirm destroy audio" onConfirm={onConfirm} />,
    );
    const btn = screen.getByRole('button', { name: 'Destroy audio' });
    fireEvent.click(btn);
    expect(onConfirm).not.toHaveBeenCalled();
    expect(screen.getByRole('button', { name: 'Confirm destroy audio' })).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Confirm destroy audio' }));
    expect(onConfirm).toHaveBeenCalledTimes(1);
    expect(screen.getByRole('button', { name: 'Destroy audio' })).toBeTruthy();
  });
});

describe('Sidebar', () => {
  const now = new Date(2026, 10, 25, 14, 0, 0).getTime(); // 2026-11-25 14:00 local
  const makeRow = (id: string, started: number, title: string): LibraryRow => ({
    id,
    started,
    length_ms: 60_000,
    title,
    title_by: 'Ai',
    tags: [],
    topics: [],
    preview: '',
    spoken: ['en'],
    draft: false,
    audio: true,
    filed: false,
    refine_failed: null,
  });

  it('groups recent rows by Today/Yesterday/This week, pins active live session, and folds months', () => {
    const rows = [
      makeRow('t1', now - 1_000, 'Morning sync'),
      makeRow('y1', now - 24 * 3_600_000, 'Yesterday standup'),
      makeRow('w1', now - 3 * 24 * 3_600_000, 'Weekly design'),
    ];
    expect(groupRecentByDay(rows, now).map((g) => g.group)).toEqual(['today', 'yesterday', 'week']);

    const summary: LibrarySummary = {
      total: 42,
      months: [
        { month: '2026-11', count: 12 },
        { month: '2026-10', count: 30 },
      ],
    };
    const onGo = vi.fn<(r: Route) => void>();
    const onOpenSearch = vi.fn();

    const { container } = render(
      <Sidebar
        recent={rows}
        summary={summary}
        session={{
          id: 'live-1',
          started: now - 30_000,
          status: { is: 'Recording' },
          outbound: false,
          viewers: 0,
          event_title: null,
        }}
        liveElapsedMs={30_000}
        spokenLanguages={['zh', 'en']}
        route={{ page: 'live' }}
        me="did:zu:demo"
        nowMs={now}
        onGo={onGo}
        onOpenSearch={onOpenSearch}
      />,
    );

    expect(container.querySelector('.dot.live')).toBeTruthy();
    expect(screen.getByText('Recording now')).toBeTruthy();
    expect(screen.getByText('Morning sync')).toBeTruthy();
    expect(screen.getByText('Yesterday')).toBeTruthy();
    expect(screen.getByText('This week')).toBeTruthy();
    expect(screen.getByText('30')).toBeTruthy();

    // Clicking October month fold jumps to library filtered by 2026-10.
    fireEvent.click(screen.getByRole('button', { name: /October 2026/i }));
    expect(onGo).toHaveBeenCalledWith({ page: 'library', month: '2026-10' });
  });

  it('displays @handle when signed in and invokes onOpenIdentity from local footer when signed out', () => {
    const onOpenIdentity = vi.fn();
    const { rerender } = render(
      <Sidebar
        recent={[]}
        summary={null}
        session={null}
        route={{ page: 'home' }}
        me="did:zu:7kq2mxw4abcdef1234f9a"
        handle="demo.zuzalu.ink"
        onGo={vi.fn()}
        onOpenSearch={vi.fn()}
        onOpenIdentity={onOpenIdentity}
      />,
    );
    expect(screen.getByText('@demo.zuzalu.ink')).toBeTruthy();

    rerender(
      <Sidebar
        recent={[]}
        summary={null}
        session={null}
        route={{ page: 'home' }}
        me={null}
        handle={null}
        onGo={vi.fn()}
        onOpenSearch={vi.fn()}
        onOpenIdentity={onOpenIdentity}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: 'Local only' }));
    expect(onOpenIdentity).toHaveBeenCalledTimes(1);
  });

  it('does not present an unconfirmed recording length as zero seconds', () => {
    const row = { ...makeRow('stopping', now - 1_000, 'Closing session'), length_ms: 0, draft: true };
    render(<Sidebar recent={[row]} summary={{ total: 1, months: [] }} session={null} liveElapsedMs={0}
      route={{ page: 'result', id: row.id }} me="did:zu:demo" nowMs={now} onGo={vi.fn()} onOpenSearch={vi.fn()} />);
    expect(screen.getByText('Closing session').closest('button')?.textContent).not.toContain('0:00');
  });

  it('labels saved audio and distinguishes an unconfirmed submission from a failed one', () => {
    const recent = [
      { ...makeRow('plain', now, 'Audio'), draft: true, preview: '' },
      { ...makeRow('check', now, 'Unresolved'), draft: true, refine_failed: 'transcription.uncertain' },
      { ...makeRow('failed', now, 'Other audio'), draft: true, refine_failed: 'transcription.failed' },
    ];
    render(<Sidebar recent={recent} summary={null} session={null} me={null} route={{ page: 'home' }}
      nowMs={now} onGo={vi.fn()} onOpenSearch={vi.fn()} />);
    expect(screen.getByText('Draft').closest('button')?.textContent).toContain('Audio');
    expect(screen.getByText('Unconfirmed').closest('button')?.textContent).toContain('Unresolved');
    expect(screen.getByText('Couldn’t transcribe').closest('button')?.textContent).toContain('Other audio');
  });

  it('keeps the retry explanation available on a compact transcription status', () => {
    const row = makeRow('pending', now, 'Still waiting');
    render(<Sidebar recent={[row]} summary={null} session={null} me={null} route={{ page: 'home' }}
      progress={{ ...EMPTY_PROGRESS, refines: [{ id: row.id, step: 'transcription-timeout', done: 0, of: 1 }] }}
      nowMs={now} onGo={vi.fn()} onOpenSearch={vi.fn()} />);
    expect(screen.getByText('Checking status').title).toContain('Checking the same transcription');
  });

  it('keeps a temporary reservation distinct from a quota interruption in the recording list', () => {
    const rows = [
      { ...makeRow('wait', now - 1_000, 'Pending session'), draft: true },
      { ...makeRow('limit', now - 2_000, 'Earlier session'), draft: true, refine_failed: 'quota' },
    ];
    render(
      <Sidebar recent={rows} summary={{ total: 2, months: [] }} session={null} liveElapsedMs={0}
        progress={{ ...EMPTY_PROGRESS, refines: [{ id: 'wait', step: 'quota.held', done: 1, of: 4 }] }}
        route={{ page: 'home' }} me="did:zu:demo" nowMs={now} onGo={vi.fn()} onOpenSearch={vi.fn()} />,
    );
    expect(screen.getByText('Waiting for quota').closest('button')?.textContent).toContain('Pending session');
    expect(screen.getByText('Quota reached').closest('button')?.textContent).toContain('Earlier session');
    expect(screen.queryByText(/Retrying automatically/)).toBeNull();
  });

  it('keeps Import button enabled while recording and renders multi-slot per-row steps plus lane summary strip', () => {
    const onImport = vi.fn();
    const rows = [
      { ...makeRow('imp-1', now - 1_000, 'Keynote audio'), draft: true },
      { ...makeRow('ref-2', now - 2_000, 'Workshop Q&A'), draft: true },
    ];
    render(
      <Sidebar
        recent={rows}
        summary={{ total: 2, months: [] }}
        session={{
          id: 'live-1',
          started: now - 15_000,
          status: { is: 'Recording' },
          outbound: false,
          viewers: 0,
          event_title: null,
        }}
        progress={{
          ...EMPTY_PROGRESS,
          imports: [
            { id: 'imp-1', step: 'decoding', done: 1, of: 2 },
            { id: 'imp-x', step: 'sealing', done: 1, of: 2 },
          ],
          refines: [{ id: 'ref-2', step: 'transcribing', done: 2, of: 5 }],
          files: [{ id: 'file-1', step: 'audio', done: 1, of: 3 }],
          queued_imports: 1,
          queued_refines: 3,
          queued_files: 2,
        }}
        liveElapsedMs={15_000}
        route={{ page: 'reader', id: 'imp-1' }}
        me="did:zu:demo"
        nowMs={now}
        onGo={vi.fn()}
        onImport={onImport}
        onOpenSearch={vi.fn()}
      />,
    );

    const importBtn = screen.getByRole('button', { name: 'Import' }) as HTMLButtonElement;
    expect(importBtn.disabled).toBe(false);
    fireEvent.click(importBtn);
    expect(onImport).toHaveBeenCalledTimes(1);

    expect(screen.getByText('Decoding')).toBeTruthy();
    expect(screen.getByText('Transcribing')).toBeTruthy();
    expect(screen.getByText('1 queued')).toBeTruthy();
    expect(screen.getByText('3 queued')).toBeTruthy();
    expect(screen.getByText('2 queued')).toBeTruthy();
  });
});

describe('Daily caption limit in Shell', () => {
  it('expires on the home screen without a venue session, navigation or a refresh', async () => {
    vi.useFakeTimers();
    const stop = startBus({
      async send() {},
      listen(on) {
        on({ kind: 'State', is: { ...EMPTY, me: 'did:zu:demo', left: 720_000, keys: [['soniox', 'Granted']],
          setup: { ...EMPTY.setup, language: 'en', shown: ['en'] },
          quota: { resets_at: Date.now() + 2_000, services: [{ service: 'soniox', used: 5, limit: 5, remaining: 0 }] },
        } });
        return () => {};
      },
    });
    try {
      go({ page: 'home' });
      render(<Shell />);
      expect(screen.getByText('Daily caption limit reached')).toBeTruthy();
      await act(async () => { vi.advanceTimersByTime(2_000); });
      expect(screen.queryByText('Daily caption limit reached')).toBeNull();
    } finally {
      stop();
    }
  });
});

describe('CommandPalette (⌘K) inside Shell', () => {
  it('opens on Cmd+K, debounces Query::Search, navigates with ArrowDown+Enter, and closes on Escape', async () => {
    vi.useFakeTimers();
    const asked: Query[] = [];
    const stop = startBus({
      send: () => Promise.resolve(),
      query: async (q): Promise<QueryReply> => {
        asked.push(q);
        if (q.view === 'Search') {
          return {
            version: 1,
            value: {
              view: 'Search',
              data: {
                hits: [
                  { recording_id: 'r1', kind: 'Title', key: 'title', lang: 'en', snippet: 'Kitchen intro' },
                  { recording_id: 'r2', kind: 'Note', key: 'n7', lang: 'en', snippet: 'Kitchen schedule note' },
                ],
                truncated: false,
              },
            },
          };
        }
        if (q.view === 'LibrarySummary') {
          return { version: 1, value: { view: 'LibrarySummary', data: { total: 2, months: [] } } };
        }
        return { version: 1, value: { view: 'LibraryPage', data: { total: 0, rows: [], has_more: false } } };
      },
      listen(on) {
        on({ kind: 'State', is: EMPTY });
        return () => {};
      },
    });

    try {
      render(<Shell />);
      await act(async () => {
        fireEvent.keyDown(window, { key: 'k', metaKey: true });
      });

      const input = screen.getByRole('searchbox', { name: 'Search recordings' });
      fireEvent.change(input, { target: { value: 'kitchen' } });

      // Not queried before debounce window expires.
      expect(asked.filter((q) => q.view === 'Search')).toHaveLength(0);

      await act(async () => {
        vi.advanceTimersByTime(SEARCH_DEBOUNCE_MS + 10);
        await Promise.resolve();
      });

      expect(asked.filter((q) => q.view === 'Search')).toHaveLength(1);
      expect(screen.getByText('Kitchen intro')).toBeTruthy();
      expect(screen.getByText('Kitchen schedule note')).toBeTruthy();

      // ArrowDown selects second hit (Note in r2), Enter navigates to reader notes tab.
      fireEvent.keyDown(input, { key: 'ArrowDown' });
      fireEvent.keyDown(input, { key: 'Enter' });

      expect(routeSource.getSnapshot()).toEqual({
        page: 'reader',
        id: 'r2',
        tab: 'notes',
        lineKey: undefined,
      });
      expect(screen.queryByRole('dialog')).toBeNull();

      // Re-open with Ctrl+K and close with Escape.
      fireEvent.keyDown(window, { key: 'k', ctrlKey: true });
      expect(screen.getByRole('dialog')).toBeTruthy();
      fireEvent.keyDown(screen.getByRole('searchbox'), { key: 'Escape' });
      expect(screen.queryByRole('dialog')).toBeNull();
    } finally {
      stop();
    }
  });

  it('omits lineKey for Tag search hits (timestamp key) while keeping lineKey for Line hits', async () => {
    vi.useFakeTimers();
    const stop = startBus({
      send: () => Promise.resolve(),
      query: async (q): Promise<QueryReply> => {
        if (q.view === 'Search') {
          return {
            version: 1,
            value: {
              view: 'Search',
              data: {
                hits: [
                  { recording_id: 'r-tag', kind: 'Tag', key: '40000', lang: '', snippet: 'Valdrada' },
                  { recording_id: 'r-line', kind: 'Line', key: 'k12', lang: 'en', snippet: 'Valdrada line' },
                ],
                truncated: false,
              },
            },
          };
        }
        if (q.view === 'LibrarySummary') {
          return { version: 1, value: { view: 'LibrarySummary', data: { total: 2, months: [] } } };
        }
        return { version: 1, value: { view: 'LibraryPage', data: { total: 0, rows: [], has_more: false } } };
      },
      listen(on) {
        on({ kind: 'State', is: EMPTY });
        return () => {};
      },
    });

    try {
      render(<Shell />);
      await act(async () => {
        fireEvent.keyDown(window, { key: 'k', metaKey: true });
      });

      const input = screen.getByRole('searchbox', { name: 'Search recordings' });
      fireEvent.change(input, { target: { value: 'Valdrada' } });
      await act(async () => {
        vi.advanceTimersByTime(SEARCH_DEBOUNCE_MS + 10);
        await Promise.resolve();
      });

      // Clicking Tag hit with millisecond key '40000' must NOT pass lineKey: '40000'.
      fireEvent.click(screen.getByRole('option', { name: /Topic.*Valdrada/ }));
      expect(routeSource.getSnapshot()).toEqual({
        page: 'reader',
        id: 'r-tag',
        tab: 'transcript',
        lineKey: undefined,
      });

      // Re-open and click Line hit -> lineKey 'k12' is preserved.
      await act(async () => {
        fireEvent.keyDown(window, { key: 'k', metaKey: true });
      });
      const input2 = screen.getByRole('searchbox', { name: 'Search recordings' });
      fireEvent.change(input2, { target: { value: 'Valdrada' } });
      await act(async () => {
        vi.advanceTimersByTime(SEARCH_DEBOUNCE_MS + 10);
        await Promise.resolve();
      });
      fireEvent.click(screen.getByRole('option', { name: /Valdrada line/ }));
      expect(routeSource.getSnapshot()).toEqual({
        page: 'reader',
        id: 'r-line',
        tab: 'transcript',
        lineKey: 'k12',
      });
    } finally {
      stop();
    }
  });
});

describe('NoticeToast', () => {
  it('announces caption interruptions in one place, preserving unrelated notices and the quota refresh receipt', () => {
    const props = { onDismiss: vi.fn(), onUndo: vi.fn(), liveStatus: { is: 'AudioOnly', why: 'keys.quota' } as const };
    const item = { n: 1, code: 'keys.quota', at: 0 };
    const { container, rerender } = render(<NoticeToast {...props} notices={[item]} />);
    expect(container.querySelector('.toast')).toBeNull();
    expect(props.onDismiss).toHaveBeenCalledWith(1);
    rerender(<NoticeToast {...props} notices={[{ ...item, n: 2, code: 'quota.refreshed' }]} />);
    expect(container.querySelector('.toast')).toBeNull();
    expect(screen.getByRole('status').textContent).toBe('Quota updated');
    rerender(<NoticeToast {...props} notices={[{ ...item, n: 3, code: 'copied' }]} />);
    expect(screen.getByText('Copied')).toBeTruthy();
    rerender(<NoticeToast {...props} liveStatus={{ is: 'Recording' }} notices={[item]} />);
    expect(screen.getByText('Quota reached')).toBeTruthy();
  });

  it('auto-dismisses ordinary notices after 5 s and triggers Restore on undo click', () => {
    vi.useFakeTimers();
    const onDismiss = vi.fn();
    const onUndo = vi.fn();
    const ordinary: NoticeItem = { n: 1, code: 'copied', at: 0 };

    const { rerender } = render(
      <NoticeToast notices={[ordinary]} onDismiss={onDismiss} onUndo={onUndo} />,
    );
    expect(screen.getByText('Copied')).toBeTruthy();
    vi.advanceTimersByTime(NOTICE_AUTO_DISMISS_MS);
    expect(onDismiss).toHaveBeenCalledWith(1);

    const undoItem: NoticeItem = { n: 2, code: 'remove', undo: { do: 'Restore', id: 'r1' } as Command, at: 0 };
    onDismiss.mockClear();
    rerender(<NoticeToast notices={[undoItem]} onDismiss={onDismiss} onUndo={onUndo} />);

    fireEvent.click(screen.getByRole('button', { name: 'Undo' }));
    expect(onUndo).toHaveBeenCalledWith(undoItem);
    expect(onDismiss).toHaveBeenCalledWith(2);
  });
});

describe('HealthOverlay', () => {
  it('renders Stalled watermarks, silent reason, queue depth and non-zero full counts', () => {
    const water: Water = {
      now_ms: 10_000,
      clock_ms: 9_000,
      paused: false,
      marks: [{ stage: { Heard: 0 }, at: 4_000, moved_ms: 4_500, why: 'silent', ended: null }],
      health: [[{ Heard: 0 }, { is: 'Stalled', why: 'silent' }]],
    };
    const stats: Tally = {
      counts: [{ name: 'frame.made', n: 99 }],
      peaks: [],
      spreads: [{ name: 'frame.draw_ms', n: 50, p50: 4, p99: 15, most: 22 }],
      queues: [{ name: 'audio.tape', capacity: 64, depth: 12, deepest: 64, sent: 400, full: 3, lost: 1 }],
    };
    const onClose = vi.fn();
    const onDiagnose = vi.fn();

    render(
      <HealthOverlay open water={water} stats={stats} onClose={onClose} onDiagnose={onDiagnose} />,
    );

    expect(screen.getByText('Heard #0')).toBeTruthy();
    expect(screen.getByText('5500 ms')).toBeTruthy();
    expect(screen.getByText('Stalled')).toBeTruthy();
    expect(screen.getByText('The service stopped answering')).toBeTruthy();
    expect(screen.getByText('audio.tape')).toBeTruthy();
    expect(screen.getByText('12/64')).toBeTruthy();
    expect(screen.getByText('3')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Export diagnostics' }));
    expect(onDiagnose).toHaveBeenCalledTimes(1);
  });
});

describe('Standalone Settings workspace inside Shell', () => {
  it('replaces recordings sidebar with SettingsSidebar, switches categories, and returns on Back', async () => {
    const stop = startBus({
      send: () => Promise.resolve(),
      query: async (q): Promise<QueryReply> => {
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
                  terms_count: 4,
                  size_chars: 64,
                  updated_at: 1_760_000_000_000,
                },
              ],
            },
          };
        }
        if (q.view === 'LibrarySummary') {
          return { version: 1, value: { view: 'LibrarySummary', data: { total: 5, months: [] } } };
        }
        if (q.view === 'Outbound') {
          return { version: 1, value: { view: 'Outbound', data: [] } };
        }
        return { version: 1, value: { view: 'LibraryPage', data: { total: 0, rows: [], has_more: false } } };
      },
      listen(on) {
        on({ kind: 'State', is: { ...EMPTY, version: '0.9.8' } });
        return () => {};
      },
    });

    try {
      const { container } = render(<Shell />);
      expect(container.querySelector('[data-workspace="app"]')).toBeTruthy();
      expect(screen.getByRole('button', { name: 'Search recordings' })).toBeTruthy();

      fireEvent.click(screen.getByRole('button', { name: 'Settings' }));
      expect(container.querySelector('[data-workspace="settings"]')).toBeTruthy();
      expect(screen.queryByRole('button', { name: 'Search recordings' })).toBeNull();
      expect(screen.getByRole('heading', { name: 'Identity' })).toBeTruthy();

      fireEvent.click(screen.getByRole('button', { name: 'Quota & keys' }));
      expect(routeSource.getSnapshot()).toEqual({ page: 'settings', section: 'quota' });
      expect(screen.getByRole('heading', { name: 'Quota & keys' })).toBeTruthy();
      expect(screen.getByLabelText('Soniox key')).toBeTruthy();

      fireEvent.click(screen.getByRole('button', { name: 'General & audio' }));
      expect(routeSource.getSnapshot()).toEqual({ page: 'settings', section: 'general' });
      expect(screen.getByRole('heading', { name: 'General & audio' })).toBeTruthy();

      fireEvent.click(screen.getByRole('button', { name: 'Caption window' }));
      expect(routeSource.getSnapshot()).toEqual({ page: 'captions' });
      expect(container.querySelector('[data-workspace="settings"]')).toBeTruthy();
      expect(container.querySelector('.screen .capwin')).toBeTruthy();

      fireEvent.click(screen.getByRole('button', { name: 'Diagnostics & updates' }));
      expect(routeSource.getSnapshot()).toEqual({ page: 'settings', section: 'system' });
      expect(screen.getByText('Current version v0.9.8')).toBeTruthy();

      fireEvent.click(screen.getByRole('button', { name: 'Back' }));
      expect(routeSource.getSnapshot()).toEqual({ page: 'home' });
      expect(container.querySelector('[data-workspace="app"]')).toBeTruthy();
      expect(screen.getByRole('button', { name: 'Search recordings' })).toBeTruthy();
    } finally {
      stop();
    }
  });

  it('supports global file drag-and-drop without hijacking route and renders TopBar live timer return pill on non-live routes', async () => {
    const sent: Command[] = [];
    let emit: (e: import('$proto/Event').Event) => void = () => {};
    const stop = startBus({
      send: async (cmd) => {
        sent.push(cmd);
      },
      query: async (q): Promise<QueryReply> => {
        if (q.view === 'LibrarySummary') {
          return { version: 1, value: { view: 'LibrarySummary', data: { total: 1, months: [] } } };
        }
        return { version: 1, value: { view: 'LibraryPage', data: { total: 0, rows: [], has_more: false } } };
      },
      listen(on) {
        emit = on;
        on({ kind: 'State', is: EMPTY });
        return () => {};
      },
    });

    try {
      const { container } = render(<Shell />);
      const shellEl = container.querySelector('.zt-shell')!;

      act(() => {
        emit({
          kind: 'Signal',
          is: {
            seq: 1,
            signal: {
              of: 'Session',
              is: {
                id: 'live-99',
                started: Date.now() - 45_000,
                status: { is: 'Recording' },
                outbound: false,
                viewers: 0,
                event_title: null,
              },
            },
          },
        });
        flushPendingSignals();
      });
      expect(routeSource.getSnapshot()).toEqual({ page: 'live' });

      act(() => {
        go({ page: 'library', month: null });
      });
      expect(routeSource.getSnapshot()).toEqual({ page: 'library', month: null });

      const f1 = new File(['audio-1'], 'morning.wav', { type: 'audio/wav' });
      const f2 = new File(['audio-2'], 'panel.m4a', { type: 'audio/mp4' });
      Object.defineProperty(f1, 'path', { value: 'recordings/morning.wav' });

      fireEvent.dragEnter(shellEl, {
        dataTransfer: { types: ['Files'], files: [f1, f2] },
      });
      expect(shellEl.getAttribute('data-drop')).toBe('on');

      fireEvent.drop(shellEl, {
        dataTransfer: { types: ['Files'], files: [f1, f2] },
      });
      expect(shellEl.getAttribute('data-drop')).toBeNull();
      expect(sent).toContainEqual({
        do: 'Import',
        paths: ['recordings/morning.wav', 'panel.m4a'],
      });
      expect(routeSource.getSnapshot()).toEqual({ page: 'library', month: null });

      const topBarReturn = container.querySelector('header.top .pill.on') as HTMLButtonElement | null;
      expect(topBarReturn).not.toBeNull();
      expect(topBarReturn?.querySelector('.dot.live')).toBeTruthy();
      expect(topBarReturn?.textContent).toContain('Back to recording');
      fireEvent.click(topBarReturn!);
      expect(routeSource.getSnapshot()).toEqual({ page: 'live' });
    } finally {
      stop();
    }
  });

  it('renders Turn Off Click-Through in unlock bar, resolves CommandPalette titles without raw IDs, and toggles Sidebar drawer', async () => {
    vi.useFakeTimers();
    const sent: Command[] = [];
    const recentRows: LibraryRow[] = [
      {
        id: 'rec-human-99',
        started: Date.UTC(2026, 10, 25, 10, 0),
        length_ms: 120_000,
        title: 'Afternoon tea discussion',
        title_by: 'Hand',
        tags: [],
        topics: [],
        preview: 'Opening words',
        spoken: ['en'],
        draft: false,
        audio: true,
        filed: false,
        refine_failed: null,
      },
    ];
    const clickThroughCaption = {
      ...structuredClone(DEFAULT_CAPTION_PREFS),
      scene: 'SelfView' as const,
      scenes: {
        ...structuredClone(DEFAULT_CAPTION_PREFS).scenes,
        self_view: {
          ...structuredClone(DEFAULT_CAPTION_PREFS).scenes.self_view,
          click_through: true,
        },
      },
    };
    const stop = startBus({
      send: async (cmd) => {
        sent.push(cmd);
      },
      query: async (q): Promise<QueryReply> => {
        if (q.view === 'LibraryRecent') {
          return {
            version: 1,
            value: { view: 'LibraryPage', data: { total: 1, rows: recentRows, has_more: false } },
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
                    recording_id: 'rec-human-99',
                    kind: 'Line',
                    key: 'k2',
                    lang: 'en',
                    snippet: 'Tea kettle boiled cleanly',
                  },
                ],
                truncated: false,
              },
            },
          };
        }
        if (q.view === 'LibrarySummary') {
          return { version: 1, value: { view: 'LibrarySummary', data: { total: 1, months: [] } } };
        }
        return { version: 1, value: { view: 'LibraryPage', data: { total: 0, rows: [], has_more: false } } };
      },
      listen(on) {
        on({
          kind: 'State',
          is: {
            ...EMPTY,
            captions: true,
            setup: { ...EMPTY.setup, caption: clickThroughCaption },
          },
        });
        return () => {};
      },
    });

    try {
      const { container } = render(<Shell />);

      const unlockBtn = screen.getByRole('button', { name: 'Turn Off Click-Through' });
      fireEvent.click(unlockBtn);
      expect(sent).toContainEqual(
        expect.objectContaining({
          do: 'Setup',
          setup: expect.objectContaining({
            caption: expect.objectContaining({
              scenes: expect.objectContaining({
                self_view: expect.objectContaining({ click_through: false }),
              }),
            }),
          }),
        }),
      );

      const drawerBtn = screen.getByRole('button', { name: 'All recordings' });
      expect(drawerBtn.getAttribute('aria-expanded')).toBe('false');
      fireEvent.click(drawerBtn);
      expect(container.querySelector('.side.open')).toBeTruthy();

      const searchTrigger = screen.getByRole('button', { name: 'Search recordings' });
      searchTrigger.focus();
      fireEvent.click(searchTrigger);
      const searchBox = screen.getByRole('searchbox', { name: 'Search recordings' });
      fireEvent.change(searchBox, { target: { value: 'kettle' } });
      await act(async () => {
        vi.advanceTimersByTime(SEARCH_DEBOUNCE_MS + 10);
        await Promise.resolve();
      });

      expect(screen.getByText('Tea kettle boiled cleanly')).toBeTruthy();
      expect(screen.getAllByText('Afternoon tea discussion').length).toBeGreaterThanOrEqual(1);
      expect(screen.queryByText('rec-human-99')).toBeNull();

      fireEvent.keyDown(searchBox, { key: 'Escape' });
      expect(screen.queryByRole('dialog')).toBeNull();
      expect(document.activeElement).toBe(searchTrigger);
    } finally {
      stop();
    }
  });

  it('shows active Venue return and End Venue controls in TopBar when browsing Library while Venue is running', () => {
    const sent: Command[] = [];
    const stop = startBus({
      send: async (cmd) => {
        sent.push(cmd);
      },
      query: async (q): Promise<QueryReply> => {
        if (q.view === 'LibrarySummary') {
          return { version: 1, value: { view: 'LibrarySummary', data: { total: 0, months: [] } } };
        }
        return {
          version: 1,
          value: { view: 'LibraryPage', data: { total: 0, rows: [], has_more: false } },
        };
      },
      listen(on) {
        on({
          kind: 'State',
          is: {
            ...EMPTY,
            me: 'did:zu:operator',
            setup: {
              ...EMPTY.setup,
              venue: {
                ...EMPTY.setup.venue,
                enabled: true,
                city: 'zuchiangmai.com',
                space: 'zu://did:zu:org/space/item/main-stage',
                space_name: 'Main Stage',
              },
            },
            venue: {
              ...EMPTY.venue,
              phase: 'Capturing',
              space: 'zu://did:zu:org/space/item/main-stage',
              space_name: 'Main Stage',
              reel_started_ms: Date.now() - 30_000,
              elapsed_ms: 30_000,
            },
          },
        });
        return () => {};
      },
    });

    try {
      go({ page: 'library', month: null });
      render(<Shell />);

      const stopBtn = screen.getByRole('button', { name: 'End Venue' });
      fireEvent.click(stopBtn);
      expect(sent).toContainEqual({ do: 'VenueStop' });

      const backBtn = screen.getByRole('button', { name: /Main Stage.*Back to Venue/i });
      fireEvent.click(backBtn);
      expect(routeSource.getSnapshot()).toEqual({ page: 'venue' });
    } finally {
      stop();
    }
  });
});

describe('Independent caption outputs', () => {
  const setup: Setup = {
    ...EMPTY.setup,
    shown: ['zh', 'en'],
    caption: { ...DEFAULT_CAPTION_PREFS, scene: 'Stage' },
  };

  function props() {
    return {
      setup,
      languages: ['en', 'zh', 'ja'],
      captionsOpen: true,
      onSetup: vi.fn(),
      onToggleWindow: vi.fn(),
      native: {
        outputs: {
          screens: [{ id: 1, name: 'Desk' }, { id: 2, name: 'Projector' }],
          audience: null,
          suspended: false,
          personalLanguages: ['en'],
          audienceLanguages: ['zh'],
        },
        liveLanguages: ['en', 'zh', 'ja'],
        dispatch: vi.fn(),
      },
    };
  }

  const button = (name: string) => screen.getByRole('button', { name });
  const languages = () => within(screen.getByRole('group', { name: 'Display Languages' }));

  it('keeps the personal window independent of the saved projection scene and live language filters', () => {
    const settings = props();
    const { container } = render(<CaptionScenesView {...settings} />);
    expect(container.querySelector('.capwin')?.getAttribute('data-scene')).toBe('SelfView');
    fireEvent.click(button('Find Captions'));
    expect(settings.native.dispatch).toHaveBeenCalledWith({ op: 'recover' });
    fireEvent.click(languages().getByRole('button', { name: '日本語' }));
    expect(settings.native.dispatch).toHaveBeenCalledWith({
      op: 'languages', audience: false, languages: ['en', 'ja'],
    });
    expect(settings.onSetup).not.toHaveBeenCalled();
    fireEvent.click(button('Always on top'));
    const updated = settings.onSetup.mock.calls[0][0];
    expect(updated.caption.scene).toBe('Stage');
    expect(updated.caption.scenes.self_view.always_on_top).toBe(!setup.caption.scenes.self_view.always_on_top);
    expect(updated.caption.scenes.stage).toEqual(setup.caption.scenes.stage);
    expect(updated.shown).toEqual(setup.shown);
  });

  it('only presents on an explicitly chosen display and never switches the personal window', () => {
    const settings = props();
    render(<CaptionScenesView {...settings} />);
    fireEvent.click(button('Audience'));
    fireEvent.click(button('Full Screen'));
    expect(button('Start Presenting').hasAttribute('disabled')).toBe(true);
    fireEvent.change(screen.getByRole('combobox', { name: 'Display' }), { target: { value: '2' } });
    expect(settings.onSetup).not.toHaveBeenCalled();
    expect(settings.native.dispatch).not.toHaveBeenCalled();
    fireEvent.click(button('Start Presenting'));
    expect(settings.native.dispatch).toHaveBeenCalledWith({
      op: 'present', screen: 2, scene: 'Stage', languages: ['zh'],
    });
    expect(settings.onToggleWindow).not.toHaveBeenCalled();
  });

  it('shows the active output across roles, separates filters, and requires restarting after disconnect', () => {
    const settings = props();
    const native = settings.native;
    const projector = { screen: 2, scene: 'Band' } satisfies { screen: number; scene: 'Band' };
    const { rerender } = render(<CaptionScenesView {...settings}
      native={{ ...native, outputs: { ...native.outputs, audience: projector } }}
    />);
    fireEvent.click(button('Stop Presenting'));
    expect(native.dispatch).toHaveBeenCalledWith({ op: 'stop' });
    fireEvent.click(button('Audience'));
    fireEvent.click(languages().getByRole('button', { name: '日本語' }));
    expect(native.dispatch).toHaveBeenLastCalledWith({
      op: 'languages', audience: true, languages: ['zh', 'ja'],
    });
    rerender(<CaptionScenesView {...settings}
      native={{ ...native, outputs: { ...native.outputs, suspended: true, screens: [{ id: 1, name: 'Desk' }] } }}
    />);
    expect(screen.getByText(/disconnected/)).toBeTruthy();
    expect(button('Start Presenting').hasAttribute('disabled')).toBe(true);
    expect(native.dispatch).toHaveBeenCalledTimes(2);
  });

  it('observes AppKit changes and opens settings even if the settings page is not mounted', async () => {
    const bridge = vi.fn();
    mockIPC(bridge, { shouldMockEvents: true });
    const platform = vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
    vi.stubGlobal('isTauri', true);
    const disconnect = connectCaptionOutputs();
    try {
      await vi.waitFor(() => expect(bridge).toHaveBeenCalledWith('caption_output', { action: { op: 'inspect' } }));
      const { outputs } = props().native;
      await emit('caption-outputs', outputs);
      expect(captionOutputsSource.getSnapshot()).toEqual(outputs);
      await emit('caption-settings');
      expect(routeSource.getSnapshot()).toEqual({ page: 'captions' });
      await emit('caption-outputs', { ...outputs, screens: [null] });
      expect(captionOutputsSource.getSnapshot()).toEqual(outputs);
    } finally {
      disconnect();
      await Promise.resolve();
      platform.mockRestore();
      vi.unstubAllGlobals();
      clearMocks();
    }
    expect(captionOutputsSource.getSnapshot()).toBeNull();
  });
});
