import { waveLevel } from '../bus/monitor';
import { recordingProblem } from './LiveControls';
import { VoiceWave, useFreshLevel, type WaveStage } from '../ds/VoiceWave';
import { useId, useMemo, useState, type ReactNode } from 'react';
import type { Progress } from '$proto/Progress';
import type { Session } from '$proto/Session';
import type { Setup } from '$proto/Setup';
import type { State } from '$proto/State';
import type { TopicSummary } from '$proto/TopicSummary';
import {
  checkQuota,
  go,
  importFiles,
  langName,
  levelSource,
  meterSource,
  openIdentitySheet,
  progressSource,
  send,
  sessionSource,
  setVenueSelected,
  stateSource,
  t,
  useQuery,
  useSource,
  venueSelectedSource,
  waterSource,
  word,
} from '../bus';
import { moveMenuFocus, useAnchoredMenu } from '../ds/useAnchoredMenu';
import { Icon } from '../ds/icons';
import { captionLimit } from '../bus/quota';
import { Button, Card, LanguagePickerMenu, Pill, Tag } from '../ds/primitives';
import '../captions/live100x.css';
import { AudioInputMenu } from './AudioInputMenu';
import { MAX_SELECTED_TOPICS } from './KnowledgePage';
import { cloudCaptions, MAX_CAPTION_COLUMNS, setCloudCaptions } from '../bus/captionSetup';

function keepLabel(keep: number | null): string {
  if (keep === null) return t('keep.always');
  if (keep === 0) return t('keep.written');
  return t('keep.days', keep);
}

type Panel = 'languages' | 'options';

function SetupPanel({ name, summary, open, onToggle, onEscape, onDismiss, children }: {
  name: Panel;
  summary: string;
  open: boolean;
  onToggle: () => void;
  onEscape: () => void;
  onDismiss: () => void;
  children: ReactNode;
}) {
  const id = useId();
  const wrap = useAnchoredMenu(open, onDismiss);
  const label = t(name === 'languages' ? 'setup.languages' : 'setup.options');
  return (
    <div ref={wrap} className="home-choice" onKeyDown={event => {
      if (event.key === 'ArrowDown' && event.target === event.currentTarget.firstElementChild) {
        event.preventDefault();
        if (!open) onToggle();
        else event.currentTarget.querySelector<HTMLButtonElement>('.setup button:not(:disabled)')?.focus();
        return;
      }
      if (!open || event.key !== 'Escape' || event.defaultPrevented || event.nativeEvent.isComposing || event.keyCode === 229) return;
      event.preventDefault();
      const target = event.currentTarget.querySelector<HTMLButtonElement>('.setup .add[aria-expanded=true]') ??
        event.currentTarget.querySelector('button');
      onEscape();
      target?.focus({ preventScroll: true });
    }}>
      <Pill className="home-choice-trigger"
        aria-label={label} title={label} aria-describedby={summary ? id : undefined} aria-expanded={open}
        aria-controls={open ? id + '-panel' : undefined}
        onClick={event => { event.currentTarget.focus({ preventScroll: true }); onToggle(); }}>
        <Icon name={name === 'languages' ? 'language' : 'sliders'} />
        <span className="home-choice-label">{label}</span>
        <span id={id} className="home-choice-value" title={summary}>{summary}</span>
        <Icon name="chevron-down" size="s" />
      </Pill>
      {open && <div id={id + '-panel'} className="setup anchored-menu" role="group" aria-label={label}>{children}</div>}
    </div>
  );
}

export type HomeViewProps = {
  state: State;
  nowMs?: number;
  session: Session | null;
  progress: Progress;
  topics?: readonly TopicSummary[];
  onStart: () => void;
  onStartVenue?: () => void;
  onSetup: (setup: Setup) => void;
  onImport: () => void;
  onHost?: () => void;
  onToggleVenue?: () => void;
  onSwitchVenueSpace?: (space: string, spaceName: string) => void;
  onOpenVenueSettings?: () => void;
  venueSelected?: boolean;
  onGoLive: () => void;
  onOpenSettings: () => void;
  onOpenQuota?: () => void;
  onSignIn?: () => void;
  onOpenKnowledge?: () => void;
  onRefreshDevices?: () => void;
};

