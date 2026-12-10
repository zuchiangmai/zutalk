/** @vitest-environment jsdom */
export const VENUE_UI_SUITE = true;

import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import type { Command } from '$proto/Command';
import type { Event } from '$proto/Event';
import type { Query } from '$proto/Query';
import type { QueryReply } from '$proto/QueryReply';
import type { State } from '$proto/State';
import { EMPTY } from '../dev/mock';
import { type Bus, resetChannel, startBus } from '../src/bus/channel';
import { go, resetRoute } from '../src/bus/route';
import { ui } from '../src/bus/words';
import { VenueView } from '../src/pages/VenuePage';
import { Shell } from '../src/shell/Shell';
import { installDomMocks } from './dom';

let restoreDom: () => void = () => {};
let stopBus: () => void = () => {};

function createVenueTestBus(initial: State) {
  let current = structuredClone(initial);
  const sent: Command[] = [];
  let listener: ((ev: Event) => void) | null = null;

  const pushState = (next: State) => {
    current = structuredClone(next);
    listener?.({ kind: 'State', is: current });
  };

  const bus: Bus = {
    async send(cmd: Command) {
      sent.push(cmd);
      if (cmd.do === 'Setup') {
        pushState({ ...current, setup: cmd.setup });
      } else if (cmd.do === 'VenueSpaces') {
        pushState({
          ...current,
          venue: {
            ...current.venue,
            spaces: [
              {
                path: 'zu://did:zu:org/space/item/main-stage',
                name: 'Main Stage',
                place: '1F Hall',
              },
              {
                path: 'zu://did:zu:org/space/item/workshop-b',
                name: 'Workshop B',
                place: '2F Studio',
              },
            ],
          },
        });
      } else if (cmd.do === 'VenueSwitchSpace') {
        pushState({
          ...current,
          setup: {
            ...current.setup,
            venue: {
              ...current.setup.venue,
              space: cmd.space,
              space_name: cmd.space_name,
            },
          },
          venue: {
            ...current.venue,
            space: cmd.space,
            space_name: cmd.space_name,
          },
        });
      } else if (cmd.do === 'VenuePause') {
        pushState({
          ...current,
          venue: {
            ...current.venue,
            phase: 'Paused',
            paused_until_ms: Date.UTC(2026, 11, 10, 15, 30),
          },
        });
      } else if (cmd.do === 'VenueResume') {
        pushState({
          ...current,
          venue: {
            ...current.venue,
            phase: 'Armed',
            paused_until_ms: null,
          },
        });
      }
    },
    async query(q: Query): Promise<QueryReply> {
      if (q.view === 'LibrarySummary') {
        return { version: 1, value: { view: 'LibrarySummary', data: { total: 0, months: [] } } };
      }
      if (q.view === 'LibraryRecent' || q.view === 'LibraryMonth') {
        return {
          version: 1,
          value: { view: 'LibraryPage', data: { total: 0, rows: [], has_more: false } },
        };
      }
      if (q.view === 'Topics') {
        return { version: 1, value: { view: 'Topics', data: [] } };
      }
      return { version: 1, value: { view: 'Glossary', data: [] } };
    },
    listen(on) {
      listener = on;
      on({ kind: 'State', is: current });
      return () => {
        listener = null;
      };
    },
  };

  return { bus, sent, pushState };
}

beforeEach(() => {
  restoreDom = installDomMocks();
  resetChannel();
  resetRoute();
  ui.lang = 'en';
});

afterEach(() => {
  cleanup();
  stopBus();
  stopBus = () => {};
  resetChannel();
  resetRoute();
  restoreDom();
});

