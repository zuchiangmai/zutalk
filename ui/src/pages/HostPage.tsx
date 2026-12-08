import { useEffect, useMemo, useRef, useState } from 'react';
import type { Calendar } from '$proto/Calendar';
import type { CityEvent } from '$proto/CityEvent';
import type { HostEvent } from '$proto/HostEvent';
import type { HostState } from '$proto/HostState';
import type { Setup } from '$proto/Setup';
import type { State } from '$proto/State';
import {
  cityLoadSource,
  go,
  langName,
  langSource,
  openIdentitySheet,
  pickNearestEvent,
  say,
  send,
  sessionSource,
  stateSource,
  t,
  useQuery,
  useSource,
  type CityLoadState,
} from '../bus';
import { Icon } from '../ds/icons';
import { Button, LanguagePickerMenu, Pill, Tag } from '../ds/primitives';
import { QrCode } from '../ds/QrCode';
import { AudioInputMenu } from './AudioInputMenu';
import { CityEventPicker } from './CityEventPicker';
import { MAX_CAPTION_COLUMNS } from './HomePage';

/** Shortens an audience URL for display while keeping the host and masked prefix/fragment visible. */
export function shortenAudienceLink(url: string): string {
  const clean = url.replace(/^https?:\/\//, '');
  const hashIdx = clean.indexOf('#');
  if (hashIdx < 0) {
    return clean.length > 34 ? `${clean.slice(0, 30)}…` : clean;
  }
  const head = clean.slice(0, hashIdx);
  const frag = clean.slice(hashIdx + 1);
  const slashR = head.indexOf('/r/');
  const shortHead =
    slashR >= 0 && head.length > slashR + 7 ? `${head.slice(0, slashR + 7)}…` : head;
  const shortFrag = frag.length > 4 ? `${frag.slice(0, 4)}…` : frag;
  return `${shortHead}#${shortFrag}`;
}

function toHostEvent(cityAddress: string, ev: CityEvent): HostEvent {
  return {
    city: cityAddress,
    event: ev.path,
    title: ev.title,
    start: ev.start,
  };
}

export type HostViewProps = {
  state: State;
  calendar: Calendar | null;
  recording: boolean;
  cityLoad?: CityLoadState;
  nowMs?: number;
  onLoadCity: (address: string) => void;
  onArm: (event: HostEvent | null, captions: boolean) => void;
  onStart: () => void;
  onCancel: () => void;
  onCopyLink: (link: string) => void;
  onSetup?: (setup: Setup) => void;
  onRefreshDevices?: () => void;
  onToggleCaptionsWindow?: () => void;
};

/** Pure props pre-session Host screen (`HostArm.dc.html`): band vs quiet paper, city event, QR, waiting viewers. */
export function HostView({
  state,
  calendar,
  recording,
  cityLoad,
  nowMs = Date.now(),
  onLoadCity,
  onArm,
  onStart,
  onCancel,
  onCopyLink,
  onSetup,
  onRefreshDevices,
  onToggleCaptionsWindow,
}: HostViewProps) {
  const { host, setup, devices, languages } = state;
  const [selectedPath, setSelectedPath] = useState<string | null>(() => {
    if (host.is === 'Armed' || host.is === 'Arming' || host.is === 'Live') {
      return host.event?.event ?? null;
    }
    return null;
  });
  const [clearedEvent, setClearedEvent] = useState(false);
  const [langPicker, setLangPicker] = useState<'spoken' | 'shown' | null>(null);
  const [qrExpanded, setQrExpanded] = useState(false);

  const events = calendar?.events ?? [];
  const nearestEvent = useMemo(() => pickNearestEvent(events, nowMs), [events, nowMs]);

  const activeCityEvent: CityEvent | null = useMemo(() => {
    if (clearedEvent || events.length === 0) return null;
    if (selectedPath) {
      const found = events.find((e) => e.path === selectedPath);
      if (found) return found;
    }
    return nearestEvent;
  }, [clearedEvent, events, selectedPath, nearestEvent]);

  const activeHostEvent: HostEvent | null = useMemo(() => {
    if (clearedEvent) return null;
    if (activeCityEvent && calendar) {
      return toHostEvent(calendar.address, activeCityEvent);
    }
    if (host.is === 'Armed' || host.is === 'Arming' || host.is === 'Live') {
      return host.event;
    }
    return null;
  }, [clearedEvent, activeCityEvent, calendar, host]);

  const captionsOn =
    host.is === 'Arming'
      ? host.captions
      : host.is === 'Armed'
        ? host.captions
        : host.is === 'Live'
          ? host.outbound
          : false;

  const isOutbound = captionsOn;
  const link = host.is === 'Armed' || host.is === 'Live' ? host.link : null;
  const viewers = host.is === 'Armed' || host.is === 'Live' ? host.viewers : 0;
  const eventTitle = activeHostEvent?.title ?? null;

  const activeSpoken = setup.spoken;
  const remainingSpoken = languages.filter((lang) => !activeSpoken.includes(lang));

  const activeShown = (
    setup.shown.length > 0 ? setup.shown : setup.spoken.length > 0 ? setup.spoken : ['zh', 'en']
  ).slice(0, MAX_CAPTION_COLUMNS);
  const remainingShown = languages.filter((lang) => !activeShown.includes(lang));
  const shownAtCap = activeShown.length >= MAX_CAPTION_COLUMNS;

  const removeSpoken = (lang: string) => {
    if (!onSetup) return;
    onSetup({ ...setup, spoken: activeSpoken.filter((x) => x !== lang) });
  };

  const addSpoken = (lang: string) => {
    if (!onSetup || activeSpoken.includes(lang)) return;
    onSetup({ ...setup, spoken: [...activeSpoken, lang] });
    setLangPicker(null);
  };

  const removeShown = (lang: string) => {
    if (!onSetup || activeShown.length <= 1) return;
    onSetup({ ...setup, shown: activeShown.filter((x) => x !== lang) });
  };

  const addShown = (lang: string) => {
    if (!onSetup || shownAtCap || activeShown.includes(lang)) return;
    onSetup({ ...setup, shown: [...activeShown, lang] });
    setLangPicker(null);
  };

  useEffect(() => {
    if (!qrExpanded) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        setQrExpanded(false);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [qrExpanded]);

  const handleSelectEvent = (ev: CityEvent | null) => {
    if (ev && calendar) {
      setClearedEvent(false);
      setSelectedPath(ev.path);
      onArm(toHostEvent(calendar.address, ev), captionsOn);
    } else {
      setClearedEvent(true);
      setSelectedPath(null);
      onArm(null, captionsOn);
    }
  };

  const handleToggleCaptions = () => {
    onArm(activeHostEvent, !captionsOn);
  };

  return (
    <div className="main" style={{ flex: 1 }}>
      {isOutbound ? (
        <header className="band" role="status">
          <Icon name="broadcast" />
          <b>{t('host.band.armed')}</b>
          <span className="sep" />
          <span className="chip">{t('host.audience_captions')}</span>
          {eventTitle && <span>{eventTitle}</span>}
          <span className="spacer" />
          <Pill onClick={onCancel}>{t('host.cancel')}</Pill>
        </header>
      ) : (
        <header className="top">
          <span className="private">
            <Icon name="lock" size="s" />
            {t('private.local')}
          </span>
          {eventTitle && <Tag>{t('host.can_file_after', eventTitle)}</Tag>}
          <span className="spacer" />
          <Pill quiet onClick={onCancel}>
            {t('host.cancel')}
          </Pill>
        </header>
      )}

      <section className="stage" style={{ justifyContent: 'flex-start', paddingTop: 30 }}>
        <button
          type="button"
          className="rec"
          aria-label={t('host.start')}
          disabled={recording || host.is === 'Arming'}
          onClick={onStart}
        >
          <Icon name="mic" />
        </button>
        <div className="stage-t">{t('host.start')}</div>

        <div className="sheet" style={{ marginTop: 22 }}>
          <div className="sheet-row" style={{ alignItems: 'start' }}>
            <span className="k" style={{ paddingTop: 8 }}>
              {t('city.event')}
            </span>
            <CityEventPicker
              calendar={calendar}
              selectedPath={activeCityEvent?.path ?? null}
              fallbackTitle={activeHostEvent?.title ?? null}
              fallbackCity={activeHostEvent?.city ?? null}
              defaultCity={setup.city ?? null}
              cityLoad={cityLoad}
              nowMs={nowMs}
              allowClear
              wide
              onSelect={handleSelectEvent}
              onLoadCity={(address) => {
                setClearedEvent(false);
                setSelectedPath(null);
                onLoadCity(address);
              }}
            />
          </div>

          <div className="sheet-row" style={{ alignItems: 'start' }}>
            <span className="k" style={{ paddingTop: 6 }}>
              {t('host.audience')}
            </span>
            <div style={{ display: 'flex', flexDirection: 'column', gap: 12, minWidth: 0 }}>
              <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 8 }}>
                <Pill
                  active={captionsOn}
                  aria-pressed={captionsOn}
                  onClick={handleToggleCaptions}
                >
                  <Icon name="captions" size="s" />
                  {t('host.captions_toggle')}
                </Pill>
                {captionsOn && host.is === 'Arming' && <Tag>{t('host.arming')}</Tag>}
                {captionsOn && host.is === 'Armed' && (
                  <Tag>
                    <Icon name="users" size="s" />
                    <span className="num">{t('host.waiting', viewers)}</span>
                  </Tag>
                )}
              </div>

              {captionsOn && link && (
                <div className="host-qr-wrap">
                  <QrCode value={link} label={t('qr')} size={92} />
                  <div className="host-link-col">
                    <span
                      className="field mono"
                      style={{ display: 'flex', alignItems: 'center', overflow: 'hidden', whiteSpace: 'nowrap' }}
                    >
                      {shortenAudienceLink(link)}
                    </span>
                    <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
                      <Pill onClick={() => onCopyLink(link)}>
                        <Icon name="copy" size="s" />
                        {t('link.copy')}
                      </Pill>
                      <Pill onClick={() => setQrExpanded(true)}>
                        <Icon name="maximize" size="s" />
                        {t('host.qr_enlarge')}
                      </Pill>
                    </div>
                  </div>
                </div>
              )}
            </div>
          </div>

          <div className="sheet-row">
            <span className="k">{t('host.archive')}</span>
            <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
              <Tag>
                <Icon name="archive" size="s" />
                {t('host.decide_after')}
              </Tag>
            </div>
          </div>
        </div>

        <div className="setup" style={{ maxWidth: 560, marginTop: 18, padding: '0 20px' }}>
          <span className="set-k">{t('setup.spoken')}</span>
          <div className="set-v">
            {onSetup ? (
              <>
                {activeSpoken.length === 0 ? (
                  <Pill active aria-pressed={true}>
                    {t('captions.size.Auto')}
                  </Pill>
                ) : (
                  activeSpoken.map((lang) => (
                    <Pill
                      key={lang}
                      active
                      aria-label={t('remove.one', langName(lang, lang))}
                      onClick={() => removeSpoken(lang)}
                    >
                      {langName(lang, lang)}
                      <Icon name="x" size="s" />
                    </Pill>
                  ))
                )}
                {remainingSpoken.length > 0 && (
                  <Pill
                    add
                    aria-label={t('lang.add', t('setup.spoken'))}
                    onClick={() => setLangPicker((prev) => (prev === 'spoken' ? null : 'spoken'))}
                  >
                    <Icon name="plus" size="s" />
                  </Pill>
                )}
                {langPicker === 'spoken' && remainingSpoken.length > 0 && (
                  <LanguagePickerMenu
                    items={remainingSpoken.map((code) => ({
                      code,
                      nativeName: langName(code, code),
                      localizedName: langName(code),
                    }))}
                    searchLabel={t('setup.spoken')}
                    onSelect={addSpoken}
                    onClose={() => setLangPicker(null)}
                  />
                )}
              </>
            ) : activeSpoken.length === 0 ? (
              <span className="pill on">{t('captions.size.Auto')}</span>
            ) : (
              activeSpoken.map((lang) => (
                <span key={lang} className="pill on">
                  {langName(lang, lang)}
                </span>
              ))
            )}
          </div>

          <span className="set-k">{t('setup.shown')}</span>
          <div className="set-v">
            {onSetup ? (
              <>
                {activeShown.map((lang) => {
                  const isLast = activeShown.length <= 1;
                  return (
                    <Pill
                      key={lang}
                      active
                      disabled={isLast}
                      aria-label={isLast ? langName(lang, lang) : t('remove.one', langName(lang, lang))}
                      onClick={() => removeShown(lang)}
                    >
                      {langName(lang, lang)}
                      {!isLast && <Icon name="x" size="s" />}
                    </Pill>
                  );
                })}
                {!shownAtCap && remainingShown.length > 0 && (
                  <Pill
                    add
                    aria-label={t('lang.add', t('setup.shown'))}
                    onClick={() => setLangPicker((prev) => (prev === 'shown' ? null : 'shown'))}
                  >
                    <Icon name="plus" size="s" />
                  </Pill>
                )}
                {shownAtCap && <span className="k">{t('code.captions.columns')}</span>}
                {langPicker === 'shown' && !shownAtCap && (
                  <LanguagePickerMenu
                    items={remainingShown.map((code) => ({
                      code,
                      nativeName: langName(code, code),
                      localizedName: langName(code),
                    }))}
                    searchLabel={t('setup.shown')}
                    onSelect={addShown}
                    onClose={() => setLangPicker(null)}
                  />
                )}
              </>
            ) : (
              activeShown.map((lang) => (
                <span key={lang} className="pill on">
                  {langName(lang, lang)}
                </span>
              ))
            )}
          </div>

          {onSetup && (
            <>
              <span className="set-k">{t('device')}</span>
              <div className="set-v">
                <AudioInputMenu
                  setup={setup}
                  devices={devices}
                  onSetup={onSetup}
                  onRefreshDevices={onRefreshDevices}
                  onOpen={() => setLangPicker(null)}
                />
              </div>
            </>
          )}

          {onToggleCaptionsWindow && (
            <>
              <span className="set-k">{t('captions')}</span>
              <div className="set-v">
                <Pill
                  active={state.captions}
                  aria-pressed={state.captions}
                  onClick={onToggleCaptionsWindow}
                >
                  <Icon name="captions" size="s" />
                  {state.captions ? t('captions.close') : t('captions.open')}
                </Pill>
              </div>
            </>
          )}
        </div>
      </section>

      {qrExpanded && link && (
        <div
          className="scrim center"
          onClick={(e) => {
            if (e.target === e.currentTarget) setQrExpanded(false);
          }}
        >
          <div className="dialog" role="dialog" aria-modal="true" aria-label={t('qr')}>
            <button
              type="button"
              className="icon-btn dialog-x"
              aria-label={t('close')}
              onClick={() => setQrExpanded(false)}
            >
              <Icon name="x" />
            </button>
            <h2 className="dialog-t">{t('host.audience_captions')}</h2>
            {eventTitle && <p className="dialog-d">{eventTitle}</p>}
            <div className="qr-dialog-body">
              <QrCode value={link} label={t('qr')} size={240} />
              <span className="mono k">{shortenAudienceLink(link)}</span>
            </div>
            <div className="dialog-a">
              <Button variant="ghost" onClick={() => onCopyLink(link)}>
                {t('link.copy')}
              </Button>
              <Button onClick={() => setQrExpanded(false)}>{t('close')}</Button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

/** Bus-connected pre-session HostPage container. */
export function HostPage() {
  const state = useSource(stateSource);
  const session = useSource(sessionSource);
  const cityLoad = useSource(cityLoadSource);
  useSource(langSource);
  const calendarQuery = useQuery({ view: 'Calendar' });
  const armedOnEntryRef = useRef(false);
  const loadedCityRef = useRef<string | null>(null);
  const autoAttachedCityRef = useRef<string | null>(null);

  const calendar = calendarQuery.data;

  useEffect(() => {
    const remembered = state?.setup.city?.trim();
    if (!remembered || calendar || loadedCityRef.current === remembered) return;
    loadedCityRef.current = remembered;
    void send({ do: 'City', address: remembered });
  }, [state?.setup.city, calendar]);

  useEffect(() => {
    if (!state) return;
    if (!state.me) {
      openIdentitySheet('ask');
      return;
    }
    if (!armedOnEntryRef.current && state.host.is === 'Idle') {
      armedOnEntryRef.current = true;
      const nearest = calendar ? pickNearestEvent(calendar.events, Date.now()) : null;
      const ev = nearest && calendar ? toHostEvent(calendar.address, nearest) : null;
      if (calendar && ev) autoAttachedCityRef.current = calendar.address;
      void send({ do: 'HostArm', event: ev, captions: true });
    }
  }, [state, calendar]);

  useEffect(() => {
    if (!state || !calendar || calendar.events.length === 0) return;
    if (autoAttachedCityRef.current === calendar.address) return;
    const host: HostState = state.host;
    if (host.is === 'Armed' && host.event === null) {
      const nearest = pickNearestEvent(calendar.events, Date.now());
      if (nearest) {
        autoAttachedCityRef.current = calendar.address;
        void send({
          do: 'HostArm',
          event: toHostEvent(calendar.address, nearest),
          captions: host.captions,
        });
      }
    }
  }, [state, calendar]);

  if (!state) {
    return (
      <section className="stage">
        <p className="k">{t('code.starting')}</p>
      </section>
    );
  }

  return (
    <HostView
      state={state}
      calendar={calendar}
      recording={session !== null}
      cityLoad={cityLoad}
      onLoadCity={(address) => {
        loadedCityRef.current = address;
        autoAttachedCityRef.current = null;
        if (state.setup.city !== address) {
          void send({ do: 'Setup', setup: { ...state.setup, city: address } });
        }
        void send({ do: 'City', address });
      }}
      onArm={(event, captions) => {
        if (!state.me) {
          openIdentitySheet('ask');
          return;
        }
        if (calendar) autoAttachedCityRef.current = calendar.address;
        void send({ do: 'HostArm', event, captions });
      }}
      onStart={() => void send({ do: 'Start' })}
      onCancel={() => {
        void send({ do: 'HostCancel' });
        go({ page: 'home' });
      }}
      onSetup={(setup) => void send({ do: 'Setup', setup })}
      onRefreshDevices={() => void send({ do: 'RefreshDevices' })}
      onToggleCaptionsWindow={() => void send({ do: 'Captions', show: !state.captions })}
      onCopyLink={(link) => {
        if (globalThis.navigator?.clipboard?.writeText) {
          void globalThis.navigator.clipboard.writeText(link).then(
            () => say('link'),
            () => say('clip'),
          );
        } else {
          say('link');
        }
      }}
    />
  );
}