function HomeInput({ session, phase }: { session: Session | null; phase: State['venue']['phase'] }) {
  const input = useSource(meterSource);
  const venueLevel = useSource(levelSource);
  const water = useSource(waterSource);
  const problem = session ? recordingProblem(water) : null;
  const paused = session ? session.status.is === 'Paused' : phase === 'Paused' || phase === 'Quiet' || phase === 'Off';
  const captured = session ? !paused && (input?.sampled ?? (input?.at ?? 0) > 0) : phase === 'Capturing';
  const enabled = session
    ? !paused && captured && !problem?.inputStopped
    : phase === 'Capturing' || phase === 'Armed';
  const fresh = useFreshLevel(session ? (input?.at ?? 0) : venueLevel, enabled);
  const stage: WaveStage = paused
    ? 'paused'
    : problem?.kind === 'audio'
      ? 'failed'
      : session
        ? !captured
          ? 'connecting'
          : 'recording'
        : phase === 'Armed' && !fresh
          ? 'connecting'
          : 'recording';
  const rawSub = session ? input?.subRms : venueLevel.sub_rms;
  const subLevels = useMemo(() => rawSub?.map(waveLevel), [rawSub]);
  return (
    <VoiceWave
      size="button"
      stage={stage}
      active={fresh}
      level={waveLevel(session ? (input?.rms ?? 0) : venueLevel.rms)}
      subLevels={subLevels}
    />
  );
}

