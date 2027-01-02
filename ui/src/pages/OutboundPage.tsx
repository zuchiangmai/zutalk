import { useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Virtualizer, type VirtualizerHandle } from 'virtua';
import type { Calendar } from '$proto/Calendar';
import type { HostState } from '$proto/HostState';
import type { OutboundRow } from '$proto/OutboundRow';
import type { Query } from '$proto/Query';
import type { Session } from '$proto/Session';
import type { Writing } from '$proto/Writing';
import {
  FILE_CANCELLED_CODES,
  go,
  langSource,
  progressSource,
  send,
  sessionSource,
  stateSource,
  t,
  useCalendarEvents,
  useCityCalendar,
  useQueries,
  useSource,
  word,
} from '../bus';
import { Icon } from '../ds/icons';
import { Pill, Tag } from '../ds/primitives';
import { findWriting } from '../ds/stateView';

/** Rows asked for in one `Query::Outbound` range. */
export const OUTBOUND_PAGE_ROWS = 50;

/** Rows fetched beyond each edge of the screen, so rows scrolled into view are already there. */
export const OUTBOUND_AHEAD_ROWS = 10;

/** Rows mounted on the first paint, before the list has measured how many fit the screen. */
export const OUTBOUND_FIRST_PAINT_ROWS = 12;

/** Initial item height estimate (px) for archive rows: the `.outbound-row` minimum height. */
export const OUTBOUND_ROW_ESTIMATE_PX = 44;

/** The pages of `OUTBOUND_PAGE_ROWS` that hold rows `start..=end`, first and last. */
export function outboundPages(start: number, end: number): readonly [number, number] {
  const first = Math.max(0, Math.floor(start / OUTBOUND_PAGE_ROWS));
  return [first, Math.max(first, Math.floor(Math.max(0, end) / OUTBOUND_PAGE_ROWS))];
}

export type OutboundViewProps = {
  host: HostState;
  session: Session | null;
  rows: readonly OutboundRow[];
  offset?: number;
  total?: number;
  onRange?: (start: number, end: number) => void;
  calendar?: Calendar | null;
  progressFile?: Writing | null;
  progressFiles?: readonly Writing[];
  queuedFiles?: number;
  onBack?: () => void;
  onStopOutbound: () => void;
  onOpenRecording: (id: string) => void;
};

/**
 * Pure props Settings -> Outbound overview (`Outbound.dc.html`): live outbound status + city archive filings.
 * `rows` is the loaded range starting at row `offset` of `total`; only rows on screen are mounted, and
 * `onRange` hears which rows those are so the owner fetches just that range.
 */
