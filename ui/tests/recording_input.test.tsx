/** @vitest-environment jsdom */
export const RECORDING_INPUT_UI_SUITE = true;

import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { Profiler, useState } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Command } from '$proto/Command';
import type { Device } from '$proto/Device';
import type { Level } from '$proto/Level';
import type { Session } from '$proto/Session';
import type { Setup } from '$proto/Setup';
import { EMPTY } from '../dev/mock';
import {
  flushPendingSignals, followInput, noticesSource, recordingInputSource, resetChannel, startBus, take,
} from '../src/bus/channel';
import type { MeterReading } from '../src/bus/monitor';
import { ui } from '../src/bus/words';
import { LivePage } from '../src/pages/LivePage';
import { RecordingMonitor } from '../src/pages/RecordingMonitor';
import type { AudioInputControl } from '../src/pages/RecordingInput';
import { installDomMocks } from './dom';

const DEVICES: Device[] = [
  { id: 'built-in', name: 'Built-in Microphone', default: true },
  { id: 'usb', name: 'USB Microphone', default: false },
];
const DEFAULT_NAMED = 'System default (Built-in Microphone)';
const NEXT = (name: string) => `Applies to the next recording. This one keeps using ${name}.`;
const FALLBACK = (name: string) => `The chosen microphone isn’t connected. This recording is using ${name}.`;
const SYSTEM_ONLY = 'Computer audio only (mute microphone)';
const USB: Setup = { ...EMPTY.setup, sound: 'Mic', device: 'usb' };
const SYSTEM: Setup = { ...EMPTY.setup, sound: 'System', device: null };
const session: Session = {
  id: 'live-rec-1', started: 1_760_000_000_000, status: { is: 'Recording' },
  outbound: false, viewers: 0, event_title: null,
};
const input: MeterReading = { quiet: false, at: 25_000, review: false, rms: 1000, bars: [0.55] };

let restoreDom: () => void = () => {};
let seq = 0;

function level(is: Level) {
  act(() => {
    take({ kind: 'Signal', is: { seq: ++seq, signal: { of: 'Level', is } } });
    flushPendingSignals();
  });
}

function control(over: Partial<AudioInputControl> = {}): AudioInputControl {
  return {
    setup: EMPTY.setup, inUse: EMPTY.setup, devices: DEVICES, systemAudio: true,
    onSetup: vi.fn(), onRefreshDevices: vi.fn(), ...over,
  };
}

function monitor(over: Partial<Parameters<typeof RecordingMonitor>[0]> = {}) {
  return <RecordingMonitor status={{ is: 'Recording' }} input={input} sampled showDevice
    device={DEFAULT_NAMED} system={false} {...over} />;
}

const open = () => fireEvent.click(screen.getByRole('button', { name: DEFAULT_NAMED }));
const tagged = () => [...document.querySelectorAll('.input-panel-tag')].map(tag => tag.parentElement!.textContent);
const heading = () => document.querySelector('.input-panel-head strong')!.textContent;
const checked = () => screen.getAllByRole('menuitemradio')
  .filter(item => item.getAttribute('aria-checked') === 'true').map(item => item.textContent);
const number = () => document.querySelector('.input-meter .num')!.textContent;
const verdict = () => document.querySelector('.input-meter-verdict')!.textContent;
const fill = () => document.querySelector<HTMLElement>('.input-meter-fill')!.style.transform;

beforeEach(() => {
  restoreDom = installDomMocks({ reducedMotion: true });
  resetChannel();
  ui.lang = 'en';
  seq = 0;
});

afterEach(() => {
  cleanup();
  resetChannel();
  restoreDom();
});

