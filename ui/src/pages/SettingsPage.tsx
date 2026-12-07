import { useMemo, useState } from 'react';
import type { Quality } from '$proto/Quality';
import type { Quota } from '$proto/Quota';
import type { ServiceQuota } from '$proto/ServiceQuota';
import type { Setup } from '$proto/Setup';
import type { State } from '$proto/State';
import {
  LANGS,
  type SettingsSection,
  type ThemePref,
  clock,
  diagnose,
  go,
  langName,
  langSource,
  openIdentitySheet,
  overlaySource,
  send,
  sessionSource,
  setOverlay,
  setTheme,
  shortDid,
  stateSource,
  t,
  themeSource,
  useQuery,
  useSource,
} from '../bus';
import { Icon } from '../ds/icons';
import { Button, InlineConfirm, Pill, Seg, Tag, type SegOption } from '../ds/primitives';
import { keyFromView } from '../ds/stateView';

/** All four audio retention policies exposed by Settings (null = forever, 30d, 7d, 0 = delete after refined). */
export const KEEP_OPTIONS: readonly (number | null)[] = [null, 30, 7, 0];

const QUALITY_OPTIONS: readonly Quality[] = ['Meeting', 'Podcast', 'Master'];

const LIVE_MICROS_PER_LANE_SECOND = 50;

/** Maps selected caption languages to concurrent Soniox stream lanes (1 for 1–2 langs, 3 for 3–4 langs). */
export function captionLanesFor(shown: readonly string[]): 1 | 3 {
  return Math.min(4, shown.length) >= 3 ? 3 : 1;
}

/** Converts remaining micro-dollar balance into remaining live-caption milliseconds at current lane count. */
export function quotaRemainingMs(leftMicros: number, shown: readonly string[]): number {
  const rate = LIVE_MICROS_PER_LANE_SECOND * captionLanesFor(shown);
  return Math.floor(Math.max(0, leftMicros) / rate) * 1000;
}

/** Pure helper returning remaining percentage clamped to 0..100 for daily quota bars. */
export function quotaPercent(remaining: number, limit: number): number {
  if (limit <= 0) return 0;
  return Math.min(100, Math.max(0, Math.round((remaining / limit) * 100)));
}

