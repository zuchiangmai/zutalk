import { ErrorReporting } from "./ErrorReporting";
import { Choice } from '../ds/Choice';
import { VersionPanel } from './VersionPanel';
import { cloudCaptions, setCloudCaptions } from '../bus/captionSetup';
import { useEffect, useMemo, useRef, useState } from 'react';
import type { Command } from '$proto/Command';
import type { Quality } from '$proto/Quality';
import type { Setup } from '$proto/Setup';
import type { State } from '$proto/State';
import {
  LANGS,
  TELEMETRY_CONSENT_VERSION,
  type SettingsSection,
  type ThemePref,
  clock,
  diagnose,
  go,
  langName,
  langSource,
  openFeedbackDialog,
  openIdentitySheet,
  progressSource,
  send,
  sessionSource,
  setTheme,
  shortDid,
  stateSource,
  t,
  themeSource,
  useQuery,
  useSource,
} from '../bus';
import { Icon, ModelMark } from '../ds/icons';
import { DiagnosticButton, DiagnosticResult } from '../shell/DiagnosticExport';
import {
  SETTING_LANDING_MS,
  setSettingLanding,
  settingLandingSource,
} from '../shell/settingsIndex';
import { Button, InlineConfirm, Pill, Seg, Tag, type SegOption } from '../ds/primitives';
import { keyFromView, titleModelInstalled, TITLE_MODEL_BYTES } from '../ds/stateView';
import { captionLanesFor, captionLimit, hasGrantedQuota, lowQuotaMinutes, quotaRemainingMs, usesCaptionQuota } from '../bus/quota';

/** All four audio retention policies exposed by Settings (null = forever, 30d, 7d, 0 = delete after refined). */
export const KEEP_OPTIONS: readonly (number | null)[] = [null, 30, 7, 0];

/** Returns true when changing audio retention from `from` to `to` makes the window strictly shorter. */
export function isRetentionShortened(from: number | null, to: number | null): boolean {
  if (from === to) return false;
  if (from === null) return to !== null;
  if (to === null) return false;
  return to < from;
}

const QUALITY_OPTIONS: readonly Quality[] = ['Meeting', 'Podcast', 'Master'];

const MB = 1_000_000;

function TitleDownload({ bytes }: { bytes: number }) {
  const preparing = bytes >= TITLE_MODEL_BYTES;
  const label = preparing ? t('titles.preparing') : bytes ? t('titles.downloading') : t('titles.connecting');
  const percent = Math.floor(bytes * 100 / TITLE_MODEL_BYTES);
  return (
    <div className="title-transfer">
      <div>
        <span role="status">{label}</span>
        {bytes > 0 && !preparing && (
          <span className="num">{Math.floor(bytes / MB)} / {Math.ceil(TITLE_MODEL_BYTES / MB)} MB · {percent}%</span>
        )}
      </div>
      <progress
        aria-label={t('titles.downloading')}
        max={TITLE_MODEL_BYTES}
        value={bytes && !preparing ? bytes : undefined}
      />
    </div>
  );
}

function avatarInitial(handle: string | null, did: string): string {
  if (handle) {
    return handle.replace(/^@/, '').slice(0, 1).toUpperCase() || 'Z';
  }
  return did.replace(/^did:zu:|^did:web:|^@/, '').slice(0, 1).toUpperCase() || 'Z';
}

function encodeKeep(keep: number | null): string {
  return keep === null ? 'always' : String(keep);
}

function decodeKeep(val: string): number | null {
  return val === 'always' ? null : Number(val);
}

function minToTimeInput(min: number): string {
  const clamped = ((Math.floor(min) % 1440) + 1440) % 1440;
  const hh = String(Math.floor(clamped / 60)).padStart(2, '0');
  const mm = String(clamped % 60).padStart(2, '0');
  return `${hh}:${mm}`;
}

function timeInputToMin(value: string, fallback: number): number {
  const parts = value.split(':');
  if (parts.length !== 2) return fallback;
  const hh = Number(parts[0]);
  const mm = Number(parts[1]);
  if (!Number.isInteger(hh) || !Number.isInteger(mm)) return fallback;
  if (hh < 0 || hh > 23 || mm < 0 || mm > 59) return fallback;
  return hh * 60 + mm;
}

