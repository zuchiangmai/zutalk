/** @vitest-environment jsdom */
export const FILING_FLOW_SUITE = true;

import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Command } from '$proto/Command';
import type { Event } from '$proto/Event';
import type { RecordingView } from '$proto/RecordingView';
import { EMPTY, MOCK_CITY_FAULTS, MOCK_FILE_AGAIN_MS, MOCK_FILE_STEP_MS, mockBus } from '../dev/mock';
import { send } from '../src/bus/act';
import { cityLoadSource, noticesSource, resetChannel, startBus } from '../src/bus/channel';
import { FILE_GRACE_MS, HOLD_TO_FILE_MS } from '../src/bus/filing';
import { useQuery } from '../src/bus/query';
import { ui } from '../src/bus/words';
import { FileArchiveCard, FileArchiveView } from '../src/pages/FileArchiveCard';
import { NoticeToast } from '../src/shell/NoticeToast';
import { installDomMocks } from './dom';

const MOCK_CALENDAR_MS = 300;

const MOCK_FILING_MS = 4_000;

const SIGNAL_FLUSH_MS = 32;

const UNREACHABLE = 'Couldn’t reach this address. Check the address and your network';
const PUBLIC_WARNING = /transcript, translations and speaker names/i;

let restoreDom: () => void = () => {};

beforeEach(() => {
  restoreDom = installDomMocks({ reducedMotion: true });
  resetChannel();
  ui.lang = 'en';
  vi.useFakeTimers();
});

afterEach(() => {
  cleanup();
  resetChannel();
  restoreDom();
  vi.useRealTimers();
});

function Filing({ id }: { id: string }) {
  const recording = useQuery({ view: 'Recording', id });
  return recording.data ? <FileArchiveCard recording={recording.data} /> : null;
}

const button = (name: string | RegExp) => screen.getByRole('button', { name });
const absent = (name: string) => screen.queryByRole('button', { name }) === null;
const pass = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const notices = () => noticesSource.getSnapshot().map(notice => notice.code);

async function loadCity(address: string) {
  if (screen.queryByRole('textbox', { name: 'City' }) === null) fireEvent.click(button('Change city'));
  fireEvent.change(screen.getByRole('textbox', { name: 'City' }), { target: { value: address } });
  fireEvent.click(button('Load calendar'));
  await pass(MOCK_CALENDAR_MS);
}

async function chooseEvent(name: RegExp) {
  await act(async () => { fireEvent.click(button('Event')); });
  fireEvent.click(screen.getByRole('option', { name }));
}

async function holdThroughGrace() {
  fireEvent.pointerDown(button('Hold to file'));
  await pass(HOLD_TO_FILE_MS);
  expect(screen.getByText(/Filing in \d+s/)).toBeTruthy();
  await pass(FILE_GRACE_MS);
}

describe('Filing to the city archive, walked against the stand-in core', () => {
  it('shows an unreachable city once where it happened, then files with audio and again text only', async () => {
    const stop = startBus(mockBus());
    try {
      render(<Filing id="r1" />);
      await pass(0);
      fireEvent.click(button('File to an event'));
      expect(absent('Hold to file')).toBe(true);
      expect(screen.queryByText(PUBLIC_WARNING)).toBeNull();
      await pass(MOCK_CALENDAR_MS);
      expect(button('Event').textContent).toContain('Choose an event');
      expect(absent('Hold to file')).toBe(true);

      await loadCity('offline.example');
      expect(screen.getAllByText(UNREACHABLE)).toHaveLength(1);
      expect(notices()).toEqual([]);
      expect(absent('Hold to file')).toBe(true);
      expect(screen.queryByText('Choose a city first')).toBeNull();

      fireEvent.click(button('Retry'));
      expect(screen.getByText(/Loading calendar from offline\.example/)).toBeTruthy();
      expect((button('Load calendar') as HTMLButtonElement).disabled).toBe(true);
      await pass(MOCK_CALENDAR_MS);
      expect(screen.getAllByText(UNREACHABLE)).toHaveLength(1);
      expect(notices()).toEqual([]);

      await loadCity('not a city');
      expect(screen.getByText("Not a city's address")).toBeTruthy();
      expect(notices()).toEqual([]);

      await loadCity('demo.example');
      expect(screen.queryByText(UNREACHABLE)).toBeNull();
      expect(absent('Hold to file')).toBe(true);
      await chooseEvent(/Open mic/);
      expect(screen.getByText(PUBLIC_WARNING)).toBeTruthy();
      expect(button('Include audio').getAttribute('aria-pressed')).toBe('true');
      expect((button('Hold to file') as HTMLButtonElement).disabled).toBe(false);

      await holdThroughGrace();
      expect(screen.getByText(/Filing|Sending|Uploading/)).toBeTruthy();
      expect(absent('Hold to file')).toBe(true);
      await pass(MOCK_FILING_MS);
      expect(screen.getByText('Filed')).toBeTruthy();
      expect(screen.getByText('Transcript · Full audio')).toBeTruthy();
      expect(notices()).toEqual([]);

      fireEvent.click(button('Re-file'));
      await pass(MOCK_CALENDAR_MS);
      fireEvent.click(button('Text only'));
      await holdThroughGrace();
      await pass(MOCK_FILING_MS);
      expect(screen.getByText('Transcript only')).toBeTruthy();
    } finally {
      stop();
    }
  });

  it('keeps a refused filing on the card with its code and lets the person review and send again', async () => {
    const full = MOCK_CITY_FAULTS.find(fault => fault.file === 'city.full');
    const stop = startBus(mockBus());
    try {
      render(<Filing id="r1" />);
      await pass(0);
      fireEvent.click(button('File to an event'));
      await pass(MOCK_CALENDAR_MS);
      await loadCity(`${full?.prefix}example`);
      await chooseEvent(/Open mic/);
      await holdThroughGrace();
      await pass(MOCK_FILING_MS);
      expect(screen.getByText('Not sent')).toBeTruthy();
      expect(screen.getAllByText('Your space at the city is used up')).toHaveLength(1);
      expect(notices()).toEqual([]);
      fireEvent.click(button('Try filing again'));
      await pass(MOCK_CALENDAR_MS);
      expect((button('Hold to file') as HTMLButtonElement).disabled).toBe(false);
      expect(button('Include audio').getAttribute('aria-pressed')).toBe('true');
    } finally {
      stop();
    }
  });
});

