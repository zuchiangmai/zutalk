/** @vitest-environment jsdom */
export const OUTBOUND_LIST_SUITE = true;

import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { OutboundRow } from '$proto/OutboundRow';
import type { Query } from '$proto/Query';
import { EMPTY } from '../dev/mock';
import { resetChannel, startBus } from '../src/bus/channel';
import { ui } from '../src/bus/words';
import {
  OUTBOUND_AHEAD_ROWS,
  OUTBOUND_FIRST_PAINT_ROWS,
  OUTBOUND_PAGE_ROWS,
  OUTBOUND_ROW_ESTIMATE_PX,
  OutboundPage,
  OutboundView,
  outboundPages,
} from '../src/pages/OutboundPage';
import { DEFAULT_VIEWPORT_HEIGHT_PX, installDomMocks } from './dom';

const HISTORY_ROWS = 2_000;

const MOUNTED_ROWS_MOST = 60;

const FAR_ROW = 1_234;

const LIST_TOP_PX = 180;

let restoreDom: () => void = () => {};

function layOutScroller(): () => void {
  const measured = vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (this: Element) {
    const scroller = this.closest('.main');
    const top = scroller && scroller !== this ? LIST_TOP_PX - scroller.scrollTop : 0;
    return { x: 0, y: top, top, left: 0, right: 0, bottom: top, width: 0, height: 0, toJSON: () => ({}) } as DOMRect;
  });
  return () => measured.mockRestore();
}

let restoreLayout: () => void = () => {};

beforeEach(() => {
  restoreDom = installDomMocks();
  restoreLayout = layOutScroller();
  resetChannel();
  ui.lang = 'en';
});

afterEach(() => {
  cleanup();
  resetChannel();
  restoreLayout();
  restoreDom();
});

function filed(n: number): OutboundRow {
  return {
    id: `rec-${n}`,
    title: `Recording ${n}`,
    started: HISTORY_ROWS - n,
    filing: { city: 'city.example', did: 'did:zu:city', event: 'zu://e/1', title: 'Open mic', audio: false, key: `k${n}`, state: 'city.filed' },
  };
}

function startHistoryBus() {
  const asked: Extract<Query, { view: 'Outbound' }>[] = [];
  const stop = startBus({
    send: async () => {},
    query: async query => {
      if (query.view !== 'Outbound') return { version: 1, value: { view: 'Calendar', data: null } };
      asked.push(query);
      const last = Math.min(HISTORY_ROWS, query.offset + query.limit);
      const rows = Array.from({ length: Math.max(0, last - query.offset) }, (_, i) => filed(query.offset + i));
      return { version: 1, value: { view: 'Outbound', data: { rows, total: HISTORY_ROWS } } };
    },
    listen(on) {
      on({ kind: 'State', is: { ...EMPTY, me: 'did:zu:me', setup: { ...EMPTY.setup, language: 'en' } } });
      return () => {};
    },
  });
  return { asked, stop };
}

const settle = () => act(async () => { await new Promise(resolve => setTimeout(resolve, 0)); });

const mountedRows = (root: HTMLElement) => root.querySelectorAll('[data-outbound-index]');

