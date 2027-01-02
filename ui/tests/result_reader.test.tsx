// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Command } from '$proto/Command';
import type { Event } from '$proto/Event';
import type { Query } from '$proto/Query';
import type { QueryReply } from '$proto/QueryReply';
import type { RecordingView } from '$proto/RecordingView';
import type { Said } from '$proto/Said';
import type { Writing } from '$proto/Writing';
import { EMPTY } from '../dev/mock';
import { type Bus, flushPendingSignals, noticesSource, overviewSource, resetChannel, startBus } from '../src/bus/channel';
import { ui, when } from '../src/bus/words';
import { routeSource } from '../src/bus/route';
import { parseLineIndex, READER_FONT_STORAGE_KEY, ReaderPage, ReaderView, REFINE_STEPS, refineStepIndex } from '../src/pages/ReaderPage';
import { FileArchiveView } from '../src/pages/FileArchiveCard';
import { ResultPage } from '../src/pages/ResultPage';
import {
  chunksForRange,
  splitHighlightedText,
  TRANSCRIPT_CHUNK_LINES,
} from '../src/pages/TranscriptList';
import { installDomMocks } from './dom';

let restoreDom: () => void = () => {};
let stopBus: () => void = () => {};

function makeLine(index: number): [string, Said] {
  return [
    `k${index}`,
    {
      t0: index * 5_600,
      t1: index * 5_600 + 4_800,
      speaker: String(1 + (index % 2)),
      language: 'en',
      text: `Line number ${index} spoken text.`,
      translations: { zh: `第 ${index} 句中文译文。` },
      via: { text: 'stt-async-v6', zh: 'deepseek-v4' },
      incomplete: false,
    },
  ];
}

function makeRecording(overrides: Partial<RecordingView> = {}): RecordingView {
  return {
    row: {
      id: 'rec-1',
      started: 1_760_000_000_000,
      length_ms: 2_538_000,
      title: 'Chapter three reading',
      title_by: 'Ai',
      tags: [],
      topics: [],
      preview: 'Line number 0 spoken text.',
      spoken: ['en'],
      draft: false,
      audio: true,
      filed: false,
      refine_failed: null,
    },
    shown: ['en', 'zh'],
    source: 'mic',
    take: 1,
    takes: [
      { take: 0, lines: 8, is_live: true, is_current: false, written_at: 1_760_002_538_000 },
      { take: 1, lines: 8, is_live: false, is_current: true, written_at: 1_760_002_568_000 },
    ],
    speakers: { '1': 'Host', '2': 'Guest' },
    notes: [{ key: 'n1', at_ms: 5_600, text: 'Keep for final chapter', anchor: 'k1' }],
    note: '',
    filed: null,
    refine: { is: 'Refined', take: 1 },
    topics: [],
    title_candidates: [],
    audio_ext: 'opus',
    ...overrides,
  };
}

function createTestBus(opts: {
  recording: RecordingView;
  totalLines: number;
  withOverview?: boolean;
}) {
  const sent: Command[] = [];
  const queried: Query[] = [];
  let listener: (e: Event) => void = () => {};

  const bus: Bus = {
    async send(cmd) {
      sent.push(cmd);
    },
    async query(q): Promise<QueryReply> {
      queried.push(q);
      if (q.view === 'Recording') {
        return { version: 1, value: { view: 'Recording', data: opts.recording } };
      }
      if (q.view === 'Overview') {
        const base = { rms: 980, seen: true, lost: false, review: false, words: false, anchor: null };
        return { version: 1, value: { view: 'Overview', data: opts.withOverview ? {
          id: q.id, take: q.take, width: 20000, duration: 80000, pending: false, last_text_ms: 18500, tail_needs_review: true,
          bins: [
            { ...base, words: true, anchor: { seq: 0, key: 'k0' } },
            { ...base, review: true }, { ...base, rms: 20 },
            { ...base, lost: true, anchor: { seq: 3, key: 'k3' } },
          ],
        } : null } };
      }
      if (q.view === 'Transcript') {
        const totalChunks = opts.totalLines === 0 ? 0 : Math.ceil(opts.totalLines / TRANSCRIPT_CHUNK_LINES);
        const start = q.chunk * TRANSCRIPT_CHUNK_LINES;
        const end = Math.min(opts.totalLines, start + TRANSCRIPT_CHUNK_LINES);
        const lines: [string, Said][] = [];
        for (let i = start; i < end; i++) lines.push(makeLine(i));
        return {
          version: 1,
          value: {
            view: 'Transcript',
            data: {
              id: q.id,
              take: q.take ?? opts.recording.take,
              chunk: q.chunk,
              total_lines: opts.totalLines,
              total_chunks: totalChunks,
              lines,
            },
          },
        };
      }
      return { version: 1, value: { view: 'Glossary', data: [] } };
    },
    listen(on) {
      listener = on;
      on({ kind: 'State', is: EMPTY });
      return () => {};
    },
  };

  return { bus, sent, queried, emit: (e: Event) => listener(e) };
}

beforeEach(() => {
  restoreDom = installDomMocks({ viewportWidth: 800, viewportHeight: 600, reducedMotion: true });
  resetChannel();
  ui.lang = 'en';
});

afterEach(() => {
  stopBus();
  stopBus = () => {};
  cleanup();
  resetChannel();
  restoreDom();
});

describe('pure helpers: chunksForRange and refineStepIndex', () => {
  it('computes bounded prefetch chunks for visible ranges', () => {
    expect(chunksForRange(0, 10, 40)).toEqual([0, 1]);
    expect(chunksForRange(128, 140, 40)).toEqual([1, 2, 3]);
    expect(chunksForRange(2500, 2559, 40)).toEqual([38, 39]);
    expect(chunksForRange(0, 10, 0)).toEqual([]);
  });

  it('maps refine step codes to 0..4 and unknown codes to -1', () => {
    REFINE_STEPS.forEach((step, idx) => {
      expect(refineStepIndex(step)).toBe(idx);
    });
    expect(refineStepIndex('offline')).toBe(-1);
  });

  it('splits text into non-overlapping highlight segments', () => {
    const segs = splitHighlightedText('Answers are cheap now, questions are scarce.', [
      { noteKey: 'n1', quote: 'Answers are cheap', noted: false },
      { noteKey: 'n2', quote: 'questions are scarce', noted: true },
    ]);
    expect(segs).toEqual([
      { text: 'Answers are cheap', noteKey: 'n1', noted: false },
      { text: ' now, ', noteKey: null, noted: false },
      { text: 'questions are scarce', noteKey: 'n2', noted: true },
      { text: '.', noteKey: null, noted: false },
    ]);
  });

  it('parses line indices from kN and <id>.<take>.<n> keys while rejecting non-line keys', () => {
    expect(parseLineIndex('k0')).toBe(0);
    expect(parseLineIndex('k130')).toBe(130);
    expect(parseLineIndex('rec-1.1.130')).toBe(130);
    expect(parseLineIndex('title')).toBeNull();
    expect(parseLineIndex('')).toBeNull();
    expect(parseLineIndex(null)).toBeNull();
    expect(parseLineIndex(undefined)).toBeNull();
  });
});

