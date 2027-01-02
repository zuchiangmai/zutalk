// @vitest-environment jsdom
import { clearMocks, mockIPC } from '@tauri-apps/api/mocks';
import { emit } from '@tauri-apps/api/event';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Column } from '$proto/Column';
import type { Frame } from '$proto/Frame';
import type { Progress } from '$proto/Progress';
import type { Session } from '$proto/Session';
import type { Setup } from '$proto/Setup';
import type { State } from '$proto/State';
import type { Status } from '$proto/Status';
import { EMPTY } from '../dev/mock';
import { EMPTY_PROGRESS, resetChannel, startBus, type Bus } from '../src/bus/channel';
import { ui } from '../src/bus/words';
import { menuPlacement } from '../src/ds/useAnchoredMenu';
import { configureUpdate, connectUpdates, postponeUpdate, showUpdate, updateSource } from '../src/bus/updates';
import { UpdateMenu } from '../src/pages/VersionPanel';
import { HomeView } from '../src/pages/HomePage';
import { LiveCaptions } from '../src/pages/LiveCaptions';
import { barScale } from '../src/bus/monitor';
import { VoiceScope, VoiceWave, subframeLevelAt, voiceAmplitude } from '../src/ds/VoiceWave';
import { RecordingMonitor } from '../src/pages/RecordingMonitor';
import {
  LEVEL_BARS_COUNT,
  levelBarHeights,
  LIVE_FONT_DEFAULT_PX,
  LIVE_FONT_STORAGE_KEY,
  LivePage,
  LiveView,
  resolveLiveAnchor,
} from '../src/pages/LivePage';
import type { Query } from '$proto/Query';
import type { QueryReply } from '$proto/QueryReply';
import type { Said } from '$proto/Said';
import { installDomMocks } from './dom';

let restoreDom: () => void = () => {};

beforeEach(() => {
  restoreDom = installDomMocks({ reducedMotion: true });
  resetChannel();
  ui.lang = 'en';
});

afterEach(() => {
  cleanup();
  resetChannel();
  restoreDom();
});

