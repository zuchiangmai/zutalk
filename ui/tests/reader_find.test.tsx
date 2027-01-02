/** @vitest-environment jsdom */
export const READER_FIND_SUITE = true;

import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Command } from '$proto/Command';
import type { Note } from '$proto/Note';
import type { Query } from '$proto/Query';
import type { QueryReply } from '$proto/QueryReply';
import type { RecordingView } from '$proto/RecordingView';
import type { Said } from '$proto/Said';
import type { TopicSummary } from '$proto/TopicSummary';
import { mockFind } from '../dev/find';
import { EMPTY, mockBus } from '../dev/mock';
import { type Bus, noticesSource, resetChannel, startBus } from '../src/bus/channel';
import { listenSource, setAudioOut } from '../src/bus/listen';
import { queryCache } from '../src/bus/query';
import { ui } from '../src/bus/words';
import { FIND_PAGE_HITS, noteFound, splitFound } from '../src/pages/ReaderFind';
import { ReaderPage, ReaderView } from '../src/pages/ReaderPage';
import {
  defaultRememberTopic,
  REMEMBER_TERM_MAX_CHARS,
  termFromSelection,
  TranscriptList,
} from '../src/pages/TranscriptList';
import { installDomMocks } from './dom';

const LONG_LINES = 600;
const FAR_LINE = 450;
const HARBOUR_LINES = [3, 200, FAR_LINE];
const MOD = navigator.platform.toLowerCase().includes('mac') ? { metaKey: true } : { ctrlKey: true };

function line(index: number): [string, Said] {
  const harbour = HARBOUR_LINES.includes(index);
  return [
    `k${index}`,
    {
      t0: index * 5_000,
      t1: index * 5_000 + 4_000,
      speaker: '1',
      language: 'en',
      text: harbour ? `Line ${index} reaches the Harbour at dusk` : `Line ${index} common words`,
      translations: index === 7 ? { zh: '第七行提到港口' } : {},
      via: { text: 'x' },
      incomplete: false,
    },
  ];
}

const ALL_LINES = Array.from({ length: LONG_LINES }, (_, index) => line(index));

const NOTES: Note[] = [
  { key: 'n1', at_ms: 1_000, text: 'Ask about the ferry', anchor: 'k0' },
  { key: 'n2', at_ms: 9_000, text: '', anchor: 'k1', quote: 'a quoted Ferry line' },
  { key: 'n3', at_ms: 20_000, text: 'Unrelated reminder', anchor: 'k4' },
];

const TOPICS: TopicSummary[] = [
  { id: 'always', name: '', domain: '', pinned: true, terms_count: 1, size_chars: 24, updated_at: 1 },
  { id: 'harbours', name: 'Harbours', domain: '', pinned: false, terms_count: 2, size_chars: 40, updated_at: 2 },
];

function recording(over: Partial<RecordingView> = {}): RecordingView {
  return {
    row: {
      id: 'rec-find',
      started: Date.UTC(2026, 10, 20, 15, 10),
      length_ms: LONG_LINES * 5_000,
      title: 'Six hours at the port',
      title_by: 'Hand',
      tags: [],
      topics: ['harbours'],
      preview: '',
      spoken: ['en'],
      draft: false,
      audio: false,
      filed: false,
      refine_failed: null,
    },
    shown: ['en', 'zh'],
    source: 'mic',
    take: 1,
    takes: [{ take: 1, lines: LONG_LINES, is_live: false, is_current: true, written_at: 1 }],
    speakers: {},
    notes: NOTES,
    note: '',
    filed: null,
    refine: { is: 'Refined', take: 1 },
    topics: ['harbours'],
    title_candidates: [],
    audio_ext: null,
    ...over,
  };
}