describe('the recording bar input panel', () => {
  it('lists every microphone and computer-audio mode with the current one checked', () => {
    const audioInput = control();
    render(monitor({ audioInput }));
    expect(screen.queryByRole('menu')).toBeNull();
    open();
    expect(audioInput.onRefreshDevices).toHaveBeenCalledTimes(1);
    expect(screen.getAllByRole('menuitemradio').map(item => item.textContent)).toEqual([
      DEFAULT_NAMED, 'Built-in Microphone', 'USB Microphone',
      'Default microphone + computer audio (online meeting)', 'Computer audio only (mute microphone)',
    ]);
    expect(checked()).toEqual([DEFAULT_NAMED]);
    expect(screen.queryByRole('note')).toBeNull();
  });

  it('leaves out computer audio and says why where the system cannot capture it', () => {
    render(monitor({ audioInput: control({ systemAudio: false }) }));
    open();
    expect(screen.getAllByRole('menuitemradio')).toHaveLength(3);
    expect(screen.getByRole('note').textContent).toBe('Computer audio needs a newer system (macOS 14.6 or later)');
  });

  it('moves to another microphone of the same sound as soon as the core holds it', () => {
    const onSetup = vi.fn<(setup: Setup) => void>();
    const onRefreshDevices = vi.fn();
    const { rerender } = render(monitor({ audioInput: control({ onSetup, onRefreshDevices }) }));
    open();
    fireEvent.click(screen.getByRole('menuitemradio', { name: 'USB Microphone' }));
    expect(onSetup).toHaveBeenCalledTimes(1);
    expect(onSetup.mock.calls[0][0]).toEqual(USB);
    expect(onRefreshDevices).toHaveBeenCalledTimes(2);
    expect(screen.getByRole('menu')).toBeTruthy();
    expect(checked()).toEqual([DEFAULT_NAMED]);

    rerender(monitor({ device: 'USB Microphone', audioInput: control({ onSetup, setup: USB, inUse: USB }) }));
    expect(checked()).toEqual(['USB Microphone']);
    expect(tagged()).toEqual([]);
    expect(screen.queryByRole('note')).toBeNull();
    expect(heading()).toBe('USB Microphone');
    expect(screen.getByRole('button', { name: 'USB Microphone' }).textContent).toBe('USB Microphone');
    expect(screen.getByRole('meter', { name: 'Input level' })).toBeTruthy();

    fireEvent.click(screen.getByRole('menuitemradio', { name: 'USB Microphone' }));
    expect(onSetup).toHaveBeenCalledTimes(1);
  });

  it('keeps another sound for the next recording and names the input still in use', () => {
    const onSetup = vi.fn<(setup: Setup) => void>();
    const { rerender } = render(monitor({ audioInput: control({ onSetup }) }));
    open();
    fireEvent.click(screen.getByRole('menuitemradio', { name: SYSTEM_ONLY }));
    expect(onSetup.mock.calls[0][0]).toEqual(SYSTEM);

    rerender(monitor({ audioInput: control({ onSetup, setup: SYSTEM }) }));
    expect(checked()).toEqual([SYSTEM_ONLY]);
    expect(tagged()).toEqual([DEFAULT_NAMED + 'In use']);
    expect(screen.getByRole('note').textContent).toBe(NEXT(DEFAULT_NAMED));
    expect(heading()).toBe(DEFAULT_NAMED);
    expect(screen.getByRole('button', { name: DEFAULT_NAMED }).textContent).toBe(DEFAULT_NAMED);
  });

  it('says which microphone is recorded when the chosen one is not connected', () => {
    const gone: Setup = { ...EMPTY.setup, sound: 'Mic', device: 'unplugged' };
    render(monitor({ audioInput: control({ setup: gone, inUse: gone }) }));
    open();
    expect(checked()).toEqual([DEFAULT_NAMED]);
    expect(tagged()).toEqual([]);
    expect(screen.getByRole('note').textContent).toBe(FALLBACK(DEFAULT_NAMED));
  });

  it('shows only the level when no setup is available', () => {
    render(monitor());
    open();
    expect(screen.queryAllByRole('menuitemradio')).toHaveLength(0);
    expect(screen.getByRole('meter', { name: 'Input level' })).toBeTruthy();
  });

  it('is anchored to its button through the positioner, outside the bar and its notice', () => {
    const { container } = render(<div className="capsule"><div className="record-notice" />{monitor({ audioInput: control() })}</div>);
    open();
    const positioner = document.querySelector<HTMLElement>('.input-panel-position')!;
    expect(positioner.getAttribute('data-side')).toBe('top');
    expect(positioner.getAttribute('data-align')).toBe('center');
    expect(positioner.style.position).toMatch(/absolute|fixed/);
    expect(positioner.contains(screen.getByRole('menu'))).toBe(true);
    expect(container.contains(positioner)).toBe(false);
    expect(positioner.closest('.zt')?.getAttribute('data-theme')).toBe('light');
    expect(container.querySelector('.monitor-detail')).toBeNull();
    expect(container.querySelector('.record-monitor')!.getAttribute('data-detail')).toBe('input');
    expect(screen.getByRole('button', { name: DEFAULT_NAMED }).getAttribute('aria-expanded')).toBe('true');
  });

  it('opens, moves, chooses and closes from the keyboard, returning focus to the button', async () => {
    const user = userEvent.setup();
    const onSetup = vi.fn();
    render(monitor({ audioInput: control({ onSetup }) }));
    const button = screen.getByRole('button', { name: DEFAULT_NAMED });
    button.focus();
    await user.keyboard('{Enter}');
    expect(screen.getByRole('menu')).toBeTruthy();
    await waitFor(() => expect(screen.getByRole('menu').contains(document.activeElement)).toBe(true));
    await user.keyboard('{Home}');
    expect(document.activeElement?.textContent).toBe(DEFAULT_NAMED);
    expect(document.activeElement?.getAttribute('role')).toBe('menuitemradio');
    await user.keyboard('{ArrowDown}{ArrowDown}');
    expect(document.activeElement?.textContent).toBe('USB Microphone');
    await user.keyboard('{End}{ArrowUp}{ArrowUp}');
    expect(document.activeElement?.textContent).toBe('USB Microphone');
    await user.keyboard('{Enter}');
    expect(onSetup).toHaveBeenCalledWith({ ...EMPTY.setup, sound: 'Mic', device: 'usb' });
    await user.keyboard('{Escape}');
    await waitFor(() => expect(screen.queryByRole('menu')).toBeNull());
    await waitFor(() => expect(document.activeElement).toBe(button));
  });
});