function sectionTitle(section: SettingsSection | 'all'): string {
  switch (section) {
    case 'account':
      return t('s.identity');
    case 'quota':
      return t('settings.quota_section');
    case 'general':
      return t('settings.nav.general');
    case 'venue':
      return t('settings.nav.venue');
    case 'system':
      return t('settings.nav.system');
    case 'all':
      return t('nav.settings');
  }
}

export type SettingsViewProps = {
  state: State;
  nowMs?: number;
  topicsCount: number;
  theme: ThemePref;
  recording: boolean;
  importing?: boolean;
  section?: SettingsSection | 'all';
  landingAnchor?: string | null;
  onClearLanding?: () => void;
  onOpenIdentity: (step: 'ask' | 'login' | 'create' | 'recover') => void;
  onSignOut: () => void;
  onRefreshQuota: () => void;
  onDiscardLocal: () => void;
  onCopyRotation: () => void;
  onRotationSaved: () => void;
  onOwnKey: (service: string, key: string | null) => void;
  onSetup: (setup: Setup) => void;
  onThemeChange: (pref: ThemePref) => void;
  onGuide?: () => void;
  onOpenKnowledge: () => void;
  onDiagnose: () => void;
  onOpenFeedback?: () => void;
  onTitleModel: (command: Extract<Command, {
    do: 'DownloadTitleModel' | 'CancelTitleDownload' | 'RemoveTitleModel' | 'SetAutoTitles';
  }>) => void;
  onCheckUpdate?: () => void;
  onUpdate: () => void;
  onOpenOutbound?: () => void;
  onOpenCaptions?: () => void;
  onVenueSpaces?: (address: string) => void;
  onVenueSwitchSpace?: (space: string, spaceName: string) => void;
};

