import { useEffect, useMemo, useRef, useState, type FormEvent } from 'react';
import type { Calendar } from '$proto/Calendar';
import type { CityEvent } from '$proto/CityEvent';
import { t, ui, word, type CityLoadState } from '../bus';
import { agenda } from '../bus/agenda';
import { Icon } from '../ds/icons';
import { Pill, Tag } from '../ds/primitives';
import { CityAgenda } from './CityAgenda';

const IDLE_CITY_LOAD: CityLoadState = { status: 'idle', address: null, error: null };

export type CityEventPickerProps = {
  calendar: Calendar | null;
  selectedPath: string | null;
  fallbackTitle?: string | null;
  fallbackCity?: string | null;
  defaultCity?: string | null;
  cityLoad?: CityLoadState;
  nowMs?: number;
  recordedAt?: number | null;
  allowClear?: boolean;
  wide?: boolean;
  onSelect: (event: CityEvent | null) => void;
  onLoadCity: (address: string) => void;
};

/** Shared city calendar loader + searchable dropdown event picker for HostPage and FileArchiveCard. */
export function CityEventPicker({
  calendar,
  selectedPath,
  fallbackTitle = null,
  fallbackCity = null,
  defaultCity = null,
  cityLoad = IDLE_CITY_LOAD,
  nowMs,
  recordedAt,
  allowClear = false,
  wide = false,
  onSelect,
  onLoadCity,
}: CityEventPickerProps) {
  const [cityInput, setCityInput] = useState<string>(
    calendar?.address ?? fallbackCity ?? defaultCity ?? '',
  );
  const [editingCity, setEditingCity] = useState(false);
  const [open, setOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (editingCity) return;
    const next = (calendar?.address ?? fallbackCity ?? defaultCity ?? '').trim();
    if (next) setCityInput(next);
  }, [calendar?.address, fallbackCity, defaultCity, editingCity]);

  const lang = ui.lang;
  const selected = useMemo(() => {
    const event = selectedPath ? calendar?.events.find(e => e.path === selectedPath) : undefined;
    return event ? agenda([event], lang)[0] : null;
  }, [calendar, selectedPath, lang]);
  const loading = cityLoad.status === 'loading';
  const loadError = cityLoad.status === 'error' ? cityLoad.error : null;

  const handleCitySubmit = (e: FormEvent) => {
    e.preventDefault();
    const trimmed = cityInput.trim();
    if (!trimmed) return;
    setOpen(false);
    setEditingCity(false);
    onLoadCity(trimmed);
  };

  const handleRefresh = () => {
    const target = (calendar?.address ?? cityInput).trim();
    if (!target) return;
    onLoadCity(target);
  };

  const handleChoose = (ev: CityEvent | null) => {
    onSelect(ev);
    setOpen(false);
    triggerRef.current?.focus({ preventScroll: true });
  };

  const triggerTitle =
    selected?.event.title ?? fallbackTitle ?? (allowClear ? t('host.event_none') : t('city.event_select'));
  const triggerSub = [
    calendar?.address ?? fallbackCity,
    selected?.date,
    selected && [selected.start, selected.end].filter(Boolean).join('–'),
    selected?.event.place,
  ].filter(Boolean).join(' · ');

  const showCityForm = editingCity || calendar === null;

  return (
    <div className="city-picker">
      {showCityForm ? (
        <form className="host-city-bar" onSubmit={handleCitySubmit}>
          <input
            className="field"
            type="text"
            aria-label={t('city')}
            placeholder={t('host.city_placeholder')}
            value={cityInput}
            onChange={(e) => setCityInput(e.target.value)}
            style={{ flex: wide ? 1 : undefined, minWidth: 180, width: wide ? undefined : 220 }}
          />
          <Pill type="submit" disabled={!cityInput.trim() || loading}>
            {t('host.city_load')}
          </Pill>
          {editingCity && calendar !== null && (
            <Pill quiet onClick={() => setEditingCity(false)}>
              {t('reader.cancel')}
            </Pill>
          )}
        </form>
      ) : calendar.events.length === 0 ? (
        <div className="host-city-bar">
          <Tag>{calendar.address}</Tag>
          <span className="k">{t('city.empty')}</span>
          <Pill quiet disabled={loading} onClick={handleRefresh}>
            <Icon name="refresh" size="s" />
            {t('city.refresh')}
          </Pill>
          <Pill quiet onClick={() => setEditingCity(true)}>
            {t('city.switch')}
          </Pill>
        </div>
      ) : (
        <div className="city-picker-row">
          <button
            type="button"
            className={`pill${wide ? ' wide' : ''} city-event-trigger`}
            aria-label={t('city.event')}
            ref={triggerRef}
            aria-haspopup="dialog"
            aria-expanded={open}
            onClick={() => setOpen((prev) => !prev)}
          >
            <span className="city-event-title">{triggerTitle}</span>
            <span className="city-event-sub">
              {triggerSub}
              <Icon name="chevron-down" size="s" />
            </span>
          </button>
          <button
            type="button"
            className="icon-btn"
            aria-label={t('city.refresh')}
            title={t('city.refresh')}
            disabled={loading}
            onClick={handleRefresh}
          >
            <Icon name="refresh" size="s" />
          </button>
          <Pill
            quiet
            onClick={() => {
              setOpen(false);
              setEditingCity(true);
            }}
          >
            {t('city.switch')}
          </Pill>

          {open && triggerRef.current && (
            <CityAgenda
              key={calendar.did}
              trigger={triggerRef.current}
              events={calendar.events}
              selectedPath={selectedPath}
              nowMs={nowMs}
              recordedAt={recordedAt}
              allowClear={allowClear}
              onChoose={handleChoose}
              onClose={() => setOpen(false)}
            />
          )}
        </div>
      )}

      {loading && (
        <div className="city-picker-status" role="status">
          <span className="shimmer k">
            {t('city.loading', cityLoad.address ?? calendar?.address ?? cityInput.trim())}
          </span>
        </div>
      )}

      {!loading && loadError && (
        <div className="city-picker-status" role="status">
          <Tag tone="warn">{word('code', loadError)}</Tag>
          <Pill
            quiet
            onClick={() => {
              const target = (cityLoad.address ?? calendar?.address ?? cityInput).trim();
              if (target) onLoadCity(target);
            }}
          >
            {t('city.retry')}
          </Pill>
        </div>
      )}
    </div>
  );
}
