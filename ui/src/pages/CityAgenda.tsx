import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { createPortal } from 'react-dom';
import { VList, type VListHandle } from 'virtua';
import type { CityEvent } from '$proto/CityEvent';
import { t, ui } from '../bus';
import { agenda, openingIndex, searchAgenda, type AgendaRow } from '../bus/agenda';
import { Icon } from '../ds/icons';

type Props = {
  trigger: HTMLButtonElement;
  events: CityEvent[];
  selectedPath: string | null;
  nowMs?: number;
  recordedAt?: number | null;
  allowClear: boolean;
  onChoose: (event: CityEvent | null) => void;
  onClose: () => void;
};

const ROW_ESTIMATE_PX = 72;
const EDGE_PX = 12;
const GAP_PX = 6;

function position(menu: HTMLElement, trigger: HTMLElement) {
  const rect = trigger.getBoundingClientRect();
  const above = rect.top - GAP_PX;
  const below = window.innerHeight - rect.bottom - GAP_PX;
  const up = above > below;
  menu.style.left = Math.max(EDGE_PX, Math.min(rect.left, window.innerWidth - menu.offsetWidth - EDGE_PX)) + 'px';
  menu.style.top = up ? 'auto' : Math.max(EDGE_PX, rect.bottom + GAP_PX) + 'px';
  menu.style.bottom = up ? Math.max(EDGE_PX, window.innerHeight - above) + 'px' : 'auto';
  menu.style.maxHeight = Math.min(window.innerHeight - EDGE_PX * 2, Math.max(above, below) - EDGE_PX) + 'px';
}

function Day({ row, pinned = false }: { row: AgendaRow; pinned?: boolean }) {
  return (
    <div className={pinned ? 'event-pop-group pinned' : 'event-pop-group'}>
      <span>{row.date || t('city.event_undated')}</span>
      {row.recorded && <span className="event-recorded">{t('city.event_recorded', row.recorded)}</span>}
    </div>
  );
}