/** Pure helper extracting one service's daily quota entry from a Quota snapshot. */
export function findServiceQuota(
  quota: Quota | null,
  service: 'soniox' | 'openrouter',
): ServiceQuota | null {
  return quota?.services.find((s) => s.service === service) ?? null;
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

function sectionTitle(section: SettingsSection | 'all'): string {
  switch (section) {
    case 'account':
      return t('s.identity');
    case 'quota':
      return t('settings.quota_section');
    case 'general':
      return t('settings.nav.general');
    case 'system':
      return t('settings.nav.system');
    case 'all':
      return t('nav.settings');
  }
}

export type SettingsViewProps = {
  state: State;
  topicsCount: number;
  theme: ThemePref;
  overlayOpen: boolean;
  recording: boolean;
  section?: SettingsSection | 'all';
  onOpenIdentity: (step: 'ask' | 'login' | 'create' | 'recover') => void;
  onSignOut: () => void;
  onRefreshQuota: () => void;
  onDiscardLocal: () => void;
  onCopyRotation: () => void;
  onRotationSaved: () => void;
  onOwnKey: (service: string, key: string | null) => void;
  onSetup: (setup: Setup) => void;
  onThemeChange: (pref: ThemePref) => void;
  onOpenKnowledge: () => void;
  onDiagnose: () => void;
  onToggleOverlay: () => void;
  onCheckUpdate?: () => void;
  onUpdate: () => void;
  onOpenOutbound?: () => void;
  onOpenCaptions?: () => void;
};

/** Pure presentational Settings page supporting focused category sections or full standalone view. */
export function SettingsView({
  state,
  topicsCount,
  theme,
  overlayOpen,
  recording,
  section = 'all',
  onOpenIdentity,
  onSignOut,
  onRefreshQuota,
  onDiscardLocal,
  onCopyRotation,
  onRotationSaved,
  onOwnKey,
  onSetup,
  onThemeChange,
  onOpenKnowledge,
  onDiagnose,
  onToggleOverlay,
  onCheckUpdate = () => {},
  onUpdate,
  onOpenOutbound,
  onOpenCaptions,
}: SettingsViewProps) {
  const [keyInputs, setKeyInputs] = useState<Record<string, string>>({});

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

  const sortedLangs = useMemo(() => [...LANGS].sort(), []);
  const showAdoptBanner =
    state.me !== null && state.local_shelf.adopted && state.local_shelf.recordings > 0;

  const quotaServices: readonly { id: 'soniox' | 'openrouter'; label: string }[] = [
    { id: 'soniox', label: t('settings.quota_service_soniox') },
    { id: 'openrouter', label: t('settings.quota_service_openrouter') },
  ];

  const showAll = section === 'all';
  const readyVersion =
    state.update ??
    (state.update_status.is === 'Ready' ? state.update_status.version : null);
  const updateBusy =
    state.update_status.is === 'Checking' || state.update_status.is === 'Downloading';

  return (
    <div className="page">
      <h1 className="page-t">{sectionTitle(section)}</h1>

      {(showAll || section === 'account') && (
        <section className="group">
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
              <Pill onClick={onSignOut}>{t('signout')}</Pill>
            </div>
          ) : (
            <div className="line">
              <Tag>{t('identity.local')}</Tag>
              <span className="spacer" />
              <Pill onClick={() => onOpenIdentity('login')}>{t('signin')}</Pill>
              <Pill onClick={() => onOpenIdentity('create')}>{t('identity.ask.create')}</Pill>
              <Pill quiet onClick={() => onOpenIdentity('recover')}>
                {t('identity.recover.submit')}
              </Pill>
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
                disabled={recording}
              />
            </div>
          )}
        </section>
      )}

      {(showAll || section === 'quota') && (
        <section className="group">
          {showAll && <h2 className="h">{t('settings.quota_section')}</h2>}

          <div className="card quota-card">
            {state.me ? (
              <>
                <div className="line" style={{ minHeight: 0 }}>
                  <span style={{ fontSize: 14, fontWeight: 600 }}>
                    {t('settings.quota_community')}
                  </span>
                  <Tag>{t('settings.quota_resets_monthly')}</Tag>
                  {state.left !== null && (
                    <Tag>{t('settings.quota_lanes', captionLanesFor(state.setup.shown))}</Tag>
                  )}
                  <span className="spacer" />
                  {state.left !== null && (
                    <span className="k num">
                      {t('left', clock(quotaRemainingMs(state.left, state.setup.shown)))}
                    </span>
                  )}
                  {state.left === 0 && <Tag tone="warn">{t('code.quota')}</Tag>}
                  <Pill onClick={onRefreshQuota}>{t('settings.quota_refresh')}</Pill>
                </div>

                {state.quota ? (
                  <div className="quota-grid">
                    {quotaServices.map(({ id, label }) => {
                      const sq = findServiceQuota(state.quota, id);
                      const remaining = sq?.remaining ?? 0;
                      const limit = sq?.limit ?? 0;
                      const pct = quotaPercent(remaining, limit);
                      const exhausted = limit > 0 && remaining === 0;
                      return (
                        <div key={id} className="quota-row">
                          <span className="k">{label}</span>
                          <span className="bar">
                            <i className={exhausted ? 'warn' : undefined} style={{ width: `${pct}%` }} />
                          </span>
                          <span className="k quota-count">
                            <span className="num">
                              {t('settings.quota_remaining_today', remaining, limit)}
                            </span>
                            {exhausted && <Tag tone="warn">{t('settings.quota_exhausted')}</Tag>}
                          </span>
                        </div>
                      );
                    })}
                  </div>
                ) : state.left === null ? (
                  <p className="k" style={{ margin: 0 }}>
                    {t('settings.quota_loading')}
                  </p>
                ) : null}
              </>
            ) : (
              <div className="line" style={{ minHeight: 0 }}>
                <span className="grow k">{t('settings.quota_signin_tip')}</span>
                <Pill onClick={() => onOpenIdentity('ask')}>{t('signin')}</Pill>
              </div>
            )}
          </div>

          <div className="line" style={{ marginTop: 16 }}>
            <span className="k">{t('settings.own_keys')}</span>
            <Tag>{t('settings.own_keys_precedence')}</Tag>
          </div>

          {state.keys.map(([service, from]) => {
            const badge = keyFromView(from);
            const grantedExhausted = from === 'Granted' && state.me !== null && state.left === 0;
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
                className="line"
                onSubmit={(e) => {
                  e.preventDefault();
                  const trimmed = inputVal.trim();
                  if (!trimmed) return;
                  onOwnKey(service, trimmed);
                  setKeyInputs((prev) => ({ ...prev, [service]: '' }));
                }}
              >
                <span style={{ width: 96, fontWeight: 500 }}>{displayName}</span>
                {grantedExhausted ? (
                  <Tag tone="warn">{t('code.quota')}</Tag>
                ) : (
                  <Tag tone={badge.tone === 'ok' ? 'ok' : 'neutral'}>{t(badge.labelKey)}</Tag>
                )}
                <span className="spacer" />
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
                  style={{ width: 176 }}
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
        </section>
      )}

      {(showAll || section === 'general') && (
        <>
          <section className="group">
            <h2 className="h">{t('s.language')}</h2>
            <div className="line">
              <select
                className="field"
                aria-label={t('s.language')}
                value={state.setup.language ?? ''}
                onChange={(e) =>
                  onSetup({
                    ...state.setup,
                    language: e.target.value === '' ? null : e.target.value,
                  })
                }
              >
                <option value="">{t('lang.system')}</option>
                {sortedLangs.map((code) => (
                  <option key={code} value={code}>
                    {langName(code, code)}
                  </option>
                ))}
              </select>
            </div>

            <h2 className="h" style={{ marginTop: 18 }}>
              {t('settings.appearance')}
            </h2>
            <div className="line">
              <Seg
                options={themeOptions}
                value={theme}
                ariaLabel={t('settings.appearance')}
                onChange={onThemeChange}
              />
            </div>
          </section>

          <section className="group">
            <h2 className="h">{t('quality.title')}</h2>
            <div className="line">
              <Seg
                options={qualityOptions}
                value={state.setup.quality}
                ariaLabel={t('quality.title')}
                onChange={(quality) => onSetup({ ...state.setup, quality })}
              />
            </div>
            <p className="k" style={{ marginTop: 8 }}>
              {t('quality.tip', t(`quality.${state.setup.quality}.tip`))}
            </p>
          </section>

          <section className="group">
            <h2 className="h">{t('home.keep')}</h2>
            <div className="line">
              <Seg
                options={keepOptions}
                value={encodeKeep(state.setup.keep)}
                ariaLabel={t('home.keep')}
                onChange={(val) => onSetup({ ...state.setup, keep: decodeKeep(val) })}
              />
            </div>
            <p className="k" style={{ marginTop: 8 }}>
              {t('keep.tip')}
            </p>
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

      {(showAll || section === 'system') && (
        <>
          <section className="group">
            <h2 className="h">{t('settings.version_title')}</h2>
            <div className="line">
              <span className="grow" style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
                <span className="num" style={{ fontWeight: 500 }}>
                  {t('settings.current_version', state.version ? `v${state.version}` : '—')}
                </span>
                {readyVersion ? (
                  <span className="k">
                    {recording
                      ? t('settings.update_recording_wait', readyVersion)
                      : t('settings.update_ready', readyVersion)}
                  </span>
                ) : state.update_status.is === 'Downloading' ? (
                  <span className="k">
                    {t('settings.update_downloading', state.update_status.version)}
                  </span>
                ) : state.update_status.is === 'Checking' ? (
                  <span className="k">{t('settings.update_checking')}</span>
                ) : state.update_status.is === 'UpToDate' ? (
                  <span className="k">{t('settings.update_up_to_date')}</span>
                ) : state.update_status.is === 'Failed' ? (
                  <span className="k">{t('settings.update_failed')}</span>
                ) : null}
              </span>
              {readyVersion ? (
                <Button disabled={recording} onClick={onUpdate}>
                  {t('update')}
                </Button>
              ) : (
                <Pill disabled={updateBusy} onClick={onCheckUpdate}>
                  {updateBusy ? t('settings.update_checking') : t('settings.check_update')}
                </Pill>
              )}
            </div>
          </section>

          <section className="group">
            <h2 className="h">{t('settings.diagnostics')}</h2>
            <div className="line">
              <span className="grow k">{t('settings.diagnose_tip')}</span>
              <Pill onClick={onDiagnose}>{t('diagnose')}</Pill>
            </div>
            <div className="line">
              <span className="grow">{t('settings.overlay_toggle')}</span>
              <Pill active={overlayOpen} aria-pressed={overlayOpen} onClick={onToggleOverlay}>
                {overlayOpen ? t('settings.overlay_on') : t('settings.overlay_off')}
              </Pill>
            </div>
          </section>
        </>
      )}
    </div>
  );
}

/** Bus-connected Settings page. */
export function SettingsPage({ section = 'all' }: { section?: SettingsSection | 'all' }) {
  const state = useSource(stateSource);
  const session = useSource(sessionSource);
  const theme = useSource(themeSource);
  const overlayOpen = useSource(overlaySource);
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
      topicsCount={topicsCount}
      theme={theme}
      overlayOpen={overlayOpen}
      recording={session !== null}
      section={section}
      onOpenIdentity={openIdentitySheet}
      onSignOut={() => void send({ do: 'SignOut' })}
      onRefreshQuota={() => void send({ do: 'RefreshQuota' })}
      onDiscardLocal={() => void send({ do: 'DiscardLocal' })}
      onCopyRotation={() => void send({ do: 'CopyRotation' })}
      onRotationSaved={() => void send({ do: 'RotationSaved' })}
      onOwnKey={(service, key) => void send({ do: 'OwnKey', service, key })}
      onSetup={(setup) => void send({ do: 'Setup', setup })}
      onThemeChange={setTheme}
      onOpenKnowledge={() => go({ page: 'knowledge' })}
      onDiagnose={() => void diagnose()}
      onToggleOverlay={() => setOverlay(!overlayOpen)}
      onCheckUpdate={() => void send({ do: 'CheckUpdate' })}
      onUpdate={() => void send({ do: 'Update' })}
      onOpenOutbound={() => go({ page: 'outbound' })}
      onOpenCaptions={() => go({ page: 'captions' })}
    />
  );
}
