// @vitest-environment jsdom
import userEvent from '@testing-library/user-event';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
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
  take,
  type NoticeItem,
} from '../src/bus/channel';
import { captionOutputsSource, connectCaptionOutputs } from '../src/bus/captionOutputs';
import { go, routeSource, type Route } from '../src/bus/route';
import { ui } from '../src/bus/words';
import { closeIdentitySheet, identitySheetSource } from '../src/bus/identity';
import { CONFIRM_ARM_TIMEOUT_MS, confirmStep, InlineConfirm } from '../src/ds/primitives';
import { healthView, keyFromView, refineStatusView, sessionStatusView } from '../src/ds/stateView';
import { SEARCH_DEBOUNCE_MS } from '../src/shell/CommandPalette';
import { GettingStarted } from '../src/pages/GettingStarted';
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

  it('does not announce a paused session as recording in the sidebar', () => {
    render(<Sidebar recent={[]} summary={null} route={{ page: 'live' }} nowMs={now}
      onGo={vi.fn()} onOpenSearch={vi.fn()} session={{
        id: 'paused', started: now, status: { is: 'Paused' }, outbound: false, viewers: 0, event_title: null,
      }} />);
    expect(screen.getByText('Paused')).toBeTruthy();
    expect(screen.queryByText('Recording now')).toBeNull();
  });

  it('keeps sign-in inside Settings and updates beside the Settings button', () => {
    const onGo = vi.fn();
    const { container } = render(<Sidebar recent={[]} summary={null} session={null}
      route={{ page: 'home' }} onGo={onGo} onOpenSearch={vi.fn()} updateMenu={<button>Updates</button>} />);
    expect(screen.queryByRole('button', { name: 'Sign in' })).toBeNull();
    expect(container.querySelector('.side-foot-nav')?.children).toHaveLength(2);
    fireEvent.click(screen.getByRole('button', { name: 'Settings' }));
    expect(onGo).toHaveBeenCalledWith({ page: 'settings' });
  });

  it('does not present an unconfirmed recording length as zero seconds', () => {
    const row = { ...makeRow('stopping', now - 1_000, 'Closing session'), length_ms: 0, draft: true };
    render(<Sidebar recent={[row]} summary={{ total: 1, months: [] }} session={null} liveElapsedMs={0}
      route={{ page: 'result', id: row.id }} nowMs={now} onGo={vi.fn()} onOpenSearch={vi.fn()} />);
    expect(screen.getByText('Closing session').closest('button')?.textContent).not.toContain('0:00');
  });

  it('labels saved audio and distinguishes an unconfirmed submission from a failed one', () => {
    const recent = [
      { ...makeRow('plain', now, 'Audio'), draft: true, preview: '' },
      { ...makeRow('check', now, 'Unresolved'), draft: true, refine_failed: 'transcription.uncertain' },
      { ...makeRow('failed', now, 'Other audio'), draft: true, refine_failed: 'transcription.failed' },
    ];
    render(<Sidebar recent={recent} summary={null} session={null} route={{ page: 'home' }}
      nowMs={now} onGo={vi.fn()} onOpenSearch={vi.fn()} />);
    expect(screen.getByText('Draft').closest('button')?.textContent).toContain('Audio');
    expect(screen.getByText('Unconfirmed').closest('button')?.textContent).toContain('Unresolved');
    expect(screen.getByText('Couldn’t transcribe').closest('button')?.textContent).toContain('Other audio');
  });

  it('keeps the retry explanation available on a compact transcription status', () => {
    const row = makeRow('pending', now, 'Still waiting');
    render(<Sidebar recent={[row]} summary={null} session={null} route={{ page: 'home' }}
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
        route={{ page: 'home' }} nowMs={now} onGo={vi.fn()} onOpenSearch={vi.fn()} />,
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

describe('Guided setup', () => {
  const button = (name: string) => screen.getByRole('button', { name });
  const state = { ...EMPTY, setup: { ...EMPTY.setup, language: 'en', shown: ['en'] } };

  it('only offers automatic setup on the first empty launch and remembers Skip', async () => {
    localStorage.removeItem('zutalk.guide.v1');
    const sent: Command[] = [];
    const stop = startBus({
      async send(command) { sent.push(command); },
      async query(q) {
        if (q.view === 'LibrarySummary') return { version: 1, value: { view: 'LibrarySummary', data: { total: 0, months: [] } } };
        return { version: 1, value: { view: 'LibraryPage', data: { total: 0, rows: [], has_more: false } } };
      },
      listen(on) {
        on({ kind: 'State', is: { ...state, first_run: true } });
        return () => {};
      },
    });
    try {
      go({ page: 'home' });
      const first = render(<Shell />);
      await screen.findByRole('dialog', { name: 'Welcome to ZuTalk' });
      fireEvent.click(button('Skip setup'));
      first.unmount();
      render(<Shell />);
      expect(screen.queryByRole('dialog')).toBeNull();
      expect(localStorage.getItem('zutalk.guide.v1')).toBe('done');
      expect(sent).not.toContainEqual(expect.objectContaining({ do: 'Setup' }));
    } finally {
      stop();
      localStorage.removeItem('zutalk.guide.v1');
    }
  });

  it('skips upgrades, account holders and existing recordings and stays closed after an interruption', async () => {
    localStorage.removeItem('zutalk.guide.v1');
    const stop = startBus({
      async send() {},
      async query(q) {
        if (q.view === 'LibrarySummary') return { version: 1, value: { view: 'LibrarySummary', data: { total: 0, months: [] } } };
        return { version: 1, value: { view: 'LibraryPage', data: { total: 0, rows: [], has_more: false } } };
      },
      listen(on) {
        on({ kind: 'State', is: state });
        return () => {};
      },
    });
    try {
      go({ page: 'home' });
      await act(async () => { render(<Shell />); });
      expect(screen.queryByRole('dialog')).toBeNull();
      const fresh = { ...state, first_run: true };
      for (const previous of [{ ...fresh, me: 'did:zu:demo' }, { ...fresh, local_shelf: { recordings: 1, adopted: false } }]) {
        act(() => take({ kind: 'State', is: previous }));
        expect(screen.queryByRole('dialog')).toBeNull();
      }
      act(() => take({ kind: 'State', is: fresh }));
      await screen.findByRole('dialog', { name: 'Welcome to ZuTalk' });
      for (const n of [1, 0]) {
        act(() => {
          take({ kind: 'Signal', is: { seq: 2 - n, signal: { of: 'Progress', is: { ...EMPTY_PROGRESS, queued_imports: n } } } });
          flushPendingSignals();
        });
        expect(screen.queryByRole('dialog')).toBeNull();
      }
    } finally { stop(); }
  });

  it('keeps audio local by default and saves once without starting a recording', async () => {
    const save = vi.fn(async () => true);
    const dismiss = vi.fn();
    render(<GettingStarted state={state} fresh dismiss={dismiss} save={save} />);
    fireEvent.click(button('Next'));
    fireEvent.click(button('Next'));
    expect(button('Record audio only').getAttribute('aria-pressed')).toBe('true');
    expect(save).not.toHaveBeenCalled();
    fireEvent.click(button('Next'));
    await act(async () => { fireEvent.click(button('Start using ZuTalk')); fireEvent.click(button('Start using ZuTalk')); });
    expect(save).toHaveBeenCalledExactlyOnceWith({
      ...state.setup,
      record_only: true,
      error_reporting: true,
      telemetry_consent_v: 2,
    });
    expect(dismiss).toHaveBeenCalledOnce();
  });

  it('keeps only progress on top and orders exit, previous and primary actions at the bottom', () => {
    const dismiss = vi.fn();
    render(<GettingStarted state={state} fresh dismiss={dismiss} save={vi.fn()} />);
    const guide = screen.getByRole('dialog');
    const footer = () => [...guide.querySelectorAll('footer button')].map(item => item.textContent);
    expect(guide.querySelector('header button')).toBeNull();
    expect(guide.querySelector('header [role=progressbar]')).toBeTruthy();
    expect(footer()).toEqual(['Skip setup', 'Next']);
    expect(button('Skip setup').classList.contains('guide-skip')).toBe(true);
    fireEvent.click(button('Next'));
    expect(footer()).toEqual(['Skip setup', 'Previous', 'Next']);
    expect(button('Previous').classList.contains('guide-skip')).toBe(false);
    expect(button('Previous').classList.contains('ghost')).toBe(true);
    fireEvent.click(button('Previous'));
    expect(screen.getByRole('combobox', { name: 'App language' })).toBeTruthy();
    for (let n = 0; n < 3; n++) fireEvent.click(button('Next'));
    expect(footer()).toEqual(['Previous', 'Start using ZuTalk']);
    fireEvent.click(button('Previous'));
    expect(dismiss).not.toHaveBeenCalled();
    fireEvent.click(button('Skip setup'));
    expect(dismiss).toHaveBeenCalledOnce();
  });

  it('advances through every optional step without microphone access, an account, a key or caption languages', async () => {
    const sent: Command[] = [];
    const stop = startBus({ async send(command) { sent.push(command); }, listen() { return () => {}; } });
    const save = vi.fn(async () => true);
    try {
      const props = { fresh: true, dismiss: vi.fn(), save };
      const view = render(<GettingStarted {...props} state={state} />);
      fireEvent.click(button('Next'));
      fireEvent.click(button('Allow microphone access'));
      view.rerender(<GettingStarted {...props} state={{ ...state, mic_check: 'audio.mic.denied' }} />);
      expect(screen.getByRole('alert')).toBeTruthy();
      expect(button('Next').hasAttribute('disabled')).toBe(false);
      fireEvent.click(button('Next'));
      fireEvent.click(button('Cloud captions'));
      fireEvent.click(button('Next'));
      expect(screen.getByLabelText('Soniox key')).toBeTruthy();
      expect(button('Next').hasAttribute('disabled')).toBe(false);
      fireEvent.click(button('Next'));
      await act(async () => { fireEvent.click(button('Start using ZuTalk')); });
      expect(save).toHaveBeenCalledExactlyOnceWith({
        ...state.setup,
        record_only: false,
        error_reporting: true,
        telemetry_consent_v: 2,
      });
      expect(sent.filter(command => command.do !== 'MicCheck')).toEqual([]);
    } finally { stop(); }
  });

  it('holds step changes while a typed key is unsaved or being stored', async () => {
    let stored = () => {};
    const dismiss = vi.fn();
    const stop = startBus({
      send: () => new Promise<void>(resolve => { stored = resolve; }),
      listen() { return () => {}; },
    });
    try {
      render(<GettingStarted state={state} fresh dismiss={dismiss} save={vi.fn()} />);
      for (const name of ['Next', 'Next', 'Cloud captions', 'Next']) fireEvent.click(button(name));
      fireEvent.change(screen.getByLabelText('Soniox key'), { target: { value: 'test-only' } });
      expect(button('Next').hasAttribute('disabled')).toBe(true);
      expect(button('Previous').hasAttribute('disabled')).toBe(true);
      expect(button('Skip setup').hasAttribute('disabled')).toBe(true);
      expect(screen.getByText(/save or clear/i)).toBeTruthy();
      fireEvent.keyDown(screen.getByLabelText('Soniox key'), { key: 'Escape' });
      expect(dismiss).not.toHaveBeenCalled();
      fireEvent.change(screen.getByLabelText('Soniox key'), { target: { value: '' } });
      expect(button('Next').hasAttribute('disabled')).toBe(false);
      expect(button('Skip setup').hasAttribute('disabled')).toBe(false);
      fireEvent.change(screen.getByLabelText('Soniox key'), { target: { value: 'test-only' } });
      fireEvent.click(button('Save Soniox key'));
      await waitFor(() => expect(button('Skip setup').hasAttribute('disabled')).toBe(true));
      expect(button('Next').hasAttribute('disabled')).toBe(true);
      await act(async () => { stored(); });
      await waitFor(() => expect(button('Next').hasAttribute('disabled')).toBe(false));
      expect(button('Skip setup').hasAttribute('disabled')).toBe(false);
    } finally { stop(); }
  });

  it('plays new example lines and delayed translations without starting a live session', () => {
    vi.useFakeTimers();
    try {
      const {container, unmount} = render(<GettingStarted state={state} fresh dismiss={vi.fn()} save={vi.fn()} />);
      const original = () => container.ownerDocument.querySelector('.guide-original')?.textContent;
      const translated = () => container.ownerDocument.querySelector('.guide-example')?.getAttribute('data-visible');
      const initial = original();
      expect(translated()).toBe('false');
      act(() => vi.advanceTimersByTime(2400));
      expect(original()?.length).toBeGreaterThan(initial?.length ?? 0);
      expect(translated()).toBe('true');
      const first = original();
      act(() => vi.advanceTimersByTime(4800));
      expect(original()).not.toBe(first);
      unmount();
    } finally { vi.useRealTimers(); }
  });

  it('marks both key providers with equal marks and reminds system audio users to allow access', () => {
    const system = { ...state, setup: { ...state.setup, sound: 'System' as const } };
    render(<GettingStarted state={system} fresh dismiss={vi.fn()} save={vi.fn()} />);
    fireEvent.click(button('Next'));
    fireEvent.click(button('Next'));
    fireEvent.click(button('Cloud captions'));
    fireEvent.click(button('Next'));
    const marks = [...document.querySelectorAll<HTMLElement>('.guide-key label .model-mark')];
    expect(marks.map(mark => mark.dataset.model)).toEqual(['soniox', 'openrouter']);
    expect(new Set(marks.map(mark => mark.style.width + 'x' + mark.style.height)).size).toBe(1);
    fireEvent.click(button('Next'));
    expect(screen.getByText('Start recording on the home screen and allow audio access when prompted.')).toBeTruthy();
  });

  it('only tests the microphone on request and releases it when leaving the step', async () => {
    const sent: Command[] = [];
    const stop = startBus({ async send(command) { sent.push(command); }, listen() { return () => {}; } });
    const save = vi.fn(async () => true);
    try {
      render(<GettingStarted state={state} fresh dismiss={vi.fn()} save={save} />);
      expect(screen.getByRole('progressbar').getAttribute('aria-valuemax')).toBe('4');
      fireEvent.click(button('Next'));
      expect(screen.getByRole('combobox', { name: 'Audio input' })).toBeTruthy();
      expect(sent).toEqual([]);
      expect(button('Next').classList.contains('ghost')).toBe(false);
      expect(button('Next').hasAttribute('data-secondary')).toBe(false);
      fireEvent.click(button('Allow microphone access'));
      fireEvent.click(button('Next'));
      expect(sent).toEqual([{ do: 'MicCheck', on: true, device: state.setup.device },
        { do: 'MicCheck', on: false, device: null }]);
      fireEvent.click(button('Next'));
      fireEvent.click(screen.getByRole('switch'));
      await act(async () => { fireEvent.click(button('Start using ZuTalk')); });
      expect(save).toHaveBeenCalledExactlyOnceWith({ ...state.setup, record_only: true, error_reporting: false, telemetry_consent_v: 2 });
    } finally { stop(); }
  });

  it('releases the old microphone when changing input and leaves the new one idle', async () => {
    const sent: Command[] = [];
    const stop = startBus({ async send(command) { sent.push(command); }, listen() { return () => {}; } });
    const user = userEvent.setup();
    const devices = [{ id: 'usb', name: 'USB Mic', default: false }];
    try {
      render(<GettingStarted state={{ ...state, devices }} fresh dismiss={vi.fn()} save={vi.fn()} />);
      await user.click(button('Next'));
      await user.click(button('Allow microphone access'));
      const input = screen.getByRole('combobox', { name: 'Audio input' });
      await user.click(input);
      await user.click(await screen.findByRole('option', { name: 'USB Mic' }));
      expect(input.textContent).toContain('USB Mic');
      expect(sent).toEqual([{ do: 'MicCheck', on: true, device: state.setup.device },
        { do: 'MicCheck', on: false, device: null }]);
      fireEvent.click(button('Allow microphone access'));
      expect(sent.at(-1)).toEqual({ do: 'MicCheck', on: true, device: 'usb' });
    } finally { cleanup(); stop(); }
  });

  it('distinguishes a pending microphone from quiet samples and a stalled stream', () => {
    vi.useFakeTimers();
    const stop = startBus({ async send() {}, listen() { return () => {}; } });
    try {
      const props = { fresh: true, dismiss: vi.fn(), save: vi.fn() };
      const view = render(<GettingStarted {...props} state={state} />);
      fireEvent.click(button('Next'));
      fireEvent.click(button('Allow microphone access'));
      view.rerender(<GettingStarted {...props} state={{ ...state, mic_check: 'checking' }} />);
      const waiting = () => screen.queryByRole('heading', { name: 'Waiting for microphone input' });
      expect(waiting()).toBeTruthy();
      expect(screen.getByText(/allow microphone access if prompted/i)).toBeTruthy();
      act(() => {
        take({ kind: 'Signal', is: { seq: 1, signal: { of: 'Level', is: { rms: 0, peak: 0 } } } });
        flushPendingSignals();
      });
      expect(waiting()).toBeNull();
      expect(screen.getByRole('heading', { name: 'Audio input' })).toBeTruthy();
      const dots = document.querySelector('.guide-panel .voice-wave')!;
      expect(dots.getAttribute('data-sound')).toBe('false');
      act(() => {
        take({ kind: 'Signal', is: { seq: 2, signal: { of: 'Level', is: { rms: 64, peak: 223 } } } });
        flushPendingSignals();
      });
      expect(dots.getAttribute('data-sound')).toBe('true');
      expect(screen.queryByRole('heading', { name: 'Sound detected' })).toBeNull();
      act(() => vi.advanceTimersByTime(500));
      expect(waiting()).toBeTruthy();
      expect(dots.getAttribute('data-sound')).toBe('false');
      view.rerender(<GettingStarted {...props} state={state} />);
      expect(waiting()).toBeNull();
      view.unmount();
    } finally {
      stop();
      vi.useRealTimers();
    }
  });

  it.each([
    [Array(6).fill(9000)],
    [[100, 100, ...Array(10).fill(25), 110, 120, 35, 85, 90, 110, 130]],
  ])('uses one waveform and confirms six audible blocks in the last ten (%#)', (levels: number[]) => {
    const stop = startBus({ async send() {}, listen() { return () => {}; } });
    try {
      const props = { fresh: true, dismiss: vi.fn(), save: vi.fn() };
      const view = render(<GettingStarted {...props} state={state} />);
      fireEvent.click(button('Next'));
      fireEvent.click(button('Allow microphone access'));
      view.rerender(<GettingStarted {...props} state={{...state, mic_check: 'checking'}} />);
      const dots = document.querySelector('.guide-wave')!;
      expect(document.querySelectorAll('.guide-panel .voice-wave')).toHaveLength(1);
      expect(document.querySelector('.guide-panel .tabler-icon-microphone')).toBeNull();
      expect(dots.getAttribute('data-size')).toBe('feature');
      expect(dots.getAttribute('data-artwork')).toBe('false');
      expect(dots.getAttribute('data-sound')).toBe('false');
      levels.forEach((rms, i) => {
        expect(screen.queryByRole('heading', { name: 'Sound detected' })).toBeNull();
        act(() => {
          take({ kind: 'Signal', is: { seq: i + 1, signal: { of: 'Level', is: { rms, peak: rms * 2 } } } });
          flushPendingSignals();
        });
      });
      expect(dots.getAttribute('data-sound')).toBe('true');
      expect(screen.getByRole('heading', { name: 'Sound detected' })).toBeTruthy();
      view.rerender(<GettingStarted {...props} state={state} />);
      expect(dots.getAttribute('data-sound')).toBe('false');
      expect(dots.getAttribute('data-artwork')).toBe('true');
      view.unmount();
    } finally { stop(); }
  });

  it('keeps the cloud draft through sign-in, cancel and completion without starting a recording', async () => {
    const sent: Command[] = [];
    const stop = startBus({
      async send(command) { sent.push(command); },
      async query(q) {
        if (q.view === 'LibrarySummary') return { version: 1, value: { view: 'LibrarySummary', data: { total: 0, months: [] } } };
        return { version: 1, value: { view: 'LibraryPage', data: { total: 0, rows: [], has_more: false } } };
      },
      listen(on) {
        on({ kind: 'State', is: { ...state, first_run: true } });
        return () => {};
      },
    });
    try {
      go({ page: 'home' });
      render(<Shell />);
      const guide = await screen.findByRole('dialog', { name: 'Welcome to ZuTalk' });
      const inGuide = (name: string) => within(guide).getByRole('button', { name });
      fireEvent.click(inGuide('Next'));
      fireEvent.click(inGuide('Next'));
      fireEvent.click(inGuide('Cloud captions'));
      fireEvent.click(inGuide('Next'));
      fireEvent.click(inGuide('Sign in'));
      expect(identitySheetSource.getSnapshot()).toBe('login');
      expect(sent).toContainEqual({ do: 'SignIn' });
      act(() => closeIdentitySheet());
      expect(screen.getByRole('dialog', { name: 'Account · API keys' })).toBeTruthy();
      fireEvent.click(button('Sign in'));
      act(() => take({ kind: 'State', is: { ...state, me: 'did:zu:demo', handle: 'demo', first_run: true } }));
      expect(identitySheetSource.getSnapshot()).toBe('closed');
      const current = await screen.findByRole('dialog', { name: 'Account · API keys' });
      expect(within(current).getByText('@demo')).toBeTruthy();
      fireEvent.click(button('Next'));
      await act(async () => { fireEvent.click(within(current).getByRole('button', { name: 'Start using ZuTalk' })); });
      expect(sent.filter(c => c.do === 'Setup')).toEqual([{
        do: 'Setup',
        setup: { ...state.setup, record_only: false, error_reporting: true, telemetry_consent_v: 2 },
      }]);
      expect(sent).not.toContainEqual({ do: 'Start' });
    } finally {
      closeIdentitySheet();
      stop();
      localStorage.removeItem('zutalk.guide.v1');
    }
  });

  it('handles an explicit key save independently of the setup draft', async () => {
    const sent: Command[] = [];
    const stop = startBus({ async send(command) { sent.push(command); }, listen() { return () => {}; } });
    const save = vi.fn(async () => true);
    try {
      render(<GettingStarted state={state} fresh dismiss={vi.fn()} save={save} />);
      for (const name of ['Next', 'Next', 'Cloud captions', 'Next']) fireEvent.click(button(name));
      const key = screen.getByLabelText('Soniox key') as HTMLInputElement;
      fireEvent.change(key, { target: { value: 'test-only' } });
      expect(button('Next').hasAttribute('disabled')).toBe(true);
      await act(async () => { fireEvent.click(button('Save Soniox key')); });
      expect(key.value).toBe('');
      fireEvent.click(button('Skip setup'));
      expect(sent).toEqual([{ do: 'OwnKey', service: 'soniox', key: 'test-only' }]);
      expect(save).not.toHaveBeenCalled();
    } finally { stop(); }
  });

  it('picks the guide language from a keyboard dropdown and keeps it in the local draft', async () => {
    const user = userEvent.setup();
    const save = vi.fn(async () => true);
    const dismiss = vi.fn();
    render(<GettingStarted state={state} fresh dismiss={dismiss} save={save} />);
    const guide = screen.getByRole('dialog', { name: 'Welcome to ZuTalk' });
    expect(guide.querySelector('.guide-grid')).toBeNull();
    const trigger = within(guide).getByRole('combobox', { name: 'App language' });
    expect(trigger.textContent).toContain('English');
    await waitFor(() => expect(guide.contains(document.activeElement)).toBe(true));
    trigger.focus();
    await user.keyboard('{ArrowDown}');
    const list = await screen.findByRole('listbox');
    expect(within(guide).queryByRole('listbox')).toBeNull();
    expect(list.closest('[aria-hidden=true]')).toBeNull();
    expect(within(list).getAllByRole('option').length).toBeGreaterThan(2);
    await user.keyboard('{Escape}');
    await waitFor(() => expect(screen.queryByRole('listbox')).toBeNull());
    expect(dismiss).not.toHaveBeenCalled();
    await waitFor(() => expect(document.activeElement).toBe(trigger));
    await user.keyboard('{Enter}');
    await screen.findByRole('listbox');
    await waitFor(() => expect(document.activeElement?.getAttribute('role')).toBe('option'));
    await user.keyboard('{End}');
    await waitFor(() => expect(document.activeElement?.textContent).toContain('中文'));
    await user.keyboard('{Enter}');
    await waitFor(() => expect(screen.queryByRole('listbox')).toBeNull());
    await waitFor(() => expect(document.activeElement).toBe(screen.getByRole('combobox')));
    expect(screen.getByRole('dialog').getAttribute('lang')).toBe('zh-Hans');
    expect(save).not.toHaveBeenCalled();
    expect(state.setup.language).toBe('en');
    for (let n = 0; n < 3; n++) fireEvent.click(within(screen.getByRole('dialog')).getAllByRole('button').at(-1)!);
    await act(async () => { fireEvent.click(within(screen.getByRole('dialog')).getAllByRole('button').at(-1)!); });
    expect(save).toHaveBeenCalledExactlyOnceWith({
      ...state.setup,
      language: 'zh-Hans',
      record_only: true,
      error_reporting: true,
      telemetry_consent_v: 2,
    });
  });

  it('keeps caption setup compact and searches each language picker independently', async () => {
    const user = userEvent.setup();
    const save = vi.fn(async () => true);
    const dismiss = vi.fn();
    render(<GettingStarted state={state} fresh dismiss={dismiss} save={save} />);
    for (const name of ['Next', 'Next', 'Cloud captions']) fireEvent.click(button(name));
    const spoken = screen.getByRole('combobox', { name: 'Spoken languages' });
    const captions = screen.getByRole('combobox', { name: 'Caption languages' });
    expect(spoken.textContent).toContain('Auto-detect');
    expect(captions.textContent).toContain('English');
    expect(screen.queryByRole('listbox')).toBeNull();
    expect(screen.queryByPlaceholderText('Search languages')).toBeNull();
    await user.click(spoken);
    const search = await screen.findByPlaceholderText('Search languages');
    await user.type(search, '日本語');
    await user.click(await screen.findByRole('option', { name: 'Japanese' }));
    expect(spoken.textContent).toBe('Japanese');
    await user.keyboard('{Escape}');
    expect(dismiss).not.toHaveBeenCalled();
    await user.click(captions);
    expect((await screen.findByPlaceholderText('Search languages') as HTMLInputElement).value).toBe('');
    expect(screen.getByRole('option', { name: 'English' }).getAttribute('aria-disabled')).toBe('true');
    for (const name of ['French', 'Spanish', 'German']) await user.click(screen.getByRole('option', { name }));
    expect(captions.textContent).toContain('4/4');
    expect(screen.getByRole('option', { name: 'Chinese' }).getAttribute('aria-disabled')).toBe('true');
    await user.click(screen.getByRole('option', { name: 'Spanish' }));
    await user.click(screen.getByRole('option', { name: 'Chinese' }));
    await user.keyboard('{Escape}');
    await user.click(spoken);
    await waitFor(() => expect(document.activeElement).toBe(screen.getByPlaceholderText('Search languages')));
    await user.click(await screen.findByRole('option', { name: 'Auto-detect' }));
    expect(spoken.textContent).toBe('Auto-detect');
    await user.keyboard('{Escape}');
    await waitFor(() => expect(screen.queryByRole('listbox')).toBeNull());
    expect(dismiss).not.toHaveBeenCalled();
    expect(save).not.toHaveBeenCalled();
    for (const name of ['Next', 'Next', 'Start using ZuTalk']) await user.click(button(name));
    expect(save).toHaveBeenCalledExactlyOnceWith({
      ...state.setup,
      spoken: [],
      shown: ['en', 'fr', 'de', 'zh'],
      record_only: false,
      error_reporting: true,
      telemetry_consent_v: 2,
    });
  });

  it('prefills a reopened guide and discards the draft on Escape', async () => {
    const save = vi.fn(async () => true);
    const dismiss = vi.fn();
    render(<GettingStarted state={state} fresh={false} dismiss={dismiss} save={save} />);
    fireEvent.click(button('Next'));
    fireEvent.click(button('Next'));
    expect(button('Cloud captions').getAttribute('aria-pressed')).toBe('true');
    fireEvent.click(button('Record audio only'));
    await userEvent.keyboard('{Escape}');
    expect(dismiss).toHaveBeenCalledOnce();
    expect(save).not.toHaveBeenCalled();
    expect(state.setup.record_only).toBe(false);
  });

  it('keeps an unsuccessful draft available for retry', async () => {
    const dismiss = vi.fn();
    render(<GettingStarted state={state} fresh dismiss={dismiss} save={async () => false} />);
    fireEvent.click(button('Next'));
    fireEvent.click(button('Next'));
    fireEvent.click(button('Next'));
    await act(async () => { fireEvent.click(button('Start using ZuTalk')); });
    expect(screen.getByRole('alert').textContent).toContain('Settings could not be saved');
    expect(dismiss).not.toHaveBeenCalled();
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
                  { recording_id: 'r1', kind: 'Title', key: 'title', lang: 'en', snippet: 'Kitchen intro', title: '', started: 0 },
                  { recording_id: 'r2', kind: 'Note', key: 'n7', lang: 'en', snippet: 'Kitchen schedule note', title: '', started: 0 },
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
                  { recording_id: 'r-tag', kind: 'Tag', key: '40000', lang: '', snippet: 'Valdrada', title: '', started: 0 },
                  { recording_id: 'r-line', kind: 'Line', key: 'k12', lang: 'en', snippet: 'Valdrada line', title: '', started: 0 },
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
          return { version: 1, value: { view: 'Outbound', data: { rows: [], total: 0 } } };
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
      fireEvent.click(screen.getByRole('button', { name: 'Hide sidebar' }));
      expect(container.querySelector('.side')?.hasAttribute('inert')).toBe(true);
      expect(screen.getByRole('button', { name: 'Show sidebar' })).toBeTruthy();
      expect(screen.getByRole('button', { name: 'New recording' })).toBeTruthy();
      fireEvent.keyDown(window, { key: '\\', metaKey: true });
      expect(container.querySelector('.side')).toBeTruthy();
      expect(screen.getByRole('button', { name: 'Search recordings' })).toBeTruthy();

      fireEvent.click(screen.getByRole('button', { name: 'Settings' }));
      expect(container.querySelector('[data-workspace="settings"]')).toBeTruthy();
      expect(screen.queryByRole('button', { name: 'Search recordings' })).toBeNull();
      expect(screen.getByRole('heading', { name: 'General' })).toBeTruthy();
      const nav = screen.getByRole('navigation', { name: 'Settings' });
      expect(within(nav).queryByRole('group')).toBeNull();
      expect(within(nav).getAllByRole('button')).toHaveLength(7);
      expect(nav.querySelectorAll(':scope > button')).toHaveLength(7);
      expect(within(nav).getByRole('button', { name: 'About' }).querySelector('.tabler-icon-info-circle')).toBeTruthy();
      expect(within(nav).getByRole('button', { name: 'Account' }).querySelector('.tabler-icon-user')).toBeTruthy();
      fireEvent.click(screen.getByRole('button', { name: /Account/ }));
      expect(screen.getByRole('heading', { name: 'Account' })).toBeTruthy();
      expect(screen.getAllByRole('button', { name: 'Sign in' })).toHaveLength(1);
      expect(screen.queryByRole('button', { name: 'Quota & keys' })).toBeNull();
      fireEvent.click(screen.getByText('API keys'));
      expect(screen.getByLabelText('Soniox key')).toBeTruthy();

      fireEvent.click(screen.getByRole('button', { name: 'General' }));
      expect(routeSource.getSnapshot()).toEqual({ page: 'settings', section: 'general' });
      expect(screen.getByRole('heading', { name: 'General' })).toBeTruthy();

      fireEvent.click(screen.getByRole('button', { name: 'Caption window' }));
      expect(routeSource.getSnapshot()).toEqual({ page: 'captions' });
      expect(container.querySelector('[data-workspace="settings"]')).toBeTruthy();
      expect(container.querySelector('.screen .capwin')).toBeTruthy();

      fireEvent.click(screen.getByRole('button', { name: 'About' }));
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
                    title: '',
                    started: 0,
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

  it('applies a style preset to the active scene without changing geometry, audio or languages', () => {
    const settings = props();
    render(<CaptionScenesView {...settings} />);
    fireEvent.click(button('Large type'));
    const { caption, ...rest } = settings.onSetup.mock.calls[0][0];
    const { caption: original, ...other } = settings.setup;
    expect(rest).toEqual(other);
    expect(caption.scenes).toEqual({
      ...original.scenes,
      self_view: { ...original.scenes.self_view, size: 'Large', bg: 'Solid', light: false, opacity: null, font_px: null },
    });
  });

  it('previews multiple pointer positions before one opacity commit on release', () => {
    const settings = props();
    const { container } = render(<CaptionScenesView {...settings} />);
    const rail = container.querySelectorAll<HTMLElement>('.preview-rail')[1];
    const panel = container.querySelector<HTMLElement>('.capwin')!;
    rail.getBoundingClientRect = () => new DOMRect(0, 0, 100, 28);
    rail.hasPointerCapture = () => false;
    const point = (clientX: number) => ({ pointerId: 0, button: 0, buttons: 1, clientX, clientY: 10 });
    fireEvent.pointerDown(rail, point(25));
    expect(panel.style.getPropertyValue('--a')).toBe('0.4');
    fireEvent.pointerMove(rail, point(75));
    expect(panel.style.getPropertyValue('--a')).toBe('0.8');
    expect(settings.onSetup).not.toHaveBeenCalled();
    fireEvent.pointerUp(rail, point(75));
    expect(settings.onSetup).toHaveBeenCalledOnce();
    expect(settings.onSetup.mock.calls[0][0].caption.scenes.self_view.opacity).toBe(80);
  });

  it('uses the preview slider to change only the active output and commits keyboard changes once', async () => {
    const settings = props();
    const { container } = render(<CaptionScenesView {...settings} />);
    expect(screen.getByText('Live preview')).toBeTruthy();
    expect(container.querySelector('.capwin')?.getAttribute('data-scene')).toBe('SelfView');
    const slider = screen.getByRole('slider', { name: 'Size' });
    slider.focus();
    await userEvent.keyboard('{ArrowRight}');
    expect(settings.onSetup).toHaveBeenCalledOnce();
    const next = settings.onSetup.mock.calls[0][0];
    expect(next.caption.scenes.self_view.font_px).toBe(32);
    expect(next.caption.scenes.stage).toEqual(setup.caption.scenes.stage);
  });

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
    fireEvent.click(screen.getByRole('switch', { name: 'Always on top' }));
    const updated = settings.onSetup.mock.calls[0][0];
    expect(updated.caption.scene).toBe('Stage');
    expect(updated.caption.scenes.self_view.always_on_top).toBe(!setup.caption.scenes.self_view.always_on_top);
    expect(updated.caption.scenes.stage).toEqual(setup.caption.scenes.stage);
    expect(updated.shown).toEqual(setup.shown);
  });

  it('only presents on an explicitly chosen display and never switches the personal window', async () => {
    const settings = props();
    render(<CaptionScenesView {...settings} />);
    fireEvent.click(button('Audience'));
    fireEvent.click(button('Full Screen'));
    expect(button('Start Presenting').hasAttribute('disabled')).toBe(true);
    const user = userEvent.setup();
    fireEvent.click(screen.getByRole('combobox', { name: 'Display' }));
    await user.click(screen.getByRole('option', { name: /Projector/ }));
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
      const sent: Command[] = [];
      const stop = startBus({ async send(command) { sent.push(command); }, listen() { return () => {}; } });
      try {
        act(() => { take({ kind: 'State', is: EMPTY }); });
        const guide = document.createElement('div');
        guide.className = 'guide-dialog';
        document.body.appendChild(guide);
        try {
          await emit('tray-start');
          expect(bridge).toHaveBeenCalledWith('caption_output', { action: { op: 'showMain' } });
          expect(sent).toEqual([]);
        } finally { guide.remove(); }
        await emit('tray-start');
        expect(sent).toEqual([{ do: 'Start' }]);
      } finally { stop(); }
      await emit('general-settings');
      expect(routeSource.getSnapshot()).toEqual({ page: 'settings', section: 'general' });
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