export function OutboundView({
  host,
  session,
  rows,
  offset = 0,
  total = offset + rows.length,
  onRange,
  calendar = null,
  progressFile = null,
  progressFiles = [],
  queuedFiles = 0,
  onBack,
  onStopOutbound,
  onOpenRecording,
}: OutboundViewProps) {
  const liveOutbound = Boolean(
    session?.outbound || (host.is === 'Live' && host.outbound) || (host.is === 'Armed' && host.captions),
  );
  const viewers = session?.outbound
    ? session.viewers
    : host.is === 'Live' || host.is === 'Armed'
      ? host.viewers
      : 0;
  const eventFor = useCalendarEvents(calendar);
  const active = host.is === 'Live' || host.is === 'Armed' ? host.event : null;
  const eventTitle = eventFor(active)?.title ?? session?.event_title ?? active?.title;
  const scroller = useRef<HTMLDivElement | null>(null);
  const listTop = useRef<HTMLDivElement | null>(null);
  const list = useRef<VirtualizerHandle | null>(null);
  const [startMargin, setStartMargin] = useState(0);
  const slots = useMemo(() => ({ length: total }), [total]);

  useLayoutEffect(() => {
    const outer = scroller.current;
    const inner = listTop.current;
    if (!outer || !inner) return;
    const top = Math.round(
      inner.getBoundingClientRect().top - outer.getBoundingClientRect().top + outer.scrollTop,
    );
    setStartMargin(previous => (previous === top ? previous : top));
  });

  const reportRange = () => {
    const handle = list.current;
    if (!handle || !onRange || total === 0) return;
    const from = handle.scrollOffset;
    onRange(
      Math.max(0, handle.findItemIndex(from) - OUTBOUND_AHEAD_ROWS),
      Math.min(total - 1, handle.findItemIndex(from + handle.viewportSize) + OUTBOUND_AHEAD_ROWS),
    );
  };

  return (
    <div className="main" style={{ flex: 1 }} ref={scroller}>
      {onBack && (
        <header className="top">
          <Pill quiet onClick={onBack}>
            <Icon name="chevron-left" size="s" />
            {t('nav.settings')}
          </Pill>
        </header>
      )}

      <div className="page" style={onBack ? undefined : { paddingTop: 28 }}>
        <h1 className="page-t">{t('outbound.title')}</h1>

        <section className="group">
          <h2 className="h">{t('outbound.live_section')}</h2>
          {liveOutbound ? (
            <div className="line" role="status">
              <span className="dot live" />
              <Tag tone="out">
                <Icon name="broadcast" size="s" />
                {t('outbound.live')}
              </Tag>
              <span className="num">
                {session ? t('host.watching', viewers) : t('host.waiting', viewers)}
              </span>
              {eventTitle && <span className="k">{eventTitle}</span>}
              <span className="spacer" />
              <Pill onClick={onStopOutbound}>
                <Icon name="eye-off" size="s" />
                {t('host.stop_outbound')}
              </Pill>
            </div>
          ) : (
            <div className="line" role="status">
              <span className="dot" />
              <span>{t('outbound.none_live')}</span>
            </div>
          )}
        </section>

        <section className="group">
          <div className="line" style={{ minHeight: 0 }}>
            <h2 className="h" style={{ margin: 0 }}>{t('outbound.archive_section')}</h2>
            {queuedFiles > 0 && <Tag>{t('progress.queued', queuedFiles)}</Tag>}
          </div>
          {total === 0 ? (
            <p className="k">{t('outbound.archive_empty')}</p>
          ) : (
            <div ref={listTop}>
              <Virtualizer
                ref={list}
                scrollRef={scroller}
                startMargin={startMargin}
                data={slots}
                itemSize={OUTBOUND_ROW_ESTIMATE_PX}
                ssrCount={Math.min(total, OUTBOUND_FIRST_PAINT_ROWS)}
                onScroll={reportRange}
              >
                {(_slot, index) => {
                const row = rows[index - offset];
                if (!row) {
                  return <div key={index} className="outbound-row" data-outbound-index={index} aria-hidden="true" />;
                }
                const activeProg = findWriting(progressFiles, progressFile, row.id);
                const isGoing = activeProg !== null || row.filing.state === '';
                const isFiled = !isGoing && row.filing.state === 'city.filed';
                const isFailed = !isGoing && !isFiled;
                const pct =
                  activeProg && activeProg.of > 0
                    ? Math.min(100, Math.round((activeProg.done / activeProg.of) * 100))
                    : 33;
                const title = eventFor(row.filing)?.title ?? row.filing.title;
                const eventMeta = [row.filing.city, title].filter(Boolean).join(' · ');
                const whatSummary = row.filing.audio
                  ? t('file.summary_with_audio')
                  : t('file.summary_text_only');

                return (
                  <button
                    key={`${row.id}:${row.filing.key}`}
                    type="button"
                    className="outbound-row"
                    data-outbound-index={index}
                    onClick={() => onOpenRecording(row.id)}
                  >
                    <span
                      className="read grow"
                      style={{
                        fontSize: 15,
                        overflow: 'hidden',
                        textOverflow: 'ellipsis',
                        whiteSpace: 'nowrap',
                      }}
                    >
                      {row.title || t('untitled')}
                    </span>
                    {eventMeta && <span className="k">{eventMeta}</span>}
                    {isFiled && (
                      <>
                        <Tag tone="out">
                          <Icon name="arrow-up-right" size="s" />
                          {t('file.filed_badge')}
                        </Tag>
                        <Tag>{whatSummary}</Tag>
                      </>
                    )}
                    {isGoing && activeProg?.retry_at_ms !== undefined && (
                      <>
                        <Tag tone="warn">{t('file.waiting_badge')}</Tag>
                        <span className="k">
                          {activeProg.step === 'city.unreachable' ? t('file.wait_unreachable') : t('file.wait_busy')}
                        </span>
                      </>
                    )}
                    {isGoing && activeProg?.retry_at_ms === undefined && (
                      <>
                        <span className="bar" style={{ width: 56 }}>
                          <i style={{ width: `${pct}%` }} />
                        </span>
                        <span className="shimmer" style={{ fontSize: 12 }}>
                          {activeProg?.step === 'audio'
                            ? t('file.uploading_audio')
                            : t('file.submitting')}
                        </span>
                      </>
                    )}
                    {isFailed && (
                      <>
                        <Tag tone="warn">
                          {FILE_CANCELLED_CODES.includes(row.filing.state) ? t('file.cancelled_badge') : t('file.failed_badge')}
                        </Tag>
                        <span className="k">{word('code', row.filing.state)}</span>
                      </>
                    )}
                  </button>
                );
              }}
              </Virtualizer>
            </div>
          )}
        </section>
      </div>
    </div>
  );
}