/** Pure props Home screen (Main.dc.html): single primary Start button, next-recording setup, topics, import, 0.8 migration. */
export function HomeView({
  state,
  nowMs,
  session,
  progress,
  topics = [],
  onStart,
  onStartVenue,
  onSetup,
  onImport,
  onHost,
  onToggleVenue,
  onSwitchVenueSpace,
  onOpenVenueSettings,
  venueSelected = false,
  onGoLive,
  onOpenSettings,
  onOpenQuota,
  onSignIn,
  onOpenKnowledge,
  onRefreshDevices,
}: HomeViewProps) {
  const [panel, setPanel] = useState<Panel | 'audio' | null>(null);
  const [picker, setPicker] = useState<'spoken' | 'shown' | 'topics' | null>(null);
  const { setup, devices, languages, unmoved } = state;
  const recording = session !== null;
  const venueEnabled = setup.venue.enabled;
  const venueRunning = state.venue.phase !== 'Off';
  const isVenueMode = venueEnabled && venueSelected;
  const micBusy = recording || venueRunning;
  const activeSpacePath = state.venue.space || setup.venue.space;
  const primaryLabel = recording ? t('home.back_to_live') : venueRunning ? t('venue.back')
    : isVenueMode ? t('venue.start') : t('start');
  const key = state.keys.find(([service]) => service === 'soniox')?.[1] ?? 'Nowhere';
  const limit = captionLimit(state, nowMs);

  const activeSpoken = setup.spoken;
  const remainingSpoken = languages.filter((lang) => !activeSpoken.includes(lang));

  const activeShown = setup.shown.slice(0, MAX_CAPTION_COLUMNS);
  const cloudEnabled = cloudCaptions(setup, isVenueMode);
  const captionsBlocked = cloudEnabled && (key === 'Nowhere' || Boolean(limit));
  const spoken = activeSpoken.map(lang => langName(lang, lang)).join(' · ') || t('setup.spoken_auto');
  const shown = activeShown.map(lang => langName(lang, lang)).join(' · ');
  const languagesLabel = !cloudEnabled ? t('overview.off') : spoken === shown ? shown : `${spoken} → ${shown}`;
  const togglePanel = (next: Panel) => {
    setPicker(null);
    setPanel(prev => prev === next ? null : next);
  };
  const dismissPanel = () => {
    setPicker(null);
    setPanel(null);
  };
  const closePanel = () => {
    if (picker) setPicker(null);
    else setPanel(null);
  };
  const remainingShown = languages.filter((lang) => !activeShown.includes(lang));
  const shownAtCap = activeShown.length >= MAX_CAPTION_COLUMNS;

  const removeSpoken = (lang: string) => {
    onSetup({ ...setup, spoken: activeSpoken.filter((x) => x !== lang) });
  };

  const addSpoken = (lang: string) => {
    if (activeSpoken.includes(lang)) return;
    onSetup({ ...setup, spoken: [...activeSpoken, lang] });
    setPicker(null);
  };

  const removeShown = (lang: string) => {
    if (activeShown.length <= 1) return;
    onSetup({ ...setup, shown: activeShown.filter((x) => x !== lang) });
  };

  const addShown = (lang: string) => {
    if (shownAtCap || activeShown.includes(lang)) return;
    onSetup({ ...setup, shown: [...activeShown, lang] });
    setPicker(null);
  };

  const selectedTopics = setup.topics ?? [];
  const topicsAtCap = selectedTopics.length >= MAX_SELECTED_TOPICS;
  const topicById = new Map(topics.map((item) => [item.id, item]));
  const topicLabel = (id: string) => topicById.get(id)?.name || id.slice(0, 8);
  const optionsLabel = selectedTopics.length === 0 ? (isVenueMode ? '' : keepLabel(setup.keep)) : selectedTopics.length === 1
    ? topicLabel(selectedTopics[0]) : `${topicLabel(selectedTopics[0])} +${selectedTopics.length - 1}`;
  const availableTopics = topics.filter((item) => !item.pinned && !selectedTopics.includes(item.id));
  const alwaysHasTerms = topics.some((item) => item.pinned && item.terms_count > 0);

  const removeTopic = (topicId: string) => {
    onSetup({ ...setup, topics: selectedTopics.filter((id) => id !== topicId) });
  };

  const addTopic = (topicId: string) => {
    if (topicsAtCap || selectedTopics.includes(topicId)) return;
    onSetup({ ...setup, topics: [...selectedTopics, topicId] });
    setPicker(null);
  };

  const moveOld = progress.move_old;
  const movePct = moveOld && moveOld.of > 0 ? Math.min(100, Math.round((moveOld.done / moveOld.of) * 100)) : 0;

  return (
    <section className="stage home-stage">
      <div className="home-record">
        <button
          type="button"
          className="rec"
          aria-label={primaryLabel}
          disabled={!recording && venueRunning && !onToggleVenue}
          onClick={recording ? onGoLive : venueRunning ? onToggleVenue
            : isVenueMode && onStartVenue ? onStartVenue : onStart}
        >
          {micBusy ? <HomeInput session={session} phase={state.venue.phase} />
            : <VoiceWave size="button" artwork />}
        </button>
      </div>
      <div className="stage-t">{primaryLabel}</div>
      {!micBusy && (!captionsBlocked || isVenueMode) && (
        <div className="home-data-use" aria-live="polite">
          {isVenueMode && setup.venue.city && <div>{t('venue.upload_notice', setup.venue.city)}</div>}
          {cloudEnabled ? <div>{t('privacy.soniox')}</div> : !isVenueMode && <div>{t('privacy.record_only')}</div>}
          {isVenueMode && !setup.venue.city && <div>{word('code', 'city.none')}</div>}
        </div>
      )}

      {!recording && captionsBlocked && (
        <div className="home-key-guard">
          <span className="home-key-guard-text">
            <Icon name="alert" size="s" />
            {t(limit === 'daily' ? 'code.captions.quota.daily' : limit ? 'code.captions.quota' : 'code.captions.no_key')}
          </span>
          <Button
            size="sm"
            className="home-key-guard-btn"
            onClick={() => {
              if (state.me) {
                if (onOpenQuota) onOpenQuota();
                else onOpenSettings();
              } else if (onSignIn) {
                onSignIn();
              } else {
                openIdentitySheet('ask');
              }
            }}
          >
            {limit ? t('quota.check') : state.me ? t('nav.settings') : t('signin')}
          </Button>
        </div>
      )}

      <div className="home-choices">
        <SetupPanel name="languages" summary={languagesLabel} open={panel === 'languages'}
          onToggle={() => togglePanel('languages')} onEscape={closePanel} onDismiss={dismissPanel}>
          {captionsBlocked && !isVenueMode && <div className="home-data-use">{t('privacy.soniox')}</div>}
          <span className="set-k">{t('privacy.cloud')}</span>
          <div className="set-v">
            <Pill active={cloudEnabled} aria-label={t('privacy.cloud')} aria-pressed={cloudEnabled} disabled={micBusy}
              onClick={() => {
                setPicker(null);
                onSetup(setCloudCaptions(setup, !cloudEnabled, isVenueMode));
              }}>
              {t(cloudEnabled ? 'venue.on' : 'venue.off')}
            </Pill>
          </div>
          {cloudEnabled && (
            <>
              <span className="set-k">{t('setup.spoken')}</span>
              <div className="set-v">
                {activeSpoken.length === 0 ? (
                  <span className="tag">
                    {t('setup.spoken_auto')}
                  </span>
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
                    aria-expanded={picker === 'spoken'}
                    onClick={() => setPicker((prev) => (prev === 'spoken' ? null : 'spoken'))}
                  >
                    <Icon name="plus" size="s" />
                  </Pill>
                )}
                {picker === 'spoken' && remainingSpoken.length > 0 && (
                  <LanguagePickerMenu
                    items={remainingSpoken.map((code) => ({
                      code,
                      nativeName: langName(code, code),
                      localizedName: langName(code),
                    }))}
                    searchLabel={t('setup.spoken')}
                    onSelect={addSpoken}
                    onClose={() => setPicker(null)}
                  />
                )}
              </div>

              <span className="set-k">{t('setup.shown')}</span>
              <div className="set-v">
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
                    aria-expanded={picker === 'shown'}
                    onClick={() => setPicker((prev) => (prev === 'shown' ? null : 'shown'))}
                  >
                    <Icon name="plus" size="s" />
                  </Pill>
                )}
                {shownAtCap && <span className="k">{t('code.captions.columns')}</span>}
                {picker === 'shown' && !shownAtCap && (
                  <LanguagePickerMenu
                    items={remainingShown.map((code) => ({
                      code,
                      nativeName: langName(code, code),
                      localizedName: langName(code),
                    }))}
                    searchLabel={t('setup.shown')}
                    onSelect={addShown}
                    onClose={() => setPicker(null)}
                  />
                )}
              </div>
            </>
          )}
        </SetupPanel>

        <AudioInputMenu showLabel setup={setup} devices={devices}
          systemAudio={state.system_audio} onSetup={onSetup}
          onRefreshDevices={onRefreshDevices} open={panel === 'audio'}
          onOpenChange={open => { setPicker(null); setPanel(open ? 'audio' : null); }} />

        <SetupPanel name="options" summary={optionsLabel} open={panel === 'options'}
          onToggle={() => togglePanel('options')} onEscape={closePanel} onDismiss={dismissPanel}>
          <span className="set-k">{t('setup.topics')}</span>
          <div className="set-v">
            {selectedTopics.map((topicId) => {
              const summary = topicById.get(topicId);
              const label = summary?.name || topicId.slice(0, 8);
              return (
                <Pill
                  key={topicId}
                  active
                  aria-label={t('remove.one', label)}
                  onClick={() => removeTopic(topicId)}
                >
                  {label}
                  <Icon name="x" size="s" />
                </Pill>
              );
            })}
            <Pill
              add
              aria-label={t('setup.topics_add')}
              aria-expanded={picker === 'topics'}
              onClick={event => {
                event.currentTarget.focus({ preventScroll: true });
                setPicker((prev) => (prev === 'topics' ? null : 'topics'));
              }}
              onKeyDown={event => {
                if (picker === 'topics' && event.key === 'ArrowDown') {
                  event.preventDefault();
                  event.currentTarget.parentElement?.querySelector<HTMLButtonElement>('[role=menuitem]')?.focus();
                }
              }}
            >
              <Icon name="plus" size="s" />
            </Pill>
            {topicsAtCap && <span className="k">{t('setup.topics_limit', MAX_SELECTED_TOPICS)}</span>}
            {picker === 'topics' && (
              <div className="pop menu" role="menu" onKeyDown={moveMenuFocus}>
                {!topicsAtCap && availableTopics.length > 0 ? (
                  availableTopics.map((item) => (
                    <button
                      key={item.id}
                      type="button"
                      role="menuitem"
                      className="menu-i"
                      onClick={event => {
                        event.currentTarget.closest('.set-v')?.querySelector<HTMLButtonElement>('button.add')?.focus({ preventScroll: true });
                        addTopic(item.id);
                      }}
                    >
                      <span>{item.name}</span>
                      <span className="k num" style={{ marginLeft: 'auto' }}>
                        {item.terms_count}
                      </span>
                    </button>
                  ))
                ) : (
                  <span className="k" style={{ padding: '6px 10px' }}>
                    {topicsAtCap ? t('setup.topics_limit', MAX_SELECTED_TOPICS) : t('setup.topics_empty')}
                  </span>
                )}
                {onOpenKnowledge && (
                  <>
                    <hr />
                    <button
                      type="button"
                      role="menuitem"
                      className="menu-i"
                      onClick={() => {
                        setPicker(null);
                        onOpenKnowledge();
                      }}
                    >
                      <Icon name="book" size="s" />
                      {t('knowledge.manage')}
                    </button>
                  </>
                )}
              </div>
            )}
            {alwaysHasTerms && (
              <span className="k" style={{ width: '100%' }}>
                {t('knowledge.always_hint')}
              </span>
            )}
          </div>
          {!isVenueMode && (
            <>
              <span className="set-k">{t('home.keep')}</span>
              <div className="set-v">
                <Pill quiet onClick={onOpenSettings}>
                  {keepLabel(setup.keep)}
                  <Icon name="chevron-right" size="s" />
                </Pill>
              </div>
            </>
          )}
        </SetupPanel>

        {isVenueMode && (
          <div className="setup">
            <span className="set-k">{t('venue.space')}</span>
            <div className="set-v">
              {state.venue.spaces.map((sp) => {
                const selected = sp.path === activeSpacePath;
                return (
                  <Pill
                    key={sp.path}
                    active={selected}
                    aria-pressed={selected}
                    onClick={() => {
                      onSetup({
                        ...setup,
                        venue: {
                          ...setup.venue,
                          space: sp.path,
                          space_name: sp.name,
                        },
                      });
                      onSwitchVenueSpace?.(sp.path, sp.name);
                    }}
                  >
                    {sp.name}
                  </Pill>
                );
              })}
              <Pill
                quiet
                aria-label={t('settings.nav.venue')}
                onClick={onOpenVenueSettings ?? onOpenSettings}
              >
                <Icon name="settings" size="s" />
                {state.venue.spaces.length === 0 && <span>{t('venue.load_spaces')}</span>}
              </Pill>
            </div>
          </div>
        )}
      </div>

      <div className="stage-foot">
        <Pill quiet onClick={onImport}>
          <Icon name="import-audio" />
          {t('import')}
        </Pill>
        <div className="stage-foot-end">
          {venueEnabled && onToggleVenue && (
            <Pill
              quiet={!isVenueMode && !venueRunning}
              active={isVenueMode || venueRunning}
              aria-pressed={venueRunning ? undefined : isVenueMode}
              disabled={recording}
              onClick={onToggleVenue}
            >
              {venueRunning ? (
                <span className={`dot${state.venue.phase === 'Capturing' ? ' live' : ''}`} />
              ) : (
                <Icon name="location" size="s" />
              )}
              {venueRunning ? t('venue.back') : t('venue.entry')}
            </Pill>
          )}
          {onHost && (
            <Pill quiet disabled={micBusy} onClick={onHost}>
              <Icon name="broadcast" />
              {t('host.entry')}
            </Pill>
          )}
        </div>
      </div>

      {(moveOld || unmoved.length > 0) && (
        <Card className="migration-card">
          {moveOld && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8, minWidth: 320 }}>
              <div className="line" style={{ minHeight: 24 }}>
                <span className="k">{word('step code', moveOld.step)}</span>
                <span className="spacer" />
                <span className="k num">
                  {moveOld.done} / {moveOld.of}
                </span>
              </div>
              <span className="bar">
                <i style={{ width: `${movePct}%` }} />
              </span>
            </div>
          )}
          {unmoved.length > 0 && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 6, marginTop: moveOld ? 12 : 0 }}>
              {unmoved.map(([title, code], idx) => (
                <div key={`${title}:${code}:${idx}`} className="line" style={{ minHeight: 24 }}>
                  <Tag tone="warn">{t('unmoved')}</Tag>
                  <span className="read">{title || t('untitled')}</span>
                  <span className="k">{word('code', code)}</span>
                </div>
              ))}
            </div>
          )}
        </Card>
      )}
    </section>
  );
}