/** A single virtual calendar, positioned once on opening or when clearing a search. */
export function CityAgenda({ trigger, events, selectedPath, nowMs, recordedAt, allowClear, onChoose, onClose }: Props) {
  const menu = useRef<HTMLDivElement>(null);
  const search = useRef<HTMLInputElement>(null);
  const list = useRef<VListHandle>(null);
  const days = useRef<HTMLDivElement>(null);
  const previous = useRef<HTMLButtonElement>(null);
  const current = useRef<HTMLButtonElement>(null);
  const [opening, setOpening] = useState(true);
  const listId = useId();
  const [filter, setFilter] = useState('');
  const [highlight, setHighlight] = useState<string | null>(null);
  const [top, setTop] = useState(0);
  const [openedAt] = useState(() => nowMs ?? Date.now());
  const lang = ui.lang;
  const all = useMemo(() => agenda(events, lang, recordedAt), [events, lang, recordedAt]);
  const rows = useMemo(() => searchAgenda(all, filter), [all, filter]);
  const target = useMemo(() => openingIndex(all, selectedPath, openedAt, recordedAt),
    [all, selectedPath, openedAt, recordedAt]);
  const cursor = highlight === null ? -1 : rows.findIndex(row => row.event.path === highlight);
  const visible = rows[top] ?? rows[0];
  const filtered = filter.trim().length > 0;

  useLayoutEffect(() => {
    const popup = menu.current!;
    const place = () => position(popup, trigger);
    const onScroll = (e: Event) => {
      if (!popup.contains(e.target as Node)) place();
    };
    place();
    search.current?.focus({ preventScroll: true });
    window.addEventListener('resize', place);
    document.addEventListener('scroll', onScroll, true);
    const observer = new ResizeObserver(place);
    observer.observe(trigger);
    return () => {
      window.removeEventListener('resize', place);
      document.removeEventListener('scroll', onScroll, true);
      observer.disconnect();
    };
  }, [trigger]);

  useEffect(() => {
    const outside = (e: PointerEvent) => {
      const node = e.target as Node;
      if (!menu.current?.contains(node) && !trigger.parentElement?.contains(node)) onClose();
    };
    const escape = (e: globalThis.KeyboardEvent) => {
      if (e.key === 'Escape' && !e.isComposing) {
        e.preventDefault();
        onClose();
        trigger.focus({ preventScroll: true });
      }
    };
    document.addEventListener('pointerdown', outside);
    window.addEventListener('keydown', escape);
    return () => {
      document.removeEventListener('pointerdown', outside);
      window.removeEventListener('keydown', escape);
    };
  }, [trigger, onClose]);

  useLayoutEffect(() => {
    if (filtered) {
      list.current?.scrollTo(0);
      return;
    }
    if (!opening || !days.current || target < 0) return;
    const header = days.current.firstElementChild?.getBoundingClientRect().height ?? 0;
    const sameDay = rows[target - 1]?.day === rows[target].day;
    const pairHeight = (previous.current?.offsetHeight ?? ROW_ESTIMATE_PX)
      + (current.current?.offsetHeight ?? ROW_ESTIMATE_PX) + header * (sameDay ? 1 : 2);
    const index = target > 0 && pairHeight <= days.current.clientHeight ? target - 1 : target;
    const offset = rows[index - 1]?.day === rows[index].day ? -header : 0;
    list.current?.scrollToIndex(index, { align: 'start', offset });
  }, [filter]);

  function changeFilter(value: string) {
    setOpening(!value.trim());
    setFilter(value);
    setHighlight(null);
    setTop(0);
    search.current?.focus({ preventScroll: true });
  }

  function navigate(e: KeyboardEvent<HTMLInputElement>) {
    if (e.nativeEvent.isComposing || !rows.length) return;
    if (e.key === 'Enter') {
      if (cursor >= 0 || rows.length === 1) {
        e.preventDefault();
        onChoose(rows[Math.max(0, cursor)].event);
      }
      return;
    }
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
    e.preventDefault();
    const next = cursor < 0
      ? filtered ? 0 : target
      : Math.min(rows.length - 1, Math.max(0, cursor + (e.key === 'ArrowDown' ? 1 : -1)));
    setHighlight(rows[next].event.path);
    list.current?.scrollToIndex(next, { align: 'center' });
  }

  return createPortal(
    <div className="pop event-pop" role="dialog" aria-label={t('city.event')} ref={menu}>
      <label className="event-pop-search">
        <Icon name="search" size="s" />
        <input
          ref={search}
          className="field"
          type="search"
          autoComplete="off"
          spellCheck={false}
          aria-label={t('city.event_search')}
          aria-controls={listId}
          aria-activedescendant={cursor >= 0 ? listId + '-' + cursor : undefined}
          placeholder={t('city.event_search')}
          value={filter}
          onChange={e => changeFilter(e.target.value)}
          onKeyDown={navigate}
        />
      </label>

      <div id={listId} role="listbox" className="event-pop-options" aria-label={t('city.event')}>
        {visible ? (
          <div className="event-pop-days" ref={days}>
            <Day row={visible} pinned />
            <VList
              ref={list}
              className="event-pop-list"
              style={{ height: undefined, contain: 'content' }}
              itemSize={ROW_ESTIMATE_PX}
              keepMounted={opening && target > 0 ? [target - 1, target] : undefined}
              data={rows}
              onScroll={offset => {
                setTop(list.current?.findItemIndex(offset) ?? 0);
                setOpening(false);
              }}
            >
              {(row, index) => {
                const { event, start, end, former } = row;
                const active = selectedPath === event.path;
                const meta = [event.place, former && t('city.event_former', former)].filter(Boolean).join(' · ');
                return (
                  <div key={event.path}>
                    {rows[index - 1]?.day !== row.day && (
                      row.day === visible.day ? <div className="event-pop-group" /> : <Day row={row} />
                    )}
                    <button
                      id={listId + '-' + index}
                      ref={index === target ? current : index === target - 1 ? previous : undefined}
                      type="button"
                      role="option"
                      tabIndex={-1}
                      aria-label={[row.date, start, end, event.title, meta].filter(Boolean).join(' ')}
                      aria-selected={active}
                      aria-posinset={index + 1}
                      aria-setsize={rows.length}
                      className={'event-opt' + (active ? ' on' : '') + (cursor === index ? ' focused' : '')}
                      onClick={() => onChoose(event)}
                    >
                      <span className="event-opt-time">
                        {start}
                        {end && <span className="event-opt-meta">{end}</span>}
                      </span>
                      <span className="event-opt-main">
                        <span className="event-opt-title">{event.title}</span>
                        {meta && <span className="event-opt-meta">{meta}</span>}
                      </span>
                      {active && <Icon name="check" size="s" className="event-opt-check" />}
                    </button>
                  </div>
                );
              }}
            </VList>
          </div>
        ) : (
          <div className="event-pop-empty k">
            {t('city.event_nomatch')}
            <button type="button" className="pill quiet" onClick={() => changeFilter('')}>
              {t('city.event_clear_search')}
            </button>
          </div>
        )}
        {allowClear && selectedPath && !filtered && (
          <button type="button" role="option" aria-selected={false} className="event-opt event-opt-none"
            onClick={() => onChoose(null)}>
            {t('host.event_none')}
          </button>
        )}
      </div>
    </div>,
    trigger.closest('.zt') ?? document.body,
  );
}