describe('Venue Mode opt-in and adaptive Console / Stage UI', () => {
  it('keeps personal HomePage and Sidebar completely free of Venue UI when disabled', () => {
    const { bus } = createVenueTestBus(EMPTY);
    stopBus = startBus(bus);

    render(<Shell />);
    expect(screen.getByText('Start recording')).toBeTruthy();
    expect(screen.queryByText('Pause 30m')).toBeNull();
    expect(screen.queryByText('Server transfers')).toBeNull();
    expect(screen.queryByText('Venue Mode')).toBeNull();
  });

  it('configures Venue Mode, loads spaces, and assigns a space inside Settings › Venue Mode', async () => {
    const { bus, sent } = createVenueTestBus(EMPTY);
    stopBus = startBus(bus);
    go({ page: 'settings', section: 'account' });

    render(<Shell />);
    fireEvent.click(screen.getByRole('button', { name: /Venue Mode/i }));

    const venueToggle = screen.getByRole('group', { name: 'Venue Mode' });
    fireEvent.click(within(venueToggle).getByRole('button', { name: 'On' }));
    expect(
      sent.some((c) => c.do === 'Setup' && c.setup.venue.enabled === true),
    ).toBe(true);

    const cityInput = screen.getByLabelText('City server');
    fireEvent.change(cityInput, { target: { value: 'chiangmai.zuzalu.ink' } });
    fireEvent.click(screen.getByRole('button', { name: 'Load spaces' }));
    expect(sent).toContainEqual({ do: 'VenueSpaces', address: 'chiangmai.zuzalu.ink' });

    const spaceSelect = screen.getByLabelText('Assigned space') as HTMLSelectElement;
    fireEvent.change(spaceSelect, {
      target: { value: 'zu://did:zu:org/space/item/workshop-b' },
    });
    expect(sent).toContainEqual({
      do: 'VenueSwitchSpace',
      space: 'zu://did:zu:org/space/item/workshop-b',
      space_name: 'Workshop B',
    });
  });

  it('switches spaces mid-stream, pauses/resumes mic, shows offline transfers, and collapses into Stage View', () => {
    const venueState: State = {
      ...EMPTY,
      me: 'did:zu:operator',
      setup: {
        ...EMPTY.setup,
        venue: {
          ...EMPTY.setup.venue,
          enabled: true,
          city: 'chiangmai.zuzalu.ink',
          space: 'zu://did:zu:org/space/item/main-stage',
          space_name: 'Main Stage',
          live_captions: false,
          stage_view: false,
        },
      },
      venue: {
        phase: 'Capturing',
        space: 'zu://did:zu:org/space/item/main-stage',
        space_name: 'Main Stage',
        reel_started_ms: Date.now() - 45_000,
        elapsed_ms: 45_000,
        paused_until_ms: null,
        queued_segments: 2,
        queued_bytes: 2_621_440,
        synced_reels: 3,
        offline: true,
        last_error: 'city.unreachable',
        spaces: [
          {
            path: 'zu://did:zu:org/space/item/main-stage',
            name: 'Main Stage',
            place: '1F Hall',
          },
          {
            path: 'zu://did:zu:org/space/item/workshop-b',
            name: 'Workshop B',
            place: '2F Studio',
          },
        ],
        transfers: [
          {
            reel_key: '1800000000000-aa11bb22',
            space: 'zu://did:zu:org/space/item/main-stage',
            space_name: 'Main Stage',
            start: Date.UTC(2026, 11, 10, 10, 0),
            end: Date.UTC(2026, 11, 10, 10, 10),
            parts_done: 1,
            parts_total: 2,
            bytes_queued: 1_310_720,
            state: 'Uploading',
            error: null,
          },
        ],
      },
    };

    const { bus, sent, pushState } = createVenueTestBus(venueState);
    stopBus = startBus(bus);

    render(<Shell />);
    expect(screen.queryByText('New recording')).toBeNull();
    expect(screen.getByText('Server transfers')).toBeTruthy();
    expect(screen.getByText(/Offline · 2 queued/)).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: /Main Stage/i }));
    const menu = screen.getByRole('menu', { name: 'Switch space' });
    fireEvent.click(within(menu).getByRole('menuitemradio', { name: /Workshop B/i }));
    expect(sent).toContainEqual({
      do: 'VenueSwitchSpace',
      space: 'zu://did:zu:org/space/item/workshop-b',
      space_name: 'Workshop B',
    });

    fireEvent.click(screen.getByRole('button', { name: 'Seal segment' }));
    expect(sent).toContainEqual({ do: 'VenueSeal' });

    fireEvent.click(screen.getByRole('button', { name: 'Pause 30m' }));
    expect(sent).toContainEqual({ do: 'VenuePause', minutes: 30 });
    expect(screen.getByRole('heading', { name: 'Microphone off' })).toBeTruthy();

    fireEvent.click(screen.getAllByRole('button', { name: 'Resume' })[0]!);
    expect(sent).toContainEqual({ do: 'VenueResume' });

    act(() => {
      pushState({
        ...venueState,
        venue: { ...venueState.venue, offline: false },
      });
    });

    fireEvent.click(screen.getByRole('button', { name: 'Stage View' }));
    expect(screen.queryByLabelText('Server transfers')).toBeNull();
    expect(screen.getByText('Uploading Main Stage 50% · 3 synced')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Console View' }));
    expect(screen.getByLabelText('Server transfers')).toBeTruthy();
  });

  it('renders pure VenueView directly with zero bus coupling', () => {
    const noop = () => {};
    const view = render(
      <VenueView
        state={{
          ...EMPTY,
          setup: {
            ...EMPTY.setup,
            venue: { ...EMPTY.setup.venue, enabled: true, space_name: 'Garden Tent' },
          },
          venue: {
            ...EMPTY.venue,
            phase: 'Quiet',
            space_name: 'Garden Tent',
          },
        }}
        frame={null}
        level={{ peak: 0, rms: 0 }}
        nowMs={Date.now()}
        onSetup={noop}
        onSwitchSpace={noop}
        onPause30m={noop}
        onResume={noop}
        onSeal={noop}
        onOpenSettings={noop}
        onShareQr={noop}
        onStopQr={noop}
        onCopyLink={noop}
      />,
    );
    expect(within(view.container).getByText('Quiet hours 23:30–07:30')).toBeTruthy();
  });
});