/** Pure presentational Settings page supporting focused category sections or full standalone view. */
export function SettingsView({
  state,
  nowMs,
  topicsCount,
  theme,
  recording,
  importing = false,
  section = 'all',
  landingAnchor = null,
  onClearLanding,
  onOpenIdentity,
  onSignOut,
  onRefreshQuota,
  onDiscardLocal,
  onCopyRotation,
  onRotationSaved,
  onOwnKey,
  onSetup,
  onThemeChange,
  onGuide,
  onOpenKnowledge,
  onDiagnose,
  onOpenFeedback,
  onTitleModel,
  onCheckUpdate = () => {},
  onUpdate,
  onOpenOutbound,
  onOpenCaptions,
  onVenueSpaces = () => {},
  onVenueSwitchSpace = () => {},
}: SettingsViewProps) {
  const [keyInputs, setKeyInputs] = useState<Record<string, string>>({});
  const [venueCityDraft, setVenueCityDraft] = useState<string | null>(null);
  const [pendingKeep, setPendingKeep] = useState<number | null | undefined>(undefined);
  const pageRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    setPendingKeep(undefined);
  }, [state.setup.keep]);

  useEffect(() => {
    if (!landingAnchor) return;
    const target = pageRef.current?.querySelector<HTMLElement>(
      `[data-setting-anchor="${landingAnchor}"]`,
    );
    if (target) {
      target.scrollIntoView?.({ block: 'center', behavior: 'smooth' });
    }
    const id = setTimeout(() => onClearLanding?.(), SETTING_LANDING_MS);
    return () => clearTimeout(id);
  }, [landingAnchor, onClearLanding]);

  const keepOptions: SegOption<string>[] = KEEP_OPTIONS.map((k) => ({
    value: encodeKeep(k),
    label:
      k === null ? t('keep.always') : k === 0 ? t('keep.written') : t('keep.days', k),
  }));

  const qualityOptions: SegOption<Quality>[] = QUALITY_OPTIONS.map((quality) => ({
    value: quality,
    label: t(`quality.${quality}`),
  }));

  const themeOptions: SegOption<ThemePref>[] = [
    { value: 'system', label: t('theme.system') },
    { value: 'light', label: t('theme.light') },
    { value: 'dark', label: t('theme.dark') },
  ];

  const onOffOptions: SegOption<'off' | 'on'>[] = [
    { value: 'off', label: t('venue.off') },
    { value: 'on', label: t('venue.on') },
  ];

  const venueSetup = state.setup.venue;
  const venueCityValue = venueCityDraft ?? venueSetup.city;

  const sortedLangs = useMemo(() => [...LANGS].sort(), []);
  const showAdoptBanner =
    state.me !== null && state.local_shelf.adopted && state.local_shelf.recordings > 0;
  const showAll = section === 'all';
  const account = section === 'account' || section === 'quota';
  const model = state.title_model;
  const installed = titleModelInstalled(model);
  const limit = captionLimit(state, nowMs);
  const lowMinutes = lowQuotaMinutes(state, nowMs);
  const streams = captionLanesFor(state.setup.shown);
  const quotaTime = (amount: number) => clock(quotaRemainingMs(amount, state.setup.shown, state.quota?.micros_per_second));
  const held = state.quota?.held_micros ?? 0;
  const grant = state.quota?.grant_left ?? 0;
  const expires = state.quota?.grant_expires_at;
  const [keysOpen, setKeysOpen] = useState(() => (section === 'quota' || showAll) && !usesCaptionQuota(state));

  return (
    <div ref={pageRef} className={account ? 'page account-page preferences' : 'page preferences'}>
      <header className="preferences-heading">
        <h1 className="page-t">{account ? t('settings.account_group') : sectionTitle(section)}</h1>
        {(showAll || section === 'general') && onGuide && (
          <Pill quiet onClick={onGuide} disabled={recording || importing}>
            <Icon name="guide" />{t('guide.title')}
          </Pill>
        )}
      </header>

      {(showAll || account) && (
        <section
          className={`group${landingAnchor === 'identity' ? ' setting-landing' : ''}`}
          data-setting-anchor="identity"
        >
          {showAll && <h2 className="h">{t('s.identity')}</h2>}
          {state.me ? (
            <div className="line">
              <span
                className="avatar"
                style={{ width: 36, height: 36, fontSize: 15 }}
                aria-hidden="true"
              >
                {avatarInitial(state.handle, state.me)}
              </span>
              <span className="grow" style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
                <span style={{ fontSize: 15, fontWeight: 600 }}>
                  {state.handle ? `@${state.handle}` : shortDid(state.me)}
                </span>
                {state.handle && (
                  <span className="mono" style={{ color: 'var(--ink3)' }}>
                    {shortDid(state.me)}
                  </span>
                )}
              </span>
            </div>
          ) : (
            <div className="account-welcome">
              <div className="account-intro">
                <h2><Icon name="user" />{t('identity.local')}</h2>
                <p className="k">{t('identity.ask.desc')}</p>
              </div>
              <Button onClick={() => onOpenIdentity('login')}>{t('signin')}</Button>
              <div className="account-more">
                <Pill quiet onClick={() => onOpenIdentity('create')}>{t('identity.ask.create')}</Pill>
                <Pill quiet onClick={() => onOpenIdentity('recover')}>
                  {t('identity.recover.submit')}
                </Pill>
              </div>
            </div>
          )}

          {state.rotation_unsaved && (
            <div className="line" style={{ marginTop: 8 }}>
              <span className="k">{t('recovery')}</span>
              <Tag tone="warn">{t('settings.recovery_unsaved')}</Tag>
              <span className="spacer" />
              <Pill onClick={onCopyRotation}>{t('act.copy')}</Pill>
              <Pill onClick={onRotationSaved}>{t('recovery.saved')}</Pill>
            </div>
          )}

          {showAdoptBanner && (
            <div className="card adopt-banner">
              <span className="grow k">
                {t('settings.local_adopted', state.local_shelf.recordings)}
              </span>
              <InlineConfirm
                label={t('settings.local_discard')}
                confirmLabel={t('settings.local_discard_confirm')}
                onConfirm={onDiscardLocal}
                disabled={recording || importing}
              />
            </div>
          )}
        </section>
      )}

      {(showAll || account) && (
        <section
          className={`group${landingAnchor === 'quota' ? ' setting-landing' : ''}`}
          data-setting-anchor="quota"
        >
          {(showAll || state.me) && <h2 className="h">{t('settings.quota_section')}</h2>}

          {(state.me || showAll) && <div className="card quota-card">
            {state.me ? (
              <>
                <div className="line" style={{ minHeight: 0 }}>
                  <span style={{ fontSize: 14, fontWeight: 600 }}>
                    {t('settings.quota_community')}
                  </span>
                  {limit !== 'daily' && !grant && !held && <Tag>{t('settings.quota_resets_monthly')}</Tag>}
                  {state.left != null && state.left > 0 && !limit && (
                    <Tag>{streams === 1 ? t('settings.quota_single') : t('settings.quota_lanes', streams)}</Tag>
                  )}
                  <span className="spacer" />
                  {held > 0 && state.left === 0 && limit !== 'daily' ? (
                    <Tag>{t('settings.quota_reserved', quotaTime(held))}</Tag>
                  ) : limit || state.left === 0 ? (
                    <Tag tone="warn">{t(limit === 'daily' ? 'code.captions.quota.daily' : 'code.captions.quota')}</Tag>
                  ) : lowMinutes ? (
                    <Tag tone="warn" className="num">{t('quota.low_minutes', lowMinutes)}</Tag>
                  ) : state.left !== null && (
                    <span className="k num">{t('left', clock(quotaRemainingMs(state.left, state.setup.shown, state.quota?.micros_per_second)))}</span>
                  )}
                  <Pill onClick={onRefreshQuota}>{t('settings.quota_refresh')}</Pill>
                </div>

                {state.left != null && grant > 0 && state.quota?.monthly_left != null && (
                  <div className="line k quota-daily">
                    <span>{t('settings.quota_sources', quotaTime(state.quota.monthly_left), quotaTime(grant))}</span>
                    {expires != null && <span>{t('settings.quota_next', new Date(expires).toLocaleString(document.documentElement.lang || undefined))}</span>}
                  </div>
                )}
                {state.left != null && state.left > 0 && held > 0 && (
                  <div className="line k quota-daily">{t('settings.quota_reserved', quotaTime(held))}</div>
                )}
                {state.left !== null && state.quota?.services.filter(s => s.limit > 0 && s.remaining !== 1_000_000).map(s => {
                  const reset = nowMs != null && nowMs >= state.quota!.resets_at;
                  return (
                    <div key={s.service} className="line k quota-daily">
                      <span>{s.service === 'soniox' ? 'Soniox' : 'OpenRouter'}</span>
                      <span className="num">{t('settings.quota_daily', reset ? 0 : s.used, reset ? s.limit : s.remaining)}</span>
                    </div>
                  );
                })}
                {state.left === null && (
                  <p className="k" style={{ margin: 0 }}>
                    {t('settings.quota_loading')}
                  </p>
                )}
              </>
            ) : (
              <div className="line" style={{ minHeight: 0 }}>
                <span className="grow k">{t('settings.quota_signin_tip')}</span>
              </div>
            )}
          </div>}

          <details className="quota-keys" open={keysOpen} onToggle={event => setKeysOpen(event.currentTarget.open)}>
            <summary>
              <Icon name="key" />
              {t('settings.own_keys')}
              <Icon name="chevron-down" className="disclosure" />
            </summary>
            <div className="k">{t('settings.own_keys_precedence')}</div>
            {state.keys.map(([service, from]) => {
              const effectiveFrom = from === 'Granted' && state.left !== null && !hasGrantedQuota(state, service, nowMs) ? 'Nowhere' : from;
              const badge = keyFromView(effectiveFrom);
              const inputVal = keyInputs[service] ?? '';
              const label =
                service === 'soniox'
                  ? t('key.soniox')
                  : service === 'openrouter'
                    ? t('key.openrouter')
                    : service;
              const displayName =
                service === 'soniox'
                  ? 'Soniox'
                  : service === 'openrouter'
                    ? 'OpenRouter'
                    : service;
              return (
                <form
                  key={service}
                  className="key-entry"
                  onSubmit={(e) => {
                    e.preventDefault();
                    const trimmed = inputVal.trim();
                    if (!trimmed) return;
                    onOwnKey(service, trimmed);
                    setKeyInputs((prev) => ({ ...prev, [service]: '' }));
                  }}
                >
                  <div className="key-provider">
                    {(service === 'openrouter' || service === 'soniox') && <ModelMark model={service} inline />}
                    <strong>{displayName}</strong>
                    <Tag tone={badge.tone === 'ok' ? 'ok' : 'neutral'}>{t(from === 'Granted' && state.left === null ? 'quota.waiting' : badge.labelKey)}</Tag>
                  </div>
                  <input
                    className="field"
                    type="password"
                    autoComplete="off"
                    aria-label={label}
                    placeholder={t('settings.key_placeholder')}
                    value={inputVal}
                    onChange={(e) =>
                      setKeyInputs((prev) => ({ ...prev, [service]: e.target.value }))
                    }
                  />
                  <Pill type="submit" disabled={!inputVal.trim()}>
                    {t('save')}
                  </Pill>
                  {from === 'Own' && (
                    <Pill quiet onClick={() => onOwnKey(service, null)}>
                      {t('remove')}
                    </Pill>
                  )}
                </form>
              );
            })}
          </details>
        </section>
      )}

      {(showAll || account) && state.me && (
        <section className="group signout-row">
          <span className="k">{state.rotation_unsaved ? t('recovery.tip') : t('settings.signout_hint')}</span>
          <InlineConfirm key={state.me} label={t('signout')} confirmLabel={t('confirm', t('signout'))} onConfirm={onSignOut} />
        </section>
      )}

      {(showAll || section === 'general') && (
        <>
          <section className="group preference-list">
            <div
              className={`preference-row${landingAnchor === 'language' ? ' setting-landing' : ''}`}
              data-setting-anchor="language"
            >
              <div>
                <h2 className="h">{t('settings.app_language')}</h2>
              </div>
              <Choice label={t('settings.app_language')} value={state.setup.language ?? ''}
                onChange={language => onSetup({ ...state.setup, language: language || null })}
                items={[{ value: '', label: t('lang.system') },
                  ...sortedLangs.map(code => ({ value: code, lang: code, label: langName(code, code) }))]}
              />
            </div>
            <div
              className={`preference-row${landingAnchor === 'appearance' ? ' setting-landing' : ''}`}
              data-setting-anchor="appearance"
            >
              <div>
                <h2 className="h">{t('settings.appearance')}</h2>
              </div>
              <Seg
                options={themeOptions}
                value={theme}
                ariaLabel={t('settings.appearance')}
                onChange={onThemeChange}
              />
            </div>
          </section>
          <section className="group preference-list">
            <div
              className={`preference-row${landingAnchor === 'quality' ? ' setting-landing' : ''}`}
              data-setting-anchor="quality"
            >
              <div>
                <h2 className="h">{t('quality.title')}</h2>
                <p className="k">{t('quality.tip', t(`quality.${state.setup.quality}.tip`))}</p>
              </div>
              <Seg
                options={qualityOptions}
                value={state.setup.quality}
                ariaLabel={t('quality.title')}
                onChange={(quality) => onSetup({ ...state.setup, quality })}
              />
            </div>
            <div
              className={`preference-row${landingAnchor === 'retention' ? ' setting-landing' : ''}`}
              data-setting-anchor="retention"
            >
              <div>
                <h2 className="h">{t('home.keep')}</h2>
                <p className="k">{t('keep.tip')}</p>
              </div>
              <Seg
                options={keepOptions}
                value={encodeKeep(pendingKeep !== undefined ? pendingKeep : state.setup.keep)}
                ariaLabel={t('home.keep')}
                onChange={(val) => {
                  const next = decodeKeep(val);
                  if (isRetentionShortened(state.setup.keep, next)) {
                    setPendingKeep(next);
                  } else {
                    setPendingKeep(undefined);
                    onSetup({ ...state.setup, keep: next });
                  }
                }}
              />
            </div>
            {pendingKeep !== undefined && (
              <div className="line keep-shorten-confirm" role="alert">
                <span className="grow k">{t('keep.shorten_confirm')}</span>
                <Pill quiet onClick={() => setPendingKeep(undefined)}>
                  {t('reader.cancel')}
                </Pill>
                <Pill
                  active
                  onClick={() => {
                    const next = pendingKeep;
                    setPendingKeep(undefined);
                    onSetup({ ...state.setup, keep: next });
                  }}
                >
                  {t('confirm', t('home.keep'))}
                </Pill>
              </div>
            )}
          </section>

          <section
            className={`group local-titles${landingAnchor === 'titles' ? ' setting-landing' : ''}`}
            data-setting-anchor="titles"
            aria-labelledby="local-titles-heading"
          >
            <h2 className="h" id="local-titles-heading">{t('titles.local')}</h2>
            {model === 'Unsupported' ? (
              <div className="line">{t('titles.unsupported')}</div>
            ) : (
              <>
                <div className="line">
                  <div className="title-model-name">
                    <span className="title-model-icon"><ModelMark model="qwen" /></span>
                    <div>
                      <div className="title-model-label">
                        <strong>{t('titles.model')}</strong>
                        {installed && <Tag tone="ok"><Icon name="check" size="s" />{t('titles.installed')}</Tag>}
                      </div>
                      <div className="k">
                        {installed ? t('titles.kept') : t('titles.source', Math.ceil(TITLE_MODEL_BYTES / MB))}
                      </div>
                    </div>
                  </div>
                  {installed && (
                    <InlineConfirm
                      label={t('titles.remove')}
                      confirmLabel={t('titles.confirm_remove')}
                      onConfirm={() => onTitleModel({ do: 'RemoveTitleModel' })}
                    />
                  )}
                  {model === 'Downloading' ? (
                    <Pill onClick={() => onTitleModel({ do: 'CancelTitleDownload' })}>
                      {t('reader.cancel')}
                    </Pill>
                  ) : !installed && (
                    <Button size="sm" onClick={() => onTitleModel({ do: 'DownloadTitleModel' })}>
                      <Icon name="download" size="s" />
                      {model === 'Failed' ? t('city.retry') : t('titles.download')}
                    </Button>
                  )}
                </div>
                {model === 'Downloading' && <TitleDownload bytes={state.title_download_bytes ?? 0} />}
                {model === 'Failed' && (
                  <div className="line title-model-error">
                    <span role="status">{t('titles.download_failed')}</span>
                    <InlineConfirm
                      label={t('titles.clear_files')}
                      confirmLabel={t('titles.confirm_remove')}
                      onConfirm={() => onTitleModel({ do: 'RemoveTitleModel' })}
                    />
                  </div>
                )}
                <div className="title-model-privacy">
                  <Icon name="lock" size="s" />
                  <span>{t('titles.privacy')}</span>
                  {!installed && <span>{t('titles.manual')}</span>}
                </div>
                {installed && (
                  <div className="line title-model-auto">
                    <span className="grow">{t('titles.automatic')}</span>
                    <Seg
                      options={onOffOptions}
                      value={model === 'Ready' ? 'on' : 'off'}
                      ariaLabel={t('titles.automatic')}
                      onChange={(value) => onTitleModel({ do: 'SetAutoTitles', enabled: value === 'on' })}
                    />
                  </div>
                )}
              </>
            )}
          </section>

        </>
      )}

      {showAll && (
        <>
          <section className="group">
            <h2 className="h">{t('knowledge.title')}</h2>
            <div className="card">
              <div className="line" style={{ minHeight: 0 }}>
                <span className="grow" style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
                  <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
                    <span style={{ fontSize: 14, fontWeight: 600 }}>{t('knowledge.title')}</span>
                    <Tag>{t('knowledge.topics_count', topicsCount)}</Tag>
                  </span>
                  <span className="k">{t('knowledge.send_notice')}</span>
                </span>
                <Pill onClick={onOpenKnowledge}>
                  {t('knowledge.open')}
                  <Icon name="chevron-right" size="s" />
                </Pill>
              </div>
            </div>
          </section>

          {onOpenCaptions && (
            <section className="group">
              <h2 className="h">{t('captions')}</h2>
              <div className="line">
                <span className="grow k">{t('captions.settings_tip')}</span>
                <Pill onClick={onOpenCaptions}>
                  {t('captions.settings')}
                  <Icon name="chevron-right" size="s" />
                </Pill>
              </div>
            </section>
          )}

          {onOpenOutbound && (
            <section className="group">
              <h2 className="h">{t('outbound.title')}</h2>
              <div className="line">
                <span className="grow k">{t('settings.outbound_tip')}</span>
                <Pill onClick={onOpenOutbound}>
                  {t('outbound.title')}
                  <Icon name="chevron-right" size="s" />
                </Pill>
              </div>
            </section>
          )}
        </>
      )}

      {(showAll || section === 'venue') && (
        <section
          className={`group venue-preferences${landingAnchor === 'venue' ? ' setting-landing' : ''}`}
          data-setting-anchor="venue"
        >
          {showAll && <h2 className="h">{t('settings.nav.venue')}</h2>}
          <div className="line">
            <span className="grow" style={{ fontWeight: 500 }}>
              {t('venue.enable')}
            </span>
            <Seg
              options={onOffOptions}
              disabled={recording}
              value={venueSetup.enabled ? 'on' : 'off'}
              ariaLabel={t('venue.enable')}
              onChange={(val) => {
                if (recording) return;
                const nextEnabled = val === 'on';
                if (!nextEnabled && state.venue.phase !== 'Off') {
                  void send({ do: 'VenueStop' });
                }
                onSetup({
                  ...state.setup,
                  venue: {
                    ...venueSetup,
                    enabled: nextEnabled,
                    tz_offset_min: -new Date().getTimezoneOffset(),
                  },
                });
              }}
            />
          </div>

          <form
            className="line"
            style={{ marginTop: 12 }}
            onSubmit={(e) => {
              e.preventDefault();
              const clean = venueCityValue.trim();
              if (!clean) return;
              setVenueCityDraft(null);
              onSetup({
                ...state.setup,
                venue: {
                  ...venueSetup,
                  city: clean,
                  tz_offset_min: -new Date().getTimezoneOffset(),
                },
              });
              onVenueSpaces(clean);
            }}
          >
            <span style={{ minWidth: 120, fontWeight: 500 }}>{t('venue.city')}</span>
            <input
              className="field grow"
              type="text"
              aria-label={t('venue.city')}
              placeholder={t('host.city_placeholder')}
              value={venueCityValue}
              onChange={(e) => setVenueCityDraft(e.target.value)}
            />
            <Pill type="submit" disabled={!venueCityValue.trim()}>
              {t('venue.load_spaces')}
            </Pill>
          </form>

          <div className="line" style={{ marginTop: 12 }}>
            <span style={{ minWidth: 120, fontWeight: 500 }}>{t('venue.space')}</span>
            <Choice label={t('venue.space')} value={venueSetup.space}
              placeholder={state.venue.spaces.length ? t('venue.space') : t('venue.space_none')}
              disabled={!state.venue.spaces.length}
              items={[
                ...(venueSetup.space && !state.venue.spaces.some(sp => sp.path === venueSetup.space)
                  ? [{ value: venueSetup.space, label: venueSetup.space_name || venueSetup.space }] : []),
                ...state.venue.spaces.map(sp => ({ value: sp.path, label: sp.place ? sp.name + ' · ' + sp.place : sp.name })),
              ]}
              onChange={path => {
                const found = state.venue.spaces.find(sp => sp.path === path);
                if (!found) return;
                onSetup({ ...state.setup, venue: { ...venueSetup, space: found.path, space_name: found.name } });
                onVenueSwitchSpace(found.path, found.name);
              }}
            />
          </div>

          <div className="line" style={{ marginTop: 12 }}>
            <span className="grow" style={{ fontWeight: 500 }}>
              {t('venue.quiet_hours')}
            </span>
            <Seg
              options={onOffOptions}
              value={venueSetup.quiet_hours_on ? 'on' : 'off'}
              ariaLabel={t('venue.quiet_hours')}
              onChange={(val) =>
                onSetup({
                  ...state.setup,
                  venue: {
                    ...venueSetup,
                    quiet_hours_on: val === 'on',
                    tz_offset_min: -new Date().getTimezoneOffset(),
                  },
                })
              }
            />
          </div>
          {venueSetup.quiet_hours_on && (
            <div className="line">
              <input
                className="field num"
                type="time"
                aria-label={t('venue.quiet_from')}
                value={minToTimeInput(venueSetup.quiet_start_min)}
                onChange={(e) =>
                  onSetup({
                    ...state.setup,
                    venue: {
                      ...venueSetup,
                      quiet_start_min: timeInputToMin(
                        e.target.value,
                        venueSetup.quiet_start_min,
                      ),
                      tz_offset_min: -new Date().getTimezoneOffset(),
                    },
                  })
                }
              />
              <span className="k">–</span>
              <input
                className="field num"
                type="time"
                aria-label={t('venue.quiet_to')}
                value={minToTimeInput(venueSetup.quiet_end_min)}
                onChange={(e) =>
                  onSetup({
                    ...state.setup,
                    venue: {
                      ...venueSetup,
                      quiet_end_min: timeInputToMin(e.target.value, venueSetup.quiet_end_min),
                      tz_offset_min: -new Date().getTimezoneOffset(),
                    },
                  })
                }
              />
            </div>
          )}

          <div className="line" style={{ marginTop: 12 }}>
            <span className="grow" style={{ fontWeight: 500 }}>
              {t('venue.live_captions')}
              <span className="k" style={{ display: 'block' }}>{t('privacy.soniox')}</span>
            </span>
            <Seg
              options={onOffOptions}
              value={cloudCaptions(state.setup, true) ? 'on' : 'off'}
              ariaLabel={t('venue.live_captions')}
              onChange={val => onSetup(setCloudCaptions(state.setup, val === 'on', true))}
            />
          </div>
        </section>
      )}

      {(showAll || section === 'system') && (
        <>
          <section
            className={`group${landingAnchor === 'updates' ? ' setting-landing' : ''}`}
            data-setting-anchor="updates"
          >
            <h2 className="h">{t('settings.version_title')}</h2>
            <VersionPanel state={state} recording={recording} importing={importing}
              onUpdate={onUpdate} onCheckUpdate={onCheckUpdate} />
          </section>

          <section
            className={`group${landingAnchor === 'telemetry' ? ' setting-landing' : ''}`}
            data-setting-anchor="telemetry"
          >
            <ErrorReporting
              t={t}
              enabled={state.setup.error_reporting !== false}
              change={(error_reporting) =>
                onSetup({
                  ...state.setup,
                  error_reporting,
                  telemetry_consent_v: TELEMETRY_CONSENT_VERSION,
                })
              }
            />
          </section>
          <details
            className={`group diagnostics-fold${landingAnchor === 'diagnostics' ? ' setting-landing' : ''}`}
            data-setting-anchor="diagnostics"
            open={showAll || landingAnchor === 'diagnostics' || state.diagnostics.is !== 'Idle'}
          >
            <summary>
              <Icon name="activity" />{t('settings.diagnostics')}
              <Icon name="chevron-down" className="disclosure" />
            </summary>
            <div className="line">
              <span className="grow k">{t('settings.diagnose_tip')}</span>
              <DiagnosticButton state={state.diagnostics} onExport={onDiagnose} />
              {onOpenFeedback && (
                <Pill onClick={onOpenFeedback}>
                  <Icon name="captions-wait" />
                  {t('feedback.open')}
                </Pill>
              )}
            </div>
            <DiagnosticResult state={state.diagnostics} />
          </details>
        </>
      )}
    </div>
  );
}