describe('A filing under way can be hurried or taken back', () => {
  const flaky = MOCK_CITY_FAULTS.find(fault => fault.wait === 'city.unreachable');

  async function fileTo(address: string) {
    render(<Filing id="r1" />);
    await pass(0);
    fireEvent.click(button('File to an event'));
    await pass(MOCK_CALENDAR_MS);
    await loadCity(address);
    await chooseEvent(/Open mic/);
    await holdThroughGrace();
    await pass(SIGNAL_FLUSH_MS);
  }

  it('says when it tries again while the city cannot be reached, and tries at once when asked', async () => {
    const stop = startBus(mockBus());
    try {
      await fileTo(`${flaky?.prefix}example`);
      expect(screen.getByText('Waiting')).toBeTruthy();
      expect(screen.getByText('Can’t reach the archive. Retrying in 60s')).toBeTruthy();
      expect(button('Retry now')).toBeTruthy();
      expect(button('Cancel')).toBeTruthy();
      await pass(5_000);
      expect(screen.getByText('Can’t reach the archive. Retrying in 55s')).toBeTruthy();
      await pass(MOCK_FILE_AGAIN_MS);
      expect(screen.getByText('Can’t reach the archive. Retrying in 2 min')).toBeTruthy();
      expect(notices()).toEqual([]);

      fireEvent.click(button('Retry now'));
      await pass(SIGNAL_FLUSH_MS);
      expect(absent('Retry now')).toBe(true);
      expect(screen.getByText(/Filing|Sending|Uploading/)).toBeTruthy();
      expect(button('Cancel')).toBeTruthy();
      await pass(MOCK_FILING_MS);
      expect(screen.getByText('Filed')).toBeTruthy();
      expect(notices()).toEqual([]);
    } finally {
      stop();
    }
  });

  it('keeps a filing cancelled while waiting as cancelled with nothing sent, ready to go again', async () => {
    const stop = startBus(mockBus());
    try {
      await fileTo(`${flaky?.prefix}example`);
      fireEvent.click(button('Cancel'));
      await pass(SIGNAL_FLUSH_MS);
      expect(screen.getByText('Cancelled')).toBeTruthy();
      expect(screen.getByText('Cancelled. Nothing was sent to the archive')).toBeTruthy();
      expect(screen.queryByText('Not sent')).toBeNull();
      expect(absent('Retry now')).toBe(true);
      expect(notices()).toEqual([]);
      await pass(MOCK_FILE_AGAIN_MS * 4);
      expect(screen.getByText('Cancelled')).toBeTruthy();

      fireEvent.click(button('Try filing again'));
      await pass(MOCK_CALENDAR_MS);
      await loadCity('demo.example');
      await chooseEvent(/Open mic/);
      await holdThroughGrace();
      await pass(MOCK_FILING_MS);
      expect(screen.getByText('Filed')).toBeTruthy();
    } finally {
      stop();
    }
  });

  it('says the transcript stays public when the upload is cancelled while the audio goes', async () => {
    const stop = startBus(mockBus());
    try {
      await fileTo('demo.example');
      await pass(MOCK_FILE_STEP_MS);
      expect(screen.getByText('Uploading full audio')).toBeTruthy();
      expect(screen.getByText(/cancelling only stops the audio upload/)).toBeTruthy();
      fireEvent.click(button('Cancel'));
      await pass(SIGNAL_FLUSH_MS);
      expect(screen.getByText('Cancelled')).toBeTruthy();
      expect(screen.getByText(/already reached the archive stays public and can’t be withdrawn/)).toBeTruthy();
      await pass(MOCK_FILING_MS);
      expect(screen.queryByText('Filed')).toBeNull();
      expect(notices()).toEqual([]);
    } finally {
      stop();
    }
  });

  it('leaves the outcome to the card while it is on screen, and to a toast that opens the recording once it is not', async () => {
    const stop = startBus(mockBus());
    try {
      await send({ do: 'City', address: 'demo.example' });
      await pass(MOCK_CALENDAR_MS);
      const calendar = await mockBus().query?.({ view: 'Calendar' });
      expect(calendar).toBeTruthy();
      const shown = render(<Filing id="r1" />);
      await pass(0);
      fireEvent.click(button('File to an event'));
      await pass(MOCK_CALENDAR_MS);
      await chooseEvent(/Open mic/);
      await holdThroughGrace();
      shown.unmount();
      await pass(MOCK_FILING_MS);
      const said = noticesSource.getSnapshot();
      expect(said.map(notice => [notice.code, notice.rec])).toEqual([['city.filed', 'r1']]);

      const open = vi.fn();
      const dismiss = vi.fn();
      render(<NoticeToast notices={said} onDismiss={dismiss} onUndo={vi.fn()} onOpenRecording={open} />);
      expect(screen.getByText('Filed')).toBeTruthy();
      fireEvent.click(button('Open'));
      expect(open).toHaveBeenCalledWith('r1');
      expect(dismiss).toHaveBeenCalledWith(said[0].n);
    } finally {
      stop();
    }
  });

  it('refuses to cancel or hurry a recording that is not being filed, and says so once', async () => {
    const stop = startBus(mockBus());
    try {
      expect(await send({ do: 'CancelFile', id: 'r1' })).toBe(false);
      expect(await send({ do: 'RetryFile', id: 'r1' })).toBe(false);
      expect(notices()).toEqual(['city.file.none', 'city.file.none']);
    } finally {
      stop();
    }
  });

  it('offers cancel and retry as plain props, disabling each once pressed', () => {
    const cancel = vi.fn();
    const retry = vi.fn();
    const recording = { row: { id: 'x', audio: true, length_ms: 1_000, started: 1 }, filed: { city: 'c', did: 'd', event: 'e', title: 'T', audio: true, key: 'k', state: '' }, shown: [], takes: [], take: 1, source: 'mic' } as unknown as RecordingView;
    const props = { recording, calendar: null, signedIn: true, onLoadCity: vi.fn(), onConfirmFile: vi.fn(), onRequireSignIn: vi.fn(), onCancelFile: cancel, onRetryNow: retry, nowMs: 1_000_000 };
    const { rerender } = render(
      <FileArchiveView {...props} progressFiles={[{ id: 'x', step: 'city.busy', done: 0, of: 0, retry_at_ms: 1_000_000 + 30 * 60_000 }]} />,
    );
    expect(screen.getByText('The archive is busy. Retrying in 30 min')).toBeTruthy();
    fireEvent.click(button('Retry now'));
    expect(retry).toHaveBeenCalledTimes(1);
    expect((button('Retry now') as HTMLButtonElement).disabled).toBe(true);
    rerender(<FileArchiveView {...props} progressFiles={[{ id: 'x', step: 'filing', done: 1, of: 3 }]} />);
    expect(absent('Retry now')).toBe(true);
    expect(screen.getByText('1 / 3')).toBeTruthy();
    fireEvent.click(button('Cancel'));
    expect(cancel).toHaveBeenCalledTimes(1);
    expect((button('Cancel') as HTMLButtonElement).disabled).toBe(true);
  });
});

