import type { HostEvent } from '$proto/HostEvent';
import { createCell, type Source } from './source';

export type SettingsSection = 'account' | 'quota' | 'general' | 'venue' | 'system';

export type Route =
  | { page: 'home' }
  | { page: 'host' }
  | { page: 'live' }
  | { page: 'result'; id: string; hostEvent?: HostEvent }
  | { page: 'reader'; id: string; tab?: 'transcript' | 'notes'; take?: number; lineKey?: string }
  | { page: 'library'; month?: string | null }
  | { page: 'settings'; section?: SettingsSection }
  | { page: 'knowledge'; topicId?: string }
  | { page: 'captions' }
  | { page: 'outbound' };

export type RouteEvent =
  | { is: 'Go'; route: Route }
  | { is: 'SessionStarted' }
  | { is: 'SessionStopped'; id: string; hostEvent?: HostEvent }
  | { is: 'RecordingRemoved'; id: string };

/** True when `route` belongs to the standalone full-page Settings workspace. */
export function isSettingsRoute(route: Route): boolean {
  return (
    route.page === 'settings' ||
    route.page === 'captions' ||
    route.page === 'knowledge' ||
    route.page === 'outbound'
  );
}

/** True when navigating away from the pre-session Host screen to anywhere other than Live (`P5.md` §3.6). */
export function leavingHostArm(prev: Route, next: Route): boolean {
  return prev.page === 'host' && next.page !== 'host' && next.page !== 'live';
}

/** Pure state-machine transition for top-level navigation (P3.md §3.4, P5.md §3.6). */
export function routeStep(current: Route, event: RouteEvent): Route {
  switch (event.is) {
    case 'Go':
      return event.route;
    case 'SessionStarted':
      return { page: 'live' };
    case 'SessionStopped':
      return current.page === 'live'
        ? event.hostEvent
          ? { page: 'result', id: event.id, hostEvent: event.hostEvent }
          : { page: 'result', id: event.id }
        : current;
    case 'RecordingRemoved':
      if ((current.page === 'result' || current.page === 'reader') && current.id === event.id) {
        return { page: 'home' };
      }
      return current;
  }
}

const routeCell = createCell<Route>({ page: 'home' });
let lastMainRoute: Route = { page: 'home' };

export const routeSource: Source<Route> = routeCell;

let leaveHostArmHook: (() => void) | null = null;

/** Registers a bus callback invoked when leaving the pre-session Host screen for a non-Live page. */
export function setLeaveHostArmHook(hook: (() => void) | null): void {
  leaveHostArmHook = hook;
}

export function navigate(event: RouteEvent): void {
  const prev = routeCell.getSnapshot();
  if (
    event.is === 'RecordingRemoved' &&
    (lastMainRoute.page === 'result' || lastMainRoute.page === 'reader') &&
    lastMainRoute.id === event.id
  ) {
    lastMainRoute = { page: 'home' };
  }
  const next = routeStep(prev, event);
  if (!isSettingsRoute(prev) && isSettingsRoute(next)) {
    lastMainRoute = prev;
  } else if (!isSettingsRoute(next)) {
    lastMainRoute = next;
  }
  routeCell.set(next);
  if (leavingHostArm(prev, next)) {
    leaveHostArmHook?.();
  }
}

export function go(route: Route): void {
  navigate({ is: 'Go', route });
}

/** Exits the standalone Settings workspace back to the last non-settings route. */
export function leaveSettings(): void {
  go(lastMainRoute);
}

export function resetRoute(): void {
  lastMainRoute = { page: 'home' };
  routeCell.set({ page: 'home' });
}