/** Bus-connected Settings page. */
export function SettingsPage({ section = 'all', nowMs, onGuide }: { onGuide?: () => void; section?: SettingsSection | 'all'; nowMs?: number }) {
  const state = useSource(stateSource);
  const session = useSource(sessionSource);
  const progress = useSource(progressSource);
  const theme = useSource(themeSource);
  const landingAnchor = useSource(settingLandingSource);
  useSource(langSource);
  const topicsQuery = useQuery({ view: 'Topics' });
  const topicsCount = Array.isArray(topicsQuery.data) ? topicsQuery.data.length : 0;

  if (!state) {
    return (
      <div className="page">
        <p className="k">{t('code.starting')}</p>
      </div>
    );
  }

  return (
    <SettingsView
      state={state}
      nowMs={nowMs}
      topicsCount={topicsCount}
      theme={theme}
      recording={session !== null}
      importing={progress.imports.length > 0 || progress.queued_imports > 0}
      section={section}
      landingAnchor={landingAnchor}
      onClearLanding={() => setSettingLanding(null)}
      onOpenIdentity={openIdentitySheet}
      onSignOut={() => void send({ do: 'SignOut' })}
      onRefreshQuota={() => void send({ do: 'RefreshQuota' })}
      onDiscardLocal={() => void send({ do: 'DiscardLocal' })}
      onCopyRotation={() => void send({ do: 'CopyRotation' })}
      onRotationSaved={() => void send({ do: 'RotationSaved' })}
      onOwnKey={(service, key) => void send({ do: 'OwnKey', service, key })}
      onSetup={(setup) => void send({ do: 'Setup', setup })}
      onThemeChange={setTheme}
      onGuide={onGuide}
      onOpenKnowledge={() => go({ page: 'knowledge' })}
      onDiagnose={() => void diagnose()}
      onOpenFeedback={openFeedbackDialog}
      onTitleModel={(command) => void send(command)}
      onCheckUpdate={() => void send({ do: 'CheckUpdate' })}
      onUpdate={() => void send({ do: 'Update' })}
      onOpenOutbound={() => go({ page: 'outbound' })}
      onOpenCaptions={() => go({ page: 'captions' })}
      onVenueSpaces={(address) => void send({ do: 'VenueSpaces', address })}
      onVenueSwitchSpace={(space, space_name) =>
        void send({ do: 'VenueSwitchSpace', space, space_name })
      }
    />
  );
}
