import { useEffect, useRef, useState } from 'react';
import type { Frame } from '$proto/Frame';
import type { Level } from '$proto/Level';
import type { Setup } from '$proto/Setup';
import type { State } from '$proto/State';
import type { VenueTransfer } from '$proto/VenueTransfer';
import {
  clock,
  frameSource,
  go,
  langSource,
  levelSource,
  openIdentitySheet,
  say,
  send,
  stateSource,
  t,
  useSource,
} from '../bus';
import { Icon } from '../ds/icons';
import { Button, Pill, Tag } from '../ds/primitives';
import { QrCode } from '../ds/QrCode';
import { shortenAudienceLink } from './HostPage';
import { LiveCaptions } from './LiveCaptions';
import { CLOCK_TICK_MS, levelBarHeights } from './LivePage';

function normalizeLevel(level: Level): Level {
  const norm = (v: number) => (v > 1 ? Math.min(1, v / 16_384) : Math.max(0, v));
  return { peak: norm(level.peak), rms: norm(level.rms) };
}

function formatMinuteOfDay(min: number): string {
  const clamped = ((Math.floor(min) % 1440) + 1440) % 1440;
  const hh = String(Math.floor(clamped / 60)).padStart(2, '0');
  const mm = String(clamped % 60).padStart(2, '0');
  return `${hh}:${mm}`;
}

