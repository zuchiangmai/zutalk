// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Calendar } from '$proto/Calendar';
import type { Command } from '$proto/Command';
import type { HostEvent } from '$proto/HostEvent';
import type { OutboundRow } from '$proto/OutboundRow';
import type { RecordingView } from '$proto/RecordingView';
import type { Session } from '$proto/Session';
import type { State } from '$proto/State';
import { EMPTY } from '../dev/mock';
import { send } from '../src/bus/act';
import { cityLoadSource, resetChannel, startBus } from '../src/bus/channel';
import {
  estimateAudioMb,
  FILE_GRACE_MS,
  filePhaseStep,
  HOLD_TO_FILE_MS,
  type FilePhase,
  type FilePhaseEvent,
} from '../src/bus/filing';
import { go, leavingHostArm, type Route } from '../src/bus/route';
import { ui } from '../src/bus/words';
import { CityEventPicker } from '../src/pages/CityEventPicker';
import { FileArchiveCard, FileArchiveView } from '../src/pages/FileArchiveCard';
import { HostPage, HostView } from '../src/pages/HostPage';
import { LivePage, LiveView } from '../src/pages/LivePage';
import { OutboundPage, OutboundView } from '../src/pages/OutboundPage';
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
  vi.useRealTimers();
});

const SAMPLE_EVENT: HostEvent = {
  city: 'chiangmai.zuzalu.ink',
  event: 'zu://did:zu:org/ev/event/open-mic',
  title: 'Open mic: next month city',
  start: 1_760_000_000_000,
};

const SAMPLE_CALENDAR: Calendar = {
  address: 'chiangmai.zuzalu.ink',
  did: 'did:zu:citycm',
  events: [
    { path: 'zu://did:zu:org/ev/event/old', title: 'Earlier workshop', start: 1_759_900_000_000 },
    { path: SAMPLE_EVENT.event, title: SAMPLE_EVENT.title, start: 1_760_000_000_000 },
    { path: 'zu://did:zu:org/ev/event/next', title: 'Thai corner', start: 1_760_100_000_000 },
  ],
};

const RENAMED: Calendar = {
  ...SAMPLE_CALENDAR,
  events: [{ ...SAMPLE_CALENDAR.events[1], title: 'Open mic with guests', start: 1_760_000_300_000 }],
};

const FILING: OutboundRow['filing'] = {
  city: SAMPLE_EVENT.city,
  did: SAMPLE_CALENDAR.did,
  event: SAMPLE_EVENT.event,
  title: SAMPLE_EVENT.title,
  audio: true,
  key: 'archive-1',
  state: 'city.filed',
};

function startCalendarBus(rows: OutboundRow[] = [], host: State['host'] = { is: 'Idle' }) {
  const commands: Command[] = [];
  let calendar = SAMPLE_CALENDAR;
  let version = 1;
  let delay: Promise<void> | undefined;
  let emit: (event: import('$proto/Event').Event) => void = () => {};
  const stop = startBus({
    send: async command => { commands.push(command); },
    query: async query => {
      if (query.view === 'Outbound') return { version, value: { view: 'Outbound', data: { rows: rows.slice(query.offset, query.offset + query.limit), total: rows.length } } };
      await delay;
      return { version, value: { view: 'Calendar', data: calendar } };
    },
    listen(on) {
      emit = on;
      on({ kind: 'State', is: {
        ...EMPTY,
        me: 'did:zu:host',
        setup: { ...EMPTY.setup, city: SAMPLE_EVENT.city, language: 'en' },
        host,
      } });
      return () => {};
    },
  });
  return {
    commands, stop,
    refresh: async (next: Calendar, pending?: Promise<void>) => act(async () => {
      delay = pending;
      calendar = next;
      emit({ kind: 'Invalidate', is: { view: 'Calendar', key: null, version: ++version } });
    }),
  };
}

function makeRecording(overrides: Partial<RecordingView> = {}): RecordingView {
  return {
    row: {
      id: 'rec-host-1',
      started: 1_760_000_000_000,
      length_ms: 4_360_000, // 1:12:40 -> ~139 MB
      title: SAMPLE_EVENT.title,
      title_by: 'Event',
      tags: [],
      topics: [],
      preview: 'Shared kitchen opens five days a week.',
      spoken: ['zh', 'en'],
      draft: false,
      audio: true,
      filed: false,
      refine_failed: null,
    },
    shown: ['zh', 'en', 'th'],
    source: 'mic',
    take: 1,
    takes: [{ take: 1, lines: 12, is_live: false, is_current: true, written_at: 1_760_004_360_000 }],
    speakers: { '1': 'Host' },
    notes: [],
    note: '',
    filed: null,
    refine: { is: 'Refined', take: 1 },
    topics: [],
    title_candidates: [],
    audio_ext: 'opus',
    ...overrides,
  };
}