function transcriptBus() {
  const asked: Extract<Query, { view: 'Find' }>[] = [];
  const sent: Command[] = [];
  const refuse = { code: null as string | null };
  const bus: Bus = {
    async send(command) {
      if (refuse.code) throw refuse.code;
      sent.push(command);
    },
    async query(q: Query): Promise<QueryReply> {
      if (q.view === 'Find') {
        asked.push(q);
        return { version: 1, value: { view: 'Find', data: mockFind(ALL_LINES, q.query, q.limit, q.offset) } };
      }
      if (q.view === 'Transcript') {
        return { version: 1, value: { view: 'Transcript', data: {
          id: q.id, take: 1, chunk: q.chunk, total_lines: LONG_LINES,
          total_chunks: Math.ceil(LONG_LINES / 64), lines: ALL_LINES.slice(q.chunk * 64, q.chunk * 64 + 64),
        } } };
      }
      if (q.view === 'Recording') return { version: 1, value: { view: 'Recording', data: recording() } };
      if (q.view === 'Overview') return { version: 1, value: { view: 'Overview', data: null } };
      return { version: 1, value: { view: 'Topics', data: TOPICS } };
    },
    listen(on) {
      on({ kind: 'State', is: EMPTY });
      return () => {};
    },
  };
  return { asked, sent, refuse, bus };
}

function handlers() {
  return {
    onChangeTitle: vi.fn(),
    onEditLine: vi.fn(),
    onEditSpeaker: vi.fn(),
    onAddNote: vi.fn(),
    onEditNote: vi.fn(),
    onRemoveNote: vi.fn(),
    onRefine: vi.fn(),
    onOpenSettings: vi.fn(),
    onCopy: vi.fn(),
    onExport: vi.fn(),
    onDestroyAudio: vi.fn(),
    onRemove: vi.fn(),
  };
}

function reader(over: Partial<RecordingView> = {}) {
  return render(
    <ReaderView recording={recording(over)} exporters={EMPTY.exporters} isRecordingThis={false} {...handlers()} />,
  );
}

const count = () => document.querySelector('.find-count')?.textContent ?? '';
const shownRows = () =>
  [...document.querySelectorAll<HTMLElement>('li[data-row-index]')].map((row) => Number(row.dataset.rowIndex));

async function openFind(text: string) {
  fireEvent.keyDown(document.body, { key: 'f', ...MOD });
  const input = await screen.findByRole('searchbox', { name: 'Find in this recording' });
  fireEvent.change(input, { target: { value: text } });
  return input;
}

let restoreDom: () => void = () => {};
let stopBus: () => void = () => {};

beforeEach(() => {
  restoreDom = installDomMocks({ viewportWidth: 800, viewportHeight: 600, reducedMotion: true });
  resetChannel();
  queryCache.clear();
  ui.lang = 'en';
});

afterEach(() => {
  setAudioOut(null);
  stopBus();
  stopBus = () => {};
  cleanup();
  resetChannel();
  queryCache.clear();
  restoreDom();
});

describe('find helpers', () => {
  it('splits text at every occurrence whatever the letter case, and leaves text alone when nothing matches', () => {
    expect(splitFound('The Harbour and the harbour', 'HARBOUR')).toEqual([
      { text: 'The ', found: false },
      { text: 'Harbour', found: true },
      { text: ' and the ', found: false },
      { text: 'harbour', found: true },
    ]);
    expect(splitFound('aaaa', 'aa')).toEqual([{ text: 'aa', found: true }, { text: 'aa', found: true }]);
    expect(splitFound('no match here', 'zeppelin')).toEqual([{ text: 'no match here', found: false }]);
    expect(splitFound('anything', '   ')).toEqual([{ text: 'anything', found: false }]);
    expect(splitFound('', 'a')).toEqual([{ text: '', found: false }]);
    expect(splitFound('İstanbul port', 'port')).toEqual([{ text: 'İstanbul port', found: false }]);
  });

  it('matches a note by what was written or what was quoted', () => {
    expect(noteFound(NOTES[0], 'FERRY')).toBe(true);
    expect(noteFound(NOTES[1], 'ferry')).toBe(true);
    expect(noteFound(NOTES[2], 'ferry')).toBe(false);
    expect(noteFound(NOTES[0], ' ')).toBe(false);
  });

  it('answers the stand-in find by range, in transcript order, originals before translations', () => {
    expect(mockFind(ALL_LINES, 'harbour', 0, 0)).toMatchObject({
      total: 3,
      hits: [{ seq: 3, kind: 'Line' }, { seq: 200, kind: 'Line' }, { seq: FAR_LINE, kind: 'Line', key: `k${FAR_LINE}` }],
    });
    expect(mockFind(ALL_LINES, '港口', 0, 0).hits).toEqual([{ seq: 7, kind: 'Translation', key: 'k7', lang: 'zh' }]);
    const tail = mockFind(ALL_LINES, 'common', 50, 590);
    expect(tail.total).toBe(LONG_LINES - HARBOUR_LINES.length);
    expect(tail.hits).toHaveLength(7);
    expect(mockFind(ALL_LINES, '  ', 0, 0)).toEqual({ total: 0, offset: 0, hits: [] });
  });
});