describe('the input level meter', () => {
  it('places speech in the upper middle of a dB scale and reads a whole, steady number', () => {
    render(monitor());
    level({ at_ms: 100, rms: 2067, peak: 11_627 });
    open();
    for (let at_ms = 200; at_ms <= 1500; at_ms += 100) level({ at_ms, rms: 2067, peak: 11_627 });
    expect(number()).toBe('−24 dBFS');
    expect(verdict()).toBe('Level is good');
    expect(Number(/scaleX\((.+)\)/.exec(fill())![1])).toBeCloseTo(0.6, 2);
    const hold = document.querySelector<HTMLElement>('.input-meter-hold')!.style.transform;
    expect(Number(/translateX\((.+)%\)/.exec(hold)![1])).toBeCloseTo(-15, 0);
    const meter = screen.getByRole('meter');
    expect(meter.getAttribute('aria-valuenow')).toBe('-24');
    expect(meter.getAttribute('aria-valuetext')).toBe('Level is good');
    expect(meter.style.getPropertyValue('--meter-low')).toMatch(/^33\.3/);
    expect(meter.style.getPropertyValue('--meter-loud')).toBe('90%');
  });

  it('keeps the number still for a short dip between words', () => {
    render(monitor());
    open();
    for (let at_ms = 100; at_ms <= 1000; at_ms += 100) level({ at_ms, rms: 2067, peak: 11_627 });
    level({ at_ms: 1100, rms: 300, peak: 900 });
    level({ at_ms: 1200, rms: 300, peak: 900 });
    expect(number()).toBe('−24 dBFS');
    expect(verdict()).toBe('Level is good');
  });

  it('tells a weak input, silence and overload apart', () => {
    render(monitor());
    open();
    for (let at_ms = 100; at_ms <= 800; at_ms += 100) level({ at_ms, rms: 200, peak: 500 });
    expect(verdict()).toBe('Level is low');
    expect(document.querySelector('.input-meter')!.getAttribute('data-verdict')).toBe('low');
    for (let at_ms = 900; at_ms <= 1600; at_ms += 100) level({ at_ms, rms: 14_000, peak: 32_768 });
    expect(verdict()).toBe('Too loud, may distort');
    for (let at_ms = 1700; at_ms <= 16_000; at_ms += 100) level({ at_ms, rms: 0, peak: 0 });
    expect(verdict()).toBe('No sound detected');
    expect(number()).toBe('≤ −60 dBFS');
  });

  it('says there is no signal, or that it is paused, instead of showing a low level', () => {
    const { rerender } = render(monitor());
    open();
    for (let at_ms = 100; at_ms <= 800; at_ms += 100) level({ at_ms, rms: 2067, peak: 11_627 });
    expect(verdict()).toBe('Level is good');
    rerender(monitor({ sampled: false }));
    expect(verdict()).toBe('No input signal');
    expect(number()).toBe('—');
    expect(fill()).toBe('scaleX(0)');
    expect(screen.getByRole('meter').hasAttribute('aria-valuenow')).toBe(false);
    rerender(monitor({ sampled: false, status: { is: 'Paused' } }));
    expect(verdict()).toBe('Paused');
    rerender(monitor());
    level({ at_ms: 900, rms: 2067, peak: 11_627 });
    expect(number()).toBe('−24 dBFS');
  });

  it('draws new levels without rendering the recording bar', () => {
    const commits = vi.fn();
    render(<Profiler id="bar" onRender={commits}>{monitor({ audioInput: control() })}</Profiler>);
    open();
    for (let at_ms = 100; at_ms <= 1000; at_ms += 100) level({ at_ms, rms: 2067, peak: 11_627 });
    const settled = commits.mock.calls.length;
    const before = fill();
    for (let at_ms = 1100; at_ms <= 4000; at_ms += 100) level({ at_ms, rms: 2067 + at_ms, peak: 11_627 + at_ms });
    expect(fill()).not.toBe(before);
    expect(commits.mock.calls.length).toBe(settled);
  });

  it('is not rendered again when the page passes a new reading of the same state', () => {
    const audioInput = control();
    let pass: (at: number) => void = () => {};
    function Page() {
      const [at, setAt] = useState(25_000);
      pass = setAt;
      return monitor({ audioInput, input: { ...input, at, rms: at % 977 } });
    }
    const { container } = render(<Page />);
    open();
    const bar = container.querySelector('.record-monitor')!;
    const rendered = () => Object.entries(bar).find(([key]) => key.startsWith('__reactProps$'))![1].onBlur;
    const first = rendered();
    expect(first).toBeTypeOf('function');
    for (let at = 25_100; at <= 28_000; at += 100) act(() => pass(at));
    expect(rendered()).toBe(first);
    act(() => pass(-1));
    expect(rendered()).toBe(first);
  });
});

