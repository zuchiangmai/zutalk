import type { CityEvent } from '$proto/CityEvent';

export type AgendaRow = {
  event: CityEvent;
  day: string | null;
  date: string;
  start: string;
  end: string;
  recorded: string | null;
  terms: string[];
  aliases: { title: string; key: string }[];
  former?: string;
};

const valid = (ms?: number | null): ms is number =>
  ms != null && Number.isFinite(new Date(ms).getTime());

const normalize = (value: string) => value.normalize('NFKC').toLowerCase()
  .replace(/[^\p{L}\p{M}\p{N}]+/gu, '').replace(/(^|\D)0+(?=\d)/g, '$1');

function dateFormats(lang: string, timeZone?: string) {
  let calendar: Intl.DateTimeFormat;
  const dayFormat = (zone?: string) => new Intl.DateTimeFormat('en', {
    timeZone: zone, year: 'numeric', month: '2-digit', day: '2-digit',
  });
  try {
    calendar = dayFormat(timeZone);
  } catch (error) {
    if (!(error instanceof RangeError)) throw error;
    timeZone = undefined;
    calendar = dayFormat();
  }
  return {
    day(ms: number) {
      const parts = calendar.formatToParts(ms);
      const part = (type: string) => parts.find(p => p.type === type)?.value;
      return [part('year'), part('month'), part('day')].join('-');
    },
    date: new Intl.DateTimeFormat(lang, {
      timeZone, year: 'numeric', month: 'short', day: 'numeric', weekday: 'short',
    }),
    time: new Intl.DateTimeFormat(lang, {
      timeZone, hourCycle: 'h23', hour: '2-digit', minute: '2-digit',
    }),
  };
}

/** Indexes the full calendar once. A recording time is a day marker and never a filter. */
export function agenda(events: readonly CityEvent[], lang: string, recordedAt?: number | null): AgendaRow[] {
  const zones = new Map<string | undefined, ReturnType<typeof dateFormats>>();
  return events.map((event): AgendaRow => {
    const { tz, start, end } = event;
    let format = zones.get(tz);
    if (!format) {
      format = dateFormats(lang, tz);
      zones.set(tz, format);
    }
    const scheduled = valid(start);
    const day = scheduled ? format.day(start) : null;
    const date = scheduled ? format.date.format(start) : '';
    const startTime = scheduled ? format.time.format(start) : '';
    const endTime = scheduled && valid(end) && end > start ? format.time.format(end) : '';
    const recorded = valid(recordedAt) && format.day(recordedAt) === day
      ? format.time.format(recordedAt) : null;
    const terms = [event.title, event.place ?? '', date, day ?? '', startTime, endTime].map(normalize);
    const aliases = (event.aliases ?? []).map(title => ({ title, key: normalize(title) }));
    return { event, day, date, start: startTime, end: endTime, recorded, terms, aliases };
  }).sort((a, b) => {
    if (a.day !== b.day) return a.day === null ? 1 : b.day === null ? -1 : a.day < b.day ? -1 : 1;
    return (a.event.start ?? 0) - (b.event.start ?? 0);
  });
}

/** Matches former names without changing the event being selected. */
export function searchAgenda(rows: AgendaRow[], filter: string): AgendaRow[] {
  const date = /^(?:(\d{4})[-./年])?(\d{1,2})[-./月](\d{1,2})日?$/.exec(filter.trim().normalize('NFKC'));
  if (date) {
    const [, year, month, day] = date;
    const key = [year ?? '', month.padStart(2, '0'), day.padStart(2, '0')].join('-');
    return rows.filter(row => row.day?.endsWith(key));
  }
  const query = normalize(filter);
  if (!query) return rows;
  const matches: AgendaRow[] = [];
  for (const row of rows) {
    if (row.terms.some(term => term.includes(query))) {
      matches.push(row);
    } else {
      const former = row.aliases.find(alias => alias.key.includes(query));
      if (former) matches.push({ ...row, former: former.title });
    }
  }
  return matches;
}

/** Undefined means live, null means imported, and a timestamp locates the original recording. */
export function openingIndex(
  rows: readonly AgendaRow[],
  selectedPath: string | null,
  now: number,
  recordedAt?: number | null,
): number {
  const reference = valid(recordedAt) ? recordedAt : now;
  let active = -1;
  let past = -1;
  let future = -1;
  let latestEnd = -Infinity;
  let nextStart = Infinity;
  for (const [i, { event }] of rows.entries()) {
    if (event.path === selectedPath) return i;
    const { start, end } = event;
    if (!valid(start)) continue;
    const finish = valid(end) && end > start ? end : start;
    if (start > reference) {
      if (start < nextStart) {
        future = i;
        nextStart = start;
      }
    } else if (reference < finish || start === reference) {
      if (active < 0 || start > (rows[active].event.start ?? -Infinity)) active = i;
    } else if (finish > latestEnd) {
      past = i;
      latestEnd = finish;
    }
  }
  if (recordedAt === null && past >= 0) return past;
  if (active >= 0) return active;
  if (past >= 0 && reference - latestEnd < nextStart - reference) return past;
  return future >= 0 ? future : rows.length ? 0 : -1;
}