function formatWallClock(ms: number): string {
  const d = new Date(ms);
  const hh = String(d.getHours()).padStart(2, '0');
  const mm = String(d.getMinutes()).padStart(2, '0');
  return `${hh}:${mm}`;
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

function transferPercent(row: VenueTransfer): number {
  if (row.state === 'Synced') return 100;
  if (row.parts_total <= 0) return 0;
  return Math.min(100, Math.round((row.parts_done / row.parts_total) * 100));
}

function transferTone(state: VenueTransfer['state']): 'ok' | 'warn' | 'neutral' {
  if (state === 'Synced') return 'ok';
  if (state === 'Failed' || state === 'Queued') return 'warn';
  return 'neutral';
}

/** Pure presentational Venue Desk supporting adaptive Console View and 1-click Stage View. */
export function VenueView({
  state,
  frame,
  level,
  nowMs,
  onSetup,
  onSwitchSpace,
  onPause30m,
  onResume,
  onSeal,
  onOpenSettings,
  onShareQr,
  onStopQr,
  onCopyLink,
}: {
  state: State;
  frame: Frame | null;
  level: Level;
  nowMs: number;
  onSetup: (setup: Setup) => void;
  onSwitchSpace: (space: string, spaceName: string) => void;
  onPause30m: () => void;
  onResume: () => void;
  onSeal: () => void;
  onOpenSettings: () => void;
  onShareQr: () => void;
  onStopQr: () => void;
  onCopyLink: (link: string) => void;
}) {
  const [spaceMenuOpen, setSpaceMenuOpen] = useState(false);
  const menuWrapRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!spaceMenuOpen) return;
    const onPointerDown = (e: MouseEvent) => {
      if (menuWrapRef.current && e.target instanceof Node && !menuWrapRef.current.contains(e.target)) {
        setSpaceMenuOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        setSpaceMenuOpen(false);
      }
    };
    window.addEventListener('mousedown', onPointerDown);
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('mousedown', onPointerDown);
      window.removeEventListener('keydown', onKey);
    };
  }, [spaceMenuOpen]);

  const venueSetup = state.setup.venue;
  const venue = state.venue;
  const stageView = venueSetup.stage_view;
  const isMicOff = venue.phase === 'Paused' || venue.phase === 'Quiet' || venue.phase === 'Off';
  const bars = levelBarHeights(normalizeLevel(level), isMicOff);

  const activeSpaceName =
    venue.space_name || venueSetup.space_name || venue.space || venueSetup.space || t('venue.space_none');
  const activeSpacePath = venue.space || venueSetup.space;

  const liveElapsedMs =
    venue.phase === 'Capturing' && venue.reel_started_ms !== null
      ? Math.max(venue.elapsed_ms, nowMs - venue.reel_started_ms)
      : venue.elapsed_ms;

  const host = state.host;
  const hostLink =
    (host.is === 'Live' && host.outbound && host.link) ||
    (host.is === 'Armed' && host.captions && host.link) ||
    null;
  const hostViewers =
    host.is === 'Live' ? host.viewers : host.is === 'Armed' ? host.viewers : 0;

  const activeUpload = venue.transfers.find(
    (tr) => tr.state === 'Uploading' || tr.state === 'Recording',
  );

  const toggleStageView = (nextStage: boolean) => {
    onSetup({
      ...state.setup,
      venue: {
        ...venueSetup,
        stage_view: nextStage,
      },
    });
  };

  const dockSummary = venue.offline
    ? t('venue.offline_queue', venue.queued_segments, formatBytes(venue.queued_bytes))
    : activeUpload
      ? t(
          'venue.dock_uploading',
          activeUpload.space_name || activeSpaceName,
          transferPercent(activeUpload),
          venue.synced_reels,
        )
      : t('venue.dock_synced', venue.synced_reels);

  return (
    <div className={`venue-desk${stageView ? ' is-stage' : ''}`} data-venue-phase={venue.phase}>
      <section className="venue-stage-pane">
        <header className="venue-top">
          <div className="venue-space-picker" ref={menuWrapRef}>
            <button
              type="button"
              className="venue-space-trigger"
              aria-haspopup="menu"
              aria-expanded={spaceMenuOpen}
              onClick={() => setSpaceMenuOpen((prev) => !prev)}
            >
              <span className="venue-space-name">{activeSpaceName}</span>
              <Icon name="chevron-down" size="s" />
            </button>
            {spaceMenuOpen && (
              <div className="pop venue-space-pop" role="menu" aria-label={t('venue.switch_space')}>
                {venue.spaces.length === 0 ? (
                  <div className="venue-space-empty k">{t('venue.space_none')}</div>
                ) : (
                  venue.spaces.map((sp) => {
                    const selected = sp.path === activeSpacePath;
                    return (
                      <button
                        key={sp.path}
                        type="button"
                        role="menuitemradio"
                        aria-checked={selected}
                        className={`event-opt${selected ? ' on' : ''}`}
                        onClick={() => {
                          setSpaceMenuOpen(false);
                          if (!selected) {
                            onSwitchSpace(sp.path, sp.name);
                          }
                        }}
                      >
                        <span className="event-opt-main">
                          <span className="event-opt-title">{sp.name}</span>
                          {sp.place && <span className="event-opt-meta">{sp.place}</span>}
                        </span>
                        {selected && (
                          <span className="event-opt-check">
                            <Icon name="check" size="s" />
                          </span>
                        )}
                      </button>
                    );
                  })
                )}
              </div>
            )}
          </div>

          <span className={`venue-phase-pill phase-${venue.phase.toLowerCase()}`}>
            <span
              className={`dot${venue.phase === 'Capturing' ? ' live' : ''}`}
              aria-hidden="true"
            />
            <span>{t(`venue.phase.${venue.phase}`)}</span>
          </span>

          <div className="venue-meter-group">
            {venue.phase === 'Capturing' && (
              <span className="venue-clock num">{clock(liveElapsedMs)}</span>
            )}
            <div className="venue-bars" aria-hidden="true">
              {bars.map((scale, idx) => (
                <span
                  key={idx}
                  className="venue-bar"
                  style={{ transform: `scaleY(${scale})` }}
                />
              ))}
            </div>
          </div>

          <span className="spacer" />

          {!stageView && (
            <Pill onClick={() => toggleStageView(true)}>
              <Icon name="maximize" size="s" />
              <span>{t('venue.stage_view')}</span>
            </Pill>
          )}
          <Pill quiet onClick={onOpenSettings} aria-label={t('nav.settings')}>
            <Icon name="settings" size="s" />
            {!stageView && <span>{t('nav.settings')}</span>}
          </Pill>
        </header>

        <div className={`venue-canvas${stageView ? ' is-podium' : ''}`}>
          {venue.phase === 'Paused' ? (
            <div className="venue-privacy-card" role="status">
              <div className="venue-privacy-icon">
                <Icon name="mic-off" />
              </div>
              <h2 className="venue-state-title">{t('venue.phase.Paused')}</h2>
              {venue.paused_until_ms !== null && (
                <p className="k num">
                  {t('venue.paused_until', formatWallClock(venue.paused_until_ms))}
                </p>
              )}
              <Button onClick={onResume}>
                <Icon name="mic" size="s" />
                <span>{t('resume')}</span>
              </Button>
            </div>
          ) : venue.phase === 'Quiet' ? (
            <div className="venue-calm-card" role="status">
              <Icon name="moon" />
              <h2 className="venue-state-title">{t('venue.phase.Quiet')}</h2>
              <p className="k num">
                {t(
                  'venue.quiet_window',
                  formatMinuteOfDay(venueSetup.quiet_start_min),
                  formatMinuteOfDay(venueSetup.quiet_end_min),
                )}
              </p>
            </div>
          ) : venueSetup.live_captions ? (
            <div className="venue-captions-wrap">
              <LiveCaptions
                columns={frame?.columns ?? []}
                layout={stageView ? 'Audience' : 'Reading'}
                keepLines={stageView ? 3 : 6}
              />
            </div>
          ) : (
            <div className="venue-waveform-card" role="status">
              <div className="venue-wave-bars" aria-hidden="true">
                {bars.map((scale, idx) => (
                  <span
                    key={idx}
                    className="venue-wave-bar"
                    style={{ transform: `scaleY(${scale})` }}
                  />
                ))}
              </div>
              <h2 className="venue-state-title">{activeSpaceName}</h2>
              <p className="k">{t(`venue.phase.${venue.phase}`)}</p>
            </div>
          )}
        </div>

        {stageView ? (
          <footer className="venue-stage-dock">
            <span className={`venue-dock-status${venue.offline ? ' is-offline' : ''}`}>
              <Icon name="upload" size="s" />
              <span className="num">{dockSummary}</span>
            </span>
            <span className="spacer" />
            {venue.phase === 'Paused' ? (
              <Pill onClick={onResume}>
                <Icon name="mic" size="s" />
                <span>{t('resume')}</span>
              </Pill>
            ) : (
              <button type="button" className="pill venue-pause-pill" onClick={onPause30m}>
                <Icon name="mic-off" size="s" />
                <span>{t('venue.pause_30m')}</span>
              </button>
            )}
            <Pill onClick={() => toggleStageView(false)}>
              <Icon name="minimize" size="s" />
              <span>{t('venue.console_view')}</span>
            </Pill>
          </footer>
        ) : (
          <footer className="venue-controls">
            {venue.phase === 'Paused' ? (
              <Button onClick={onResume}>
                <Icon name="mic" size="s" />
                <span>{t('resume')}</span>
              </Button>
            ) : (
              <button type="button" className="btn venue-pause-btn" onClick={onPause30m}>
                <Icon name="mic-off" size="s" />
                <span>{t('venue.pause_30m')}</span>
              </button>
            )}
            <Pill disabled={venue.phase !== 'Capturing'} onClick={onSeal}>
              {t('venue.seal_segment')}
            </Pill>
          </footer>
        )}
      </section>

      {!stageView && (
        <aside className="venue-rail" aria-label={t('venue.transfers')}>
          <div className="venue-rail-head">
            <h2 className="h" style={{ margin: 0 }}>
              {t('venue.transfers')}
            </h2>
            {venue.synced_reels > 0 && (
              <Tag tone="ok">{t('venue.dock_synced', venue.synced_reels)}</Tag>
            )}
          </div>

          {(venue.offline || (venue.queued_segments > 0 && venue.last_error !== null)) && (
            <div className="venue-offline-banner" role="status">
              <Icon name="info" size="s" />
              <span className="num">
                {t('venue.offline_queue', venue.queued_segments, formatBytes(venue.queued_bytes))}
              </span>
            </div>
          )}

          <div className="venue-transfer-list">
            {venue.transfers.length === 0 ? (
              <p className="k venue-transfer-empty">{t('venue.transfers_empty')}</p>
            ) : (
              venue.transfers.map((tr) => {
                const pct = transferPercent(tr);
                return (
                  <div key={tr.reel_key} className="venue-transfer-row">
                    <div className="venue-transfer-top">
                      <span className="venue-transfer-space">
                        {tr.space_name || tr.space}
                      </span>
                      <Tag tone={transferTone(tr.state)}>
                        {t(`venue.transfer.${tr.state}`)}
                      </Tag>
                    </div>
                    <div className="venue-transfer-meta k num">
                      <span>
                        {formatWallClock(tr.start)}–{formatWallClock(tr.end)}
                      </span>
                      <span>{t('venue.parts_progress', tr.parts_done, tr.parts_total)}</span>
                    </div>
                    <div className="venue-transfer-track" aria-hidden="true">
                      <div className="venue-transfer-fill" style={{ width: `${pct}%` }} />
                    </div>
                  </div>
                );
              })
            )}
          </div>

          {venueSetup.live_captions && (
            <div className="venue-qr-card">
              <div className="line" style={{ minHeight: 0 }}>
                <span style={{ fontWeight: 600, fontSize: 13 }}>
                  {t('host.audience_captions')}
                </span>
                <span className="spacer" />
                {hostLink ? (
                  <Pill quiet onClick={onStopQr}>
                    {t('act.unshare')}
                  </Pill>
                ) : (
                  <Pill disabled={host.is === 'Arming'} onClick={onShareQr}>
                    <Icon name="qrcode" size="s" />
                    <span>{t('venue.share_qr')}</span>
                  </Pill>
                )}
              </div>
              {hostLink && (
                <div className="venue-qr-body">
                  <QrCode value={hostLink} size={132} label={t('qr')} />
                  <div className="venue-qr-foot">
                    <span className="k num">{t('host.watching', hostViewers)}</span>
                    <Pill quiet onClick={() => onCopyLink(hostLink)}>
                      <Icon name="copy" size="s" />
                      <span>{shortenAudienceLink(hostLink)}</span>
                    </Pill>
                  </div>
                </div>
              )}
            </div>
          )}
        </aside>
      )}
    </div>
  );
}