describe('the input level meter in motion', () => {
  it('moves every frame between two samples and stops drawing once it has arrived', () => {
    restoreDom();
    restoreDom = installDomMocks({ reducedMotion: false });
    vi.useFakeTimers({ toFake: ['requestAnimationFrame', 'cancelAnimationFrame', 'performance', 'setTimeout', 'clearTimeout'] });
    try {
      render(monitor());
      open();
      level({ at_ms: 100, rms: 2067, peak: 11_627 });
      const seen = new Set<string>();
      for (let frame = 0; frame < 6; frame++) {
        act(() => { vi.advanceTimersToNextFrame(); });
        seen.add(fill());
      }
      expect(seen.size).toBe(6);
      const scales = [...seen].map(each => Number(/scaleX\((.+)\)/.exec(each)![1]));
      expect(scales).toEqual([...scales].sort((a, b) => a - b));
      expect(scales.at(-1)).toBeLessThanOrEqual(0.6);
      act(() => { vi.advanceTimersByTime(4000); });
      expect(Number(/scaleX\((.+)\)/.exec(fill())![1])).toBeCloseTo(0.6, 2);
      expect(number()).toBe('−24 dBFS');
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      cleanup();
      vi.useRealTimers();
    }
  });
});

describe('the input a running recording uses', () => {
  const state = (setup: Setup, devices = DEVICES) => take({ kind: 'State', is: { ...EMPTY, devices, setup } });

  it('follows the microphone of a setup that keeps its sound, and nothing of one that changes it', () => {
    const mic = { sound: 'Mic', device: null } as const;
    expect(followInput(null, USB)).toEqual({ sound: 'Mic', device: 'usb' });
    expect(followInput(mic, USB)).toEqual({ sound: 'Mic', device: 'usb' });
    expect(followInput(mic, { ...EMPTY.setup, sound: 'Both', device: 'usb' })).toBe(mic);
    expect(followInput(mic, SYSTEM)).toBe(mic);
    expect(followInput(mic, { ...EMPTY.setup, keep: 7 })).toBe(mic);
  });

  it('is kept from the start of the recording to its end', () => {
    state(EMPTY.setup);
    expect(recordingInputSource.getSnapshot()).toBeNull();
    take({ kind: 'Signal', is: { seq: 1, signal: { of: 'Session', is: session } } });
    flushPendingSignals();
    const started = recordingInputSource.getSnapshot();
    expect(started).toEqual({ sound: 'Mic', device: null });
    state({ ...EMPTY.setup, keep: 7 });
    expect(recordingInputSource.getSnapshot()).toBe(started);
    state(USB);
    expect(recordingInputSource.getSnapshot()).toEqual({ sound: 'Mic', device: 'usb' });
    state({ ...EMPTY.setup, sound: 'Both', device: 'built-in' });
    state(SYSTEM);
    expect(recordingInputSource.getSnapshot()).toEqual({ sound: 'Mic', device: 'usb' });
    state(EMPTY.setup);
    expect(recordingInputSource.getSnapshot()).toEqual({ sound: 'Mic', device: null });
    take({ kind: 'Signal', is: { seq: 2, signal: { of: 'Session', is: null } } });
    flushPendingSignals();
    expect(recordingInputSource.getSnapshot()).toBeNull();
  });

  function livePage(refuse: { code?: string } = {}) {
    const sent: Command[] = [];
    let push: Parameters<Parameters<typeof startBus>[0]['listen']>[0] = () => {};
    const stop = startBus({
      async send(command) {
        if (command.do === 'Setup' && refuse.code) throw refuse.code;
        sent.push(command);
      },
      listen(on) {
        push = on;
        on({ kind: 'State', is: { ...EMPTY, devices: DEVICES } });
        on({ kind: 'Signal', is: { seq: 1, signal: { of: 'Session', is: session } } });
        return () => {};
      },
    });
    act(() => flushPendingSignals());
    render(<LivePage />);
    const held = (setup: Setup, devices = DEVICES) =>
      act(() => push({ kind: 'State', is: { ...EMPTY, devices, setup } }));
    return { sent, held, stop };
  }

  it('switches the live page to the chosen microphone once the core holds the setup', () => {
    const { sent, held, stop } = livePage();
    try {
      open();
      fireEvent.click(screen.getByRole('menuitemradio', { name: 'USB Microphone' }));
      expect(sent).toEqual([{ do: 'RefreshDevices' }, { do: 'Setup', setup: USB }, { do: 'RefreshDevices' }]);
      expect(checked()).toEqual([DEFAULT_NAMED]);
      held(USB);
      expect(checked()).toEqual(['USB Microphone']);
      expect(tagged()).toEqual([]);
      expect(screen.queryByRole('note')).toBeNull();
      expect(heading()).toBe('USB Microphone');
      expect(screen.getByRole('button', { name: 'USB Microphone' })).toBeTruthy();
      expect(screen.queryByRole('button', { name: DEFAULT_NAMED })).toBeNull();
      level({ at_ms: 100, rms: 2067, peak: 11_627 });
      expect(screen.getByRole('meter').getAttribute('aria-valuenow')).not.toBeNull();
    } finally {
      stop();
    }
  });

  it('keeps a change of sound for the next recording, then follows the microphone again', () => {
    const { sent, held, stop } = livePage();
    try {
      open();
      fireEvent.click(screen.getByRole('menuitemradio', { name: SYSTEM_ONLY }));
      expect(sent).toContainEqual({ do: 'Setup', setup: SYSTEM });
      held(SYSTEM);
      expect(checked()).toEqual([SYSTEM_ONLY]);
      expect(tagged()).toEqual([DEFAULT_NAMED + 'In use']);
      expect(screen.getByRole('note').textContent).toBe(NEXT(DEFAULT_NAMED));
      expect(screen.getByRole('button', { name: DEFAULT_NAMED })).toBeTruthy();
      held(USB);
      expect(checked()).toEqual(['USB Microphone']);
      expect(screen.queryByRole('note')).toBeNull();
      expect(screen.getByRole('button', { name: 'USB Microphone' })).toBeTruthy();
    } finally {
      stop();
    }
  });

  it('stays on the microphone in use and says why when the core refuses the setup', async () => {
    const { sent, stop } = livePage({ code: 'desk.busy' });
    try {
      open();
      fireEvent.click(screen.getByRole('menuitemradio', { name: 'USB Microphone' }));
      await waitFor(() => expect(noticesSource.getSnapshot().map(notice => notice.code)).toEqual(['desk.busy']));
      expect(sent.filter(command => command.do === 'Setup')).toEqual([]);
      expect(checked()).toEqual([DEFAULT_NAMED]);
      expect(heading()).toBe(DEFAULT_NAMED);
      expect(screen.getByRole('button', { name: DEFAULT_NAMED })).toBeTruthy();
      expect(screen.queryByRole('note')).toBeNull();
    } finally {
      stop();
    }
  });

  it('names the default microphone when the chosen one has gone from the list', () => {
    const { held, stop } = livePage();
    try {
      open();
      fireEvent.click(screen.getByRole('menuitemradio', { name: 'USB Microphone' }));
      held(USB, DEVICES.slice(0, 1));
      expect(checked()).toEqual([DEFAULT_NAMED]);
      expect(heading()).toBe(DEFAULT_NAMED);
      expect(screen.getByRole('button', { name: DEFAULT_NAMED })).toBeTruthy();
      expect(screen.getByRole('note').textContent).toBe(FALLBACK(DEFAULT_NAMED));
    } finally {
      stop();
    }
  });
});
