/** @vitest-environment jsdom */
export const VENUE_UI_SUITE = true;

import userEvent from '@testing-library/user-event';
import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import type { Command } from '$proto/Command';
import type { Event } from '$proto/Event';
import type { Query } from '$proto/Query';
import type { QueryReply } from '$proto/QueryReply';
import type { State } from '$proto/State';
import { EMPTY } from '../dev/mock';
import { type Bus, resetChannel, startBus } from '../src/bus/channel';
import { go, resetRoute, routeSource } from '../src/bus/route';
import { ui } from '../src/bus/words';
import { cloudCaptions, setCloudCaptions } from '../src/bus/captionSetup';
import { CaptionsWindowView } from '../src/captions/CaptionsWindow';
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
      } else if (cmd.do === 'VenueStart') {
        const space = current.setup.venue.space || current.venue.space;
        const space_name = current.setup.venue.space_name || current.venue.space_name;
        pushState({
          ...current,
          venue: {
            ...current.venue,
            phase: 'Armed',
            space,
            space_name,
            paused_until_ms: null,
          },
        });
      } else if (cmd.do === 'VenueStop') {
        pushState({
          ...current,
          captions: false,
          host: { is: 'Idle' },
          venue: {
            ...current.venue,
            phase: 'Off',
            reel_started_ms: null,
            elapsed_ms: 0,
            paused_until_ms: null,
          },
        });
      } else if (cmd.do === 'Captions') {
        pushState({ ...current, captions: cmd.show });
      } else if (cmd.do === 'HostArm') {
        pushState({
          ...current,
          host: {
            is: 'Live',
            event: cmd.event,
            outbound: cmd.captions,
            link: cmd.captions ? 'https://talk.zuzalu.ink/r/venue1#secret' : null,
            viewers: 4,
          },
        });
      } else if (cmd.do === 'StopOutbound') {
        pushState({ ...current, host: { is: 'Idle' } });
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
  it('restores venue columns without enabling personal recognition on a legacy audio-only profile', () => {
    const enabled = setCloudCaptions({ ...EMPTY.setup, spoken: ['th'], shown: [] }, true, true);
    expect(enabled.shown).toEqual(['th']);
    expect(cloudCaptions(enabled, true)).toBe(true);
    expect(cloudCaptions(enabled)).toBe(false);
  });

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

    const user = userEvent.setup();
    fireEvent.click(screen.getByRole('combobox', { name: 'Assigned space' }));
    await user.click(screen.getByRole('option', { name: /Workshop B/ }));
    expect(sent).toContainEqual({
      do: 'VenueSwitchSpace',
      space: 'zu://did:zu:org/space/item/workshop-b',
      space_name: 'Workshop B',
    });
  });

  it('toggles Venue Mode in-place on HomePage, switches spaces, preserves disabled cloud captions, and dispatches VenueStart', () => {
    const homeVenueReady: State = {
      ...EMPTY,
      me: 'did:zu:operator',
      keys: [
        ['soniox', 'Granted'],
        ['openrouter', 'Granted'],
      ],
      left: 5_000_000,
      setup: {
        ...EMPTY.setup,
        spoken: ['zh'],
        shown: ['zh', 'en'],
        venue: {
          ...EMPTY.setup.venue,
          enabled: true,
          city: 'zuchiangmai.com',
          space: 'zu://did:zu:org/space/item/main-stage',
          space_name: 'Main Stage',
          live_captions: false,
          stage_view: false,
        },
      },
      venue: {
        ...EMPTY.venue,
        phase: 'Off',
        space: 'zu://did:zu:org/space/item/main-stage',
        space_name: 'Main Stage',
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
    };

    const { bus, sent } = createVenueTestBus(homeVenueReady);
    stopBus = startBus(bus);

    render(<Shell />);
    expect(screen.getByRole('button', { name: 'Start recording' })).toBeTruthy();
    expect(screen.getByText('Not shared with viewers')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Venue' }));
    expect(screen.getByRole('button', { name: 'Start Venue' })).toBeTruthy();
    expect(screen.getByText('City Archive · zuchiangmai.com')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Workshop B' }));
    expect(sent).toContainEqual({
      do: 'VenueSwitchSpace',
      space: 'zu://did:zu:org/space/item/workshop-b',
      space_name: 'Workshop B',
    });

    fireEvent.click(screen.getByRole('button', { name: 'Start Venue' }));
    expect(
      sent.some((c) => c.do === 'Setup' && c.setup.venue.live_captions === true),
    ).toBe(false);
    expect(sent).toContainEqual({ do: 'VenueStart' });
    expect(routeSource.getSnapshot()).toEqual({ page: 'venue' });
  });

  it('switches spaces mid-stream, exposes all 3 live subtitle surfaces in 1 click, pauses/resumes mic, and stops Venue', () => {
    const venueState: State = {
      ...EMPTY,
      me: 'did:zu:operator',
      setup: {
        ...EMPTY.setup,
        shown: ['zh', 'en'],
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
    go({ page: 'venue' });

    render(<Shell />);
    expect(screen.queryByText('New recording')).toBeNull();
    expect(screen.getByText('Server transfers')).toBeTruthy();
    expect(screen.getByText(/Offline · 2 queued/)).toBeTruthy();
    act(() => pushState({ ...venueState, venue: { ...venueState.venue, offline: false, last_error: 'venue.recovery' } }));
    expect(screen.queryByText(/Offline · 2 queued/)).toBeNull();
    expect(screen.getByText(/A venue recording needs recovery/)).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Live screen captions' })).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: /Main Stage/i }));
    const menu = screen.getByRole('menu', { name: 'Switch space' });
    fireEvent.click(within(menu).getByRole('menuitemradio', { name: /Workshop B/i }));
    expect(sent).toContainEqual({
      do: 'VenueSwitchSpace',
      space: 'zu://did:zu:org/space/item/workshop-b',
      space_name: 'Workshop B',
    });

    expect(document.querySelectorAll('.voice-wave')).toHaveLength(1);
    expect(document.querySelector('.venue-waveform-card .voice-wave')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Seal segment' }));
    expect(sent).toContainEqual({ do: 'VenueSeal' });

    expect((screen.getByRole('button', { name: 'Caption window' }) as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByRole('button', { name: 'Share QR' }) as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByText(/send audio and selected context to Soniox/)).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Live screen captions' }));
    fireEvent.click(screen.getByRole('button', { name: 'Caption window' }));
    expect(
      sent.some((c) => c.do === 'Setup' && c.setup.venue.live_captions === true),
    ).toBe(true);
    expect(sent).toContainEqual({ do: 'Captions', show: true });

    fireEvent.click(screen.getByRole('button', { name: 'Share QR' }));
    expect(sent).toContainEqual({ do: 'HostArm', event: null, captions: true });
    expect(screen.getByText('4 watching')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Pause 30m' }));
    expect(sent).toContainEqual({ do: 'VenuePause', minutes: 30 });
    expect(screen.getByRole('heading', { name: 'Microphone off' })).toBeTruthy();

    fireEvent.click(screen.getAllByRole('button', { name: 'Resume' })[0]!);
    expect(sent).toContainEqual({ do: 'VenueResume' });

    act(() => {
      pushState({
        ...venueState,
        captions: true,
        setup: {
          ...venueState.setup,
          venue: { ...venueState.setup.venue, live_captions: true },
        },
        venue: { ...venueState.venue, offline: false },
      });
    });

    fireEvent.click(screen.getByRole('button', { name: 'Stage View' }));
    expect(screen.queryByLabelText('Server transfers')).toBeNull();
    expect(screen.getByText('Uploading Main Stage 50% · 3 synced')).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Close caption window' })).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Console View' }));
    expect(screen.getByLabelText('Server transfers')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'End Venue' }));
    expect(sent).toContainEqual({ do: 'VenueStop' });
    expect(routeSource.getSnapshot()).toEqual({ page: 'home' });
  });

  it('renders pure VenueView directly and shows Venue phase status in CaptionsWindowView', () => {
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

    const capWin = render(
      <CaptionsWindowView
        frame={null}
        session={null}
        venuePhase="Capturing"
        mode="Audience"
        outbound={false}
        onToggleMode={noop}
        onClose={noop}
        onReconnect={noop}
      />,
    );
    expect(within(capWin.container).getByRole('status').textContent).toBe('Capturing');
    expect(within(capWin.container).getByText('Listening for speech…')).toBeTruthy();
  });
});