/** Bus-connected OutboundPage container (`Query::Outbound` + live status). */
export function OutboundPage({ embedded = false }: { embedded?: boolean } = {}) {
  const state = useSource(stateSource);
  const session = useSource(sessionSource);
  const progress = useSource(progressSource);
  useSource(langSource);
  const [pages, setPages] = useState<readonly [number, number]>([0, 0]);
  const queries = useMemo<readonly Extract<Query, { view: 'Outbound' }>[]>(
    () =>
      Array.from({ length: pages[1] - pages[0] + 1 }, (_, i) => ({
        view: 'Outbound' as const,
        limit: OUTBOUND_PAGE_ROWS,
        offset: (pages[0] + i) * OUTBOUND_PAGE_ROWS,
      })),
    [pages],
  );
  const loaded = useQueries(queries);
  const known = useRef(0);
  const reported = loaded.find(page => page.data)?.data?.total;
  if (reported !== undefined) known.current = reported;
  const total = known.current;
  const offset = pages[0] * OUTBOUND_PAGE_ROWS;
  const rows = useMemo(() => {
    const window: OutboundRow[] = [];
    loaded.forEach((page, i) => {
      page.data?.rows.forEach((row, n) => {
        window[i * OUTBOUND_PAGE_ROWS + n] = row;
      });
    });
    return window;
  }, [loaded]);
  const active = state && 'event' in state.host ? state.host.event : null;
  const city = state?.setup.city?.trim();
  const filedHere = rows.some(row => row?.filing.city === city);
  const { calendar } = useCityCalendar(active?.city ?? (filedHere ? city : null));

  return (
    <OutboundView
      host={state?.host ?? { is: 'Idle' }}
      session={session}
      rows={rows}
      offset={offset}
      total={total}
      onRange={(start, end) => {
        const next = outboundPages(start, end);
        setPages(previous => (previous[0] === next[0] && previous[1] === next[1] ? previous : next));
      }}
      calendar={calendar}
      progressFile={progress.file}
      progressFiles={progress.files}
      queuedFiles={progress.queued_files}
      onBack={embedded ? undefined : () => go({ page: 'settings' })}
      onStopOutbound={() => void send({ do: 'StopOutbound' })}
      onOpenRecording={(id) => go({ page: 'reader', id })}
    />
  );
}