describe('Home updates', () => {
  const props = { recording: false, importing: false, onUpdate: vi.fn(), onCheckUpdate: vi.fn() };

  it('shows the local changelog without claiming an online check, and returns focus', () => {
    render(<UpdateMenu {...props} state={{ ...EMPTY, version: '0.9.40', update: null, update_status: { is: 'Disabled' } }} />);
    const button = screen.getByRole('button', { name: /Version & updates/ });
    expect(button.querySelector('.tabler-icon-circle-arrow-up')).toBeTruthy();
    fireEvent.click(button);
    expect(screen.getByText(/continuous agenda/)).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Check for updates' })).toBeNull();
    fireEvent.keyDown(screen.getByRole('button', { name: 'Close' }), { key: 'Escape' });
    expect(button.getAttribute('aria-expanded')).toBe('false');
    expect(document.activeElement).toBe(button);
  });

  it('snoozes only the ready version for one day and keeps the manual action', () => {
    vi.useFakeTimers();
    try {
      const state: State = { ...EMPTY, update: '1.2.3', update_status: { is: 'Ready', version: '1.2.3' } };
      render(<UpdateMenu {...props} state={state} />);
      const trigger = screen.getByRole('button', { name: /1.2.3/ });
      fireEvent.click(trigger);
      fireEvent.click(screen.getByRole('button', { name: 'Remind me in 24 hours' }));
      expect(trigger.getAttribute('data-ready')).toBe('false');
      expect(showUpdate('1.2.4', updateSource.getSnapshot())).toBe(true);
      expect(screen.getByRole('button', { name: /Restart to update/ })).toBeTruthy();
      expect(screen.getByRole('button', { name: 'Install on quit' })).toBeTruthy();
      act(() => vi.advanceTimersByTime(24 * 60 * 60 * 1000));
      expect(trigger.getAttribute('data-ready')).toBe('true');
    } finally {
      act(() => postponeUpdate(null));
      vi.useRealTimers();
    }
  });

  it('shows indeterminate progress when the package size is unknown', () => {
    const state: State = { ...EMPTY, update: null, update_status: { is: 'Downloading', version: '1.2.3' } };
    render(<UpdateMenu {...props} state={state} />);
    fireEvent.click(screen.getByRole('button', { name: /1.2.3/ }));
    expect(screen.getByRole('progressbar').hasAttribute('value')).toBe(false);
    expect(screen.queryByRole('button', { name: 'Beta' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Install on quit' })).toBeNull();
  });

  it('keeps new progress and user choices when the initial read arrives late', async () => {
    let finish: (snapshot: unknown) => void = () => {};
    const initial = new Promise(resolve => { finish = resolve; });
    const original = { beta: false, selected: false, atExit: false, progress: [0, null] };
    const bridge = vi.fn().mockReturnValueOnce(initial)
      .mockResolvedValueOnce({ ...original, selected: true }).mockResolvedValue(original);
    mockIPC(bridge, { shouldMockEvents: true });
    vi.stubGlobal('isTauri', true);
    localStorage.setItem('zutalk.update.reminder', '{');
    const disconnect = connectUpdates();
    try {
      expect(localStorage.getItem('zutalk.update.reminder')).toBeNull();
      await vi.waitFor(() => expect(bridge).toHaveBeenCalledWith('update_options', {}));
      expect(updateSource.getSnapshot().saving).toBe(false);
      await emit('update-progress', [51, 100]);
      await configureUpdate({ beta: true });
      finish(original);
      await initial;
      expect(updateSource.getSnapshot()).toMatchObject({ selected: true, progress: [51, 100] });
    } finally {
      await configureUpdate({ beta: false });
      await emit('update-progress', [0, null]);
      disconnect();
      await Promise.resolve();
      vi.unstubAllGlobals();
      clearMocks();
    }
  });

  it('tracks native progress and cancels scheduled installation on channel change', async () => {
    let selected = false;
    let atExit = false;
    const bridge = vi.fn((command: string, args?: unknown) => {
      if (command !== 'update_options' || !args || typeof args !== 'object') throw new Error(command);
      if ('beta' in args && typeof args.beta === 'boolean') {
        selected = args.beta;
        atExit = false;
      }
      if ('atExit' in args && typeof args.atExit === 'boolean') atExit = args.atExit;
      return { beta: false, selected, atExit, progress: [0, null] };
    });
    mockIPC(bridge, { shouldMockEvents: true });
    vi.stubGlobal('isTauri', true);
    const disconnect = connectUpdates();
    try {
      await vi.waitFor(() => expect(bridge).toHaveBeenCalledWith('update_options', {}));
      const state: State = { ...EMPTY, update: null, update_status: { is: 'Downloading', version: '1.2.3' } };
      const { rerender } = render(<UpdateMenu {...props} state={state} />);
      fireEvent.click(screen.getByRole('button', { name: /1.2.3/ }));
      await act(async () => emit('update-progress', [20, 80]));
      expect(screen.getByRole('progressbar').getAttribute('value')).toBe('25');
      const ready: State = { ...state, update: '1.2.3', update_status: { is: 'Ready', version: '1.2.3' } };
      rerender(<UpdateMenu {...props} state={ready} />);
      fireEvent.click(screen.getByRole('button', { name: 'Install on quit' }));
      expect(await screen.findByRole('button', { name: 'Cancel install on quit' })).toBeTruthy();
      expect(bridge).toHaveBeenCalledWith('update_options', { atExit: true });
      await act(async () => configureUpdate({ beta: true }));
      expect(await screen.findByText('Restart ZuTalk to check the selected channel.')).toBeTruthy();
      expect(updateSource.getSnapshot().atExit).toBe(false);
      expect(screen.queryByRole('button', { name: /Restart to update/ })).toBeNull();
    } finally {
      await act(async () => configureUpdate({ beta: false }));
      await act(async () => emit('update-progress', [0, null]));
      disconnect();
      await Promise.resolve();
      vi.unstubAllGlobals();
      clearMocks();
    }
  });

  it('shows release notes as text and requires an explicit restart after recording', () => {
    const state: State = { ...EMPTY, update: '0.9.42', update_status: { is: 'Ready', version: '0.9.42' },
      update_notes: '<b>Faster search</b>', restart_busy: false };
    const { rerender } = render(<UpdateMenu {...props} recording state={state} />);
    fireEvent.click(screen.getByRole('button', { name: /0.9.42/ }));
    expect(screen.getByText('<b>Faster search</b>')).toBeTruthy();
    const restart = screen.getByRole('button', { name: /Restart to update/ }) as HTMLButtonElement;
    expect(restart.disabled).toBe(true);
    expect(props.onUpdate).not.toHaveBeenCalled();
    rerender(<UpdateMenu {...props} state={state} />);
    fireEvent.click(restart);
    expect(props.onUpdate).toHaveBeenCalledTimes(1);
    fireEvent.pointerDown(document.body);
    expect(screen.queryByText('<b>Faster search</b>')).toBeNull();
  });
});

describe('HomeView', () => {
  const baseState: State = {
    ...EMPTY,
    setup: {
      ...EMPTY.setup,
      spoken: ['zh', 'en'],
      shown: ['zh', 'en'],
      sound: 'Mic',
      device: null,
      mode: 'Audience',
      language: 'en',
      keep: 30,
    },
    devices: [
      { id: 'mbp', name: 'Built-in Mic', default: true },
      { id: 'usb', name: 'USB Mic', default: false },
    ],
    unmoved: [['Board call', 'migrate.audio']],
  };

  const progress: Progress = {
    ...EMPTY_PROGRESS,
    move_old: { id: 'old-1', step: 'moving', done: 41, of: 175 },
  };

  it('keeps all three menus below their rows at default size and flips near the lower edge', () => {
    for (const bottom of [395, 448, 501]) {
      const box = { top: bottom - 52, bottom, right: 851 };
      const placed = menuPlacement(box, 340, { width: 1000, height: 688 });
      expect(placed.up).toBe(false);
      expect(placed.left).toBe(511);
      expect(placed.inset).toBe(bottom + 6);
      expect(placed.inset + placed.height).toBe(676);
    }
    const above = menuPlacement({ top: 376, bottom: 428, right: 380 }, 356, { width: 380, height: 480 });
    expect(above).toEqual({ up: true, left: 12, height: 358, inset: 110 });
  });

  it('opens one panel, navigates input choices without changing them, and restores focus', () => {
    const onSetup = vi.fn();
    render(<HomeView state={baseState} progress={progress} session={null} onStart={vi.fn()}
      onSetup={onSetup} onOpenSettings={vi.fn()} onGoLive={vi.fn()} onImport={vi.fn()} />);
    const languages = screen.getByRole('button', { name: 'Languages' });
    const audio = screen.getByRole('button', { name: 'Audio input' });
    fireEvent.click(languages);
    fireEvent.keyDown(audio, { key: 'ArrowDown' });
    expect(languages.getAttribute('aria-expanded')).toBe('false');
    const menu = screen.getByRole('menu', { name: 'Audio input' });
    expect(audio.getAttribute('aria-controls')).toBe(menu.id);
    const choices = screen.getAllByRole('menuitemradio');
    expect(document.activeElement).toBe(choices[0]);
    fireEvent.keyDown(choices[0], { key: 'End' });
    expect(document.activeElement).toBe(choices.at(-1));
    fireEvent.keyDown(menu, { key: 'Home' });
    fireEvent.keyDown(menu, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(choices[1]);
    expect(choices[0].getAttribute('aria-checked')).toBe('true');
    fireEvent.keyDown(menu, { key: 'Escape' });
    expect(document.activeElement).toBe(audio);
    expect(onSetup).not.toHaveBeenCalled();
    fireEvent.click(languages);
    fireEvent.pointerDown(document.body);
    expect(languages.getAttribute('aria-expanded')).toBe('false');
  });

  it('respects daily resets and own keys without blocking audio recording', () => {
    const props = { session: null, progress, onStart: vi.fn(), onSetup: vi.fn(), onImport: vi.fn(),
      onGoLive: vi.fn(), onOpenSettings: vi.fn(), onOpenQuota: vi.fn() };
    const account: State = { ...baseState, me: 'did:zu:demo', keys: [['soniox', 'Granted']],
      left: 9000, quota: { resets_at: 10_000, services: [{ service: 'soniox', used: 2, limit: 2, remaining: 0 }] } };
    const { rerender } = render(<HomeView {...props} state={account} nowMs={9999} />);
    expect(screen.getByText('Daily caption limit reached')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Start recording' }));
    expect(props.onStart).toHaveBeenCalledOnce();
    rerender(<HomeView {...props} state={account} nowMs={10_000} />);
    expect(screen.queryByRole('button', { name: 'Check Quota' })).toBeNull();
    rerender(<HomeView {...props} state={{ ...account, keys: [['soniox', 'Own']], left: 0 }} nowMs={9999} />);
    expect(screen.queryByRole('button', { name: 'Check Quota' })).toBeNull();
  });

  it('turns off personal cloud captions without discarding languages or venue preferences', () => {
    const props = { session: null, progress, onStart: vi.fn(), onSetup: vi.fn(), onImport: vi.fn(),
      onGoLive: vi.fn(), onOpenSettings: vi.fn() };
    const { rerender } = render(<HomeView {...props} state={baseState} />);
    fireEvent.click(screen.getByRole('button', { name: 'Languages' }));
    const toggle = screen.getByRole('button', { name: 'Cloud captions' });
    expect(toggle.getAttribute('aria-pressed')).toBe('true');
    fireEvent.click(toggle);
    expect(props.onSetup).toHaveBeenCalledWith({ ...baseState.setup, record_only: true });
    rerender(<HomeView {...props} state={{ ...baseState, setup: props.onSetup.mock.calls[0]![0] }} />);
    expect(screen.queryByText(/send audio and selected context/)).toBeNull();
    expect(screen.getByText('Record audio only')).toBeTruthy();
    fireEvent.click(toggle);
    expect(props.onSetup).toHaveBeenLastCalledWith(baseState.setup);
  });

  it('starts recording, updates unified languages/sound/device setup, imports, and shows 0.8 migration status', () => {
    const onStart = vi.fn();
    const onSetup = vi.fn<(setup: Setup) => void>();
    const onImport = vi.fn();
    const onGoLive = vi.fn();
    const onOpenSettings = vi.fn();
    const onRefreshDevices = vi.fn();

    render(
      <HomeView
        state={baseState}
        session={null}
        progress={progress}
        onStart={onStart}
        onSetup={onSetup}
        onImport={onImport}
        onGoLive={onGoLive}
        onOpenSettings={onOpenSettings}
        onRefreshDevices={onRefreshDevices}
      />,
    );

    // Primary Start button
    fireEvent.click(screen.getByRole('button', { name: 'Start recording' }));
    expect(onStart).toHaveBeenCalledTimes(1);

    const languages = screen.getByRole('button', { name: 'Languages' });
    expect(languages.getAttribute('aria-describedby')).toBe(screen.getByText('中文 · English').id);
    expect(languages.getAttribute('aria-expanded')).toBe('false');
    expect(screen.queryByRole('button', { name: 'Add to Captions' })).toBeNull();
    expect(screen.getByText('30 days')).toBeTruthy();
    fireEvent.click(languages);
    fireEvent.click(screen.getByRole('button', { name: 'Add to Captions' }));
    fireEvent.click(screen.getByRole('option', { name: 'ไทย' }));
    expect(onSetup).toHaveBeenCalledWith(
      expect.objectContaining({ spoken: ['zh', 'en'], shown: ['zh', 'en', 'th'] }),
    );

    onSetup.mockClear();
    const removeEnglishBtns = screen.getAllByRole('button', { name: 'Remove English' });
    fireEvent.click(removeEnglishBtns[1]);
    expect(onSetup).toHaveBeenCalledWith(expect.objectContaining({ spoken: ['zh', 'en'], shown: ['zh'] }));

    onSetup.mockClear();
    fireEvent.click(screen.getByRole('button', { name: 'Add to Spoken languages' }));
    fireEvent.click(screen.getByRole('option', { name: '日本語' }));
    expect(onSetup).toHaveBeenCalledWith(
      expect.objectContaining({ spoken: ['zh', 'en', 'ja'], shown: ['zh', 'en'] }),
    );

    fireEvent.keyDown(screen.getByRole('button', { name: 'Add to Spoken languages' }), { key: 'Escape' });
    expect(document.activeElement).toBe(languages);
    expect(languages.getAttribute('aria-expanded')).toBe('false');
    onSetup.mockClear();
    const audioTrigger = screen.getByRole('button', { name: 'Audio input' });
    expect(audioTrigger.querySelector('.tabler-icon-microphone')).toBeTruthy();
    expect(screen.getByText('System default (Built-in Mic)')).toBeTruthy();
    fireEvent.click(audioTrigger);
    expect(document.querySelectorAll('.audio-menu-check svg')).toHaveLength(1);
    expect(document.querySelector('.audio-menu-check .tabler-icon-check')).toBeTruthy();
    expect(onRefreshDevices).toHaveBeenCalledTimes(1);
    expect(
      screen.getByRole('menuitemradio', { name: 'System default (Built-in Mic)' }).getAttribute('aria-checked'),
    ).toBe('true');

    fireEvent.click(screen.getByRole('menuitemradio', { name: 'USB Mic' }));
    expect(onSetup).toHaveBeenCalledWith(expect.objectContaining({ sound: 'Mic', device: 'usb' }));

    onSetup.mockClear();
    fireEvent.click(audioTrigger);
    fireEvent.click(
      screen.getByRole('menuitemradio', {
        name: 'Default microphone + computer audio (online meeting)',
      }),
    );
    expect(onSetup).toHaveBeenCalledWith(expect.objectContaining({ sound: 'Both', device: null }));

    // Import button
    const importButton = screen.getByRole('button', { name: 'Import' });
    expect(importButton.querySelector('.tabler-icon-file-music')).toBeTruthy();
    fireEvent.click(importButton);
    expect(onImport).toHaveBeenCalledTimes(1);

    // 0.8 migration progress and unmoved error code visible
    expect(screen.getByText('41 / 175')).toBeTruthy();
    expect(screen.getByText('Board call')).toBeTruthy();
    expect(screen.getByText('Its audio from ZuTalk 0.8 does not open')).toBeTruthy();
  });

  it('splits spoken Auto from single shown caption language and shows clickable No-Key guard', () => {
    const onSetup = vi.fn<(setup: Setup) => void>();
    const onSignIn = vi.fn();
    const onOpenQuota = vi.fn();
    const autoChineseState: State = {
      ...baseState,
      me: null,
      keys: [
        ['soniox', 'Nowhere'],
        ['openrouter', 'Nowhere'],
      ],
      setup: {
        ...baseState.setup,
        spoken: [],
        shown: ['zh'],
      },
    };

    const { rerender } = render(
      <HomeView
        state={autoChineseState}
        session={null}
        progress={progress}
        onStart={vi.fn()}
        onSetup={onSetup}
        onImport={vi.fn()}
        onGoLive={vi.fn()}
        onOpenSettings={vi.fn()}
        onOpenQuota={onOpenQuota}
        onSignIn={onSignIn}
      />,
    );

    const summary = screen.getByRole('button', { name: 'Languages' });
    expect(summary.getAttribute('aria-describedby')).toBe(screen.getByText('Auto-detect → 中文').id);
    fireEvent.click(summary);
    expect(screen.getByText('Auto-detect')).toBeTruthy();
    const lastShown = screen.getByRole('button', { name: '中文' }) as HTMLButtonElement;
    expect(lastShown.disabled).toBe(true);
    fireEvent.click(lastShown);
    expect(onSetup).not.toHaveBeenCalled();

    expect(screen.getByText('Live captions unavailable')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Sign in' }));
    expect(onSignIn).toHaveBeenCalledTimes(1);

    rerender(
      <HomeView
        state={{
          ...autoChineseState,
          me: 'did:zu:host',
          keys: [
            ['soniox', 'Granted'],
            ['openrouter', 'Granted'],
          ],
          left: 0,
        }}
        session={null}
        progress={progress}
        onStart={vi.fn()}
        onSetup={onSetup}
        onImport={vi.fn()}
        onGoLive={vi.fn()}
        onOpenSettings={vi.fn()}
        onOpenQuota={onOpenQuota}
        onSignIn={onSignIn}
      />,
    );
    expect(screen.getByText('No caption quota available')).toBeTruthy();
    expect(screen.queryByText('Live captions unavailable')).toBeNull();
    expect(screen.getByRole('button', { name: 'Start recording' }).hasAttribute('disabled')).toBe(false);
    fireEvent.click(screen.getByRole('button', { name: 'Check Quota' }));
    expect(onOpenQuota).toHaveBeenCalledTimes(1);

    rerender(
      <HomeView
        state={{
          ...autoChineseState,
          me: 'did:zu:host',
          keys: [
            ['soniox', 'Own'],
            ['openrouter', 'Own'],
          ],
        }}
        session={null}
        progress={progress}
        onStart={vi.fn()}
        onSetup={onSetup}
        onImport={vi.fn()}
        onGoLive={vi.fn()}
        onOpenSettings={vi.fn()}
        onOpenQuota={onOpenQuota}
        onSignIn={onSignIn}
      />,
    );
    expect(screen.queryByText('Live captions unavailable')).toBeNull();
  });

  it('keeps the unified audio input menu visible with muted warning in System mode and preserves pinned mic in Both mode', () => {
    ui.lang = 'zh-Hans';
    const onSetup = vi.fn<(setup: Setup) => void>();
    const { rerender } = render(
      <HomeView
        state={{
          ...baseState,
          setup: { ...baseState.setup, sound: 'Mic', device: 'usb' },
        }}
        session={null}
        progress={progress}
        onStart={vi.fn()}
        onSetup={onSetup}
        onImport={vi.fn()}
        onGoLive={vi.fn()}
        onOpenSettings={vi.fn()}
      />,
    );

    const trigger = screen.getByRole('button', { name: '音频输入' });
    expect(screen.getByText('USB Mic')).toBeTruthy();
    fireEvent.click(trigger);
    fireEvent.click(
      screen.getByRole('menuitemradio', { name: 'USB Mic + 系统音频' }),
    );
    expect(onSetup).toHaveBeenCalledWith(expect.objectContaining({ sound: 'Both', device: 'usb' }));

    onSetup.mockClear();
    rerender(
      <HomeView
        state={{
          ...baseState,
          setup: { ...baseState.setup, sound: 'System', device: null },
        }}
        session={null}
        progress={progress}
        onStart={vi.fn()}
        onSetup={onSetup}
        onImport={vi.fn()}
        onGoLive={vi.fn()}
        onOpenSettings={vi.fn()}
      />,
    );

    const mutedTrigger = screen.getByRole('button', { name: '音频输入' });
    expect(mutedTrigger.querySelector('.tabler-icon-device-desktop')).toBeTruthy();
    expect(mutedTrigger.classList.contains('warn')).toBe(true);
    expect(screen.getByText('仅系统音频（麦克风关闭）')).toBeTruthy();

    fireEvent.click(mutedTrigger);
    fireEvent.click(screen.getByRole('menuitemradio', { name: '系统默认（Built-in Mic）' }));
    expect(onSetup).toHaveBeenCalledWith(expect.objectContaining({ sound: 'Mic', device: null }));
  });

  it('keeps Import enabled while a live recording session is active', () => {
    const onImport = vi.fn();
    const onGoLive = vi.fn();
    const onStart = vi.fn();
    const activeSession: Session = {
      id: 'live-1',
      started: 1_760_000_000_000,
      status: { is: 'Recording' },
      outbound: false,
      viewers: 0,
      event_title: null,
    };
    render(
      <HomeView
        state={baseState}
        session={activeSession}
        progress={progress}
        onStart={onStart}
        onSetup={vi.fn()}
        onImport={onImport}
        onHost={vi.fn()}
        onGoLive={onGoLive}
        onOpenSettings={vi.fn()}
      />,
    );
    const back = screen.getByRole('button', { name: 'Back to recording' });
    expect(back.querySelector('.voice-wave')?.getAttribute('data-artwork')).toBe('false');
    fireEvent.click(back);
    expect(onGoLive).toHaveBeenCalledOnce();
    expect(onStart).not.toHaveBeenCalled();
    const importBtn = screen.getByRole('button', { name: 'Import' }) as HTMLButtonElement;
    const hostBtn = screen.getByRole('button', { name: 'Host a session' }) as HTMLButtonElement;
    expect(importBtn.disabled).toBe(false);
    expect(hostBtn.disabled).toBe(true);
    fireEvent.click(importBtn);
    expect(onImport).toHaveBeenCalledTimes(1);
  });
});

describe('LiveCaptions and fault visibility', () => {
  it('renders bilingual lines and tail, exposes Stalled and Dead reasons, and dispatches Reconnect', () => {
    const columns: Column[] = [
      {
        language: 'zh',
        rate: 7,
        lines: [{ speaker: '1', text: '我们从第三章开始。', units: [] }],
        tail: { speaker: '1', text: '记忆里的城', units: [1, 2, 3, 4, 5] },
        health: { is: 'Stalled', why: 'silent' },
      },
      {
        language: 'en',
        rate: 4,
        lines: [{ speaker: '1', text: 'Let us start from chapter three.', units: [] }],
        tail: { speaker: '1', text: 'city in memory', units: [4, 7, 14] },
        health: { is: 'Dead', why: 'offline' },
      },
    ];
    const onReconnect = vi.fn();

    render(<LiveCaptions columns={columns} layout="Reading" onReconnect={onReconnect} />);

    expect(screen.getByText('我们从第三章开始。')).toBeTruthy();
    expect(screen.getByText('记忆里的城')).toBeTruthy();
    expect(screen.getByText('Let us start from chapter three.')).toBeTruthy();
    expect(screen.getByText('city in memory')).toBeTruthy();

    // Both fault reasons are visibly surfaced to the person.
    expect(screen.getByText(/Stalled · The service stopped answering/)).toBeTruthy();
    expect(screen.getByText(/Disconnected · Offline/)).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Reconnect' }));
    expect(onReconnect).toHaveBeenCalledTimes(1);
  });
});

describe('VoiceWave', () => {
  it('uses the input level, falls flat in silence and bounds the glow', () => {
    expect(voiceAmplitude(0.2)).toBe(0);
    expect(voiceAmplitude(0.35)).toBeLessThan(voiceAmplitude(0.8));
    expect(voiceAmplitude(4)).toBe(1);
    expect(voiceAmplitude(NaN)).toBe(0);
    const { container, rerender } = render(<VoiceWave level={0.8} />);
    const wave = container.querySelector('.voice-wave')!;
    expect(wave.getAttribute('data-sound')).toBe('true');
    rerender(<VoiceWave active={false} level={0.8} />);
    expect(wave.getAttribute('data-sound')).toBe('false');
  });

  it('propagates a syllable across opposing traces, leaves a fading trail and settles', () => {
    const scope = new VoiceScope();
    const idle = scope.step(0, true).slice();
    const mid = (scope.rows - 1) / 2;
    const bandEnergy = (dots: Float32Array, fromX: number, toX: number) => {
      let peak = 0;
      for (let x = fromX; x <= toX; x++) {
        for (let y = 0; y < scope.rows; y++) {
          if (y === mid) continue;
          peak = Math.max(peak, dots[y * scope.columns + x] - idle[y * scope.columns + x]);
        }
      }
      return peak;
    };
    const pulse = scope.step(1).slice();
    expect(bandEnergy(pulse, 20, 28)).toBeGreaterThan(0.25);
    expect(bandEnergy(pulse, 4, 9)).toBeLessThan(0.02);
    const fade = scope.step(0).slice();
    expect(bandEnergy(fade, 20, 28)).toBeGreaterThan(0.1);
    let wingPeak = 0;
    for (let i = 0; i < 6; i++) {
      wingPeak = Math.max(wingPeak, bandEnergy(scope.step(0), 4, 9));
    }
    expect(wingPeak).toBeGreaterThan(0.2);
    expect(scope.settled).toBe(false);
    for (let i = 0; i < 24; i++) scope.step(0);
    expect(scope.settled).toBe(true);
    expect(scope.step(0)).toEqual(idle);
  });

  it.each(['feature', 'compact', 'button'] as const)('distinguishes soft speech, normal voice and accents at %s size', size => {
    const scope = new VoiceScope(size);
    const height = (rms: number) => {
      const dots = scope.step(voiceAmplitude(barScale(rms)), true);
      let extent = 0;
      dots.forEach((intensity, i) => {
        if (intensity > 0.35) extent = Math.max(extent, Math.abs(Math.floor(i / scope.columns) - (scope.rows - 1) / 2));
      });
      return extent;
    };
    expect(height(80)).toBe(0);
    expect(height(85)).toBeGreaterThanOrEqual(2);
    expect(height(85)).toBeLessThan(height(1100));
    expect(height(200)).toBeLessThan(height(1100));
    expect(height(1100)).toBeLessThan(height(6400));
    expect(height(6400)).toBeGreaterThanOrEqual(Math.floor(scope.rows * 0.33));
  });

  it.each(['feature', 'compact', 'button'] as const)('draws two distinct, readable crests for a quiet syllable at %s size', size => {
    const scope = new VoiceScope(size);
    const mid = (scope.rows - 1) / 2;
    const soft = voiceAmplitude(barScale(84));
    scope.step(0, true);
    for (let i = 0; i < 5; i++) scope.step(soft);
    const dots = scope.step(soft);
    let upperLit = 0;
    let lowerLit = 0;
    let separatedColumns = 0;
    for (let x = 2; x < scope.columns - 2; x++) {
      let colUpper = 0;
      let colLower = 0;
      for (let y = 0; y < mid; y++) if (dots[y * scope.columns + x] > 0.45) colUpper++;
      for (let y = mid + 1; y < scope.rows; y++) if (dots[y * scope.columns + x] > 0.45) colLower++;
      upperLit += colUpper;
      lowerLit += colLower;
      if ((colUpper > 0 || colLower > 0) && dots[mid * scope.columns + x] < 0.35) separatedColumns++;
    }
    expect(upperLit).toBeGreaterThanOrEqual(4);
    expect(lowerLit).toBeGreaterThanOrEqual(4);
    if (size === 'feature') expect(separatedColumns).toBeGreaterThanOrEqual(3);
  });

  it('keeps moving at sustained volume and can clear immediately on pause', () => {
    const scope = new VoiceScope();
    const first = scope.step(0.8, true).slice();
    for (let i = 0; i < 7; i++) scope.step(0.8);
    expect(scope.step(0.8)).not.toEqual(first);
    expect(scope.step(0, true)).toEqual(new VoiceScope().step(0, true));
  });

  it('keeps a brighter primary curve distinct from a lighter trailing curve without mirror symmetry', () => {
    const scope = new VoiceScope('feature');
    const mid = (scope.rows - 1) / 2;
    const speech = voiceAmplitude(barScale(160));
    scope.step(0, true);
    for (let i = 0; i < 4; i++) scope.step(speech);
    const active = scope.step(speech).slice();
    let leadPeak = 0;
    let echoPeak = 0;
    for (let i = 0; i < active.length; i++) {
      if (scope.leadShare[i] > 0.75) leadPeak = Math.max(leadPeak, active[i]);
      if (scope.leadShare[i] < 0.35) echoPeak = Math.max(echoPeak, active[i]);
    }
    expect(leadPeak).toBeGreaterThan(echoPeak + 0.12);

    let tbMirrorDelta = 0;
    let tbPairs = 0;
    for (let y = 0; y < mid; y++) {
      for (let x = 0; x < scope.columns; x++) {
        const top = active[y * scope.columns + x];
        const bottom = active[(scope.rows - 1 - y) * scope.columns + x];
        if (top > 0.2 || bottom > 0.2) {
          tbMirrorDelta += Math.abs(top - bottom);
          tbPairs++;
        }
      }
    }
    expect(tbMirrorDelta / Math.max(1, tbPairs)).toBeGreaterThan(0.2);

    let lrMirrorDelta = 0;
    let lrPairs = 0;
    for (let y = 0; y < scope.rows; y++) {
      for (let x = 0; x < (scope.columns - 1) / 2; x++) {
        const left = active[y * scope.columns + x];
        const right = active[y * scope.columns + (scope.columns - 1 - x)];
        if (left > 0.2 || right > 0.2) {
          lrMirrorDelta += Math.abs(left - right);
          lrPairs++;
        }
      }
    }
    expect(lrMirrorDelta / Math.max(1, lrPairs)).toBeGreaterThan(0.2);

    for (let i = 0; i < 6; i++) scope.step(0);
    const trailing = scope.step(0);
    let leadTrailSum = 0;
    let echoTrailSum = 0;
    for (let i = 0; i < trailing.length; i++) {
      if (Math.floor(i / scope.columns) === mid) continue;
      if (scope.leadShare[i] > 0.65) leadTrailSum += trailing[i];
      if (scope.leadShare[i] < 0.35) echoTrailSum += trailing[i];
    }
    expect(echoTrailSum).toBeGreaterThan(leadTrailSum);
  });

  it('produces irregular multi-peak opposing waves during speech, stays poised on steady input, and is deterministic', () => {
    const a = new VoiceScope('feature');
    const b = new VoiceScope('feature');
    const mid = (a.rows - 1) / 2;
    const cadence = [90, 220, 1400, 4600, 1800, 320, 110, 880, 3600, 950];
    let frameA = a.step(0, true);
    let frameB = b.step(0, true);
    for (const rms of cadence) {
      const amp = voiceAmplitude(barScale(rms));
      for (let k = 0; k < 2; k++) {
        frameA = a.step(amp);
        frameB = b.step(amp);
      }
    }
    expect(frameA).toEqual(frameB);

    const leadProfile: number[] = [];
    for (let x = 6; x < a.columns - 6; x++) {
      let bestY = mid;
      let bestV = 0;
      for (let y = 0; y < a.rows; y++) {
        const i = y * a.columns + x;
        if (a.leadShare[i] > 0.65 && frameA[i] > bestV) {
          bestV = frameA[i];
          bestY = y;
        }
      }
      leadProfile.push(bestY - mid);
    }
    let extrema = 0;
    for (let k = 2; k < leadProfile.length - 2; k++) {
      const v = leadProfile[k];
      if (
        Math.abs(v) >= 2 &&
        ((v >= leadProfile[k - 1] && v > leadProfile[k + 1] && v >= leadProfile[k - 2] && v >= leadProfile[k + 2]) ||
          (v <= leadProfile[k - 1] && v < leadProfile[k + 1] && v <= leadProfile[k - 2] && v <= leadProfile[k + 2]))
      ) {
        extrema++;
      }
    }
    expect(extrema).toBeGreaterThanOrEqual(3);

    const pulseScope = new VoiceScope('feature');
    const idle = pulseScope.step(0, true).slice();
    const centroid = (dots: Float32Array, primary: boolean) => {
      let sumX = 0;
      let weight = 0;
      for (let x = 0; x < pulseScope.columns; x++) {
        for (let y = 0; y < pulseScope.rows; y++) {
          if (y === mid) continue;
          const i = y * pulseScope.columns + x;
          const delta = Math.max(0, dots[i] - idle[i]);
          if (delta > 0.15 && (primary ? pulseScope.leadShare[i] > 0.65 : pulseScope.leadShare[i] < 0.35)) {
            sumX += x * delta;
            weight += delta;
          }
        }
      }
      return weight > 0 ? sumX / weight : (pulseScope.columns - 1) / 2;
    };
    const first = pulseScope.step(1).slice();
    const leadStart = centroid(first, true);
    const echoStart = centroid(first, false);
    let later: Float32Array = first;
    for (let i = 0; i < 6; i++) later = pulseScope.step(0);
    expect(centroid(later, true)).toBeLessThan(leadStart - 6);
    expect(centroid(later, false)).toBeGreaterThan(echoStart + 6);

    const steady = new VoiceScope('feature');
    steady.step(0.8, true);
    let prev = steady.step(0.8).slice();
    let maxStepDelta = 0;
    const peakXs: number[] = [];
    for (let i = 0; i < 45; i++) {
      const cur = steady.step(0.8).slice();
      let diff = 0;
      let bestX = 0;
      let bestExt = -1;
      for (let idx = 0; idx < cur.length; idx++) {
        diff += Math.abs(cur[idx] - prev[idx]);
        if (cur[idx] > 0.5 && steady.leadShare[idx] > 0.7) {
          const ext = Math.abs(Math.floor(idx / steady.columns) - mid);
          if (ext > bestExt) {
            bestExt = ext;
            bestX = idx % steady.columns;
          }
        }
      }
      maxStepDelta = Math.max(maxStepDelta, diff / cur.length);
      peakXs.push(bestX);
      prev = cur;
    }
    expect(maxStepDelta).toBeLessThan(0.015);
    expect(Math.max(...peakXs) - Math.min(...peakXs)).toBeLessThanOrEqual(4);
  });

  it('reacts immediately to very soft speech, leaves interior breathing room and stays still in silence', () => {
    const scope = new VoiceScope('feature');
    const mid = (scope.rows - 1) / 2;
    const idle = scope.step(0, true).slice();
    for (let i = 0; i < 45; i++) {
      expect(scope.step(0)).toEqual(idle);
      expect(scope.settled).toBe(true);
    }

    const whisper = voiceAmplitude(0.23);
    for (let i = 0; i < 5; i++) scope.step(whisper);
    const softDots = scope.step(whisper);
    let softExtent = 0;
    softDots.forEach((v, i) => {
      if (v > 0.35) softExtent = Math.max(softExtent, Math.abs(Math.floor(i / scope.columns) - mid));
    });
    expect(softExtent).toBeGreaterThanOrEqual(4);

    for (const rms of [84, 152, 235, 1100]) {
      const amp = voiceAmplitude(barScale(rms));
      for (let f = 0; f < 3; f++) scope.step(amp);
    }
    const speaking = scope.step(voiceAmplitude(barScale(235)));
    let interiorDots = 0;
    let openDots = 0;
    for (let x = 10; x < scope.columns - 10; x++) {
      let top = scope.rows;
      let bottom = -1;
      for (let y = 0; y < scope.rows; y++) {
        if (speaking[y * scope.columns + x] > 0.35) {
          top = Math.min(top, y);
          bottom = Math.max(bottom, y);
        }
      }
      for (let y = top + 1; y < bottom; y++) {
        interiorDots++;
        if (speaking[y * scope.columns + x] < 0.25) openDots++;
      }
    }
    expect(interiorDots).toBeGreaterThan(20);
    expect(openDots / interiorDots).toBeGreaterThan(0.22);
  });

  it('plays back 5x20ms subframes across a 100ms block and handles stage transitions with reduced motion', () => {
    expect(subframeLevelAt([], 40)).toBe(0);
    expect(subframeLevelAt([0.1, 0.3, 0.9, 0.4, 0.2], 0)).toBeCloseTo(0.1, 5);
    expect(subframeLevelAt([0.1, 0.3, 0.9, 0.4, 0.2], 30)).toBeCloseTo(0.6, 5);
    expect(subframeLevelAt([0.1, 0.3, 0.9, 0.4, 0.2], 40)).toBeCloseTo(0.9, 5);
    expect(subframeLevelAt([0.1, 0.3, 0.9, 0.4, 0.2], 95)).toBeCloseTo(0.2, 5);

    const sum = (dots: Float32Array) => dots.reduce((acc, v) => acc + v, 0);
    const scope = new VoiceScope('feature');
    const centerCol = Math.floor(scope.columns / 2);
    const colEnergy = (dots: Float32Array, x: number) => {
      let total = 0;
      for (let y = 0; y < scope.rows; y++) total += dots[y * scope.columns + x];
      return total;
    };

    const earlyConnect = scope.step(0, false, 'connecting').slice();
    expect(scope.settled).toBe(false);
    expect(colEnergy(earlyConnect, centerCol)).toBeGreaterThan(colEnergy(earlyConnect, 2));
    for (let i = 0; i < 16; i++) scope.step(0, false, 'connecting');
    const unfolded = scope.step(0, false, 'connecting').slice();
    expect(colEnergy(unfolded, 4)).toBeGreaterThan(0.2);

    const instantConnect = new VoiceScope('feature');
    instantConnect.step(0, true, 'connecting');
    expect(instantConnect.settled).toBe(true);

    const pausedA = scope.step(0, false, 'paused').slice();
    expect(scope.settled).toBe(false);
    expect(sum(pausedA)).toBeGreaterThan(5);
    const instantPaused = new VoiceScope('feature');
    instantPaused.step(0, true, 'paused');
    expect(instantPaused.settled).toBe(true);

    const procA = scope.step(0, false, 'processing').slice();
    for (let i = 0; i < 8; i++) scope.step(0, false, 'processing');
    const procB = scope.step(0, false, 'processing').slice();
    expect(procB).not.toEqual(procA);
    expect(scope.settled).toBe(false);

    const doneMid = scope.step(0, false, 'done').slice();
    expect(scope.settled).toBe(false);
    expect(sum(doneMid)).toBeGreaterThan(0);
    for (let i = 0; i < 16; i++) scope.step(0, false, 'done');
    expect(scope.settled).toBe(true);
    expect(sum(scope.step(0, false, 'done'))).toBe(0);
    const instantDone = new VoiceScope('feature');
    instantDone.step(0.9, true, 'recording');
    expect(sum(instantDone.step(0, true, 'done'))).toBe(0);
    expect(instantDone.settled).toBe(true);

    const failScope = new VoiceScope('feature');
    const failStart = failScope.step(0, false, 'failed').slice();
    expect(sum(failStart)).toBeGreaterThan(10);
    expect(failScope.settled).toBe(false);
    for (let i = 0; i < 20; i++) failScope.step(0, false, 'failed');
    expect(failScope.settled).toBe(true);
    const instantFail = new VoiceScope('feature');
    const failInstantDots = instantFail.step(0, true, 'failed');
    expect(instantFail.settled).toBe(true);
    expect(sum(failInstantDots)).toBeGreaterThan(10);
  });
});

describe('levelBarHeights and resolveLiveAnchor', () => {
  it('computes resting bars when silent or paused and rises on loud input', () => {
    const silent = levelBarHeights({ rms: 0, peak: 0 }, false);
    expect(silent).toHaveLength(LEVEL_BARS_COUNT);
    expect(silent.every((v) => v === 0.2)).toBe(true);

    const quiet = levelBarHeights({ rms: 4, peak: 12 }, false);
    expect(quiet).toEqual(silent);
    const loud = levelBarHeights({ rms: 16384, peak: 32000 }, false);
    expect(loud.at(-1)).toBeGreaterThan(0.8);
    expect(loud.every((v) => v >= 0.2 && v <= 1.0)).toBe(true);

    const paused = levelBarHeights({ rms: 16384, peak: 32000 }, true);
    expect(paused.every((v) => v === 0.2)).toBe(true);
  });

  it('prefers frame.t_audio and active tail text when resolving live anchor', () => {
    const frame: Frame = {
      t_audio: 15_400,
      columns: [
        {
          language: 'en',
          rate: 4,
          lines: [{ speaker: '1', text: 'Older line', units: [] }],
          tail: { speaker: '1', text: 'Current sentence', units: [7, 16] },
          health: { is: 'Live' },
        },
      ],
    };
    expect(resolveLiveAnchor(frame, 20_000)).toEqual({ at_ms: 15_400, quote: 'Current sentence' });
    expect(resolveLiveAnchor(null, 9_500)).toEqual({ at_ms: 9_500, quote: '' });
  });
});

describe('LiveView statuses, LiveNotes anchor locking, M hotkey, and Stop', () => {
  it('shows honest Connecting before the first audio sample and switches to Recording on arrival', () => {
    const props = liveProps();
    const { container, rerender } = render(
      <LiveView
        {...props}
        frame={null}
        level={{ rms: 0, peak: 0 }}
        session={makeSession({ is: 'Connecting' })}
      />,
    );
    expect(container.querySelector('.record-label')?.textContent).toBe('Connecting');
    expect(container.querySelector('.record-time .dot.connecting')).toBeTruthy();
    expect(container.querySelector('.record-time .dot.live')).toBeNull();
    expect(container.querySelector('.voice-wave')?.getAttribute('data-stage')).toBe('connecting');

    rerender(
      <LiveView
        {...props}
        frame={null}
        level={{ rms: 2400, peak: 6000, at_ms: 100, sub_rms: [400, 1200, 3600, 2200, 800] }}
        session={makeSession({ is: 'Connecting' })}
      />,
    );
    expect(container.querySelector('.record-label')?.textContent).toBe('Recording');
    expect(container.querySelector('.record-time .dot.live')).toBeTruthy();
    expect(container.querySelector('.voice-wave')?.getAttribute('data-stage')).toBe('recording');

    rerender(
      <LiveView
        {...props}
        frame={null}
        level={{ rms: 0, peak: 0, at_ms: 100 }}
        session={makeSession({ is: 'Paused' })}
      />,
    );
    expect(container.querySelector('.record-label')?.textContent).toBe('Paused');
    expect(container.querySelector('.voice-wave')?.getAttribute('data-stage')).toBe('paused');

    rerender(
      <LiveView
        {...props}
        frame={null}
        level={{ rms: 2400, peak: 6000, at_ms: 100 }}
        session={makeSession({ is: 'Recording' })}
        water={{
          now_ms: 5000,
          clock_ms: 4900,
          marks: [],
          paused: false,
          health: [['Capture', { is: 'Stalled', why: 'error' }]],
        }}
      />,
    );
    expect(container.querySelector('.voice-wave')?.getAttribute('data-stage')).toBe('failed');
  });

  it('shows recording even in silence, and clears the only waveform and live dot on pause', () => {
    const props = liveProps();
    const view = (paused: boolean, rms: number) => <LiveView {...props} frame={null}
      level={{ at_ms: 1200, rms, peak: rms }} session={makeSession({ is: paused ? 'Paused' : 'Recording' })} />;
    const { container, rerender } = render(view(false, 0));
    const label = () => container.querySelector('.record-label')?.textContent;
    const wave = container.querySelector('.live-scroll .voice-wave')!;
    expect(container.querySelectorAll('.voice-wave')).toHaveLength(1);
    expect(container.querySelector('.monitor-input .tabler-icon-microphone')).toBeNull();
    expect(label()).toBe('Recording');
    expect(container.querySelector('.record-time .live')).toBeTruthy();
    expect(wave.getAttribute('data-sound')).toBe('false');
    rerender(view(false, 2400));
    expect(wave.getAttribute('data-sound')).toBe('true');
    rerender(view(true, 2400));
    expect(label()).toBe('Paused');
    expect(container.querySelector('.record-time .live')).toBeNull();
    expect(wave.getAttribute('data-sound')).toBe('false');
  });

  it('keeps intentionally disabled captions compact without hiding a real audio interruption', () => {
    const props = liveProps();
    const session = makeSession({ is: 'AudioOnly', why: 'captions.off' });
    const { container, rerender } = render(<LiveView {...props} session={session} frame={null} />);
    expect(container.querySelector('.record-notice')).toBeNull();
    expect(screen.getByRole('img', { name: 'Live captions are off.' })).toBeTruthy();
    expect(screen.getByRole('status').textContent).toBe('Recording');
    expect(container.querySelector('.live-scroll .voice-wave')?.getAttribute('data-sound')).toBe('true');
    rerender(<LiveView {...props} session={session} frame={null} water={{
      now_ms: 5000, clock_ms: 4900, marks: [], paused: false, health: [['Capture', { is: 'Stalled', why: 'error' }]],
    }} />);
    expect(screen.getByRole('alert').textContent).toBe('Sound stopped arriving');
    expect(container.querySelector('.record-label')).toBeNull();
    expect(container.querySelector('.voice-wave')?.getAttribute('data-sound')).toBe('false');
  });

  it('moves the same signal into the controls when captions or notes need the stage', () => {
    const props = liveProps();
    const view = (frame: Frame | null) => <LiveView {...props} frame={frame}
      session={makeSession({ is: 'Recording' })} />;
    const { container, rerender } = render(view(null));
    const check = (parent: string) => {
      expect(container.querySelectorAll('.voice-wave')).toHaveLength(1);
      expect(container.querySelector(parent + ' .voice-wave')?.getAttribute('data-sound')).toBe('true');
    };
    check('.live-scroll');
    fireEvent.click(screen.getByRole('button', { name: 'Notes' }));
    check('.monitor-input');
    fireEvent.click(screen.getByRole('button', { name: 'Notes' }));
    check('.live-scroll');
    rerender(view(makeFrame(500, 'Hello')));
    check('.monitor-input');
  });

  it('stops showing input after missed samples and resumes on a fresh capture timestamp', () => {
    vi.useFakeTimers();
    try {
      const input = { quiet: false, at: 1200, review: false, rms: 9200, bars: [0.85] };
      const meter = (at: number) => <LiveView {...liveProps()} frame={makeFrame(1200, 'Test')}
        reading={{ ...input, at }} device="USB" system={false} session={makeSession({ is: 'Recording' })} />;
      const { container, rerender } = render(meter(1200));
      const wave = container.querySelector('.voice-wave')!;
      expect(wave.getAttribute('data-sound')).toBe('true');
      act(() => { vi.advanceTimersByTime(300); });
      rerender(meter(1300));
      act(() => { vi.advanceTimersByTime(300); });
      expect(wave.getAttribute('data-sound')).toBe('true');
      act(() => { vi.advanceTimersByTime(160); });
      expect(wave.getAttribute('data-sound')).toBe('false');
      rerender(meter(1900));
      expect(wave.getAttribute('data-sound')).toBe('true');
    } finally { cleanup(); vi.useRealTimers(); }
  });

  it('leaves healthy input quiet and keeps the retry action outside the meter', () => {
    const input = { quiet: false, at: 25000, review: false, rms: 1000, bars: [0.55] };
    const props = { input, sampled: true, device: 'Microphone', system: false };
    const { container, rerender } = render(<RecordingMonitor {...props} status={{ is: 'Recording' }} />);
    expect(container.querySelector('[role=tooltip]')).toBeNull();
    expect(container.querySelector('button.monitor-captions')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Microphone' }));
    expect(screen.getByText(/dBFS/)).toBeTruthy();
    expect(screen.queryByText(/sound is coming in/i)).toBeNull();
    fireEvent.keyDown(document, { key: 'Escape' });
    rerender(<RecordingMonitor {...props} status={{ is: 'AudioOnly', why: 'silent' }} />);
    expect(container.querySelector('button.monitor-captions')).toBeNull();
    expect(container.querySelector('[role=tooltip]')).toBeNull();
  });

  it('reserves the meter for captured input and gives one explanation per warning', () => {
    const input = { quiet: true, at: 0, review: false, rms: 0, bars: [0.2] };
    const props = { input, sampled: false, onReconnect: vi.fn(), device: 'Microphone', system: false };
    const { container, rerender } = render(<RecordingMonitor {...props} status={{ is: 'Recording' }} />);
    expect(container.querySelector('[role=tooltip]')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Microphone' }));
    expect(screen.queryByText(/dBFS/)).toBeNull();
    rerender(<RecordingMonitor {...props} input={{...input, at: 9000}} status={{ is: 'Paused' }} />);
    expect(screen.queryByText(/dBFS/)).toBeNull();
    fireEvent.keyDown(document, {key: 'Escape'});
    rerender(<RecordingMonitor {...props} sampled input={{...input, at: 22000, rms: 500, quiet: false, review: true}} status={{ is: 'Recording' }} />);
    expect(container.querySelectorAll('[role=tooltip]')).toHaveLength(1);
  });

  const makeSession = (status: Status): Session => ({
    id: 'live-rec-1',
    started: 1_760_000_000_000,
    status,
    outbound: false,
    viewers: 0,
    event_title: null,
  });

  const makeFrame = (t_audio: number, tailText: string): Frame => ({
    t_audio,
    columns: [
      {
        language: 'en',
        rate: 4,
        lines: [],
        tail: { speaker: '1', text: tailText, units: [] },
        health: { is: 'Live' },
      },
    ],
  });

  const liveProps = () => ({
    level: { rms: 550, peak: 3100, at_ms: 4_380_000 },
    notes: [], elapsedMs: 4_380_000, captionsOpen: false, host: { is: 'Idle' } as const,
    signedIn: true, onPause: vi.fn(), onResume: vi.fn(), onStop: vi.fn(),
    onReconnect: vi.fn(), onToggleCaptions: vi.fn(), onAddNote: vi.fn(), onRemoveNote: vi.fn(),
    onOpenSettings: vi.fn(), onRefreshQuota: vi.fn(),
  });

  const cut = (why: string, health: 'Dead' | 'Stalled' = 'Dead'): Frame => ({
    t_audio: 4_379_000,
    columns: ['en', 'zh'].map(language => ({
      language, rate: 0, lines: [{ speaker: '', text: language === 'en' ? 'Last words' : '上一句', units: [] }],
      tail: null, health: { is: health, why },
    })),
  });

  it.each(['keys.quota', 'quota', 'keys.quota.daily', 'quota.daily'])(
    'keeps one visible recovery next to the clock after a bilingual %s interruption', why => {
      const props = liveProps();
      const { container, rerender } = render(
        <LiveView {...props} session={makeSession({ is: 'AudioOnly', why })} frame={cut(why)}
          quotaMs={0} lowQuotaMins={5} />,
      );
      expect(screen.getByText('Last words')).toBeTruthy();
      expect(screen.getByText('上一句')).toBeTruthy();
      const message = screen.getByText(why.endsWith('daily') ? 'Daily caption limit reached' : 'Caption quota reached');
      expect(message.closest('.live-scroll, .record-sr, [role=tooltip]')).toBeNull();
      expect(screen.getByText('Recording continues.')).toBeTruthy();
      expect(screen.queryByText(/Disconnected|API key/)).toBeNull();
      expect(container.querySelector('.cap-head button, .cap-tail .caret')).toBeNull();
      expect(screen.getByText('1:13:00')).toBeTruthy();
      fireEvent.click(screen.getByRole('button', { name: 'Check Quota' }));
      expect(props.onRefreshQuota).toHaveBeenCalledOnce();
      expect(props.onReconnect).not.toHaveBeenCalled();
      rerender(<LiveView {...props} session={makeSession({ is: 'AudioOnly', why })} frame={cut(why)}
        quotaMs={3_600_000} />);
      if (why.endsWith('daily')) {
        expect(screen.queryByText(/1:00:00/)).toBeNull();
        expect(screen.queryByRole('button', { name: 'Resume Captions' })).toBeNull();
        rerender(<LiveView {...props} session={makeSession({ is: 'AudioOnly', why })} frame={cut(why)}
          quotaMs={3_600_000} dailyBlocked={false} />);
      }
      expect(screen.getByText(/1:00:00/)).toBeTruthy();
      fireEvent.click(screen.getByRole('button', { name: 'Resume Captions' }));
      expect(props.onReconnect).toHaveBeenCalledOnce();
      expect(props.onStop).not.toHaveBeenCalled();
      rerender(<LiveView {...props} session={makeSession({ is: 'Recording' })}
        frame={makeFrame(4_390_000, 'New sentence')} quotaMs={0} />);
      expect(screen.queryByText(/quota reached|Recording continues/)).toBeNull();
      expect(screen.getByText('New sentence')).toBeTruthy();
    },
  );

  it('distinguishes a temporary interruption, a stopped connection and a single affected column', () => {
    const props = liveProps();
    const session = makeSession({ is: 'AudioOnly', why: 'connect' });
    const { rerender } = render(<LiveView {...props} session={session} frame={cut('connect', 'Stalled')} />);
    expect(screen.getByText('Reconnecting captions…')).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Reconnect' })).toBeNull();
    rerender(<LiveView {...props} session={session} frame={cut('connect')} />);
    expect(screen.getByText('Captions disconnected')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Reconnect' }));
    expect(props.onReconnect).toHaveBeenCalledOnce();
    const partial = cut('connect');
    partial.columns[0].health = { is: 'Live' };
    rerender(<LiveView {...props} session={makeSession({ is: 'Recording' })} frame={partial} />);
    expect(screen.queryByText('Captions disconnected')).toBeNull();
    const reconnect = screen.getByRole('button', { name: 'Reconnect' });
    expect(reconnect.closest('.live-scroll')).toBeNull();
    const alert = screen.getByRole('status');
    expect(alert.textContent).toContain('中文');
    expect(alert.textContent).toContain('Disconnected');
    expect(alert.textContent).not.toContain('English');
    const details = screen.getByRole('button', { name: 'Caption Details' });
    fireEvent.click(details);
    expect(screen.getByRole('group', { name: 'Caption Details' }).textContent).toContain('Disconnected');
    fireEvent.click(details);
    fireEvent.click(reconnect);
    expect(props.onReconnect).toHaveBeenCalledTimes(2);
  });

  it('keeps an empty delayed or stalled language visible outside the scrolling history until recovery', () => {
    const props = liveProps();
    const frame = cut('offline');
    frame.columns[0].health = { is: 'Live' };
    frame.columns[1].health = { is: 'Slow' };
    frame.columns[1].lines = [];
    const session = makeSession({ is: 'Behind' });
    const { rerender } = render(<LiveView {...props} session={session} frame={frame} />);
    const warning = screen.getByRole('status');
    expect(warning.closest('.live-scroll, [role=tooltip], .record-sr')).toBeNull();
    expect(warning.textContent).toContain('中文');
    expect(warning.textContent).toContain('Slow');
    const interrupted = { ...frame, columns: [frame.columns[0], cut('offline', 'Stalled').columns[1]] };
    rerender(<LiveView {...props} session={session} frame={interrupted} />);
    expect(screen.getByRole('status').textContent).toContain('Stalled');
    expect(screen.queryByRole('button', { name: 'Reconnect' })).toBeNull();
    rerender(<LiveView {...props} session={makeSession({ is: 'Recording' })} frame={makeFrame(5_000, 'Back')} />);
    expect(screen.getByRole('status').textContent).toBe('Recording');
  });

  it('keeps the actionable failure when another language is reconnecting', () => {
    const props = liveProps();
    const mixed = cut('connect', 'Stalled');
    mixed.columns[1].health = { is: 'Dead', why: 'keys.quota' };
    const { rerender } = render(<LiveView {...props} session={makeSession({ is: 'AudioOnly', why: 'connect' })}
      frame={mixed} quotaMs={0} />);
    expect(screen.getByRole('button', { name: 'Check Quota' })).toBeTruthy();
    expect(screen.queryByText('Captions disconnected')).toBeNull();
    rerender(<LiveView {...props} session={makeSession({ is: 'AudioOnly', why: 'keys.refused' })}
      frame={cut('keys.refused')} />);
    fireEvent.click(screen.getByRole('button', { name: 'Settings' }));
    expect(props.onOpenSettings).toHaveBeenCalledOnce();
    fireEvent.click(screen.getByRole('button', { name: 'Reconnect' }));
    expect(props.onReconnect).toHaveBeenCalledOnce();
  });

  it('marks and locks notes to current audio when the last caption is stale', () => {
    const props = liveProps();
    const session = makeSession({ is: 'AudioOnly', why: 'keys.quota' });
    const frame = { ...cut('keys.quota'), t_audio: 3_739_000 };
    const { container, rerender } = render(<LiveView {...props} session={session} frame={frame} initialNotesOpen />);
    fireEvent.keyDown(window, { key: 'm' });
    fireEvent.click(screen.getByRole('button', { name: 'Mark' }));
    expect(props.onAddNote.mock.calls).toEqual([[props.elapsedMs, ''], [props.elapsedMs, '']]);
    const input = screen.getByRole('textbox', { name: 'Jot a note' });
    fireEvent.change(input, { target: { value: 'Discussion' } });
    expect(container.querySelector('.anchor')?.textContent).not.toContain('Last words');
    rerender(<LiveView {...props} session={makeSession({ is: 'Recording' })}
      elapsedMs={4_400_000} frame={makeFrame(4_397_000, 'After')} initialNotesOpen />);
    fireEvent.submit(input.closest('form')!);
    expect(props.onAddNote).toHaveBeenLastCalledWith(props.elapsedMs, 'Discussion');
  });

  it('never offers a dead reconnect when recording started with no caption channel', () => {
    const props = liveProps();
    const { rerender } = render(<LiveView {...props} session={makeSession({ is: 'AudioOnly', why: 'captions.quota' })}
      frame={null} quotaMs={0} />);
    expect(screen.getByText('No caption quota available')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Check Quota' }));
    expect(screen.queryByRole('button', { name: /Reconnect|Resume Captions/ })).toBeNull();
    expect(screen.getByRole('button', { name: 'Stop' })).toBeTruthy();
    rerender(<LiveView {...props} session={makeSession({ is: 'AudioOnly', why: 'captions.quota' })}
      frame={null} quotaMs={3_600_000} />);
    expect(screen.getByText('Captions are off for this recording')).toBeTruthy();
    expect(screen.queryByText('No caption quota available')).toBeNull();
    expect(screen.queryByRole('button', { name: /Reconnect|Resume Captions/ })).toBeNull();
  });

  it('keeps normal activity distinct from a silent caption service and a stopped one', () => {
    const props = liveProps();
    const session = makeSession({ is: 'Recording' });
    const reading = { quiet: false, review: true, at: 25_000, rms: 1500, bars: [0.5] };
    const { rerender } = render(<LiveView {...props} session={session} frame={makeFrame(1000, 'Earlier')}
      reading={reading} />);
    expect(screen.getByRole('status').textContent).toContain('20s of sound without new captions');
    expect(screen.queryByText(/quota|disconnected/i)).toBeNull();
    expect(screen.queryByRole('button', { name: 'Reconnect' })).toBeNull();
    rerender(<LiveView {...props} session={session} frame={makeFrame(26_000, 'Later')}
      reading={{ ...reading, review: false }} />);
    expect(screen.getByRole('status').textContent).toBe('Recording');
    const stopped = makeSession({ is: 'AudioOnly', why: 'keys.quota' });
    rerender(<LiveView {...props} session={stopped} frame={cut('keys.quota', 'Stalled')} />);
    expect(screen.getByText('Reconnecting captions…')).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Check Quota' })).toBeNull();
    rerender(<LiveView {...props} session={stopped} frame={cut('keys.quota')} quotaMs={500_000} />);
    expect(screen.getByRole('button', { name: 'Check Quota' })).toBeTruthy();
    expect(props.onReconnect).not.toHaveBeenCalled();
  });

  it('keeps captions paused after a daily reset until explicitly resumed', () => {
    const props = liveProps();
    const why = 'keys.quota.daily';
    const view = { ...props, session: makeSession({ is: 'AudioOnly', why }), frame: cut(why), quotaMs: 3_600_000 };
    const { rerender } = render(<LiveView {...view} dailyBlocked />);
    fireEvent.click(screen.getByRole('button', { name: 'Check Quota' }));
    expect(screen.getByText('Daily caption limit reached')).toBeTruthy();
    expect(screen.queryByText(/1:00:00/)).toBeNull();
    expect(screen.queryByRole('button', { name: 'Resume Captions' })).toBeNull();
    rerender(<LiveView {...view} dailyBlocked={false} quotaRefreshed />);
    expect(screen.queryByText('Daily caption limit reached')).toBeNull();
    expect(screen.getByText('Captions paused')).toBeTruthy();
    expect(screen.getByText(/1:00:00/)).toBeTruthy();
    expect(props.onReconnect).not.toHaveBeenCalled();
    rerender(<LiveView {...view} dailyBlocked={false} />);
    fireEvent.click(screen.getByRole('button', { name: 'Resume Captions' }));
    expect(props.onReconnect).toHaveBeenCalledOnce();
  });

  it('does not show unused balance as immediately available time while a daily limit applies', () => {
    const props = liveProps();
    const session = makeSession({ is: 'AudioOnly', why: 'captions.quota.daily' });
    const { rerender } = render(<LiveView {...props} session={session} frame={null} quotaMs={3_600_000} dailyBlocked />);
    fireEvent.click(screen.getByRole('button', { name: 'Check Quota' }));
    expect(screen.queryByText(/1:00:00/)).toBeNull();
    expect(screen.getByText('Daily caption limit reached')).toBeTruthy();
    rerender(<LiveView {...props} session={session} frame={null} quotaMs={3_600_000} dailyBlocked={false} />);
    expect(screen.getByText('Captions are off for this recording')).toBeTruthy();
    expect(screen.queryByText('Daily caption limit reached')).toBeNull();
    expect(screen.queryByRole('button', { name: /Reconnect|Resume Captions/ })).toBeNull();
  });

  it.each([
    ['Capture', 'Stalled', 'Sound stopped arriving'],
    ['Tape', 'Stalled', 'Saving audio fell behind'],
    ['Tape', 'Dead', 'The audio could not be saved'],
  ] as const)('puts a %s %s audio fault ahead of a caption interruption', (stage, is, message) => {
    const props = liveProps();
    const water = { now_ms: 10_000, clock_ms: 9_000, marks: [], paused: false };
    const session = makeSession({ is: 'AudioOnly', why: 'keys.quota' });
    const { rerender, container } = render(<LiveView {...props} session={session} frame={cut('keys.quota')}
      water={{ ...water, health: [[stage, { is, why: 'error' }]] }} />);
    expect(screen.getByRole('alert').textContent).toBe(message);
    const sound = () => container.querySelector('.voice-wave.meter')!.getAttribute('data-sound');
    if (stage === 'Capture') {
      expect(sound()).toBe('false');
      fireEvent.click(container.querySelector('.monitor-input')!);
      expect(document.querySelector('.input-panel .monitor-scale .num')?.textContent).toBe('—');
    } else {
      expect(sound()).toBe('true');
    }
    expect(screen.queryByText('Recording continues.')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Check Quota' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Stop' })).toBeTruthy();
    rerender(<LiveView {...props} session={session} frame={cut('keys.quota')}
      water={{ ...water, health: [[stage, { is: 'Live' }]] }} />);
    expect(screen.queryByRole('alert')).toBeNull();
    expect(sound()).toBe('true');
    expect(screen.getByText('Caption quota reached')).toBeTruthy();
  });

  it.each([
    ['Capture', 'Audio input delayed'],
    ['Tape', 'Saving audio fell behind'],
  ] as const)('withdraws recording reassurance while %s is slow without declaring a failure', (stage, message) => {
    const props = liveProps();
    const session = makeSession({ is: 'AudioOnly', why: 'keys.quota' });
    const water = { now_ms: 4_383_000, clock_ms: 4_383_000, marks: [], paused: false };
    const { rerender, container } = render(<LiveView {...props} session={session} frame={cut('keys.quota')}
      water={{ ...water, health: [[stage, { is: 'Slow' }]] }} />);
    expect(screen.getByRole('status').textContent).toBe(message);
    expect(screen.queryByRole('alert')).toBeNull();
    expect(screen.queryByText('Recording continues.')).toBeNull();
    expect(container.querySelector('.record-label')).toBeNull();
    expect(!!container.querySelector('.record-time .dot.live')).toBe(false);
    const sound = () => container.querySelector('.voice-wave.meter')!.getAttribute('data-sound');
    expect(sound() === 'false').toBe(stage === 'Capture');
    rerender(<LiveView {...props} session={session} frame={cut('keys.quota')}
      water={{ ...water, health: [[stage, { is: 'Live' }]] }} />);
    expect(screen.getByText('Recording continues.')).toBeTruthy();
    expect(screen.getByText('Caption quota reached')).toBeTruthy();
  });

  it('keeps a failed save visible when input is also slow', () => {
    const props = liveProps();
    render(<LiveView {...props} session={makeSession({ is: 'Behind' })} frame={null}
      water={{ now_ms: 6_000, clock_ms: 6_000, marks: [], paused: false,
        health: [['Capture', { is: 'Slow' }], ['Tape', { is: 'Dead', why: 'tape' }]] }} />);
    expect(screen.getByRole('alert').textContent).toBe('The audio could not be saved');
    expect(screen.queryByText(/Recording continues/)).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'System default microphone' }));
    expect(screen.getByText('—')).toBeTruthy();
  });

  it('does not promise recording in caption tooltips before receiving audio', () => {
    const props = liveProps();
    render(<LiveView {...props} session={makeSession({ is: 'Connecting' })} frame={null}
      level={{ rms: 0, peak: 0 }} />);
    expect(screen.getByRole('button', { name: 'Connecting live captions.' })).toBeTruthy();
    expect(screen.queryByText(/Recording continues/)).toBeNull();
  });

  it('does not promise audio before a sample arrives or while paused', () => {
    const props = liveProps();
    const session = makeSession({ is: 'AudioOnly', why: 'keys.quota' });
    const { rerender } = render(<LiveView {...props} session={session} frame={null}
      level={{ rms: 0, peak: 0 }} />);
    expect(screen.queryByText('Recording continues.')).toBeNull();
    rerender(<LiveView {...props} session={session} frame={cut('keys.quota')} />);
    expect(screen.getByText('Recording continues.')).toBeTruthy();
    rerender(<LiveView {...props} session={makeSession({ is: 'Paused' })} frame={cut('keys.quota')} />);
    expect(screen.queryByText('Recording continues.')).toBeNull();
    expect(screen.queryByText('Caption quota reached')).toBeNull();
  });

  it('displays all 5 session statuses and switches between Pause and Resume', () => {
    const statuses: [Status, string, 'Pause' | 'Resume'][] = [
      [{ is: 'Recording' }, 'Recording', 'Pause'],
      [{ is: 'Paused' }, 'Paused', 'Resume'],
      [{ is: 'AudioOnly', why: 'captions.no_key' }, 'Live captions unavailable', 'Pause'],
      [{ is: 'Connecting' }, 'Recording · connecting text', 'Pause'],
      [{ is: 'Behind' }, 'Recording · text is a little behind', 'Pause'],
    ];

    const onPause = vi.fn();
    const onResume = vi.fn();

    const { rerender } = render(
      <LiveView
        session={makeSession({ is: 'Recording' })}
        frame={null}
        level={{ rms: 0.3, peak: 0.5 }}
        notes={[]}
        elapsedMs={65_000}
        captionsOpen={false}
        host={{ is: 'Idle' }}
        onPause={onPause}
        onResume={onResume}
        onStop={vi.fn()}
        onReconnect={vi.fn()}
        onToggleCaptions={vi.fn()}
        onAddNote={vi.fn()}
        onRemoveNote={vi.fn()}
      />,
    );

    for (const [status, expectedText, expectedBtn] of statuses) {
      rerender(
        <LiveView
          session={makeSession(status)}
          frame={null}
          level={{ rms: 0.3, peak: 0.5 }}
          notes={[]}
          elapsedMs={65_000}
          captionsOpen={false}
          host={{ is: 'Idle' }}
          onPause={onPause}
          onResume={onResume}
          onStop={vi.fn()}
          onReconnect={vi.fn()}
          onToggleCaptions={vi.fn()}
          onAddNote={vi.fn()}
          onRemoveNote={vi.fn()}
        />,
      );
      expect(screen.getByRole('status').textContent).toBe(expectedText);
      expect(screen.getByRole('button', { name: expectedBtn })).toBeTruthy();
    }

    fireEvent.click(screen.getByRole('button', { name: 'Pause' }));
    expect(onPause).toHaveBeenCalledTimes(1);
  });

  it('locks at_ms on first keystroke, supports M hotkey outside inputs, and stops recording', () => {
    const onAddNote = vi.fn<(at_ms: number, text: string) => void>();
    const onStop = vi.fn<(id: string) => void>();

    const props = {
      session: makeSession({ is: 'Recording' }),
      level: { rms: 0.5, peak: 0.7 },
      notes: [],
      elapsedMs: 12_000,
      captionsOpen: false,
      host: { is: 'Idle' as const },
      initialNotesOpen: true,
      onPause: vi.fn(),
      onResume: vi.fn(),
      onStop,
      onReconnect: vi.fn(),
      onToggleCaptions: vi.fn(),
      onAddNote,
      onRemoveNote: vi.fn(),
    };

    const { container, rerender } = render(<LiveView {...props} frame={makeFrame(12_000, 'Chapter three begins')} />);

    const input = screen.getByRole('textbox', { name: 'Jot a note' });
    // First character locks at_ms = 12_000.
    fireEvent.change(input, { target: { value: 'R' } });
    expect(container.querySelector('.anchor')?.textContent).toContain('0:12');
    expect(container.querySelector('.anchor')?.textContent).toContain('Chapter three begins');

    // Typing 'm' inside the composer input must NOT fire the M mark shortcut.
    fireEvent.keyDown(input, { key: 'm' });
    expect(onAddNote).not.toHaveBeenCalled();

    // Audio advances 10 seconds while the person finishes typing.
    rerender(<LiveView {...props} elapsedMs={22_000} frame={makeFrame(22_000, 'Much later sentence')} />);
    fireEvent.change(input, { target: { value: 'Remember chapter three' } });
    fireEvent.submit(input.closest('form')!);

    // Dispatched note MUST keep the first-keystroke timestamp (12_000), not 22_000.
    expect(onAddNote).toHaveBeenCalledWith(12_000, 'Remember chapter three');

    // Pressing M outside an input drops a bare mark at current t_audio (22_000).
    onAddNote.mockClear();
    fireEvent.keyDown(window, { key: 'm' });
    expect(onAddNote).toHaveBeenCalledWith(22_000, '');

    // Clicking the Mark button also drops a bare mark at 22_000.
    onAddNote.mockClear();
    fireEvent.click(screen.getByRole('button', { name: /Mark/i }));
    expect(onAddNote).toHaveBeenCalledWith(22_000, '');

    // Clicking Stop passes session.id.
    fireEvent.click(screen.getByRole('button', { name: 'Stop' }));
    expect(onStop).toHaveBeenCalledWith('live-rec-1');
  });

  it('supports A-/A+ font zoom, paired stacked scrollback beyond 6 lines, follow-live floating button, and AudioOnly action', async () => {
    localStorage.removeItem(LIVE_FONT_STORAGE_KEY);
    const lines: [string, Said][] = Array.from({ length: 12 }, (_, i) => [
      `k${i}`,
      {
        t0: i * 3_000,
        t1: i * 3_000 + 2_500,
        speaker: String(1 + (i % 2)),
        language: 'en',
        text: `Line number ${i} spoken`,
        translations: { zh: `第 ${i} 句译文` },
        via: { text: 'stt', zh: 'stt' },
        incomplete: false,
      },
    ]);

    const onSignIn = vi.fn();
    const { container, rerender } = render(
      <LiveView
        session={makeSession({ is: 'AudioOnly', why: 'captions.no_key' })}
        frame={null}
        level={{ rms: 0, peak: 0 }}
        notes={[]}
        elapsedMs={5_000}
        captionsOpen={false}
        host={{ is: 'Idle' }}
        transcriptLines={[]}
        shownLangs={['zh']}
        signedIn={false}
        onPause={vi.fn()}
        onResume={vi.fn()}
        onStop={vi.fn()}
        onReconnect={vi.fn()}
        onToggleCaptions={vi.fn()}
        onAddNote={vi.fn()}
        onRemoveNote={vi.fn()}
        onSignIn={onSignIn}
      />,
    );

    expect(screen.getByText('Live captions unavailable', { selector: 'p' })).toBeTruthy();
    expect(screen.queryByRole('button', { name: /reconnect/i })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Sign in' }));
    expect(onSignIn).toHaveBeenCalledTimes(1);

    rerender(
      <LiveView
        session={makeSession({ is: 'Recording' })}
        frame={makeFrame(36_000, 'Current live tail')}
        level={{ rms: 0.4, peak: 0.6 }}
        notes={[]}
        elapsedMs={36_000}
        captionsOpen={false}
        host={{ is: 'Idle' }}
        transcriptLines={lines}
        shownLangs={['zh']}
        onPause={vi.fn()}
        onResume={vi.fn()}
        onStop={vi.fn()}
        onReconnect={vi.fn()}
        onToggleCaptions={vi.fn()}
        onAddNote={vi.fn()}
        onRemoveNote={vi.fn()}
      />,
    );

    expect(screen.getByText('Line number 0 spoken')).toBeTruthy();
    expect(screen.getByText('第 0 句译文')).toBeTruthy();
    expect(screen.getByText('Line number 11 spoken')).toBeTruthy();
    expect(screen.getByText('第 11 句译文')).toBeTruthy();

    const stage = container.querySelector('.live-stage')!;
    expect(stage.getAttribute('style')).toContain(`${LIVE_FONT_DEFAULT_PX}px`);

    expect(screen.queryByRole('button', { name: 'Larger caption text' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Caption Display' }));
    fireEvent.click(screen.getByRole('button', { name: 'Larger caption text' }));
    expect(stage.getAttribute('style')).toContain('29px');
    expect(localStorage.getItem(LIVE_FONT_STORAGE_KEY)).toBe('29');

    fireEvent.keyDown(window, { key: '=', ctrlKey: true });
    expect(stage.getAttribute('style')).toContain('32px');
    fireEvent.keyDown(window, { key: '-', ctrlKey: true });
    expect(stage.getAttribute('style')).toContain('29px');

    const scroller = container.querySelector('.live-scroll') as HTMLDivElement;
    Object.defineProperty(scroller, 'scrollHeight', { configurable: true, value: 1200 });
    Object.defineProperty(scroller, 'clientHeight', { configurable: true, value: 400 });
    Object.defineProperty(scroller, 'scrollTop', { configurable: true, writable: true, value: 200 });
    fireEvent.scroll(scroller);

    const followBtn = screen.getByRole('button', { name: 'Jump to latest' });
    expect(followBtn).toBeTruthy();
    fireEvent.click(followBtn);
    expect(screen.queryByRole('button', { name: 'Jump to latest' })).toBeNull();

    const layoutGroup = screen.getByRole('group', { name: 'Switch caption layout' });
    const layoutButtons = Array.from(layoutGroup.querySelectorAll('button'));
    expect(layoutButtons.map((b) => b.textContent)).toEqual(['Side by side', 'Stacked']);
    expect(layoutButtons[0]?.getAttribute('aria-pressed')).toBe('true');
    expect(container.querySelector('.caps.Reading')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Stacked' }));
    expect(layoutButtons[1]?.getAttribute('aria-pressed')).toBe('true');
    fireEvent.click(screen.getByRole('button', { name: 'Side by side' }));
    expect(layoutButtons[0]?.getAttribute('aria-pressed')).toBe('true');
    expect(container.querySelector('.caps.Reading')).toBeTruthy();
    localStorage.removeItem(LIVE_FONT_STORAGE_KEY);
  });

  it('estimates caption time for the active three-language session even if the next setup is bilingual', async () => {
    const frame = cut('connect');
    frame.columns.push({ ...frame.columns[0], language: 'th', lines: [] });
    for (const c of frame.columns) c.health = { is: 'Live' };
    const stop = startBus({
      async send() {},
      listen(on) {
        on({ kind: 'State', is: { ...EMPTY, me: 'did:zu:demo', keys: [['soniox', 'Granted']],
          left: 135_000, setup: { ...EMPTY.setup, shown: ['zh', 'en'] } } });
        on({ kind: 'Signal', is: { seq: 1, signal: { of: 'Session', is: makeSession({ is: 'Recording' }) } } });
        on({ kind: 'Signal', is: { seq: 1, signal: { of: 'Frame', is: frame } } });
        return () => {};
      },
    });
    try {
      render(<LivePage />);
      expect(await screen.findByText('≈ 15 min of captions')).toBeTruthy();
    } finally {
      stop();
    }
  });

  it('LivePage queries Transcript take 0 so live scrollback persists across chunks', async () => {
    const chunk0Lines: [string, Said][] = Array.from({ length: 10 }, (_, i) => [
      `c0-${i}`,
      {
        t0: i * 2_000,
        t1: i * 2_000 + 1_500,
        speaker: '1',
        language: 'en',
        text: `Archived live sentence ${i}`,
        translations: { zh: `直播归档句 ${i}` },
        via: { text: 'stt', zh: 'stt' },
        incomplete: false,
      },
    ]);
    const asked: Query[] = [];
    const bus: Bus = {
      async send() {},
      async query(q: Query): Promise<QueryReply> {
        asked.push(q);
        if (q.view === 'Transcript') {
          return {
            version: 1,
            value: {
              view: 'Transcript',
              data: {
                id: q.id,
                take: 0,
                chunk: 0,
                total_lines: 10,
                total_chunks: 1,
                lines: chunk0Lines,
              },
            },
          };
        }
        return { version: 1, value: { view: 'Recording', data: null } };
      },
      listen(on) {
        on({ kind: 'State', is: { ...EMPTY, setup: { ...EMPTY.setup, shown: ['zh'] } } });
        on({
          kind: 'Signal',
          is: {
            seq: 1,
            signal: { of: 'Session', is: makeSession({ is: 'Recording' }) },
          },
        });
        return () => {};
      },
    };
    const stop = startBus(bus);
    try {
      render(<LivePage />);
      expect(await screen.findByText('直播归档句 0')).toBeTruthy();
      expect(screen.getByText('直播归档句 9')).toBeTruthy();
      expect(asked.some((q) => q.view === 'Transcript' && q.take === 0 && q.chunk === 0)).toBe(true);
    } finally {
      stop();
    }
  });

  it('shows primary Reconnect and secondary Settings for transient AudioOnly busy state', () => {
    const onReconnect = vi.fn();
    const onOpenSettings = vi.fn();
    render(
      <LiveView
        session={makeSession({ is: 'AudioOnly', why: 'busy' })}
        frame={null}
        level={{ rms: 0.2, peak: 0.3 }}
        notes={[]}
        elapsedMs={5_000}
        captionsOpen={false}
        host={{ is: 'Idle' }}
        signedIn
        onPause={vi.fn()}
        onResume={vi.fn()}
        onStop={vi.fn()}
        onReconnect={onReconnect}
        onToggleCaptions={vi.fn()}
        onAddNote={vi.fn()}
        onRemoveNote={vi.fn()}
        onOpenSettings={onOpenSettings}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: 'Reconnect' }));
    expect(onReconnect).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole('button', { name: 'Settings' }));
    expect(onOpenSettings).toHaveBeenCalledTimes(1);
  });
});