/** Bus-connected Venue Desk rendered whenever `state.setup.venue.enabled` is active. */
export function VenuePage() {
  const state = useSource(stateSource);
  const frame = useSource(frameSource);
  const level = useSource(levelSource);
  useSource(langSource);
  const [nowMs, setNowMs] = useState(() => Date.now());

  const capturing = state?.venue.phase === 'Capturing';
  useEffect(() => {
    if (!capturing) return;
    const id = setInterval(() => setNowMs(Date.now()), CLOCK_TICK_MS);
    return () => clearInterval(id);
  }, [capturing]);

  if (!state) {
    return (
      <div className="page">
        <p className="k">{t('code.starting')}</p>
      </div>
    );
  }

  return (
    <VenueView
      state={state}
      frame={frame}
      level={level}
      nowMs={nowMs}
      onSetup={(setup) => void send({ do: 'Setup', setup })}
      onSwitchSpace={(space, space_name) =>
        void send({ do: 'VenueSwitchSpace', space, space_name })
      }
      onPause30m={() => void send({ do: 'VenuePause', minutes: 30 })}
      onResume={() => void send({ do: 'VenueResume' })}
      onSeal={() => void send({ do: 'VenueSeal' })}
      onOpenSettings={() => go({ page: 'settings', section: 'venue' })}
      onShareQr={() => {
        if (!state.me) {
          openIdentitySheet('ask');
          return;
        }
        void send({ do: 'HostArm', event: null, captions: true });
      }}
      onStopQr={() => void send({ do: 'StopOutbound' })}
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