describe('find in the reader', () => {
  it('opens with the shortcut, counts hits across the whole transcript and walks to a line never rendered', async () => {
    const { asked, bus } = transcriptBus();
    stopBus = startBus(bus);
    reader();
    await screen.findByText('Line 0 common words');
    expect(screen.queryByRole('search')).toBeNull();
    expect(shownRows()).not.toContain(FAR_LINE);

    const input = await openFind('harbour');
    expect(document.activeElement).toBe(input);
    expect(asked).toHaveLength(0);
    await waitFor(() => expect(count()).toBe('1 of 3'));
    expect(asked).toEqual([{ view: 'Find', id: 'rec-find', take: 1, query: 'harbour', limit: FIND_PAGE_HITS, offset: 0 }]);

    await waitFor(() => expect(document.querySelector('.tl-row.find-now')?.getAttribute('data-line-key')).toBe('k3'));
    const current = document.querySelector('.tl-row.find-now mark.find-mark.now');
    expect(current?.textContent).toBe('Harbour');

    fireEvent.keyDown(input, { key: 'Enter' });
    await waitFor(() => expect(count()).toBe('2 of 3'));
    await waitFor(() => expect(document.querySelector('.tl-row.find-now')?.getAttribute('data-line-key')).toBe('k200'));

    fireEvent.click(screen.getByRole('button', { name: 'Next match' }));
    await waitFor(() => expect(count()).toBe('3 of 3'));
    await waitFor(() => expect(shownRows()).toContain(FAR_LINE));
    await waitFor(() =>
      expect(document.querySelector('.tl-row.find-now')?.getAttribute('data-line-key')).toBe(`k${FAR_LINE}`));
    expect(shownRows().length).toBeLessThanOrEqual(40);

    fireEvent.keyDown(input, { key: 'Enter' });
    await waitFor(() => expect(count()).toBe('1 of 3'));
    fireEvent.keyDown(input, { key: 'Enter', shiftKey: true });
    await waitFor(() => expect(count()).toBe('3 of 3'));
    fireEvent.click(screen.getByRole('button', { name: 'Previous match' }));
    await waitFor(() => expect(count()).toBe('2 of 3'));

    fireEvent.keyDown(input, { key: 'Escape' });
    expect(screen.queryByRole('search')).toBeNull();
    expect(document.querySelector('mark.find-mark')).toBeNull();
    expect(document.querySelector('.find-now')).toBeNull();
    expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Find in this recording' }));
  });

  it('says when nothing matches, finds a translation, and ignores Enter while a word is being composed', async () => {
    const { bus } = transcriptBus();
    stopBus = startBus(bus);
    reader();
    await screen.findByText('Line 0 common words');

    fireEvent.click(screen.getByRole('button', { name: 'Find in this recording' }));
    const input = await screen.findByRole('searchbox', { name: 'Find in this recording' });
    fireEvent.change(input, { target: { value: 'zeppelin' } });
    await waitFor(() => expect(count()).toBe('No matches'));
    expect(screen.getByRole<HTMLButtonElement>('button', { name: 'Next match' }).disabled).toBe(true);
    expect(screen.getByRole<HTMLButtonElement>('button', { name: 'Previous match' }).disabled).toBe(true);
    expect(document.querySelector('mark.find-mark')).toBeNull();
    fireEvent.keyDown(input, { key: 'Enter' });
    expect(count()).toBe('No matches');

    fireEvent.change(input, { target: { value: '港口' } });
    await waitFor(() => expect(count()).toBe('1 of 1'));
    await waitFor(() => expect(document.querySelector('.tl-row.find-now p.tr mark.find-mark.now')?.textContent).toBe('港口'));
    expect(document.querySelector('.tl-row.find-now p.said mark')).toBeNull();

    fireEvent.change(input, { target: { value: 'harbour' } });
    await waitFor(() => expect(count()).toBe('1 of 3'));
    fireEvent.keyDown(input, { key: 'Enter', isComposing: true });
    fireEvent.keyDown(input, { key: 'Enter', keyCode: 229 });
    expect(count()).toBe('1 of 3');

    fireEvent.change(input, { target: { value: '   ' } });
    await waitFor(() => expect(count()).toBe(''));
    expect(document.querySelector('.find-now')).toBeNull();
  });

  it('holds one range of hits however many there are, and asks the next range only when walked into', async () => {
    const { asked, bus } = transcriptBus();
    stopBus = startBus(bus);
    reader();
    await screen.findByText('Line 0 common words');
    const total = LONG_LINES - HARBOUR_LINES.length;

    const input = await openFind('common');
    await waitFor(() => expect(count()).toBe(`1 of ${total}`));
    expect(asked.map((q) => q.offset)).toEqual([0]);

    fireEvent.keyDown(input, { key: 'Enter', shiftKey: true });
    await waitFor(() => expect(count()).toBe(`${total} of ${total}`));
    expect(asked.map((q) => q.offset)).toEqual([0, 500]);
    await waitFor(() => expect(shownRows()).toContain(LONG_LINES - 1));
    await waitFor(() =>
      expect(document.querySelector('.tl-row.find-now')?.getAttribute('data-line-key')).toBe(`k${LONG_LINES - 1}`));
    expect(document.querySelectorAll('li[data-row-index]').length).toBeLessThanOrEqual(40);
  });

  it('finds in the notes tab among the notes already there', async () => {
    const { asked, bus } = transcriptBus();
    stopBus = startBus(bus);
    reader();
    await screen.findByText('Line 0 common words');
    fireEvent.click(screen.getByRole('button', { name: 'Notes' }));

    const input = await openFind('ferry');
    await waitFor(() => expect(count()).toBe('1 of 2'));
    expect(asked).toHaveLength(0);
    expect(document.querySelector('.note-card.find-now')?.getAttribute('data-note-key')).toBe('n1');
    expect(document.querySelector('.note-card.find-now mark.find-mark.now')?.textContent).toBe('ferry');
    expect(document.querySelectorAll('mark.find-mark')).toHaveLength(2);

    fireEvent.keyDown(input, { key: 'Enter' });
    await waitFor(() => expect(count()).toBe('2 of 2'));
    expect(document.querySelector('.note-card.find-now')?.getAttribute('data-note-key')).toBe('n2');

    fireEvent.change(input, { target: { value: 'nothing like it' } });
    await waitFor(() => expect(count()).toBe('No matches'));
    expect(document.querySelector('.note-card.find-now')).toBeNull();
  });

  it('shows a failed find as no matches rather than waiting for ever', async () => {
    const { bus } = transcriptBus();
    const answer = bus.query!;
    bus.query = (q) => (q.view === 'Find' ? Promise.reject('index') : answer(q));
    stopBus = startBus(bus);
    reader();
    await screen.findByText('Line 0 common words');
    await openFind('harbour');
    await waitFor(() => expect(count()).toBe('No matches'));
  });

  it('keeps the playback keys to itself while the find bar has focus, and a jump to a hit plays nothing', async () => {
    const opened = { count: 0 };
    setAudioOut(() => {
      opened.count++;
      return { now: () => 0, start: () => ({ stop() {} }), wake() {}, rest() {}, close() {} };
    });
    stopBus = startBus(mockBus());
    render(<ReaderPage id="r2" />);
    await screen.findByRole('button', { name: 'Play' });
    await waitFor(() => expect(listenSource.getSnapshot()).toMatchObject({ id: 'r2', status: 'idle' }));

    fireEvent.keyDown(document.body, { key: 'f', ...MOD });
    const input = await screen.findByRole('searchbox', { name: 'Find in this recording' });
    fireEvent.keyDown(input, { key: ' ' });
    fireEvent.keyDown(input, { key: 'ArrowRight' });
    fireEvent.keyDown(input, { key: 'ArrowLeft' });
    fireEvent.keyDown(screen.getByRole('button', { name: 'Next match' }), { key: ' ' });
    fireEvent.keyDown(screen.getByRole('button', { name: 'Next match' }), { key: 'ArrowRight' });
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'idle', at: 0 });

    const word = document.querySelector('li[data-line-key] p.said')?.textContent?.trim().slice(0, 2) ?? '';
    expect(word.length).toBeGreaterThan(0);
    fireEvent.change(input, { target: { value: word } });
    await waitFor(() => expect(count()).toMatch(/^1 of \d+$/));
    fireEvent.keyDown(input, { key: 'Enter' });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 30));
    });
    expect(listenSource.getSnapshot()).toMatchObject({ status: 'idle', at: 0 });
    expect(opened.count).toBe(0);

    fireEvent.keyDown(input, { key: 'Escape' });
    fireEvent.keyDown(document.body, { key: ' ' });
    await waitFor(() => expect(listenSource.getSnapshot().status).not.toBe('idle'));
  });
});