describe('Filing card preconditions', () => {
  const untranscribed = (recording: RecordingView): RecordingView => ({
    ...recording,
    take: 0,
    takes: [],
    refine: { is: 'Failed', code: 'keys.missing', at: 1 },
  });

  function startRecordedBus(city: string | null = 'city.example') {
    const commands: Command[] = [];
    let emit: (event: Event) => void = () => {};
    const stop = startBus({
      send: async command => { commands.push(command); },
      query: async () => ({ version: 1, value: { view: 'Calendar', data: null } }),
      listen(on) {
        emit = on;
        on({ kind: 'State', is: { ...EMPTY, me: 'did:zu:me', setup: { ...EMPTY.setup, city, language: 'en' } } });
        return () => {};
      },
    });
    return { commands, stop, emit: (event: Event) => act(() => emit(event)) };
  }

  async function sample(): Promise<RecordingView> {
    const reply = await mockBus().query?.({ view: 'Recording', id: 'r1' });
    if (reply?.value.view !== 'Recording' || !reply.value.data) throw new Error('no sample recording');
    return reply.value.data;
  }

  it('asks for a transcript instead of a form when there is nothing to file, and reads no calendar', async () => {
    const recording = untranscribed(await sample());
    const bus = startRecordedBus();
    try {
      render(<FileArchiveCard recording={recording} />);
      fireEvent.click(button('File to an event'));
      expect(screen.getByText(/no transcript yet, so there is nothing to file/)).toBeTruthy();
      expect(absent('Hold to file')).toBe(true);
      expect(screen.queryByRole('textbox', { name: 'City' })).toBeNull();
      expect(screen.queryByText(PUBLIC_WARNING)).toBeNull();
      expect(bus.commands).toEqual([]);
      fireEvent.click(button('Transcribe'));
      expect(bus.commands).toEqual([{ do: 'Refine', id: recording.row.id }]);
      fireEvent.click(button('Don’t file'));
      expect(button('File to an event')).toBeTruthy();
    } finally {
      bus.stop();
    }
  });

  it('waits without a transcribe action while the transcript is being written', async () => {
    const recording = untranscribed(await sample());
    const props = { calendar: null, signedIn: true, defaultOpen: true, onLoadCity: vi.fn(), onConfirmFile: vi.fn(), onRequireSignIn: vi.fn() };
    const transcribe = vi.fn();
    const { rerender } = render(
      <FileArchiveView {...props} recording={recording} hasText={false} refining onTranscribe={transcribe} />,
    );
    expect(screen.getByText('Review the transcript when processing finishes.')).toBeTruthy();
    expect(absent('Transcribe')).toBe(true);
    rerender(
      <FileArchiveView
        {...props}
        recording={{ ...recording, row: { ...recording.row, audio: false } }}
        hasText={false}
        onTranscribe={transcribe}
      />,
    );
    expect(absent('Transcribe')).toBe(true);
    expect(screen.getByText(/nothing to file/)).toBeTruthy();
  });

  it('says why the hold is closed while a chosen event waits for a calendar that failed to refresh', async () => {
    const recording = await sample();
    const calendar = { address: 'city.example', did: 'did:zu:city', events: [{ path: 'zu://e/1', title: 'Town hall', start: 1 }] };
    const props = {
      recording, calendar, signedIn: true, defaultOpen: true,
      hostEvent: { city: calendar.address, event: 'zu://e/1', title: 'Town hall', start: 1 },
      onLoadCity: vi.fn(), onConfirmFile: vi.fn(), onRequireSignIn: vi.fn(),
    };
    const { rerender } = render(<FileArchiveView {...props} />);
    expect((button('Hold to file') as HTMLButtonElement).disabled).toBe(false);
    rerender(<FileArchiveView {...props} cityLoad={{ status: 'error', address: calendar.address, error: 'city.busy' }} />);
    expect((button('Hold to file') as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByText('Filing opens once the latest calendar is loaded.')).toBeTruthy();
    expect(screen.getAllByText("The city's server is busy")).toHaveLength(1);
    fireEvent.click(button('Retry'));
    expect(props.onLoadCity).toHaveBeenCalledWith(calendar.address);
  });

  it('does not show another city’s failed load on this card, and a refused send is said once', async () => {
    const recording = await sample();
    const bus = startRecordedBus(null);
    try {
      await send({ do: 'City', address: 'elsewhere.example' });
      await bus.emit({ kind: 'Notice', is: 'city.unreachable' });
      expect(cityLoadSource.getSnapshot().error).toBe('city.unreachable');
      expect(notices()).toEqual([]);
      render(<FileArchiveCard recording={recording} />);
      fireEvent.click(button('File to an event'));
      expect(screen.queryByText(UNREACHABLE)).toBeNull();
      expect(screen.getByText('Choose a city first')).toBeTruthy();
      await bus.emit({ kind: 'Notice', is: 'city.unreachable' });
      expect(notices()).toEqual(['city.unreachable']);
    } finally {
      bus.stop();
    }
  });
});