/** Bus-connected HomePage container. */
export function HomePage({ nowMs }: { nowMs?: number }) {
  const state = useSource(stateSource);
  const session = useSource(sessionSource);
  const progress = useSource(progressSource);
  const venueSelected = useSource(venueSelectedSource);
  const topicsQuery = useQuery({ view: 'Topics' });

  if (!state) {
    return (
      <section className="stage">
        <p className="k">{t('code.starting')}</p>
      </section>
    );
  }

  return (
    <HomeView
      state={state}
      nowMs={nowMs}
      session={session}
      progress={progress}
      topics={Array.isArray(topicsQuery.data) ? topicsQuery.data : []}
      venueSelected={state.setup.venue.enabled && venueSelected}
      onStart={() => void send({ do: 'Start' })}
      onStartVenue={() => {
        if (!state.me) {
          openIdentitySheet('ask');
          return;
        }
        const hasCity = Boolean(state.setup.venue.city.trim());
        const hasSpace = Boolean(state.setup.venue.space.trim() || state.venue.space.trim());
        if (!hasCity || !hasSpace) {
          void send({ do: 'VenueStart' });
          return;
        }
        void send({ do: 'VenueStart' });
        go({ page: 'venue' });
      }}
      onSetup={(setup) => void send({ do: 'Setup', setup })}
      onImport={() => {
        void importFiles();
      }}
      onToggleVenue={() => {
        if (state.venue.phase !== 'Off') {
          go({ page: 'venue' });
          return;
        }
        setVenueSelected(!venueSelected);
      }}
      onSwitchVenueSpace={(space, space_name) =>
        void send({ do: 'VenueSwitchSpace', space, space_name })
      }
      onOpenVenueSettings={() => go({ page: 'settings', section: 'venue' })}
      onHost={() => {
        if (!state.me) {
          openIdentitySheet('ask');
        } else {
          go({ page: 'host' });
        }
      }}
      onGoLive={() => go({ page: 'live' })}
      onOpenSettings={() => go({ page: 'settings', section: 'general' })}
      onOpenQuota={checkQuota}
      onSignIn={() => openIdentitySheet('ask')}
      onOpenKnowledge={() => go({ page: 'knowledge' })}
      onRefreshDevices={() => void send({ do: 'RefreshDevices' })}
    />
  );
}
