// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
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
import { HomeView } from '../src/pages/HomePage';
import { LiveCaptions } from '../src/pages/LiveCaptions';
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

    fireEvent.click(screen.getByRole('button', { name: 'Add to Captions' }));
    fireEvent.click(screen.getByRole('menuitem', { name: 'ไทย' }));
    expect(onSetup).toHaveBeenCalledWith(
      expect.objectContaining({ spoken: ['zh', 'en'], shown: ['zh', 'en', 'th'] }),
    );

    onSetup.mockClear();
    const removeEnglishBtns = screen.getAllByRole('button', { name: 'Remove English' });
    fireEvent.click(removeEnglishBtns[1]);
    expect(onSetup).toHaveBeenCalledWith(expect.objectContaining({ spoken: ['zh', 'en'], shown: ['zh'] }));

    onSetup.mockClear();
    fireEvent.click(screen.getByRole('button', { name: 'Add to Spoken languages' }));
    fireEvent.click(screen.getByRole('menuitem', { name: '日本語' }));
    expect(onSetup).toHaveBeenCalledWith(
      expect.objectContaining({ spoken: ['zh', 'en', 'ja'], shown: ['zh', 'en'] }),
    );

    onSetup.mockClear();
    const audioTrigger = screen.getByRole('button', { name: 'Audio input' });
    expect(screen.getByText('System default (Built-in Mic)')).toBeTruthy();
    fireEvent.click(audioTrigger);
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
    fireEvent.click(screen.getByRole('button', { name: 'Import' }));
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

    expect(screen.getByText('Auto')).toBeTruthy();
    const lastShown = screen.getByRole('button', { name: '中文' }) as HTMLButtonElement;
    expect(lastShown.disabled).toBe(true);
    fireEvent.click(lastShown);
    expect(onSetup).not.toHaveBeenCalled();

    expect(screen.getByText('No key for live text')).toBeTruthy();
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
    expect(screen.getByText('No key for live text')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Settings' }));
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
    expect(screen.queryByText('No key for live text')).toBeNull();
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

    const trigger = screen.getByRole('button', { name: '录入设备' });
    expect(screen.getByText('USB Mic')).toBeTruthy();
    fireEvent.click(trigger);
    fireEvent.click(
      screen.getByRole('menuitemradio', { name: 'USB Mic + 电脑播放声（线上会议）' }),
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

    const mutedTrigger = screen.getByRole('button', { name: '录入设备' });
    expect(mutedTrigger.classList.contains('warn')).toBe(true);
    expect(screen.getByText('仅电脑播放声（关闭麦克风）')).toBeTruthy();

    fireEvent.click(mutedTrigger);
    fireEvent.click(screen.getByRole('menuitemradio', { name: '系统默认（Built-in Mic）' }));
    expect(onSetup).toHaveBeenCalledWith(expect.objectContaining({ sound: 'Mic', device: null }));
  });

  it('keeps Import enabled while a live recording session is active', () => {
    const onImport = vi.fn();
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
        onStart={vi.fn()}
        onSetup={vi.fn()}
        onImport={onImport}
        onHost={vi.fn()}
        onGoLive={vi.fn()}
        onOpenSettings={vi.fn()}
      />,
    );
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
  it('leaves healthy input and captions quiet while keeping device details and retry', () => {
    const onReconnect = vi.fn();
    const input = { quiet: false, at: 25000, review: false, rms: 1000, bars: [0.55] };
    const props = { input, onReconnect, device: 'Microphone', system: false };
    const { container, rerender } = render(<RecordingMonitor {...props} status={{ is: 'Recording' }} />);
    expect(container.querySelector('[role=tooltip]')).toBeNull();
    expect(container.querySelector('button.monitor-captions')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Microphone' }));
    expect(screen.getByText(/dBFS/)).toBeTruthy();
    expect(screen.queryByText(/sound is coming in/i)).toBeNull();
    fireEvent.keyDown(document, { key: 'Escape' });
    rerender(<RecordingMonitor {...props} status={{ is: 'AudioOnly', why: 'silent' }} />);
    fireEvent.click(screen.getByRole('button', { name: /Click to reconnect captions/ }));
    expect(onReconnect).toHaveBeenCalledOnce();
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

  it('displays all 5 session statuses and switches between Pause and Resume', () => {
    const statuses: [Status, string, 'Pause' | 'Resume'][] = [
      [{ is: 'Recording' }, 'Recording', 'Pause'],
      [{ is: 'Paused' }, 'Paused', 'Resume'],
      [{ is: 'AudioOnly', why: 'captions.no_key' }, 'Recording · audio only · No key for live text', 'Pause'],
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
        update={null}
        onPause={onPause}
        onResume={onResume}
        onStop={vi.fn()}
        onReconnect={vi.fn()}
        onToggleCaptions={vi.fn()}
        onAddNote={vi.fn()}
        onRemoveNote={vi.fn()}
        onUpdate={vi.fn()}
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
          update={null}
          onPause={onPause}
          onResume={onResume}
          onStop={vi.fn()}
          onReconnect={vi.fn()}
          onToggleCaptions={vi.fn()}
          onAddNote={vi.fn()}
          onRemoveNote={vi.fn()}
          onUpdate={vi.fn()}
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
      update: null,
      initialNotesOpen: true,
      onPause: vi.fn(),
      onResume: vi.fn(),
      onStop,
      onReconnect: vi.fn(),
      onToggleCaptions: vi.fn(),
      onAddNote,
      onRemoveNote: vi.fn(),
      onUpdate: vi.fn(),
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
        update={null}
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
        onUpdate={vi.fn()}
        onSignIn={onSignIn}
      />,
    );

    expect(screen.getByText('No key for live text', { selector: 'p' })).toBeTruthy();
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
        update={null}
        transcriptLines={lines}
        shownLangs={['zh']}
        onPause={vi.fn()}
        onResume={vi.fn()}
        onStop={vi.fn()}
        onReconnect={vi.fn()}
        onToggleCaptions={vi.fn()}
        onAddNote={vi.fn()}
        onRemoveNote={vi.fn()}
        onUpdate={vi.fn()}
      />,
    );

    expect(screen.getByText('Line number 0 spoken')).toBeTruthy();
    expect(screen.getByText('第 0 句译文')).toBeTruthy();
    expect(screen.getByText('Line number 11 spoken')).toBeTruthy();
    expect(screen.getByText('第 11 句译文')).toBeTruthy();

    const stage = container.querySelector('.live-stage')!;
    expect(stage.getAttribute('style')).toContain(`${LIVE_FONT_DEFAULT_PX}px`);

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
        update={null}
        signedIn
        onPause={vi.fn()}
        onResume={vi.fn()}
        onStop={vi.fn()}
        onReconnect={onReconnect}
        onToggleCaptions={vi.fn()}
        onAddNote={vi.fn()}
        onRemoveNote={vi.fn()}
        onUpdate={vi.fn()}
        onOpenSettings={onOpenSettings}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: 'Reconnect' }));
    expect(onReconnect).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole('button', { name: 'Settings' }));
    expect(onOpenSettings).toHaveBeenCalledTimes(1);
  });
});
