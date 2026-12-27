import { describe, expect, it } from 'vitest';
import type { CityEvent } from '$proto/CityEvent';
import { agenda, openingIndex, searchAgenda } from '../src/bus/agenda';

const start = Date.UTC(2026, 11, 26, 23, 30);
const minute = 60_000;
const hour = 60 * minute;
const current: CityEvent = {
  path: 'first',
  title: 'Open science',
  place: 'Room A',
  tz: 'UTC',
  aliases: ['Longevity Workshop #1'],
  start,
  end: start + 2 * hour,
};
const previous = { path: 'previous', title: 'Breakfast', start: start - 12 * hour, end: start - 11 * hour, tz: 'UTC' };
const next = { path: 'next', title: 'Morning talks', start: start + 9 * hour, tz: 'UTC' };
const parallel = { ...current, path: 'second', place: 'Room B', aliases: [] };
const unknown = { path: 'unknown', title: 'Unscheduled', start: null };
const events = [unknown, next, previous, current, parallel];

describe('City agenda', () => {
  it('keeps the entire calendar in local day order, with concurrent events together and unknown dates last', () => {
    const rows = agenda(events, 'en', start + 4 * minute);
    expect(rows.map(r => r.event.path)).toEqual(['previous', 'first', 'second', 'next', 'unknown']);
    expect(rows.map(r => r.day)).toEqual(['2026-12-26', '2026-12-26', '2026-12-26', '2026-12-27', null]);
    expect(rows[1]).toMatchObject({ start: '23:30', end: '01:30', recorded: '23:34' });
    expect(rows[3].recorded).toBeNull();
    expect(agenda(events, 'en', null).every(r => !r.recorded)).toBe(true);
    expect(agenda([{ ...current, tz: 'Etc/GMT-2' }], 'en', start)[0]).toMatchObject({
      day: '2026-12-27', start: '01:30', end: '03:30', recorded: '01:30',
    });
    const local = agenda([{ ...current, tz: undefined }], 'en')[0];
    expect(agenda([{ ...current, tz: 'invalid/zone' }], 'en')[0].day).toBe(local.day);
    expect(agenda([{ ...current, start: Number.NaN }], 'en')[0].day).toBeNull();
  });

  it('locates a selected event, active overnight session, recording or latest completed event without cutting off history', () => {
    const rows = agenda(events, 'en');
    const locate = (now: number, recording?: number | null, path: string | null = null) =>
      rows[openingIndex(rows, path, now, recording)].event.path;
    expect(locate(start + hour)).toBe('first');
    expect(locate(start - minute)).toBe('first');
    expect(locate(start + 9 * hour, start + hour)).toBe('first');
    expect(locate(start + 9 * hour, start, 'previous')).toBe('previous');
    expect(locate(start + hour, start, 'second')).toBe('second');
    expect(locate(start + 8 * hour, null)).toBe('first');
    expect(locate(start + 8 * hour)).toBe('next');
    expect(locate(start - 24 * hour, null)).toBe('previous');
    expect(openingIndex(agenda([unknown], 'en'), null, start)).toBe(0);
    expect(openingIndex([], null, start)).toBe(-1);
  });

  it('searches current and previous titles, places, local dates, times and unscheduled entries', () => {
    const rows = agenda(events, 'en');
    for (const query of ['workshop01', 'Workshop #1', 'Ｗｏｒｋｓｈｏｐ０１']) {
      const matches = searchAgenda(rows, query);
      expect(matches).toHaveLength(1);
      expect(matches[0].event).toBe(current);
      expect(matches[0].former).toBe('Longevity Workshop #1');
    }
    expect(searchAgenda(rows, 'Room B').map(r => r.event)).toEqual([parallel]);
    expect(searchAgenda(rows, 'Open science').map(r => r.former)).toEqual([undefined, undefined]);
    for (const query of ['12月26日', '2026-12-26', '12/26', 'Dec 26']) {
      expect(searchAgenda(rows, query).map(r => r.event)).toEqual([previous, current, parallel]);
    }
    const coincidental = { ...current, path: 'clock', start: Date.UTC(2026, 0, 2, 12, 26) };
    const dated = agenda([coincidental, current], 'zh-Hans');
    expect(searchAgenda(dated, '12/26').map(r => r.event)).toEqual([current]);
    expect(searchAgenda(dated, '2026-1-2').map(r => r.event)).toEqual([coincidental]);
    expect(searchAgenda(dated, '1月2日').map(r => r.event)).toEqual([coincidental]);
    expect(searchAgenda(rows, '23:30').map(r => r.event)).toEqual([current, parallel]);
    expect(searchAgenda(rows, 'Unscheduled').map(r => r.event)).toEqual([unknown]);
    expect(searchAgenda(rows, 'no such session')).toEqual([]);
  });
});