describe('Continuous city agenda', () => {
  const start = Date.UTC(2026, 11, 26, 10, 30);
  const day = 86_400_000;
  const calendar: Calendar = {
    address: 'city.example',
    did: 'did:zu:city',
    events: Array.from({ length: 420 }, (_, i) => ({
      title: 'Session ' + i,
      start: start + i * day,
      end: start + i * day + 3_600_000,
      tz: 'UTC',
      path: 'ev/' + i,
      place: 'Room ' + i,
    })),
  };

  it('opens around the recording, keeps older and later sessions searchable and ignores import time', async () => {
    const recording = makeRecording({
      row: { ...makeRecording().row, started: start + 74 * day + 240_000 },
    });
    const props = {
      recording,
      calendar,
      nowMs: start + 334 * day + 240_000,
      signedIn: true,
      defaultOpen: true,
      onLoadCity: vi.fn(),
      onConfirmFile: vi.fn(),
      onRequireSignIn: vi.fn(),
    };
    const { rerender } = render(<FileArchiveView {...props} />);
    const trigger = screen.getByRole('button', { name: 'Event' });
    fireEvent.click(trigger);
    expect(await screen.findByRole('option', { name: /Session 74 / })).toBeTruthy();
    expect(screen.getAllByRole('option').length).toBeLessThan(30);
    expect(screen.getByText('Recording started at 10:34')).toBeTruthy();
    const search = screen.getByRole('searchbox');
    for (const i of [0, 419]) {
      fireEvent.change(search, { target: { value: 'Room ' + i } });
      expect(await screen.findByRole('option', { name: new RegExp('Session ' + i + ' ') })).toBeTruthy();
    }
    fireEvent.change(search, { target: { value: 'no matches' } });
    fireEvent.click(screen.getByRole('button', { name: 'Clear Search' }));
    expect(await screen.findByRole('option', { name: /Session 74 / })).toBeTruthy();
    fireEvent.keyDown(search, { key: 'Escape' });
    expect(document.activeElement).toBe(trigger);
    rerender(<FileArchiveView {...props} recording={{ ...recording, source: 'file' }} />);
    fireEvent.click(trigger);
    expect(await screen.findByRole('option', { name: /Session 333 / })).toBeTruthy();
    expect(screen.queryByText(/Recording started at/)).toBeNull();
    expect(props.onConfirmFile).not.toHaveBeenCalled();
  });

  it('finds a refreshed name in place, selects its current path by keyboard and reopens on that choice', async () => {
    const event = calendar.events[0];
    const updated = { ...event, title: 'A new session title', aliases: ['Longevity Workshop #1'] };
    const refreshed = { ...calendar, events: [updated, ...calendar.events.slice(1)] };
    const props = {
      calendar,
      selectedPath: null,
      nowMs: start + 250 * day,
      onSelect: vi.fn(),
      onLoadCity: vi.fn(),
      allowClear: true,
    };
    const { rerender } = render(<div className="zt" data-theme="dark"><CityEventPicker {...props} /></div>);
    const trigger = screen.getByRole('button', { name: 'Event' });
    fireEvent.click(trigger);
    expect(screen.getByRole('dialog').closest('.zt')?.getAttribute('data-theme')).toBe('dark');
    expect(await screen.findByRole('option', { name: /Session 250 / })).toBeTruthy();
    const input = screen.getByRole('searchbox');
    expect(input).toBe(document.activeElement);
    fireEvent.change(input, { target: { value: '12月26日' } });
    expect(await screen.findByRole('option', { name: /Session 0 / })).toBeTruthy();
    fireEvent.change(input, { target: { value: 'workshop01' } });
    expect(screen.getByText('No matching events')).toBeTruthy();
    rerender(<div className="zt" data-theme="dark"><CityEventPicker {...props} calendar={refreshed} /></div>);
    expect(await screen.findByRole('option', { name: /A new session title.*Formerly Longevity Workshop #1/ })).toBeTruthy();
    expect(input).toBe(document.activeElement);
    fireEvent.keyDown(input, { key: 'Enter' });
    expect(props.onSelect).toHaveBeenCalledWith(updated);
    expect(screen.queryByRole('dialog')).toBeNull();
    rerender(<div className="zt" data-theme="dark"><CityEventPicker {...props} calendar={refreshed} selectedPath={updated.path} /></div>);
    expect(trigger.textContent).toContain('10:30–11:30');
    expect(trigger.textContent).toContain('Room 0');
    fireEvent.click(trigger);
    expect(await screen.findByRole('option', { name: /A new session title/, selected: true })).toBeTruthy();
    expect(screen.queryByText(/Formerly/)).toBeNull();
    const reopened = screen.getByRole('searchbox');
    fireEvent.keyDown(reopened, { key: 'ArrowDown' });
    fireEvent.keyDown(reopened, { key: 'ArrowDown' });
    fireEvent.keyDown(reopened, { key: 'Enter' });
    expect(props.onSelect).toHaveBeenLastCalledWith(calendar.events[1]);
    fireEvent.click(trigger);
    fireEvent.click(screen.getByRole('option', { name: 'No event selected' }));
    expect(props.onSelect).toHaveBeenLastCalledWith(null);
  });
});

describe('City event renames', () => {
  const city = { do: 'City', address: SAMPLE_EVENT.city };

  it('checks again when returning to the host window and shares an in-flight refresh', async () => {
    const bus = startCalendarBus([], {
      is: 'Armed', event: SAMPLE_EVENT, captions: false, viewers: 0, link: null,
    });
    try {
      const page = render(<HostPage />);
      await bus.refresh(SAMPLE_CALENDAR);
      act(() => { window.dispatchEvent(new Event('focus')); });
      act(() => { window.dispatchEvent(new Event('focus')); });
      expect(bus.commands).toEqual([city, city]);
      await bus.refresh(RENAMED);
      page.unmount();
      act(() => { window.dispatchEvent(new Event('focus')); });
      expect(bus.commands).toEqual([city, city]);
    } finally {
      bus.stop();
    }
  });

  it.each([SAMPLE_EVENT, null])('only refreshes a bound event on returning to a live recording (%j)', async event => {
    const commands: Command[] = [];
    const stop = startBus({
      send: async command => { commands.push(command); },
      listen(on) {
        on({ kind: 'State', is: {
          ...EMPTY, me: 'did:zu:host', setup: { ...EMPTY.setup, city: 'other.example', language: 'en' },
          host: { is: 'Live', event, outbound: true, viewers: 2, link: 'https://zutalk.example/r/demo' },
        } });
        on({ kind: 'Signal', is: { seq: 1, signal: { of: 'Session', is: {
          id: 'live-host', started: 1, status: { is: 'Recording' },
          outbound: true, viewers: 2, event_title: event?.title ?? null,
        } } } });
        return () => {};
      },
    });
    try {
      render(<LivePage />);
      expect(await screen.findByText('2 watching')).toBeTruthy();
      expect(commands).toEqual([]);
      act(() => { window.dispatchEvent(new Event('focus')); });
      expect(commands).toEqual(event ? [city] : []);
    } finally {
      stop();
    }
  });

  it('does not create an audience room when personal cloud captions are disabled', () => {
    const commands: Command[] = [];
    const stop = startBus({
      send: async command => { commands.push(command); },
      listen(on) {
        on({ kind: 'State', is: { ...EMPTY, me: 'did:zu:host',
          setup: { ...EMPTY.setup, record_only: true, shown: ['en', 'th'] } } });
        return () => {};
      },
    });
    try {
      render(<HostPage />);
      expect(commands.filter(c => c.do === 'HostArm')).toEqual([{ do: 'HostArm', captions: false, event: null }]);
      expect(screen.getByText(/Turn on cloud captions to share/)).toBeTruthy();
    } finally {
      stop();
    }
  });

  it('updates the host banner, picker and QR without rearming, including after a warm re-entry', async () => {
    const host: State['host'] = {
      is: 'Armed', event: SAMPLE_EVENT, captions: true, viewers: 2, link: 'https://zutalk.example/r/demo',
    };
    const bus = startCalendarBus([], host);
    try {
      const first = render(<HostPage />);
      await bus.refresh(SAMPLE_CALENDAR);
      first.unmount();
      const second = render(<HostPage />);
      second.unmount();
      render(<HostPage />);
      expect(bus.commands).toEqual([city, city]);
      fireEvent.click(screen.getByRole('button', { name: 'Enlarge QR' }));
      await bus.refresh(RENAMED);
      expect(screen.queryByText(SAMPLE_EVENT.title)).toBeNull();
      expect(within(screen.getByRole('dialog')).getByText(RENAMED.events[0].title)).toBeTruthy();
      expect(screen.getByRole('button', { name: 'Event' }).textContent).toContain(RENAMED.events[0].title);
      expect(bus.commands).toEqual([city, city]);
      fireEvent.click(screen.getAllByRole('button', { name: 'Close' })[0]);
      fireEvent.click(screen.getByRole('button', { name: 'Captions' }));
      expect(bus.commands.at(-1)).toEqual({
        do: 'HostArm', captions: false,
        event: { ...SAMPLE_EVENT, title: RENAMED.events[0].title, start: RENAMED.events[0].start },
      });
    } finally {
      bus.stop();
    }
  });

  it('only refreshes a private archive picker on opening and preserves the same event on a manual refresh', async () => {
    const bus = startCalendarBus();
    try {
      render(<FileArchiveCard recording={makeRecording()} />);
      await act(async () => {});
      expect(bus.commands).toEqual([]);
      fireEvent.click(screen.getByRole('button', { name: 'File to an event' }));
      expect(bus.commands).toEqual([city]);
      await bus.refresh(SAMPLE_CALENDAR);
      fireEvent.click(screen.getByRole('button', { name: 'Event' }));
      fireEvent.click(await screen.findByRole('option', { name: /Open mic/ }));
      fireEvent.click(screen.getByRole('button', { name: 'Refresh calendar' }));
      expect(bus.commands).toEqual([city, city]);
      expect(screen.getByRole('button', { name: 'Hold to file' }).hasAttribute('disabled')).toBe(true);
      await bus.refresh(RENAMED);
      expect(screen.getByRole('button', { name: 'Event' }).textContent).toContain(RENAMED.events[0].title);
      expect(screen.getByRole('button', { name: 'Hold to file' }).hasAttribute('disabled')).toBe(false);
      fireEvent.click(screen.getByRole('button', { name: 'Don’t file' }));
      fireEvent.click(screen.getByRole('button', { name: 'File to an event' }));
      expect(bus.commands).toEqual([city, city, city]);
    } finally {
      bus.stop();
    }
  });

  it('uses a matching calendar for a filed label and keeps the stored title for a different city identity', async () => {
    const bus = startCalendarBus();
    try {
      render(<FileArchiveCard recording={makeRecording({ filed: FILING })} />);
      await bus.refresh(RENAMED);
      expect(screen.getByText(`${FILING.city} · ${RENAMED.events[0].title}`)).toBeTruthy();
      await bus.refresh({ ...RENAMED, did: 'did:zu:other' });
      expect(screen.getByText(`${FILING.city} · ${FILING.title}`)).toBeTruthy();
      fireEvent.click(screen.getByRole('button', { name: 'Re-file' }));
      expect(bus.commands).toEqual([city, city]);
      expect(screen.queryByRole('button', { name: 'Hold to file' })).toBeNull();
      expect(screen.queryByText(/transcript, translations and speaker names/i)).toBeNull();
    } finally {
      bus.stop();
    }
  });

  it('waits for the new Calendar query before enabling filing, even when the old event is cached', async () => {
    const bus = startCalendarBus();
    try {
      render(<FileArchiveCard recording={makeRecording()} hostEvent={SAMPLE_EVENT} defaultOpen />);
      await screen.findByText(SAMPLE_EVENT.title);
      let resolve!: () => void;
      await bus.refresh(RENAMED, new Promise<void>(done => { resolve = done; }));
      const hold = screen.getByRole('button', { name: 'Hold to file' });
      expect(hold.hasAttribute('disabled')).toBe(true);
      await act(async () => resolve());
      expect(screen.getByText(RENAMED.events[0].title)).toBeTruthy();
      expect(hold.hasAttribute('disabled')).toBe(false);
    } finally {
      bus.stop();
    }
  });

  it('refreshes outbound filings once per page and leaves recording titles and other cities untouched', async () => {
    const rows = [FILING, FILING, { ...FILING, city: 'other.example' }, { ...FILING, did: 'did:zu:other' }]
      .map((filing, index) => ({ id: String(index), title: `My notes ${index}`, started: 1, filing }));
    const bus = startCalendarBus(rows);
    try {
      render(<OutboundPage />);
      await screen.findByText('My notes 0');
      await bus.refresh(RENAMED);
      expect(bus.commands).toEqual([city]);
      expect(screen.getAllByText(`${FILING.city} · ${RENAMED.events[0].title}`)).toHaveLength(2);
      expect(screen.getByText(`${FILING.city} · ${FILING.title}`)).toBeTruthy();
      expect(screen.getByText(`other.example · ${FILING.title}`)).toBeTruthy();
      expect(screen.getAllByText(/My notes/)).toHaveLength(4);
    } finally {
      bus.stop();
    }
  });

  it('does not fetch an unrelated historical city when browsing outbound or opening a filed recording', async () => {
    const filing = { ...FILING, city: 'past.example' };
    const bus = startCalendarBus([{ id: 'rec-1', title: 'My notes', started: 1, filing }]);
    try {
      const outbound = render(<OutboundPage />);
      await screen.findByText('My notes');
      outbound.unmount();
      render(<FileArchiveCard recording={makeRecording({ filed: filing })} />);
      expect(screen.getByText(`${filing.city} · ${filing.title}`)).toBeTruthy();
      expect(bus.commands).toEqual([]);
      fireEvent.click(screen.getByRole('button', { name: 'Re-file' }));
      expect(bus.commands).toEqual([{ do: 'City', address: filing.city }]);
    } finally {
      bus.stop();
    }
  });

  it('waits for an earlier city load and never selects its same-path event', async () => {
    const bus = startCalendarBus();
    const other = { do: 'City' as const, address: 'other.example' };
    try {
      await send(other);
      render(<FileArchiveCard recording={makeRecording()} hostEvent={SAMPLE_EVENT} defaultOpen />);
      expect(bus.commands).toEqual([other]);
      await bus.refresh({ ...RENAMED, address: other.address });
      expect(screen.queryByText(RENAMED.events[0].title)).toBeNull();
      expect(screen.queryByRole('button', { name: 'Hold to file' })).toBeNull();
      expect(bus.commands).toEqual([other, city]);
      await bus.refresh(SAMPLE_CALENDAR);
      expect(screen.getByText(SAMPLE_EVENT.title)).toBeTruthy();
      expect(screen.getByRole('button', { name: 'Hold to file' }).hasAttribute('disabled')).toBe(false);
    } finally {
      bus.stop();
    }
  });

  it('keeps a manual city change visible and clears the old selection even if the path exists in both cities', async () => {
    const bus = startCalendarBus();
    try {
      render(<FileArchiveCard recording={makeRecording()} hostEvent={SAMPLE_EVENT} defaultOpen />);
      await bus.refresh(SAMPLE_CALENDAR);
      fireEvent.click(screen.getByRole('button', { name: 'Change city' }));
      const address = 'new.example';
      fireEvent.change(screen.getByRole('textbox', { name: 'City' }), { target: { value: address } });
      fireEvent.click(screen.getByRole('button', { name: 'Load calendar' }));
      expect(screen.getByDisplayValue(address)).toBeTruthy();
      await bus.refresh({ ...RENAMED, address });
      expect(screen.queryByRole('button', { name: 'Hold to file' })).toBeNull();
      expect(bus.commands.filter(command => command.do === 'City')).toEqual([city, { do: 'City', address }]);
    } finally {
      bus.stop();
    }
  });
});

describe('P5-04 hosting, filing, and outbound flows', () => {
  it('filePhaseStep_transition_table', () => {
    const phases: FilePhase[] = ['review', 'holding', 'grace', 'submitting', 'filed', 'failed', 'kept'];
    const events: FilePhaseEvent[] = [
      { is: 'HoldStart' },
      { is: 'HoldCancel' },
      { is: 'HoldComplete' },
      { is: 'GraceUndo' },
      { is: 'GraceExpire' },
      { is: 'Keep' },
      { is: 'Reopen' },
      { is: 'SubmitRejected' },
      { is: 'ServerFiled' },
      { is: 'ServerFailed' },
    ];

    const expected: Record<FilePhase, Record<FilePhaseEvent['is'], FilePhase>> = {
      review: {
        HoldStart: 'holding',
        HoldCancel: 'review',
        HoldComplete: 'review',
        GraceUndo: 'review',
        GraceExpire: 'review',
        Keep: 'kept',
        Reopen: 'review',
        SubmitRejected: 'review',
        ServerFiled: 'filed',
        ServerFailed: 'failed',
      },
      holding: {
        HoldStart: 'holding',
        HoldCancel: 'review',
        HoldComplete: 'grace',
        GraceUndo: 'holding',
        GraceExpire: 'holding',
        Keep: 'kept',
        Reopen: 'holding',
        SubmitRejected: 'holding',
        ServerFiled: 'filed',
        ServerFailed: 'holding',
      },
      grace: {
        HoldStart: 'grace',
        HoldCancel: 'grace',
        HoldComplete: 'grace',
        GraceUndo: 'review',
        GraceExpire: 'submitting',
        Keep: 'grace',
        Reopen: 'grace',
        SubmitRejected: 'grace',
        ServerFiled: 'filed',
        ServerFailed: 'grace',
      },
      submitting: {
        HoldStart: 'submitting',
        HoldCancel: 'submitting',
        HoldComplete: 'submitting',
        GraceUndo: 'submitting',
        GraceExpire: 'submitting',
        Keep: 'submitting',
        Reopen: 'submitting',
        SubmitRejected: 'review',
        ServerFiled: 'filed',
        ServerFailed: 'failed',
      },
      filed: {
        HoldStart: 'filed',
        HoldCancel: 'filed',
        HoldComplete: 'filed',
        GraceUndo: 'filed',
        GraceExpire: 'filed',
        Keep: 'filed',
        Reopen: 'review',
        SubmitRejected: 'filed',
        ServerFiled: 'filed',
        ServerFailed: 'filed',
      },
      failed: {
        HoldStart: 'holding',
        HoldCancel: 'failed',
        HoldComplete: 'failed',
        GraceUndo: 'failed',
        GraceExpire: 'failed',
        Keep: 'kept',
        Reopen: 'review',
        SubmitRejected: 'failed',
        ServerFiled: 'filed',
        ServerFailed: 'failed',
      },
      kept: {
        HoldStart: 'kept',
        HoldCancel: 'kept',
        HoldComplete: 'kept',
        GraceUndo: 'kept',
        GraceExpire: 'kept',
        Keep: 'kept',
        Reopen: 'review',
        SubmitRejected: 'kept',
        ServerFiled: 'filed',
        ServerFailed: 'kept',
      },
    };

    for (const phase of phases) {
      for (const ev of events) {
        expect(filePhaseStep(phase, ev), `${phase} + ${ev.is}`).toBe(expected[phase][ev.is]);
      }
    }

    // Pure helpers
    expect(estimateAudioMb(4_360_000)).toBe(139);
    expect(estimateAudioMb(1_000)).toBe(1);
  });

  it('leavingHostArm_triggers_cancel_except_entering_live', () => {
    const hostRoute: Route = { page: 'host' };
    expect(leavingHostArm(hostRoute, { page: 'home' })).toBe(true);
    expect(leavingHostArm(hostRoute, { page: 'settings' })).toBe(true);
    expect(leavingHostArm(hostRoute, { page: 'reader', id: 'r1' })).toBe(true);
    expect(leavingHostArm(hostRoute, { page: 'outbound' })).toBe(true);
    expect(leavingHostArm(hostRoute, { page: 'live' })).toBe(false);
    expect(leavingHostArm(hostRoute, { page: 'host' })).toBe(false);
    expect(leavingHostArm({ page: 'home' }, { page: 'settings' })).toBe(false);

    // End-to-end bus hook: navigating from host -> settings dispatches HostCancel, while host -> live does not.
    const sent: Command[] = [];
    const armedState: State = {
      ...EMPTY,
      me: 'did:zu:host',
      host: {
        is: 'Armed',
        event: SAMPLE_EVENT,
        captions: true,
        link: 'https://zutalk.example/r/0123456789abcdef0123456789abcdef#secretkey',
        viewers: 3,
      },
    };
    const stop = startBus({
      send: async (cmd) => {
        sent.push(cmd);
      },
      listen: (on) => {
        on({ kind: 'State', is: armedState });
        return () => {};
      },
    });
    try {
      go({ page: 'host' });
      go({ page: 'live' });
      expect(sent).toEqual([]);

      go({ page: 'host' });
      go({ page: 'settings' });
      expect(sent).toEqual([{ do: 'HostCancel' }]);
    } finally {
      stop();
    }
  });

  it('HostView_shows_band_qr_waiting_viewers_and_toggles_quiet_paper', () => {
    const onArm = vi.fn();
    const onStart = vi.fn();
    const onCancel = vi.fn();
    const onCopyLink = vi.fn();
    const link = 'https://zutalk.example/r/2b7e0000111122223333444455556666#Xq9secretKey';

    const armedOutbound: State = {
      ...EMPTY,
      me: 'did:zu:host',
      setup: { ...EMPTY.setup, spoken: ['zh', 'en'], shown: ['zh', 'en', 'th'] },
      host: {
        is: 'Armed',
        event: SAMPLE_EVENT,
        captions: true,
        link,
        viewers: 3,
      },
    };

    const { container, rerender } = render(
      <HostView
        state={armedOutbound}
        calendar={SAMPLE_CALENDAR}
        recording={false}
        nowMs={1_760_000_100_000}
        onLoadCity={vi.fn()}
        onArm={onArm}
        onStart={onStart}
        onCancel={onCancel}
        onCopyLink={onCopyLink}
      />,
    );

    // Colored outbound band, waiting viewers count, and SVG QR path rendered via uqr (no dangerouslySetInnerHTML).
    expect(container.querySelector('header.band')).toBeTruthy();
    expect(screen.getByText('Outbound for this session')).toBeTruthy();
    expect(screen.getByText('3 waiting')).toBeTruthy();
    const qrSvg = screen.getByRole('img', { name: 'QR code for the link' });
    expect(qrSvg.querySelector('path')?.getAttribute('d')).toBeTruthy();

    // Copy link and enlarge QR dialog work.
    fireEvent.click(screen.getByRole('button', { name: 'Copy link' }));
    expect(onCopyLink).toHaveBeenCalledWith(link);
    fireEvent.click(screen.getByRole('button', { name: 'Enlarge QR' }));
    expect(screen.getByRole('dialog', { name: 'QR code for the link' })).toBeTruthy();
    fireEvent.click(screen.getAllByRole('button', { name: 'Close' })[0]);
    expect(screen.queryByRole('dialog')).toBeNull();

    // Toggling Captions off invokes onArm(..., false).
    fireEvent.click(screen.getByRole('button', { name: 'Captions' }));
    expect(onArm).toHaveBeenCalledWith(SAMPLE_EVENT, false);

    // Rerendering with captions: false switches back to quiet local paper.
    const quietState: State = {
      ...armedOutbound,
      host: { is: 'Armed', event: SAMPLE_EVENT, captions: false, link: null, viewers: 0 },
    };
    rerender(
      <HostView
        state={quietState}
        calendar={SAMPLE_CALENDAR}
        recording={false}
        nowMs={1_760_000_100_000}
        onLoadCity={vi.fn()}
        onArm={onArm}
        onStart={onStart}
        onCancel={onCancel}
        onCopyLink={onCopyLink}
      />,
    );

    expect(container.querySelector('header.band')).toBeNull();
    expect(container.querySelector('header.top')).toBeTruthy();
    expect(screen.getByText('Not shared with viewers')).toBeTruthy();
    expect(screen.queryByRole('img', { name: 'QR code for the link' })).toBeNull();
  });

  it('LiveView_outbound_band_shows_viewers_and_stop_outbound_keeps_recording', () => {
    const onStop = vi.fn();
    const onStopOutbound = vi.fn();
    const session: Session = {
      id: 'live-host-1',
      started: 1_760_000_000_000,
      status: { is: 'Recording' },
      outbound: true,
      viewers: 12,
      event_title: SAMPLE_EVENT.title,
    };

    const { container } = render(
      <LiveView
        session={session}
        frame={null}
        level={{ rms: 0.3, peak: 0.4 }}
        notes={[]}
        elapsedMs={185_000}
        captionsOpen
        host={{
          is: 'Live',
          event: SAMPLE_EVENT,
          outbound: true,
          link: 'https://zutalk.example/r/aaaa1111bbbb2222cccc3333dddd4444#key',
          viewers: 12,
        }}
        onPause={vi.fn()}
        onResume={vi.fn()}
        onStop={onStop}
        onReconnect={vi.fn()}
        onToggleCaptions={vi.fn()}
        onAddNote={vi.fn()}
        onRemoveNote={vi.fn()}
        onStopOutbound={onStopOutbound}
      />,
    );

    expect(container.querySelector('header.band')).toBeTruthy();
    expect(screen.getByText('12 watching')).toBeTruthy();
    expect(screen.getByText(/Open mic: next month city/)).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Stop outbound' }));
    expect(onStopOutbound).toHaveBeenCalledTimes(1);
    expect(onStop).not.toHaveBeenCalled();
  });

  it('requires a destination and includes available audio by default on open, event selection and retry', async () => {
    vi.useFakeTimers();
    const submit = vi.fn(async () => false);
    const props = {
      recording: makeRecording(),
      calendar: SAMPLE_CALENDAR,
      signedIn: true,
      onLoadCity: vi.fn(),
      onConfirmFile: submit,
      onRequireSignIn: vi.fn(),
    };
    const { rerender } = render(<FileArchiveView {...props} />);
    const button = (name: string) => screen.getByRole('button', { name });
    expect(button('File to an event').textContent).toContain('File to an event');
    fireEvent.click(button('File to an event'));
    expect(screen.getByText('Choose an event')).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Hold to file' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Include audio' })).toBeNull();
    expect(screen.queryByText(/transcript, translations and speaker names/i)).toBeNull();
    expect(screen.queryByText('Choose a city first')).toBeNull();
    await act(async () => { fireEvent.click(button('Event')); });
    fireEvent.click(screen.getByRole('option', { name: /Earlier workshop/ }));
    expect(button('Hold to file').hasAttribute('disabled')).toBe(false);
    expect(screen.getByText(/transcript, translations and speaker names/i)).toBeTruthy();
    expect(button('Include audio').getAttribute('aria-pressed')).toBe('true');
    expect(screen.getByText(/audio can’t be removed/i)).toBeTruthy();
    expect(screen.getByText(/approx\. .* MB/)).toBeTruthy();
    fireEvent.click(button('Text only'));
    fireEvent.click(button('Don’t file'));
    fireEvent.click(button('File to an event'));
    await act(async () => { fireEvent.click(button('Event')); });
    fireEvent.click(screen.getByRole('option', { name: /Earlier workshop/ }));
    expect(button('Include audio').getAttribute('aria-pressed')).toBe('true');
    fireEvent.pointerDown(button('Hold to file'));
    act(() => { vi.advanceTimersByTime(HOLD_TO_FILE_MS); });
    expect(screen.getByText('Transcript · Full audio')).toBeTruthy();
    await act(async () => { vi.advanceTimersByTime(FILE_GRACE_MS); });
    expect(submit).toHaveBeenCalledWith(SAMPLE_CALENDAR.events[0].path, true);
    expect(button('Include audio').getAttribute('aria-pressed')).toBe('true');
    rerender(<FileArchiveView {...props} recording={makeRecording({ filed: {
      city: SAMPLE_EVENT.city, did: SAMPLE_CALENDAR.did, title: SAMPLE_EVENT.title,
      event: SAMPLE_EVENT.event, audio: false, key: 'f2', state: 'city.interrupted',
    } })} />);
    expect(screen.getByText('Upload interrupted. Review and submit again.')).toBeTruthy();
    fireEvent.click(button('Try filing again'));
    expect(button('Include audio').getAttribute('aria-pressed')).toBe('true');
    expect(submit).toHaveBeenCalledTimes(1);
  });

  it('files text only without an audio choice or warning when there is no local recording', () => {
    vi.useFakeTimers();
    const submit = vi.fn();
    render(
      <FileArchiveView
        recording={makeRecording({ row: { ...makeRecording().row, audio: false }, audio_ext: null })}
        calendar={SAMPLE_CALENDAR}
        hostEvent={SAMPLE_EVENT}
        defaultOpen
        signedIn
        onLoadCity={vi.fn()}
        onConfirmFile={submit}
        onRequireSignIn={vi.fn()}
      />,
    );
    expect(screen.queryByRole('button', { name: 'Include audio' })).toBeNull();
    expect(screen.queryByText(/audio can’t be removed/i)).toBeNull();
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Hold to file' }));
    act(() => { vi.advanceTimersByTime(HOLD_TO_FILE_MS); });
    expect(screen.getByText('Transcript only')).toBeTruthy();
    act(() => { vi.advanceTimersByTime(FILE_GRACE_MS); });
    expect(submit).toHaveBeenCalledWith(SAMPLE_EVENT.event, false);
  });

  it.each(['city', 'event', 'rename', 'end', 'place', 'tz', 'account', 'take', 'audio', 'refine', 'import'])('cancels the filing countdown if %s changes', change => {
    vi.useFakeTimers();
    const props = {
      recording: makeRecording(),
      hostEvent: SAMPLE_EVENT,
      calendar: SAMPLE_CALENDAR,
      signedIn: true,
      defaultOpen: true,
      onLoadCity: vi.fn(),
      onConfirmFile: vi.fn(),
      onRequireSignIn: vi.fn(),
    };
    const { rerender } = render(<FileArchiveView {...props} />);
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Hold to file' }));
    act(() => { vi.advanceTimersByTime(HOLD_TO_FILE_MS); });
    expect(screen.getByText('Filing in 8s')).toBeTruthy();
    const update = {
      city: { calendar: { ...SAMPLE_CALENDAR, did: 'did:zu:other' } },
      event: { calendar: { ...SAMPLE_CALENDAR, events: [SAMPLE_CALENDAR.events[0]] } },
      rename: { calendar: RENAMED },
      end: { calendar: { ...SAMPLE_CALENDAR, events: [{ ...SAMPLE_CALENDAR.events[1], end: 1_760_000_100_000 }] } },
      place: { calendar: { ...SAMPLE_CALENDAR, events: [{ ...SAMPLE_CALENDAR.events[1], place: 'Hall A' }] } },
      tz: { calendar: { ...SAMPLE_CALENDAR, events: [{ ...SAMPLE_CALENDAR.events[1], tz: 'UTC' }] } },
      account: { signedIn: false },
      take: { recording: makeRecording({ take: 2 }) },
      audio: { recording: makeRecording({ row: { ...props.recording.row, audio: false }, audio_ext: null }) },
      refine: { refining: true },
      import: { importing: true },
    }[change];
    rerender(<FileArchiveView {...props} {...update} />);
    act(() => { vi.advanceTimersByTime(FILE_GRACE_MS); });
    expect(props.onConfirmFile).not.toHaveBeenCalled();
    expect(screen.queryByText(/Filing in/)).toBeNull();
    expect(screen.getByRole('button', { name: 'Don’t file' })).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Hold to file' }) === null).toBe(change === 'event');
  });

  it('FileArchiveView_requires_1500ms_hold_and_8s_undo_cancels_before_dispatch', async () => {
    vi.useFakeTimers();
    const onConfirmFile = vi.fn();

    render(
      <FileArchiveView
        recording={makeRecording()}
        calendar={SAMPLE_CALENDAR}
        progressFile={null}
        hostEvent={SAMPLE_EVENT}
        defaultOpen
        signedIn
        nowMs={1_760_000_000_000}
        onLoadCity={vi.fn()}
        onConfirmFile={onConfirmFile}
        onRequireSignIn={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: 'Text only' }));
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'Event' })); });
    fireEvent.click(screen.getByRole('option', { name: /Earlier workshop/ }));
    expect(screen.getByRole('button', { name: 'Text only' }).getAttribute('aria-pressed')).toBe('true');
    expect(screen.queryByText(/audio can’t be removed/i)).toBeNull();
    expect(screen.queryByText(/approx\. .* MB/)).toBeNull();
    const holdBtn = screen.getByRole('button', { name: 'Hold to file' });

    // 1) Release early at 800 ms -> returns to review, zero File calls.
    fireEvent.pointerDown(holdBtn);
    act(() => {
      vi.advanceTimersByTime(800);
    });
    fireEvent.pointerUp(holdBtn);
    expect(screen.getByRole('button', { name: 'Hold to file' })).toBeTruthy();
    expect(onConfirmFile).not.toHaveBeenCalled();

    // 2) Hold full 1,400 ms -> enters 8 s undoable grace, STILL zero File calls.
    fireEvent.pointerDown(holdBtn);
    act(() => {
      vi.advanceTimersByTime(HOLD_TO_FILE_MS);
    });
    expect(screen.getByText('Filing in 8s')).toBeTruthy();
    expect(onConfirmFile).not.toHaveBeenCalled();

    // 3) Advance 5 s and click Undo -> returns to review; advancing another 10 s fires ZERO File calls.
    act(() => {
      vi.advanceTimersByTime(5_000);
    });
    fireEvent.click(screen.getByRole('button', { name: 'Undo' }));
    expect(screen.getByRole('button', { name: 'Hold to file' })).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Text only' }).getAttribute('aria-pressed')).toBe('true');
    act(() => {
      vi.advanceTimersByTime(10_000);
    });
    expect(onConfirmFile).not.toHaveBeenCalled();

    // 4) Hold full 1,400 ms again and let the 8,000 ms grace window expire -> dispatches File exactly once.
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Hold to file' }));
    act(() => {
      vi.advanceTimersByTime(HOLD_TO_FILE_MS);
    });
    expect(screen.getByText('Filing in 8s')).toBeTruthy();
    expect(onConfirmFile).not.toHaveBeenCalled();

    act(() => {
      vi.advanceTimersByTime(FILE_GRACE_MS);
    });
    expect(onConfirmFile).toHaveBeenCalledTimes(1);
    expect(onConfirmFile).toHaveBeenCalledWith(SAMPLE_CALENDAR.events[0].path, false);
  });

  it('FileArchiveView_resets_and_cancels_grace_when_recording_id_changes', async () => {
    vi.useFakeTimers();
    const onConfirmFileA = vi.fn(() => Promise.resolve(true));
    const onConfirmFileB = vi.fn(() => Promise.resolve(true));
    const recA = makeRecording();
    const recB = makeRecording({
      row: {
        ...makeRecording().row,
        id: 'rec-host-2',
        title: 'Different local note',
      },
      filed: null,
    });

    const { rerender } = render(
      <FileArchiveView
        recording={recA}
        calendar={SAMPLE_CALENDAR}
        progressFile={null}
        hostEvent={SAMPLE_EVENT}
        defaultOpen
        signedIn
        nowMs={1_760_000_000_000}
        onLoadCity={vi.fn()}
        onConfirmFile={onConfirmFileA}
        onRequireSignIn={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: 'Text only' }));
    // Hold 1.5 s on recording A -> enters 8 s grace window.
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Hold to file' }));
    act(() => {
      vi.advanceTimersByTime(HOLD_TO_FILE_MS);
    });
    expect(screen.getByText('Filing in 8s')).toBeTruthy();

    // Advance 3 s into grace, then switch to recording B.
    act(() => {
      vi.advanceTimersByTime(3_000);
    });
    rerender(
      <FileArchiveView
        recording={recB}
        calendar={SAMPLE_CALENDAR}
        progressFile={null}
        hostEvent={null}
        defaultOpen={false}
        signedIn
        nowMs={1_760_000_000_000}
        onLoadCity={vi.fn()}
        onConfirmFile={onConfirmFileB}
        onRequireSignIn={vi.fn()}
      />,
    );

    // Recording B must reset to its own initial state ('kept') rather than inheriting A's 'grace'.
    expect(screen.queryByText(/Filing in/)).toBeNull();
    expect(screen.getByText('Not filed')).toBeTruthy();

    // Advance 10 s -> neither A nor B may ever be filed.
    act(() => {
      vi.advanceTimersByTime(10_000);
    });
    expect(onConfirmFileA).not.toHaveBeenCalled();
    expect(onConfirmFileB).not.toHaveBeenCalled();

    // Also verify switching from a filed recording A to an unfiled recording B resets from 'filed'.
    const recAFiled = makeRecording({
      filed: {
        city: SAMPLE_EVENT.city,
        did: 'did:zu:citycm',
        event: SAMPLE_EVENT.event,
        title: SAMPLE_EVENT.title,
        audio: true,
        key: 'f1',
        state: 'city.filed',
      },
    });
    rerender(
      <FileArchiveView
        recording={recAFiled}
        calendar={SAMPLE_CALENDAR}
        progressFile={null}
        hostEvent={SAMPLE_EVENT}
        defaultOpen
        signedIn
        nowMs={1_760_000_000_000}
        onLoadCity={vi.fn()}
        onConfirmFile={onConfirmFileA}
        onRequireSignIn={vi.fn()}
      />,
    );
    expect(screen.getByText('Filed')).toBeTruthy();

    rerender(
      <FileArchiveView
        recording={recB}
        calendar={SAMPLE_CALENDAR}
        progressFile={null}
        hostEvent={null}
        defaultOpen
        signedIn
        nowMs={1_760_000_000_000}
        onLoadCity={vi.fn()}
        onConfirmFile={onConfirmFileB}
        onRequireSignIn={vi.fn()}
      />,
    );
    expect(screen.queryByText('Filed')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Hold to file' })).toBeNull();
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'Event' })); });
    fireEvent.click(screen.getByRole('option', { name: /Earlier workshop/ }));
    expect(screen.getByRole('button', { name: 'Hold to file' })).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Include audio' }).getAttribute('aria-pressed')).toBe('true');
  });

  it('FileArchiveView keeps the text-only choice after rejection and on retry', async () => {
    vi.useFakeTimers();
    const onConfirmFile = vi.fn(() => Promise.resolve(false));

    const props = {
      recording: makeRecording(),
      calendar: SAMPLE_CALENDAR,
      hostEvent: SAMPLE_EVENT,
      defaultOpen: true,
      signedIn: true,
      onLoadCity: vi.fn(),
      onConfirmFile,
      onRequireSignIn: vi.fn(),
    };
    const { rerender } = render(<FileArchiveView {...props} calendar={null} />);
    expect(screen.queryByRole('button', { name: 'Hold to file' })).toBeNull();

    rerender(<FileArchiveView {...props} refining />);
    expect(screen.getByRole('button', { name: 'Hold to file' }).hasAttribute('disabled')).toBe(true);

    rerender(<FileArchiveView {...props} />);
    fireEvent.click(screen.getByRole('button', { name: 'Text only' }));
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Hold to file' }));
    act(() => {
      vi.advanceTimersByTime(HOLD_TO_FILE_MS);
    });
    expect(screen.getByText('Filing in 8s')).toBeTruthy();

    await act(async () => {
      vi.advanceTimersByTime(FILE_GRACE_MS);
      await Promise.resolve();
    });

    expect(onConfirmFile).toHaveBeenCalledTimes(1);
    expect(onConfirmFile).toHaveBeenCalledWith(SAMPLE_EVENT.event, false);
    expect(screen.getByRole('button', { name: 'Text only' }).getAttribute('aria-pressed')).toBe('true');
    expect(screen.getByRole('button', { name: 'Hold to file' })).toBeTruthy();

    rerender(<FileArchiveView {...props} recording={makeRecording({ filed: {
      city: SAMPLE_EVENT.city, did: SAMPLE_CALENDAR.did, title: SAMPLE_EVENT.title,
      event: SAMPLE_EVENT.event, audio: false, key: 'f1', state: 'city.unreachable',
    } })} />);
    fireEvent.click(screen.getByRole('button', { name: 'Try filing again' }));
    expect(screen.getByRole('button', { name: 'Text only' }).getAttribute('aria-pressed')).toBe('true');
    expect(onConfirmFile).toHaveBeenCalledTimes(1);
  });

  it('OutboundView_renders_idle_or_live_and_all_filing_states', () => {
    const onBack = vi.fn();
    const onStopOutbound = vi.fn();
    const onOpenRecording = vi.fn();

    const rows: OutboundRow[] = [
      {
        id: 'rec-going',
        title: 'Open mic: next month city',
        started: 1_760_000_000_000,
        filing: {
          city: 'chiangmai.zuzalu.ink',
          did: 'did:zu:cm',
          event: 'zu://did:zu:org/ev/event/1',
          title: 'Open mic',
          audio: true,
          key: 'f1',
          state: '',
        },
      },
      {
        id: 'rec-filed',
        title: 'Community kitchen sharing',
        started: 1_759_900_000_000,
        filing: {
          city: 'chiangmai.zuzalu.ink',
          did: 'did:zu:cm',
          event: 'zu://did:zu:org/ev/event/2',
          title: 'Kitchen night',
          audio: true,
          key: 'f2',
          state: 'city.filed',
        },
      },
      {
        id: 'rec-failed',
        title: 'October retrospective',
        started: 1_759_800_000_000,
        filing: {
          city: 'chiangmai.zuzalu.ink',
          did: 'did:zu:cm',
          event: 'zu://did:zu:org/ev/event/3',
          title: 'Retro',
          audio: false,
          key: 'f3',
          state: 'city.unreachable',
        },
      },
    ];

    const { rerender } = render(
      <OutboundView
        host={{ is: 'Idle' }}
        session={null}
        rows={rows}
        progressFile={{ id: 'rec-going', step: 'audio', done: 1, of: 3 }}
        onBack={onBack}
        onStopOutbound={onStopOutbound}
        onOpenRecording={onOpenRecording}
      />,
    );

    expect(screen.getByText('Nothing is outbound right now')).toBeTruthy();
    expect(screen.getByText('Uploading full audio')).toBeTruthy();
    expect(screen.getByText('Filed')).toBeTruthy();
    expect(screen.getByText('Transcript · Full audio')).toBeTruthy();
    expect(screen.getByText('Not sent')).toBeTruthy();
    expect(screen.getByText('Couldn’t reach this address. Check the address and your network')).toBeTruthy();

    fireEvent.click(screen.getByText('Community kitchen sharing').closest('button')!);
    expect(onOpenRecording).toHaveBeenCalledWith('rec-filed');

    // Live outbound state shows viewer count and Stop outbound button.
    rerender(
      <OutboundView
        host={{
          is: 'Live',
          event: SAMPLE_EVENT,
          outbound: true,
          link: 'https://zutalk.example/r/1111#k',
          viewers: 7,
        }}
        session={{
          id: 'live-1',
          started: 1_760_000_000_000,
          status: { is: 'Recording' },
          outbound: true,
          viewers: 7,
          event_title: SAMPLE_EVENT.title,
        }}
        rows={rows}
        progressFile={null}
        onBack={onBack}
        onStopOutbound={onStopOutbound}
        onOpenRecording={onOpenRecording}
      />,
    );
    expect(screen.getByText('7 watching')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Stop outbound' }));
    expect(onStopOutbound).toHaveBeenCalledTimes(1);
  });

  it('CityEventPicker_opens_searchable_dropdown_with_status_and_selection', async () => {
    const now = 1_760_000_000_000;
    const cal: Calendar = {
      address: 'zuchiangmai.com',
      did: 'did:zu:zcm',
      events: [
        { path: 'ev/past-old', title: 'Old retro', start: now - 2 * 86_400_000 },
        { path: 'ev/past-recent', title: 'Yesterday salon', start: now - 86_400_000 },
        { path: 'ev/now', title: 'Live town hall', start: now + 60_000 },
        { path: 'ev/next', title: 'Tomorrow workshop', start: now + 86_400_000 },
      ],
    };

    const onArm = vi.fn();
    const onLoadCity = vi.fn();
    const onSetup = vi.fn();
    const onToggleCaptionsWindow = vi.fn();
    const armedState: State = {
      ...EMPTY,
      me: 'did:zu:host',
      languages: ['zh', 'en', 'th', 'ja'],
      setup: { ...EMPTY.setup, spoken: ['zh', 'en'], shown: ['zh', 'en'] },
      host: { is: 'Armed', event: null, captions: true, link: null, viewers: 0 },
    };

    const { rerender } = render(
      <HostView
        state={armedState}
        calendar={cal}
        recording={false}
        nowMs={now}
        onLoadCity={onLoadCity}
        onArm={onArm}
        onStart={vi.fn()}
        onCancel={vi.fn()}
        onCopyLink={vi.fn()}
        onSetup={onSetup}
        onToggleCaptionsWindow={onToggleCaptionsWindow}
      />,
    );

    expect(screen.getByText('No event selected')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Event' }));
    expect(screen.getByRole('listbox', { name: 'Event' })).toBeTruthy();
    expect(screen.getByRole('searchbox')).toBe(document.activeElement);

    fireEvent.change(screen.getByRole('searchbox', { name: 'Search events or dates' }), {
      target: { value: 'salon' },
    });
    expect(await screen.findByRole('option', { name: /Yesterday salon/ })).toBeTruthy();
    expect(screen.queryByRole('option', { name: /Tomorrow workshop/ })).toBeNull();

    fireEvent.click(screen.getByRole('option', { name: /Yesterday salon/ }));
    expect(onArm).toHaveBeenCalledWith(
      {
        city: 'zuchiangmai.com',
        event: 'ev/past-recent',
        title: 'Yesterday salon',
        start: now - 86_400_000,
      },
      true,
    );

    // Refresh button reloads the current city calendar.
    fireEvent.click(screen.getByRole('button', { name: 'Refresh calendar' }));
    expect(onLoadCity).toHaveBeenCalledWith('zuchiangmai.com');

    fireEvent.click(screen.getByRole('button', { name: 'Audio input' }));
    fireEvent.click(
      screen.getByRole('menuitemradio', { name: 'Computer audio only (mute microphone)' }),
    );
    expect(onSetup).toHaveBeenCalledWith({ ...armedState.setup, sound: 'System', device: null });
    fireEvent.click(screen.getByRole('button', { name: 'Open caption window' }));
    expect(onToggleCaptionsWindow).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole('button', { name: 'Add to Captions' }));
    fireEvent.click(screen.getByRole('menuitem', { name: '日本語' }));
    expect(onSetup).toHaveBeenCalledWith(
      expect.objectContaining({ spoken: ['zh', 'en'], shown: ['zh', 'en', 'ja'] }),
    );

    rerender(
      <HostView
        state={{
          ...armedState,
          setup: { ...armedState.setup, spoken: [], shown: ['zh'] },
        }}
        calendar={cal}
        recording={false}
        nowMs={now}
        onLoadCity={onLoadCity}
        onArm={onArm}
        onStart={vi.fn()}
        onCancel={vi.fn()}
        onCopyLink={vi.fn()}
        onSetup={onSetup}
      />,
    );
    expect(screen.getByText('Auto-detect')).toBeTruthy();
    expect((screen.getByRole('button', { name: '中文' }) as HTMLButtonElement).disabled).toBe(true);

    // Inline error state with Retry button.
    rerender(
      <HostView
        state={armedState}
        calendar={null}
        recording={false}
        cityLoad={{ status: 'error', address: 'bad.example', error: 'city.unknown' }}
        nowMs={now}
        onLoadCity={onLoadCity}
        onArm={onArm}
        onStart={vi.fn()}
        onCancel={vi.fn()}
        onCopyLink={vi.fn()}
      />,
    );
    expect(screen.getByText('No city answers at this address')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(onLoadCity).toHaveBeenCalledWith('bad.example');
  });

  it('cityLoadSource_tracks_loading_invalidate_and_city_notice_errors', async () => {
    let emit: (e: import('$proto/Event').Event) => void = () => {};
    const stop = startBus({
      send: async () => {},
      listen: (on) => {
        emit = on;
        return () => {};
      },
    });
    try {
      await send({ do: 'City', address: 'zuchiangmai.com' });
      expect(cityLoadSource.getSnapshot()).toEqual({
        status: 'loading',
        address: 'zuchiangmai.com',
        error: null,
      });

      emit({ kind: 'Notice', is: 'city.unreachable' });
      expect(cityLoadSource.getSnapshot()).toEqual({
        status: 'error',
        address: 'zuchiangmai.com',
        error: 'city.unreachable',
      });

      await send({ do: 'City', address: 'zuchiangmai.com' });
      expect(cityLoadSource.getSnapshot().status).toBe('loading');

      emit({ kind: 'Invalidate', is: { view: 'Calendar', key: null, version: 2 } });
      expect(cityLoadSource.getSnapshot()).toEqual({
        status: 'idle',
        address: null,
        error: null,
      });
    } finally {
      stop();
    }
  });

  it('OutboundView_renders_4_concurrent_archive_uploads_independently_and_queued_badge', () => {
    const makeOutboundRow = (n: number): OutboundRow => ({
      id: `rec-u${n}`,
      title: `Upload slot ${n}`,
      started: 1_760_000_000_000 + n * 1_000,
      filing: {
        city: 'zuchiangmai.com',
        did: 'did:zu:zcm',
        event: `zu://did:zu:org/ev/event/${n}`,
        title: `Event ${n}`,
        audio: true,
        key: `f${n}`,
        state: '',
      },
    });
    const rows = [1, 2, 3, 4].map(makeOutboundRow);
    const { container } = render(
      <OutboundView
        host={{ is: 'Idle' }}
        session={null}
        rows={rows}
        progressFiles={[
          { id: 'rec-u1', step: 'filing', done: 1, of: 4 },
          { id: 'rec-u2', step: 'audio', done: 2, of: 4 },
          { id: 'rec-u3', step: 'audio', done: 3, of: 4 },
          { id: 'rec-u4', step: 'filing', done: 1, of: 2 },
        ]}
        queuedFiles={2}
        onStopOutbound={vi.fn()}
        onOpenRecording={vi.fn()}
      />,
    );

    expect(screen.getByText('2 queued')).toBeTruthy();
    const bars = container.querySelectorAll('.outbound-row .bar i');
    expect(bars).toHaveLength(4);
    expect((bars[0] as HTMLElement).style.width).toBe('25%');
    expect((bars[1] as HTMLElement).style.width).toBe('50%');
    expect((bars[2] as HTMLElement).style.width).toBe('75%');
    expect((bars[3] as HTMLElement).style.width).toBe('50%');
    expect(screen.getAllByText('Uploading full audio')).toHaveLength(2);
    expect(screen.getAllByText('Sending to archive…')).toHaveLength(2);
  });

  it('FileArchiveView blocks filing during refinement and resolves progressFiles', () => {
    vi.useFakeTimers();
    const onConfirmFile = vi.fn();
    const rec = makeRecording();
    const { rerender } = render(
      <FileArchiveView
        recording={rec}
        calendar={SAMPLE_CALENDAR}
        hostEvent={SAMPLE_EVENT}
        defaultOpen
        refining
        signedIn
        onLoadCity={vi.fn()}
        onConfirmFile={onConfirmFile}
        onRequireSignIn={vi.fn()}
      />,
    );

    const holdBtn = screen.getByRole('button', { name: 'Hold to file' }) as HTMLButtonElement;
    expect(holdBtn.disabled).toBe(true);
    expect(screen.getByText('Review the transcript when processing finishes.')).toBeTruthy();
    fireEvent.pointerDown(holdBtn);
    act(() => { vi.advanceTimersByTime(HOLD_TO_FILE_MS + FILE_GRACE_MS); });
    expect(onConfirmFile).not.toHaveBeenCalled();
    vi.useRealTimers();

    rerender(
      <FileArchiveView
        recording={rec}
        calendar={SAMPLE_CALENDAR}
        progressFiles={[
          { id: 'other-slot', step: 'filing', done: 1, of: 3 },
          { id: rec.row.id, step: 'audio', done: 2, of: 3 },
        ]}
        defaultOpen
        signedIn
        onLoadCity={vi.fn()}
        onConfirmFile={vi.fn()}
        onRequireSignIn={vi.fn()}
      />,
    );
    expect(screen.getByText('Uploading full audio')).toBeTruthy();
    expect(screen.getByText('2 / 3')).toBeTruthy();
  });
});