describe('The archive list on the outbound page', () => {
  it('names the pages that hold a range of rows', () => {
    expect(outboundPages(0, 0)).toEqual([0, 0]);
    expect(outboundPages(0, OUTBOUND_PAGE_ROWS - 1)).toEqual([0, 0]);
    expect(outboundPages(OUTBOUND_PAGE_ROWS - 1, OUTBOUND_PAGE_ROWS)).toEqual([0, 1]);
    expect(outboundPages(FAR_ROW, FAR_ROW + 20)).toEqual([24, 25]);
    expect(outboundPages(-5, -1)).toEqual([0, 0]);
  });

  it('mounts only the rows on screen and asks the core only for their range, however long the history', async () => {
    const bus = startHistoryBus();
    try {
      const { container } = render(<OutboundPage />);
      await settle();
      await settle();
      expect(screen.getByText('Recording 0')).toBeTruthy();
      expect(mountedRows(container).length).toBeGreaterThan(0);
      expect(mountedRows(container).length).toBeLessThan(MOUNTED_ROWS_MOST);
      expect(bus.asked).toEqual([{ view: 'Outbound', limit: OUTBOUND_PAGE_ROWS, offset: 0 }]);
      expect(screen.queryByText(`Recording ${FAR_ROW}`)).toBeNull();

      const scroller = container.querySelector('.main') as HTMLElement;
      await act(async () => {
        scroller.scrollTop = LIST_TOP_PX + FAR_ROW * OUTBOUND_ROW_ESTIMATE_PX;
        fireEvent.scroll(scroller);
      });
      await settle();
      await settle();
      const offsets = bus.asked.map(query => query.offset);
      expect(Math.max(...offsets)).toBeGreaterThan(0);
      expect(bus.asked.length).toBeLessThan(6);
      expect(offsets.every(offset => offset % OUTBOUND_PAGE_ROWS === 0)).toBe(true);
      expect(mountedRows(container).length).toBeLessThan(MOUNTED_ROWS_MOST);
      expect(screen.queryByText('Recording 0')).toBeNull();
      const shown = [...mountedRows(container)].map(row => Number(row.getAttribute('data-outbound-index')));
      const titled = shown.filter(index => screen.queryByText(`Recording ${index}`) !== null);
      expect(titled.length).toBeGreaterThan(0);
      expect(Math.min(...shown)).toBeGreaterThan(OUTBOUND_PAGE_ROWS);
    } finally {
      bus.stop();
    }
  });

  it('keeps a row’s place while its range is still on the way, and opens the recording of a loaded row', () => {
    const open = vi.fn();
    const rows = [filed(100), filed(101)];
    const { container } = render(
      <OutboundView
        host={{ is: 'Idle' }}
        session={null}
        rows={rows}
        offset={0}
        total={3}
        onStopOutbound={vi.fn()}
        onOpenRecording={open}
      />,
    );
    expect(DEFAULT_VIEWPORT_HEIGHT_PX).toBeGreaterThan(OUTBOUND_ROW_ESTIMATE_PX * 3);
    const mounted = [...mountedRows(container)];
    expect(mounted).toHaveLength(3);
    expect(mounted[2].getAttribute('aria-hidden')).toBe('true');
    expect(mounted[2].textContent).toBe('');
    fireEvent.click(screen.getByText('Recording 101'));
    expect(open).toHaveBeenCalledWith('rec-101');
  });

  it('paints a first screenful at once, then reports the rows on screen with a margin on each side', async () => {
    const range = vi.fn();
    const { container } = render(
      <OutboundView
        host={{ is: 'Idle' }}
        session={null}
        rows={Array.from({ length: OUTBOUND_PAGE_ROWS }, (_, n) => filed(n))}
        total={HISTORY_ROWS}
        onRange={range}
        onStopOutbound={vi.fn()}
        onOpenRecording={vi.fn()}
      />,
    );
    expect(mountedRows(container)).toHaveLength(OUTBOUND_FIRST_PAINT_ROWS);
    await settle();
    const scroller = container.querySelector('.main') as HTMLElement;
    await act(async () => {
      scroller.scrollTop = LIST_TOP_PX + FAR_ROW * OUTBOUND_ROW_ESTIMATE_PX;
      fireEvent.scroll(scroller);
    });
    const [start, end] = range.mock.calls[range.mock.calls.length - 1] as [number, number];
    expect(end - start).toBeGreaterThanOrEqual(2 * OUTBOUND_AHEAD_ROWS);
    expect(start).toBeGreaterThan(OUTBOUND_PAGE_ROWS);
    expect(end).toBeLessThan(HISTORY_ROWS);
  });

  it('says there is nothing filed yet when the history is empty', () => {
    render(
      <OutboundView host={{ is: 'Idle' }} session={null} rows={[]} onStopOutbound={vi.fn()} onOpenRecording={vi.fn()} />,
    );
    expect(screen.getByText(/filed|archive/i, { selector: 'p' })).toBeTruthy();
  });
});
