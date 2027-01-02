import { useEffect, useMemo, useRef, useState } from 'react';
import type { Calendar } from '$proto/Calendar';
import type { HostEvent } from '$proto/HostEvent';
import { send } from './act';
import { calendarVersionSource, cityLoadSource, type CityLoadState } from './channel';
import { useQuery } from './query';
import { useSource } from './source';

type CalendarReference = Pick<HostEvent, 'city' | 'event'> & { did?: string };

/** A host can rename the event in the city app without leaving the recording screen. */
export function useHostCalendarOnFocus(city?: string | null) {
  useEffect(() => {
    if (!city) return;
    const refresh = () => {
      if (cityLoadSource.getSnapshot().status !== 'loading') void send({ do: 'City', address: city });
    };
    window.addEventListener('focus', refresh);
    return () => window.removeEventListener('focus', refresh);
  }, [city]);
}

/** Looks up current event details only inside the referenced city, including its identity when known. */
export function useCalendarEvents(calendar: Calendar | null) {
  return useMemo(() => {
    const byPath = new Map(calendar?.events.map(event => [event.path, event]));
    return (target: CalendarReference | null) =>
      target && calendar && target.city === calendar.address && (!target.did || target.did === calendar.did)
        ? byPath.get(target.event) ?? null
        : null;
  }, [calendar]);
}

/** Refreshes once on entry, sharing in-flight loads and keeping a manual city choice across setup updates. */
export function useCityCalendar(initialCity?: string | null) {
  const version = useSource(calendarVersionSource);
  const load = useSource(cityLoadSource);
  const [chosen, setChosen] = useState<string | null>(null);
  const city = chosen ?? initialCity?.trim();
  const query = useQuery(city ? { view: 'Calendar' } : null);
  const requested = useRef<string | null>(null);

  useEffect(() => {
    if (!city || requested.current === city) return;
    const pending = cityLoadSource.getSnapshot();
    if (pending.status === 'loading' && pending.address !== city) return;
    requested.current = city;
    if (pending.status !== 'loading') void send({ do: 'City', address: city });
  }, [city, load.status]);

  const refresh = (address: string) => {
    setChosen(address);
    if (address === city && cityLoadSource.getSnapshot().status !== 'loading') {
      void send({ do: 'City', address });
    }
  };

  const calendar = city && query.data?.address === city ? query.data : null;
  let cityLoad: CityLoadState = load;
  if (load.status === 'error' && load.address !== (city ?? null)) {
    cityLoad = { status: 'idle', address: null, error: null };
  } else if (city && load.status === 'loading' && load.address !== city) {
    cityLoad = { ...load, address: city };
  } else if (city && load.status === 'idle' && query.version < version) {
    cityLoad = { status: query.error ? 'error' : 'loading', address: city, error: query.error };
  }
  return { city, calendar, cityLoad, refresh };
}