describe('Just-saved reader refine states', () => {
  const baseHandlers = () => ({
    onChangeTitle: vi.fn(),
    onRefine: vi.fn(),
    onOpenSettings: vi.fn(),
    onEditNote: vi.fn(),
    onRemoveNote: vi.fn(),
    onDestroyAudio: vi.fn(),
    onRemove: vi.fn(),
    onCopy: vi.fn(),
    onExport: vi.fn(),
    onEditLine: vi.fn(),
    onEditSpeaker: vi.fn(),
    onAddNote: vi.fn(),
  });

  it.each(['mic', 'file'])('waits for an explicit Transcribe command on a textless %s recording', async source => {
    const recording = makeRecording({
      source, row: { ...makeRecording().row, draft: true, preview: '' }, take: 0, takes: [],
      refine: { is: 'Draft', why: null },
    });
    const harness = createTestBus({ recording, totalLines: 0 });
    stopBus = startBus(harness.bus);
    render(<ReaderPage id={recording.row.id} justSaved={source === 'mic'} />);
    await screen.findByText('No transcript yet');
    expect(screen.queryByText('Live version')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Refine' })).toBeNull();
    expect(harness.sent).toEqual([]);
    fireEvent.click(screen.getByRole('button', { name: 'Transcribe' }));
    expect(harness.sent).toEqual([{ do: 'Refine', id: recording.row.id }]);
  });

  it('chooses Transcribe for gaps alone and Refine for actual speech, even without a preview', () => {
    const recording = makeRecording({
      row: { ...makeRecording().row, draft: true, preview: '' }, take: 0,
      takes: [{ take: 0, lines: 1, is_live: true, is_current: true, written_at: null }],
      refine: { is: 'Draft', why: 'keys.none' },
    });
    const props = { recording, isRecordingThis: false, exporters: EMPTY.exporters, ...baseHandlers() };
    const { rerender } = render(<ReaderView {...props} />);
    expect(screen.getByRole('button', { name: 'Refine' })).toBeTruthy();
    const overview = { id: recording.row.id, take: 0, duration: 1000, width: 1000, last_text_ms: null,
      bins: [{ words: false, lost: true, review: false, rms: 0, seen: false }] };
    rerender(<ReaderView {...props} overview={overview} />);
    expect(screen.getByRole('button', { name: 'Transcribe' })).toBeTruthy();
    rerender(<ReaderView {...props} overview={overview} isRecordingThis />);
    expect(screen.queryByRole('button', { name: 'Transcribe' })).toBeNull();
  });

  it.each([
    { code: 'transcription.uncertain', action: 'Check Status', message: /without resubmitting it/ },
    { code: 'transcription.failed', action: 'Try Again', message: /may be charged again/ },
  ])('explains what retrying $code does before sending a command', ({ code, action, message }) => {
    const recording = makeRecording({
      row: { ...makeRecording().row, draft: true, refine_failed: code }, take: 0, takes: [],
      refine: { is: 'Failed', code, at: 1_760_002_700_000 },
    });
    const handlers = baseHandlers();
    render(<ReaderView recording={recording} isRecordingThis={false} exporters={EMPTY.exporters} {...handlers} />);
    expect(screen.getByText(message)).toBeTruthy();
    expect(screen.queryByText('Refine failed')).toBeNull();
    expect(handlers.onRefine).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: action }));
    expect(handlers.onRefine).toHaveBeenCalledOnce();
  });

  it('renders Refining progress steps, Draft with/without audio, Failed async_refused, and Refined', () => {
    const rec = makeRecording({ refine: { is: 'Refining', step: 'translating', done: 3, of: 5 } });
    const work: Writing = { id: rec.row.id, step: 'translating', done: 3, of: 5 };
    const handlers = baseHandlers();

    const { container, rerender } = render(
      <ReaderView justSaved isRecordingThis={false} recording={rec} progressRefine={work} exporters={EMPTY.exporters} {...handlers} />,
    );

    // 1. Refining: 5 step bars, translating step label, and 3 / 5 progress
    expect(container.querySelectorAll('.steps i')).toHaveLength(5);
    expect(screen.getByText(/Refining · Translating/)).toBeTruthy();
    expect(screen.getByText('3 / 5')).toBeTruthy();

    // 2. Draft with audio -> Refine button dispatches onRefine
    const draftAudio = makeRecording({
      row: { ...rec.row, draft: true, audio: true },
      refine: { is: 'Draft', why: 'keys.none' },
    });
    rerender(<ReaderView justSaved isRecordingThis={false} recording={draftAudio} progressRefine={null} exporters={EMPTY.exporters} {...handlers} />);
    fireEvent.click(screen.getByRole('button', { name: 'Refine' }));
    expect(handlers.onRefine).toHaveBeenCalledTimes(1);

    // 3. Draft without audio -> Audio destroyed · cannot refine, no Refine button
    const draftNoAudio = makeRecording({
      row: { ...rec.row, draft: true, audio: false },
      refine: { is: 'Draft', why: null },
    });
    rerender(<ReaderView justSaved isRecordingThis={false} recording={draftNoAudio} progressRefine={null} exporters={EMPTY.exporters} {...handlers} />);
    expect(screen.getByText('Audio destroyed · cannot refine')).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Refine' })).toBeNull();

    // 4. Failed('keys.async_refused') -> error copy, Try Again, and Settings
    handlers.onRefine.mockClear();
    const failedRec = makeRecording({
      row: { ...rec.row, draft: true, audio: true, refine_failed: 'keys.async_refused' },
      refine: { is: 'Failed', code: 'keys.async_refused', at: 1_760_002_600_000 },
    });
    rerender(<ReaderView justSaved isRecordingThis={false} recording={failedRec} progressRefine={null} exporters={EMPTY.exporters} {...handlers} />);
    expect(screen.getByText('Refine failed')).toBeTruthy();
    expect(screen.getByText('Not refined · needs a key that can transcribe the whole recording')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Try Again' }));
    expect(handlers.onRefine).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole('button', { name: 'Settings' }));
    expect(handlers.onOpenSettings).toHaveBeenCalledTimes(1);

    const translatingWork: Writing = { id: rec.row.id, step: 'translating', done: 120, of: 340 };
    rerender(
      <ReaderView justSaved isRecordingThis={false} recording={rec} progressRefine={translatingWork} exporters={EMPTY.exporters} {...handlers} />,
    );
    const busyWork: Writing = { id: rec.row.id, step: 'busy', done: 120, of: 340 };
    rerender(
      <ReaderView justSaved isRecordingThis={false} recording={rec} progressRefine={busyWork} exporters={EMPTY.exporters} {...handlers} />,
    );
    expect(screen.getByText('Server busy, retrying…')).toBeTruthy();
    expect(screen.getByText('120 / 340')).toBeTruthy();
    const barsAfterBusy = container.querySelectorAll('.steps i');
    expect(barsAfterBusy[0]?.className).toBe('done');
    expect(barsAfterBusy[3]?.className).toBe('now');

    const heldWork: Writing = { id: rec.row.id, step: 'quota.held', done: 120, of: 340 };
    rerender(
      <ReaderView justSaved isRecordingThis={false} recording={rec} progressRefine={heldWork} exporters={EMPTY.exporters} {...handlers} />,
    );
    expect(screen.getByText('Waiting for quota. Retrying automatically.')).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Settings' })).toBeTruthy();

    const quotaFailed = makeRecording({
      row: { ...rec.row, draft: true, audio: true, refine_failed: 'keys.quota' },
      refine: { is: 'Failed', code: 'keys.quota', at: 1_760_002_700_000 },
    });
    rerender(<ReaderView justSaved isRecordingThis={false} recording={quotaFailed} progressRefine={null} exporters={EMPTY.exporters} {...handlers} />);
    expect(screen.getByText('Couldn’t refine. Quota reached.')).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Check Quota' }).classList.contains('on')).toBe(true);
    expect(screen.queryByText(/Add an API key/)).toBeNull();
    expect(screen.getByRole('button', { name: 'Try Again' })).toBeTruthy();
  });

  it.each([true, false])('waits for final duration before offering audio actions after Stop (audio %s)', audio => {
    const rec = makeRecording();
    const recording = makeRecording({
      row: { ...rec.row, draft: true, audio, length_ms: 0 }, take: 0, audio_ext: audio ? 'wav' : null,
      refine: { is: 'Draft', why: audio ? null : 'tape.none' },
    });
    const props = { justSaved: true, isRecordingThis: false, ...baseHandlers(), progressRefine: null,
      exporters: ['markdown', 'audio'], archiveSlot: <button>File this recording</button> };
    const { rerender } = render(<ReaderView {...props} recording={recording} />);
    expect(screen.getByText('Duration pending').getAttribute('role')).toBe('status');
    expect(screen.queryByText('Recording saved')).toBeNull();
    expect(screen.queryByText('0:00')).toBeNull();
    expect(screen.queryByText('Audio destroyed · cannot refine')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Refine' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'File this recording' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Export' }));
    expect(screen.getAllByRole('menuitem')).toHaveLength(1);
    fireEvent.click(screen.getByRole('button', { name: 'Export' }));
    rerender(<ReaderView {...props} recording={{ ...recording, row: { ...recording.row, length_ms: 80_000 } }} />);
    expect(screen.queryByText('Duration pending')).toBeNull();
    expect(screen.getByText('1:20')).toBeTruthy();
    expect(!!screen.queryByText('Recording saved')).toBe(audio);
    expect(!!screen.queryByRole('button', { name: 'Refine' })).toBe(audio);
    expect(!!screen.queryByText('Audio destroyed · cannot refine')).toBe(!audio);
    expect(screen.getByRole('button', { name: 'File this recording' })).toBeTruthy();
  });

  it('shows sound without text on a blank live draft without creating a transcript or timestamp', () => {
    const recording = makeRecording({
      row: { ...makeRecording().row, draft: true, audio: true, preview: '' },
      take: 0, takes: [], refine: { is: 'Draft', why: null },
    });
    const props = { recording, isRecordingThis: false, exporters: EMPTY.exporters, ...baseHandlers() };
    const data = { id: recording.row.id, take: 0, duration: 20_000, width: 20_000,
      last_text_ms: null, tail_needs_review: false,
      bins: [{ words: false, seen: true, rms: 900, review: true, lost: false }] };
    const { rerender } = render(<ReaderView {...props} overview={data} />);
    expect(screen.getByText('Sound without text')).toBeTruthy();
    expect(screen.queryByText(/Last caption/)).toBeNull();
    expect(screen.getByRole('button', { name: 'Transcribe' })).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Next interval to review' }));
    expect(props.onRefine).not.toHaveBeenCalled();
    rerender(<ReaderView {...props} overview={{ ...data, bins: [{ ...data.bins[0], review: false }] }} />);
    expect(screen.queryByText('Sound without text')).toBeNull();
  });

  it('labels the last actual live caption only when the saved timeline warrants review', () => {
    const rec = makeRecording();
    const recording = makeRecording({
      row: { ...rec.row, draft: true, audio: true }, take: 0, refine: { is: 'Draft', why: null },
    });
    const data = { id: rec.row.id, take: 0, duration: rec.row.length_ms, width: 1_269_000,
      last_text_ms: 950_000, tail_needs_review: true, bins: [
        { words: true, seen: true, rms: 800, review: false, lost: false },
        { words: false, seen: true, rms: 700, review: true, lost: false },
      ] };
    const props = { justSaved: true, isRecordingThis: false, recording, ...baseHandlers(),
      progressRefine: null, exporters: EMPTY.exporters };
    const { rerender } = render(<ReaderView {...props} overview={data} />);
    expect(screen.getByText('Recording saved')).toBeTruthy();
    expect(screen.getByText('Last caption at 15:50')).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Refine' })).toBeTruthy();
    const sameBin = { ...data, width: data.duration, bins: [{ ...data.bins[0], lost: true }] };
    rerender(<ReaderView {...props} overview={sameBin} />);
    expect(screen.getByText('Last caption at 15:50')).toBeTruthy();
    rerender(<ReaderView {...props} overview={{ ...sameBin, tail_needs_review: false }} />);
    expect(screen.queryByText(/Last caption/)).toBeNull();
    rerender(<ReaderView {...props} overview={{ ...data, tail_needs_review: false,
      bins: data.bins.map(b => ({ ...b, review: false })) }} />);
    expect(screen.queryByText(/Last caption/)).toBeNull();
    rerender(<ReaderView {...props} recording={rec} overview={{ ...data, take: 1 }} />);
    expect(screen.queryByText(/Last caption/)).toBeNull();
  });
});