describe('remember a term from a selection', () => {
  const props = { id: 'rec-find', take: 1, speakers: {}, notes: [], activeLangs: ['en'] };

  function select(row: Element, from: number, to: number) {
    const text = row.querySelector('.said span')!.firstChild!;
    const range = document.createRange();
    range.setStart(text, from);
    range.setEnd(text, to);
    const selection = window.getSelection()!;
    selection.removeAllRanges();
    selection.addRange(range);
    fireEvent.mouseUp(document);
  }

  it('prefills a term from a selection and picks the recording’s first kept topic', () => {
    expect(termFromSelection('  Valdrada \n  of the\tlake ')).toBe('Valdrada of the lake');
    expect(termFromSelection('x'.repeat(300))).toHaveLength(REMEMBER_TERM_MAX_CHARS);
    expect(termFromSelection(' \n ')).toBe('');
    expect(defaultRememberTopic(['gone', 'harbours'], ['always', 'harbours'])).toBe('harbours');
    expect(defaultRememberTopic(['gone'], ['always', 'harbours'])).toBe('always');
    expect(defaultRememberTopic([], [])).toBe('always');
  });

  it('offers the action in the selection popover only, saves to the chosen topic and closes on success', async () => {
    const { bus } = transcriptBus();
    stopBus = startBus(bus);
    const onRememberTerm = vi.fn(async () => true);
    const { container } = render(
      <TranscriptList {...props} topics={TOPICS} recordingTopics={['harbours']}
        onAddNote={vi.fn()} onRememberTerm={onRememberTerm} />,
    );
    await screen.findByText('Line 0 common words');
    expect(screen.queryByRole('button', { name: 'Add to knowledge base' })).toBeNull();
    expect(container.querySelector('.remember-chip')).toBeNull();

    select(container.querySelector('li[data-line-key="k3"]')!, 19, 26);
    fireEvent.click(screen.getByRole('button', { name: 'Add to knowledge base' }));
    const form = screen.getByRole('form', { name: 'Add to knowledge base' });
    const term = screen.getByRole<HTMLInputElement>('textbox', { name: 'Term' });
    const target = screen.getByRole<HTMLSelectElement>('combobox', { name: 'Save to topic' });
    expect(term.value).toBe('Harbour');
    expect(target.value).toBe('harbours');
    expect([...target.options].map((option) => option.textContent)).toEqual(['My words', 'Harbours']);
    expect(screen.queryByRole('toolbar', { name: 'Notes' })).toBeNull();

    fireEvent.mouseDown(term);
    fireEvent.mouseUp(term);
    expect(screen.getByRole('form', { name: 'Add to knowledge base' })).toBe(form);

    fireEvent.change(term, { target: { value: '  Harbour of Valdrada ' } });
    fireEvent.change(target, { target: { value: 'always' } });
    await act(async () => {
      fireEvent.submit(form);
    });
    expect(onRememberTerm).toHaveBeenCalledTimes(1);
    expect(onRememberTerm).toHaveBeenCalledWith('always', 'Harbour of Valdrada');
    expect(screen.queryByRole('form', { name: 'Add to knowledge base' })).toBeNull();
  });

  it('falls back to the pinned topic, refuses an empty term and stays open when saving fails', async () => {
    const { bus } = transcriptBus();
    stopBus = startBus(bus);
    const onRememberTerm = vi.fn(async () => false);
    const { container } = render(
      <TranscriptList {...props} topics={[]} recordingTopics={['gone']}
        onAddNote={vi.fn()} onRememberTerm={onRememberTerm} />,
    );
    await screen.findByText('Line 0 common words');
    select(container.querySelector('li[data-line-key="k0"]')!, 0, 6);
    fireEvent.click(screen.getByRole('button', { name: 'Add to knowledge base' }));
    const term = screen.getByRole<HTMLInputElement>('textbox', { name: 'Term' });
    expect(screen.getByRole<HTMLSelectElement>('combobox', { name: 'Save to topic' }).value).toBe('always');

    fireEvent.change(term, { target: { value: '   ' } });
    const save = screen.getByRole<HTMLButtonElement>('button', { name: 'Save term' });
    expect(save.disabled).toBe(true);
    fireEvent.submit(screen.getByRole('form', { name: 'Add to knowledge base' }));
    expect(onRememberTerm).not.toHaveBeenCalled();

    fireEvent.change(term, { target: { value: 'Line 0' } });
    await act(async () => {
      fireEvent.submit(screen.getByRole('form', { name: 'Add to knowledge base' }));
    });
    expect(onRememberTerm).toHaveBeenCalledWith('always', 'Line 0');
    expect(screen.getByRole<HTMLInputElement>('textbox', { name: 'Term' }).value).toBe('Line 0');
    expect(screen.getByRole<HTMLButtonElement>('button', { name: 'Save term' }).disabled).toBe(false);

    fireEvent.keyDown(term, { key: 'Escape' });
    expect(screen.queryByRole('form', { name: 'Add to knowledge base' })).toBeNull();
  });

  it('sends RememberTerm from the reader, keeps the form when refused and says why', async () => {
    const { sent, refuse, bus } = transcriptBus();
    stopBus = startBus(bus);
    const { container } = render(<ReaderPage id="rec-find" />);
    await screen.findByText('Line 0 common words');
    select(container.querySelector('li[data-line-key="k3"]')!, 19, 26);
    fireEvent.click(screen.getByRole('button', { name: 'Add to knowledge base' }));
    expect(screen.getByRole<HTMLSelectElement>('combobox', { name: 'Save to topic' }).value).toBe('harbours');

    refuse.code = 'topic.full';
    await act(async () => {
      fireEvent.submit(screen.getByRole('form', { name: 'Add to knowledge base' }));
    });
    expect(sent).toHaveLength(0);
    expect(noticesSource.getSnapshot().map((notice) => notice.code)).toEqual(['topic.full']);
    expect(screen.getByRole<HTMLInputElement>('textbox', { name: 'Term' }).value).toBe('Harbour');

    refuse.code = null;
    await act(async () => {
      fireEvent.submit(screen.getByRole('form', { name: 'Add to knowledge base' }));
    });
    expect(sent).toEqual([{ do: 'RememberTerm', topic_id: 'harbours', said: 'Harbour', written: {} }]);
    expect(screen.queryByRole('form', { name: 'Add to knowledge base' })).toBeNull();
  });

  it('shows the stand-in core’s confirmation once the term is kept', async () => {
    stopBus = startBus(mockBus());
    const { container } = render(<ReaderPage id="r2" />);
    const row = await waitFor(() => {
      const found = container.querySelector('li[data-line-key] .said span');
      expect(found?.firstChild?.textContent?.length ?? 0).toBeGreaterThan(1);
      return found!.closest('li')!;
    });
    select(row, 0, 2);
    fireEvent.click(screen.getByRole('button', { name: 'Add to knowledge base' }));
    await act(async () => {
      fireEvent.submit(screen.getByRole('form', { name: 'Add to knowledge base' }));
    });
    await waitFor(() =>
      expect(noticesSource.getSnapshot().map((notice) => notice.code)).toContain('topic.remembered'));
    expect(screen.queryByRole('form', { name: 'Add to knowledge base' })).toBeNull();
  });
});