describe('ReaderPage virtualization, inline edits, notes, and confirmable actions', () => {
  it('uses the date instead of transcript content as the empty title placeholder', async () => {
    const recording = makeRecording();
    recording.row.title = '';
    recording.row.title_by = 'None';
    recording.row.preview = 'Private opening words';
    const harness = createTestBus({ recording, totalLines: 8 });
    stopBus = startBus(harness.bus);
    render(<ReaderPage id={recording.row.id} />);
    expect(await screen.findByPlaceholderText(when(recording.row.started))).toBeTruthy();
    expect(screen.queryByPlaceholderText(recording.row.preview)).toBeNull();
    expect(harness.sent).toEqual([]);
  });

  it('opens on-device title setup directly without downloading or changing an untitled recording', async () => {
    const recording = makeRecording({ title_candidates: [] });
    const harness = createTestBus({ recording, totalLines: 8 });
    stopBus = startBus(harness.bus);
    render(<ReaderPage id={recording.row.id} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Local Titles…' }));
    expect(routeSource.getSnapshot()).toEqual({ page: 'settings', section: 'general' });
    expect(harness.sent).toEqual([]);
  });

  it('retains saved candidates and only offers local generation when the model is installed', async () => {
    const recording = makeRecording({ title_candidates: [{ by: 'Ai', text: 'Saved suggestion' }] });
    const harness = createTestBus({ recording, totalLines: 8 });
    stopBus = startBus(harness.bus);
    render(<ReaderPage id={recording.row.id} />);
    const menu = await screen.findByRole('button', { name: 'Pick another title' });
    fireEvent.click(menu);
    expect(screen.getByText('Saved suggestion')).toBeTruthy();
    expect(screen.queryByRole('menuitem', { name: 'Generate Locally' })).toBeNull();
    fireEvent.click(screen.getByRole('menuitem', { name: 'Local Titles…' }));
    expect(routeSource.getSnapshot()).toEqual({ page: 'settings', section: 'general' });
    expect(harness.sent).toEqual([]);
    for (const title_model of ['Manual', 'Ready'] as const) {
      act(() => {
        harness.emit({ kind: 'State', is: { ...EMPTY, title_model } });
      });
      fireEvent.click(menu);
      fireEvent.click(screen.getByRole('menuitem', { name: 'Generate Locally' }));
      expect(harness.sent.pop()).toEqual({ do: 'GenerateTitle', id: recording.row.id });
    }
    act(() => {
      harness.emit({ kind: 'State', is: { ...EMPTY, title_model: 'Unsupported' } });
    });
    fireEvent.click(menu);
    expect(screen.getByText('Saved suggestion')).toBeTruthy();
    expect(screen.queryByRole('menuitem', { name: 'Generate Locally' })).toBeNull();
    expect(screen.queryByRole('menuitem', { name: 'Local Titles…' })).toBeNull();
  });

  it('still waits for duration when the same recording is reopened from the sidebar after Stop', async () => {
    const rec = makeRecording();
    const recording = makeRecording({ row: { ...rec.row, draft: true, length_ms: 0 }, take: 0,
      refine: { is: 'Draft', why: null } });
    const harness = createTestBus({ recording, totalLines: 2 });
    stopBus = startBus(harness.bus);
    const session = { id: rec.row.id, started: rec.row.started, status: { is: 'Recording' } as const,
      outbound: false, viewers: 0, event_title: null };
    harness.emit({ kind: 'Signal', is: { seq: 1, signal: { of: 'Session', is: session } } });
    flushPendingSignals();
    harness.emit({ kind: 'Signal', is: { seq: 2, signal: { of: 'Session', is: null } } });
    flushPendingSignals();
    expect(overviewSource.getSnapshot()?.id).toBe(rec.row.id);
    render(<ReaderPage id={rec.row.id} />);
    await screen.findByText('Duration pending');
    expect(screen.queryByRole('button', { name: 'Refine' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'File to an event' })).toBeNull();
    expect(screen.queryByText('Recording saved')).toBeNull();
    expect(harness.sent).toEqual([]);
  });

  it.each(['result', 'reader'])('navigates saved %s evidence by keyboard and locates the matching line', async page => {
    const harness = createTestBus({ recording: makeRecording(), totalLines: 5, withOverview: true });
    stopBus = startBus(harness.bus);
    const { container } = render(page === 'result' ? <ResultPage id="rec-1" /> : <ReaderPage id="rec-1" take={0} />);
    const axis = await screen.findByRole('slider', { name: 'Sound and transcript' });
    expect(harness.queried).toContainEqual({ view: 'Overview', id: 'rec-1', take: page === 'result' ? 1 : 0 });
    expect(axis.getAttribute('aria-valuenow')).toBe('1');
    expect(container.querySelector('.meta + .audio-overview')).toBeTruthy();
    expect(screen.getByRole('button', {name: 'Notes'})).toBeTruthy();
    expect(screen.queryByRole('button', {name: 'Read transcript'})).toBeNull();
    expect(container.querySelector('.audio-overview')?.textContent).toBe('0:00 / 1:20');
    expect(container.querySelector('.result-card')).toBeNull();
    expect(screen.getByRole('button', { name: 'File to an event' }).closest('.acts')).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Copy' }).textContent).toBe('');
    expect(screen.queryByText('Refined transcript ready')).toBeNull();
    fireEvent.keyDown(axis, { key: 'ArrowRight' });
    expect(axis.getAttribute('aria-valuetext')).toContain('Quiet input');
    expect(screen.getByRole('tooltip').textContent).toContain('Quiet input');
    fireEvent.keyDown(axis, { key: 'Escape' });
    expect(screen.queryByRole('tooltip')).toBeNull();
    const next = screen.getByRole('button', { name: 'Next interval to review' });
    fireEvent.click(next);
    await waitFor(() => expect(container.querySelector('.tl-row.hit')?.textContent).toContain('Line number 0'));
    fireEvent.click(next);
    expect(axis.getAttribute('aria-valuenow')).toBe('3');
    await waitFor(() => expect(container.querySelector('.tl-row.hit')?.textContent).toContain('Line number 3'));
    const pin = container.querySelector<HTMLElement>('.overview-pin')!.style.left;
    fireEvent.keyDown(axis, { key: 'Home' });
    expect(axis.getAttribute('aria-valuenow')).toBe('0');
    expect(container.querySelector<HTMLElement>('.overview-pin')!.style.left).toBe(pin);
    expect(container.querySelector('.tl-row.hit')?.textContent).toContain('Line number 3');
    fireEvent.pointerLeave(axis);
    expect(screen.queryByRole('tooltip')).toBeNull();
    expect(axis.getAttribute('aria-valuenow')).toBe('3');
    fireEvent.click(screen.getByRole('button', { name: '0:00' }));
    expect(axis.getAttribute('aria-valuenow')).toBe('0');
    fireEvent.keyDown(axis, { key: 'End' });
    fireEvent.keyDown(axis, { key: 'Enter' });
    expect(container.querySelector('.tl-row.hit')?.textContent).toContain('Line number 3');
  });

  it('virtualizes a 4-hour 2,560-line recording and fetches only visible chunks (I8)', async () => {
    const rec = makeRecording({
      takes: [{ take: 1, lines: 2_560, is_live: false, is_current: true, written_at: 1_760_002_568_000 }],
    });
    const harness = createTestBus({ recording: rec, totalLines: 2_560 });
    stopBus = startBus(harness.bus);

    const { container } = render(<ReaderPage id="rec-1" />);

    await waitFor(() => {
      expect(container.querySelectorAll('li[data-row-index]').length).toBeGreaterThan(0);
    });

    const mountedRows = container.querySelectorAll('li[data-row-index]').length;
    expect(mountedRows).toBeLessThanOrEqual(40);

    const transcriptChunks = harness.queried
      .filter((q): q is Extract<Query, { view: 'Transcript' }> => q.view === 'Transcript')
      .map((q) => q.chunk);
    expect(transcriptChunks).toContain(0);
    expect(transcriptChunks).not.toContain(39);
    expect(new Set(transcriptChunks).size).toBeLessThanOrEqual(3);
  });

  it('edits lines with IME protection, edits title, and renames speakers', async () => {
    const rec = makeRecording();
    const harness = createTestBus({ recording: rec, totalLines: 6 });
    stopBus = startBus(harness.bus);

    render(<ReaderPage id="rec-1" />);
    await waitFor(() => expect(screen.getByText('Line number 0 spoken text.')).toBeTruthy());

    // Edit title
    const titleInput = screen.getByRole('textbox', { name: 'Title' });
    fireEvent.change(titleInput, { target: { value: 'Updated meeting title' } });
    fireEvent.blur(titleInput);
    expect(harness.sent).toContainEqual({
      do: 'Change',
      id: 'rec-1',
      change: { what: 'Title', text: 'Updated meeting title' },
    });

    // Click line 0 to edit; Enter while IME composing MUST NOT commit
    fireEvent.click(screen.getByText('Line number 0 spoken text.'));
    const editor = screen.getByRole('textbox', { name: 'Click to correct' });
    fireEvent.change(editor, { target: { value: 'Corrected line zero.' } });
    fireEvent.keyDown(editor, { key: 'Enter', isComposing: true, keyCode: 229 });
    expect(
      harness.sent.some((c) => c.do === 'Change' && c.change.what === 'Line'),
    ).toBe(false);

    // Normal Enter commits Change::Line
    fireEvent.keyDown(editor, { key: 'Enter', isComposing: false });
    expect(harness.sent).toContainEqual({
      do: 'Change',
      id: 'rec-1',
      change: { what: 'Line', key: 'k0', language: 'en', text: 'Corrected line zero.' },
    });

    // Rename speaker
    fireEvent.click(screen.getAllByRole('button', { name: 'Host' })[0]);
    const speakerInput = screen.getByRole('textbox', { name: 'Rename speaker' });
    fireEvent.change(speakerInput, { target: { value: 'Moderator' } });
    fireEvent.keyDown(speakerInput, { key: 'Enter' });
    expect(harness.sent).toContainEqual({
      do: 'Change',
      id: 'rec-1',
      change: { what: 'Speaker', label: '1', name: 'Moderator' },
    });
  });

  it('highlights via left gutter, combines multiple lines via drag, annotates via selection popover, and shows all items in Notes tab', async () => {
    const rec = makeRecording({
      notes: [
        {
          key: 'n1',
          at_ms: 5_600,
          text: 'Keep for final chapter',
          anchor: 'k1',
          quote: 'Line number 1',
        },
        {
          key: 'n2',
          at_ms: 11_200,
          text: '',
          anchor: 'k2',
          quote: 'spoken text.',
        },
      ],
    });
    const harness = createTestBus({ recording: rec, totalLines: 4 });
    stopBus = startBus(harness.bus);

    const { container } = render(<ReaderPage id="rec-1" />);
    await waitFor(() => expect(screen.getByText('Line number 0 spoken text.')).toBeTruthy());

    expect(screen.queryByRole('button', { name: 'Add note' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Add to knowledge base' })).toBeNull();
    expect(container.querySelector('.row-actions')).toBeNull();
    expect(container.querySelector('mark.hl-noted')?.textContent).toBe('Line number 1');
    expect(container.querySelector('mark.hl-mark')?.textContent).toBe('spoken text.');

    const gutters = screen.getAllByRole('button', { name: 'Highlight' });
    fireEvent.mouseDown(gutters[0]);
    fireEvent.mouseUp(document);
    expect(harness.sent).toContainEqual({
      do: 'Note',
      id: 'rec-1',
      op: { op: 'Add', at_ms: 0, text: '', anchor: 'k0', quote: undefined, anchors: undefined },
    });

    harness.sent.length = 0;
    const row0 = container.querySelector('li[data-line-key="k0"]')!;
    const row1 = container.querySelector('li[data-line-key="k1"]')!;
    fireEvent.mouseDown(gutters[0]);
    fireEvent.mouseEnter(row1);
    fireEvent.mouseUp(document);
    expect(screen.getByText('2 lines selected')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Add note' }));
    const multiNoteInput = screen.getByRole('textbox', { name: 'Jot a note' });
    fireEvent.change(multiNoteInput, { target: { value: 'Combined insight' } });
    fireEvent.submit(multiNoteInput.closest('form')!);
    expect(harness.sent).toContainEqual({
      do: 'Note',
      id: 'rec-1',
      op: {
        op: 'Add',
        at_ms: 0,
        text: 'Combined insight',
        anchor: 'k0',
        quote: 'Line number 0 spoken text.\nLine number 1 spoken text.',
        anchors: ['k0', 'k1'],
      },
    });

    harness.sent.length = 0;
    const textNode = row0.querySelector('.said span')?.firstChild;
    const range = document.createRange();
    range.setStart(textNode!, 0);
    range.setEnd(textNode!, 11);
    const sel = window.getSelection()!;
    sel.removeAllRanges();
    sel.addRange(range);
    fireEvent.mouseUp(document);

    const toolbar = screen.getByRole('toolbar', { name: 'Notes' });
    expect(toolbar.textContent).toContain('Highlight');
    expect(toolbar.textContent).toContain('Add note');
    expect(toolbar.textContent).toContain('Add to knowledge base');
    fireEvent.click(toolbar.querySelector('button')!);
    expect(harness.sent).toContainEqual({
      do: 'Note',
      id: 'rec-1',
      op: {
        op: 'Add',
        at_ms: 0,
        text: '',
        anchor: 'k0',
        quote: 'Line number',
        anchors: undefined,
      },
    });

    fireEvent.click(screen.getByRole('button', { name: 'Notes' }));
    await waitFor(() => expect(screen.getByText('Keep for final chapter')).toBeTruthy());
    expect(screen.getByText('Line number 1')).toBeTruthy();
    expect(screen.getByText('spoken text.')).toBeTruthy();

    fireEvent.click(screen.getByText('Keep for final chapter'));
    const editNoteInput = screen.getByDisplayValue('Keep for final chapter');
    fireEvent.change(editNoteInput, { target: { value: 'Edited note text' } });
    fireEvent.keyDown(editNoteInput, { key: 'Enter' });
    expect(harness.sent).toContainEqual({
      do: 'Note',
      id: 'rec-1',
      op: { op: 'Edit', key: 'n1', text: 'Edited note text' },
    });

    fireEvent.click(screen.getAllByRole('button', { name: 'Remove' })[0]);
    expect(harness.sent).toContainEqual({
      do: 'Note',
      id: 'rec-1',
      op: { op: 'Remove', key: 'n1' },
    });
  });

  it('requires two-step confirmation for DestroyAudio and offers Undo on Delete', async () => {
    const rec = makeRecording();
    const harness = createTestBus({ recording: rec, totalLines: 4 });
    stopBus = startBus(harness.bus);

    render(<ReaderPage id="rec-1" />);
    await waitFor(() => expect(screen.getByRole('button', { name: 'More' })).toBeTruthy());

    fireEvent.click(screen.getByRole('button', { name: 'More' }));

    // First click arms DestroyAudio without sending command
    fireEvent.click(screen.getByRole('button', { name: 'Destroy audio' }));
    expect(harness.sent.some((c) => c.do === 'DestroyAudio')).toBe(false);

    // Second click confirms and dispatches DestroyAudio
    fireEvent.click(screen.getByRole('button', { name: 'Confirm destroy audio' }));
    expect(harness.sent).toContainEqual({ do: 'DestroyAudio', id: 'rec-1' });

    // Re-open More menu, then Delete dispatches Command::Remove and posts an Undo notice
    fireEvent.click(screen.getByRole('button', { name: 'More' }));
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: 'Delete' }));
    });
    expect(harness.sent).toContainEqual({ do: 'Remove', id: 'rec-1' });
    const notices = noticesSource.getSnapshot();
    expect(notices.some((n) => n.code === 'remove' && n.undo?.do === 'Restore' && n.undo.id === 'rec-1')).toBe(true);
  });

  it('surfaces Recording and Transcript query errors instead of reporting gone or empty transcript', async () => {
    // 1. Query::Recording fails with 'index'
    const recErrBus: Bus = {
      async send() {},
      async query() {
        throw 'index';
      },
      listen(on) {
        on({ kind: 'State', is: EMPTY });
        return () => {};
      },
    };
    stopBus = startBus(recErrBus);
    const first = render(<ReaderPage id="rec-err" />);
    await waitFor(() => {
      expect(screen.getByRole('status').textContent).toContain('Local index could not be read or updated');
    });
    expect(screen.queryByText('This recording is no longer there')).toBeNull();
    first.unmount();
    stopBus();
    resetChannel();

    // 2. Query::Recording succeeds but Query::Transcript chunk 0 fails with 'index'
    const rec = makeRecording();
    const txErrBus: Bus = {
      async send() {},
      async query(q): Promise<QueryReply> {
        if (q.view === 'Recording') {
          return { version: 1, value: { view: 'Recording', data: rec } };
        }
        throw 'index';
      },
      listen(on) {
        on({ kind: 'State', is: EMPTY });
        return () => {};
      },
    };
    stopBus = startBus(txErrBus);
    render(<ReaderPage id="rec-1" />);
    await waitFor(() => {
      expect(screen.getByRole('status').textContent).toContain('Local index could not be read or updated');
    });
    expect(screen.queryByText('No transcript yet')).toBeNull();
  });

  it('scrolls to and fetches the target chunk when opening ReaderPage with a deep search lineKey', async () => {
    const rec = makeRecording({
      takes: [{ take: 1, lines: 2_560, is_live: false, is_current: true, written_at: 1_760_002_568_000 }],
    });
    const queriedChunks: number[] = [];
    const bus: Bus = {
      async send() {},
      async query(q): Promise<QueryReply> {
        if (q.view === 'Recording') {
          return { version: 1, value: { view: 'Recording', data: rec } };
        }
        if (q.view === 'Transcript') {
          queriedChunks.push(q.chunk);
          const start = q.chunk * TRANSCRIPT_CHUNK_LINES;
          const end = Math.min(2_560, start + TRANSCRIPT_CHUNK_LINES);
          const lines: [string, Said][] = [];
          for (let i = start; i < end; i++) {
            const [, said] = makeLine(i);
            lines.push([`rec-1.1.${i}`, said]);
          }
          return {
            version: 1,
            value: {
              view: 'Transcript',
              data: { id: q.id, take: 1, chunk: q.chunk, total_lines: 2_560, total_chunks: 40, lines },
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
    const { container } = render(<ReaderPage id="rec-1" lineKey="rec-1.1.130" />);

    await waitFor(() => {
      expect(queriedChunks).toContain(2); // Math.floor(130 / 64) === 2
      const hitRow = container.querySelector('li[data-line-key="rec-1.1.130"]');
      expect(hitRow).toBeTruthy();
      expect(hitRow?.classList.contains('hit')).toBe(true);
    });
  });

  it('dispatches CopyTranscript for full 2,560-line recording on ReaderPage and ResultPage instead of truncating to viewport chunks', async () => {
    const rec = makeRecording({
      takes: [{ take: 1, lines: 2_560, is_live: false, is_current: true, written_at: 1_760_002_568_000 }],
    });
    const harness = createTestBus({ recording: rec, totalLines: 2_560 });
    stopBus = startBus(harness.bus);

    const reader = render(<ReaderPage id="rec-1" />);
    await waitFor(() => expect(screen.getByRole('button', { name: 'Copy' })).toBeTruthy());
    fireEvent.click(screen.getByRole('button', { name: 'Copy' }));
    expect(harness.sent).toContainEqual({
      do: 'CopyTranscript',
      id: 'rec-1',
      take: 1,
      languages: ['en', 'zh'],
    });
    reader.unmount();

    harness.sent.length = 0;
    render(<ResultPage id="rec-1" />);
    await waitFor(() => expect(screen.getByRole('button', { name: 'Copy' })).toBeTruthy());
    fireEvent.click(screen.getByRole('button', { name: 'Copy' }));
    expect(harness.sent).toContainEqual({
      do: 'CopyTranscript',
      id: 'rec-1',
      take: 1,
      languages: ['en', 'zh'],
    });
  });

  it('resets transcript scroll and chunk scope immediately when switching from a deep-scrolled long recording to a cached shorter recording', async () => {
    const counts: Record<string, number> = { short: 93, long: 579 };
    const queried: { id: string; chunk: number }[] = [];
    const bus: Bus = {
      async send() {},
      async query(q: Query): Promise<QueryReply> {
        if (q.view === 'Recording') {
          const total = counts[q.id] ?? 0;
          return {
            version: 1,
            value: {
              view: 'Recording',
              data: makeRecording({
                row: { ...makeRecording().row, id: q.id, title: `Rec ${q.id}` },
                take: 0,
                takes: [{ take: 0, lines: total, is_live: true, is_current: true, written_at: null }],
              }),
            },
          };
        }
        if (q.view === 'Transcript') {
          queried.push({ id: q.id, chunk: q.chunk });
          const total = counts[q.id] ?? 0;
          const totalChunks = Math.ceil(total / TRANSCRIPT_CHUNK_LINES);
          const start = q.chunk * TRANSCRIPT_CHUNK_LINES;
          const end = Math.min(total, start + TRANSCRIPT_CHUNK_LINES);
          const lines: [string, Said][] = [];
          for (let i = start; i < end; i++) {
            const [, said] = makeLine(i);
            lines.push([`${q.id}.0.${i}`, said]);
          }
          return {
            version: 1,
            value: {
              view: 'Transcript',
              data: { id: q.id, take: 0, chunk: q.chunk, total_lines: total, total_chunks: totalChunks, lines },
            },
          };
        }
        return { version: 1, value: { view: 'Topics', data: [] } };
      },
      listen(on) {
        on({ kind: 'State', is: EMPTY });
        return () => {};
      },
    };

    stopBus = startBus(bus);
    const { container, rerender } = render(<ReaderPage id="short" />);
    await waitFor(() => expect(container.querySelector('li[data-line-key="short.0.0"]')).toBeTruthy());

    const vlistInitial = container.querySelector('.tl-vlist') as HTMLElement | null;
    expect(vlistInitial?.style.height).toBe('');

    rerender(<ReaderPage id="long" lineKey="long.0.520" />);
    await waitFor(() => expect(container.querySelector('li[data-line-key="long.0.520"]')).toBeTruthy());

    queried.length = 0;
    rerender(<ReaderPage id="short" />);
    await waitFor(() => expect(container.querySelector('li[data-line-key="short.0.0"]')).toBeTruthy());

    const outOfRange = queried.filter((entry) => entry.id === 'short' && entry.chunk >= 2);
    expect(outOfRange).toEqual([]);
  });

  it('keeps narrow-window, tall-header, and caption-canvas scroll CSS rules intact', () => {
    const cssPath = resolve(dirname(fileURLToPath(import.meta.url)), '../src/ds/controls.css');
    const css = readFileSync(cssPath, 'utf8');

    const narrowShellBlock = css.slice(
      css.indexOf('@media (max-width: 860px)'),
      css.indexOf('.side-top {'),
    );
    expect(narrowShellBlock).toMatch(/flex:\s*1\s+1\s+100%/);
    expect(narrowShellBlock).toMatch(/\.main[\s\S]*?flex:\s*1\s+1\s+100%/);

    const docStart = css.indexOf('\n.doc {');
    const docRule = css.slice(docStart, css.indexOf('\n.page {', docStart));
    expect(docRule).toMatch(/overflow-y:\s*auto/);
    expect(docRule).toMatch(/\.doc\s*>\s*\.tl-vlist[\s\S]*?min-height:\s*[1-9]\d*px/);

    const narrowDocBlock = css.slice(css.lastIndexOf('@media (max-width: 860px)'), css.indexOf('.lrow {'));
    expect(narrowDocBlock).toMatch(/\.doc\s*>\s*\.tl-vlist/);
    expect(narrowDocBlock).toMatch(/\.days\s*\{[\s\S]*?flex:\s*1\s+1\s+100%/);
    expect(narrowDocBlock).toMatch(/\.days\s*>\s*\.lib-vlist/);

    const capCanvasRule = css.slice(css.indexOf('.cap-canvas {'), css.indexOf('.cap-win .caps {'));
    expect(capCanvasRule).not.toMatch(/justify-content:\s*flex-end/);
    const capWinCapsRule = css.slice(css.indexOf('.cap-win .caps {'), css.indexOf('.cap-win.rows .caps {'));
    expect(capWinCapsRule).toMatch(/margin-top:\s*auto/);

    const capsRule = css.slice(css.indexOf('.caps {'), css.indexOf('.caps.Audience {'));
    expect(capsRule).not.toMatch(/mask-image/);
    const viewerFocusRule = css.slice(css.indexOf('.viewer-focus {'), css.indexOf('.viewer-old {'));
    expect(viewerFocusRule).not.toMatch(/mask-image/);
    expect(css.slice(css.indexOf('.cap-win {'), css.indexOf('.cap-win::before {'))).toMatch(/backdrop-filter:\s*blur\(14px\)/);

    const tokensPath = resolve(dirname(fileURLToPath(import.meta.url)), '../src/ds/tokens.css');
    const tokensCss = readFileSync(tokensPath, 'utf8');
    expect(tokensCss).toMatch(/prefers-reduced-motion:\s*reduce[\s\S]*:not\(\.hold \.fill\):not\(\.ring \.fg\)/);
  });

  it('toggles spoken language visibility cleanly, guards last active language, scales A-/A+ font size, dismisses popovers, and skips edit on active text selection', async () => {
    localStorage.removeItem(READER_FONT_STORAGE_KEY);
    const rec = makeRecording();
    const harness = createTestBus({ recording: rec, totalLines: 4 });
    stopBus = startBus(harness.bus);

    const { container } = render(<ReaderPage id="rec-1" />);
    await waitFor(() => expect(screen.getByText('Line number 0 spoken text.')).toBeTruthy());

    expect(screen.queryByRole('button', { name: 'English' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Reading Options' }));
    const enPill = screen.getByRole('button', { name: 'English' }) as HTMLButtonElement;
    const zhPill = screen.getByRole('button', { name: '中文' }) as HTMLButtonElement;

    fireEvent.click(enPill);
    expect(screen.queryByText('Line number 0 spoken text.')).toBeNull();
    expect(screen.getByText('第 0 句中文译文。')).toBeTruthy();
    expect(zhPill.disabled).toBe(true);
    fireEvent.click(zhPill);
    expect(screen.getByText('第 0 句中文译文。')).toBeTruthy();

    fireEvent.click(enPill);
    expect(screen.getByText('Line number 0 spoken text.')).toBeTruthy();

    const doc = container.querySelector('.doc') as HTMLElement;
    expect(doc.style.getPropertyValue('--reader-font-px')).toBe('17px');
    fireEvent.click(screen.getByRole('button', { name: 'Larger caption text' }));
    expect(doc.style.getPropertyValue('--reader-font-px')).toBe('19px');
    expect(localStorage.getItem(READER_FONT_STORAGE_KEY)).toBe('19');
    fireEvent.click(screen.getByRole('button', { name: 'Smaller caption text' }));
    expect(doc.style.getPropertyValue('--reader-font-px')).toBe('17px');

    fireEvent.click(screen.getByRole('button', { name: 'More' }));
    expect(screen.getByRole('menuitem', { name: 'Delete' })).toBeTruthy();
    expect(screen.queryByRole('menuitem', { name: 'Markdown (.md)' })).toBeNull();
    expect(screen.queryByRole('menuitem', { name: 'Audio (.opus)' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Export' }));
    expect(screen.getByRole('menuitem', { name: 'Audio (.opus)' })).toBeTruthy();
    expect(screen.queryByRole('menuitem', { name: 'Delete' })).toBeNull();
    expect(screen.getByRole('menuitem', { name: 'Markdown (.md)' })).toBeTruthy();
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByRole('menuitem', { name: 'Markdown (.md)' })).toBeNull();

    const lineSpan = container.querySelector('li[data-line-key="k0"] .said span')!;
    const range = document.createRange();
    range.setStart(lineSpan.firstChild!, 0);
    range.setEnd(lineSpan.firstChild!, 4);
    const sel = window.getSelection()!;
    sel.removeAllRanges();
    sel.addRange(range);
    fireEvent.click(lineSpan.closest('p')!);
    expect(container.querySelector('textarea.editing')).toBeNull();

    sel.removeAllRanges();
    const para = lineSpan.closest('p')!;
    expect(para.getAttribute('tabindex')).toBe('0');
    fireEvent.keyDown(para, { key: 'Enter' });
    expect(container.querySelector('textarea.editing')).toBeTruthy();
  });

  it('shows inline hold hint when FileArchiveView is released before 1.5s', async () => {
    vi.useFakeTimers();
    render(
      <FileArchiveView
        recording={makeRecording()}
        calendar={{
          address: 'chiangmai.zuzalu.ink',
          did: 'did:zu:city',
          events: [{ path: 'zu://did:zu:org/ev/1', title: 'Morning sync', start: 1_760_000_000_000 }],
        }}
        progressFile={null}
        defaultOpen
        signedIn
        nowMs={1_760_000_000_000}
        onLoadCity={vi.fn()}
        onConfirmFile={vi.fn()}
        onRequireSignIn={vi.fn()}
      />,
    );

    await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'Event' })); });
    fireEvent.click(screen.getByRole('option', { name: /Morning sync/ }));
    const holdBtn = screen.getByRole('button', { name: 'Hold to file' });
    fireEvent.pointerDown(holdBtn);
    act(() => {
      vi.advanceTimersByTime(300);
    });
    fireEvent.pointerUp(holdBtn);
    expect(screen.getByText('Hold for 1.5 seconds to confirm.')).toBeTruthy();
    vi.useRealTimers();
  });

  it('resolves multi-slot progressImports and progressRefines after saving and reopening', () => {
    const rec = makeRecording({
      row: { ...makeRecording().row, id: 'slot-2', draft: true, audio: true },
      refine: { is: 'Draft', why: null },
    });
    const baseHandlers = {
      onChangeTitle: vi.fn(),
      onRefine: vi.fn(),
      onOpenSettings: vi.fn(),
      onEditNote: vi.fn(),
      onRemoveNote: vi.fn(),
      onDestroyAudio: vi.fn(),
      onRemove: vi.fn(),
      onCopy: vi.fn(),
      onExport: vi.fn(),
      onEditLine: vi.fn(),
      onEditSpeaker: vi.fn(),
      onAddNote: vi.fn(),
    };

    const { rerender } = render(
      <ReaderView justSaved isRecordingThis={false}
        recording={rec}
        progressRefine={{ id: 'slot-1', step: 'uploading', done: 1, of: 5 }}
        progressImports={[{ id: 'slot-2', step: 'decoding', done: 1, of: 2 }]}
        exporters={EMPTY.exporters}
        {...baseHandlers}
      />,
    );
    expect(screen.getByText('Importing · Decoding')).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Refine' })).toBeNull();

    rerender(
      <ReaderView justSaved isRecordingThis={false}
        recording={rec}
        progressRefine={{ id: 'slot-1', step: 'uploading', done: 1, of: 5 }}
        progressRefines={[
          { id: 'slot-1', step: 'uploading', done: 1, of: 5 },
          { id: 'slot-2', step: 'translating', done: 3, of: 5 },
        ]}
        exporters={EMPTY.exporters}
        {...baseHandlers}
      />,
    );
    expect(screen.getByText('Refining · Translating')).toBeTruthy();
    expect(screen.getByText('3 / 5')).toBeTruthy();

    cleanup();
    render(
      <ReaderView
        recording={rec}
        progressRefine={{ id: 'slot-1', step: 'uploading', done: 1, of: 5 }}
        progressImports={[{ id: 'slot-2', step: 'sealing', done: 2, of: 2 }]}
        exporters={EMPTY.exporters}
        isRecordingThis={false}
        onChangeTitle={vi.fn()}
        onEditLine={vi.fn()}
        onEditSpeaker={vi.fn()}
        onAddNote={vi.fn()}
        onEditNote={vi.fn()}
        onRemoveNote={vi.fn()}
        onRefine={vi.fn()}
        onOpenSettings={vi.fn()}
        onCopy={vi.fn()}
        onExport={vi.fn()}
        onDestroyAudio={vi.fn()}
        onRemove={vi.fn()}
      />,
    );
    expect(screen.getByText('Importing · Saving audio')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'More' }));
    expect((screen.getByRole('button', { name: 'Destroy audio' }) as HTMLButtonElement).disabled).toBe(true);
  });

  it('shows Refine again button when refined with kept audio and hides it when audio is destroyed', () => {
    const onRefine = vi.fn();
    const handlers = {
      onChangeTitle: vi.fn(),
      onRefine,
      onOpenSettings: vi.fn(),
      onCopy: vi.fn(),
      onExport: vi.fn(),
      onEditLine: vi.fn(),
      onEditSpeaker: vi.fn(),
      onAddNote: vi.fn(),
      onEditNote: vi.fn(),
      onRemoveNote: vi.fn(),
      onDestroyAudio: vi.fn(),
      onRemove: vi.fn(),
    };

    const withAudio = makeRecording({ row: { ...makeRecording().row, audio: true } });
    const { rerender } = render(
      <ReaderView justSaved isRecordingThis={false} recording={withAudio} exporters={['markdown', 'audio']} {...handlers} />,
    );
    fireEvent.click(screen.getByRole('button', { name: 'More' }));
    const resultBtn = screen.getByRole('menuitem', { name: 'Refine again' });
    fireEvent.click(resultBtn);
    expect(onRefine).toHaveBeenCalledTimes(1);

    const noAudio = makeRecording({
      row: { ...makeRecording().row, audio: false },
      audio_ext: null,
    });
    rerender(<ReaderView justSaved isRecordingThis={false} recording={noAudio} exporters={['markdown', 'audio']} {...handlers} />);
    fireEvent.click(screen.getByRole('button', { name: 'More' }));
    expect(screen.queryByRole('menuitem', { name: 'Refine again' })).toBeNull();

    cleanup();
    render(
      <ReaderView
        recording={withAudio}
        exporters={['markdown', 'audio']}
        isRecordingThis={false}
        {...handlers}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: 'More' }));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Refine again' }));
    expect(onRefine).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole('group', { name: 'Version' })).toBeNull();
  });

  it('FileArchiveView offers Re-file from filed phase and flips to submitting on empty state reset', () => {
    const filedRec = makeRecording({
      filed: {
        city: 'chiangmai.zuzalu.ink',
        did: 'did:zu:city',
        event: 'zu://did:zu:org/ev/1',
        title: 'Morning sync',
        audio: false,
        key: 'rec-key',
        state: 'city.filed',
      },
    });
    const props = {
      calendar: {
        address: 'chiangmai.zuzalu.ink',
        did: 'did:zu:city',
        events: [{ path: 'zu://did:zu:org/ev/1', title: 'Morning sync', start: 1_760_000_000_000 }],
      },
      progressFile: null,
      signedIn: true,
      nowMs: 1_760_000_000_000,
      onLoadCity: vi.fn(),
      onConfirmFile: vi.fn(),
      onRequireSignIn: vi.fn(),
    };

    const { rerender } = render(<FileArchiveView recording={filedRec} {...props} />);
    expect(screen.getByText('Filed')).toBeTruthy();

    rerender(
      <FileArchiveView
        recording={{ ...filedRec, filed: { ...filedRec.filed!, state: '' } }}
        {...props}
      />,
    );
    expect(screen.getByText('Sending to archive…')).toBeTruthy();

    rerender(<FileArchiveView recording={filedRec} {...props} />);
    expect(screen.getByText('Filed')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Re-file' }));
    expect(screen.getByRole('button', { name: 'Hold to file' })).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Include audio' }).getAttribute('aria-pressed')).toBe('true');
    expect(props.onConfirmFile).not.toHaveBeenCalled();
  });
});
