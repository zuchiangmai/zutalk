import { Dialog } from '@base-ui/react/dialog';
import { levelBarHeights, QUIET_RMS, LEVEL_BARS_COUNT } from '../bus/monitor';
import { levelSource } from '../bus/channel';
import { previewFor } from './previewSample';
import { ErrorReporting } from './ErrorReporting';
import { IconUser, IconCheck, IconMicrophone, IconSubtitles } from '@tabler/icons-react';
import { useEffect, useRef, useState } from 'react';
import type { Setup } from '$proto/Setup';
import type { State } from '$proto/State';
import { go, microphoneSettings, openIdentitySheet, resolvedThemeSource, send, useSource } from '../bus';
import { LANGS, langName, system, wordsIn, type Key } from '../bus/words';
import { cloudCaptions, MAX_CAPTION_COLUMNS, setCloudCaptions } from '../bus/captionSetup';
import { identitySheetSource } from '../bus/identity';
import { Button, Pill } from '../ds/primitives';
import { applyAudioInputChoice, buildAudioInputChoices } from './AudioInputMenu';

const marker = 'zutalk.guide.v1';

export function guideSeen() {
  try {
    return localStorage.getItem(marker) === 'done';
  } catch {
    return false;
  }
}

export function rememberGuide() {
  try {
    localStorage.setItem(marker, 'done');
  } catch {
    return;
  }
}

type Props = {
  state: State;
  fresh: boolean;
  dismiss: () => void;
  save: (setup: Setup) => Promise<boolean>;
};

/** Keeps choices local until the final confirmation, including the guide's own language. */
export function GettingStarted({ state, fresh, dismiss, save }: Props) {
  const theme = useSource(resolvedThemeSource);
  const identity = useSource(identitySheetSource);
  const [index, step] = useState(0);
  const [heard, setHeard] = useState(false);
  const [checked, setChecked] = useState(false);
  const panel = useRef<HTMLDivElement>(null);
  const [query, search] = useState('');
  const [credentials, updateKeys] = useState<Record<string, string>>({});
  const [writing, setWriting] = useState<string | null>(null);
  const [keyError, setKeyError] = useState(false);
  const [draft, edit] = useState(() => (fresh ? setCloudCaptions(state.setup, false) : state.setup));
  const [pending, setPending] = useState(false);
  const [failed, setFailed] = useState(false);
  const saving = useRef(false);
  const language = draft.language ?? system;
  const t = (key: Key, ...args: (string | number)[]) => wordsIn(language, key, ...args);
  const cloud = cloudCaptions(draft);
  const { microphones, computerModes } = buildAudioInputChoices(draft, state.devices, t);
  const devices = [...microphones, ...computerModes];
  const device = devices.find((item) => item.active);
  const own = state.keys.some(([service, source]) => service === 'soniox' && source === 'Own');
  const account = state.handle
    ? '@' + state.handle
    : state.me
      ? t('code.id.signed_in')
      : own
        ? t('from.Own')
        : t('identity.local');
  const steps = [
    [t('settings.app_language'), draft.language ? langName(language, language) : t('lang.system')],
    [t('device'), device?.label],
    [
      t('setup.shown'),
      cloud ? draft.shown.map((code) => langName(code, language)).join(' · ') : t('privacy.record_only'),
    ],
    [t('settings.account_group') + ' · ' + t('settings.own_keys'), account],
  ];
  const pages = cloud ? [0, 1, 2, 3, 4] : [0, 1, 2, 4];
  const at = pages.indexOf(index);
  const unsaved = Object.values(credentials).some((value) => value.trim());
  const blocked = pending || Boolean(writing);
  const choose = (n: number) => {
    search('');
    step(n);
    if (panel.current) panel.current.scrollTop = 0;
  };

  async function saveKey(service: string) {
    const key = credentials[service]?.trim();
    if (!key || blocked) return;
    setWriting(service);
    setKeyError(false);
    updateKeys((prev) => ({ ...prev, [service]: '' }));
    try {
      setKeyError(!(await send({ do: 'OwnKey', service, key })));
    } finally {
      setWriting(null);
    }
  }

  async function finish() {
    if (saving.current || blocked || unsaved) return;
    saving.current = true;
    setPending(true);
    const { sound, device, spoken, shown, language, record_only } = draft;
    try {
      const accepted = await save({
        ...state.setup,
        sound,
        device,
        spoken,
        shown,
        language,
        record_only,
        error_reporting: draft.error_reporting,
      });
      if (accepted) {
        dismiss();
        if (fresh) go({ page: 'home' });
        return;
      }
    } catch {
      setFailed(true);
      return;
    } finally {
      saving.current = false;
      setPending(false);
    }
    setFailed(true);
  }

  function languages(field: 'spoken' | 'shown') {
    const selected = draft[field];
    const label = t(field === 'shown' ? 'setup.shown' : 'setup.spoken');
    const needle = query.trim().toLowerCase();
    const available = state.languages.filter(
      (code) =>
        !selected.includes(code) &&
        (!needle ||
          [code, langName(code, code), langName(code, language)].some((name) =>
            name.toLowerCase().includes(needle),
          )),
    );
    return (
      <div className="guide-field" role="group" aria-label={label}>
        <strong>{label}</strong>
        <div className="guide-chips">
          {field === 'spoken' && (
            <Pill
              active={!selected.length}
              aria-pressed={!selected.length}
              onClick={() => edit({ ...draft, spoken: [] })}
            >
              {t('setup.spoken_auto')}
            </Pill>
          )}
          {[...selected, ...available].map((code) => {
            const on = selected.includes(code);
            const disabled =
              field === 'shown' && (on ? selected.length === 1 : selected.length >= MAX_CAPTION_COLUMNS);
            return (
              <Pill
                key={code}
                active={on}
                aria-pressed={on}
                disabled={disabled}
                onClick={() =>
                  edit({
                    ...draft,
                    [field]: on ? selected.filter((x) => x !== code) : [...selected, code],
                  })
                }
              >
                {on && <IconCheck size={14} />}
                {langName(code, language)}
              </Pill>
            );
          })}
          {needle && !available.length && <span>{t('lang.no_results')}</span>}
        </div>
      </div>
    );
  }

  if (identity !== 'closed') return null;
  return (
    <Dialog.Root
      open
      onOpenChange={(open) => {
        if (!open && !saving.current && !writing) dismiss();
      }}
    >
      <Dialog.Portal className="zt" data-theme={theme}>
        <Dialog.Popup className="guide-dialog" ref={panel} lang={language}>
          <div className="guide-body">
            <header>
              <div
                className="guide-progress"
                role="progressbar"
                aria-label={t('guide.title')}
                aria-valuemin={1}
                aria-valuemax={pages.length}
                aria-valuenow={at + 1}
              >
                {pages.map((n) => (
                  <i key={n} data-on={n <= index} />
                ))}
              </div>
              <Button variant="ghost" disabled={blocked} onClick={dismiss}>
                {t('guide.skip')}
              </Button>
            </header>
            <div key={index} data-step={index} className="guide-panel">
              {index === 0 || index === 2 ? (
                <Scene
                  enabled={index === 0 || cloud}
                  label={t('guide.sample')}
                  languages={index === 0 ? [language] : draft.shown}
                  source={index === 0 ? 'en' : (draft.spoken[0] ?? 'en')}
                />
              ) : (
                <div className="guide-badge" data-done={index === 4 || (index === 1 && heard)}>
                  {index === 4 || (index === 1 && heard) ? (
                    <IconCheck size={42} />
                  ) : index === 1 ? (
                    <IconMicrophone size={38} />
                  ) : (
                    <IconUser size={38} />
                  )}
                </div>
              )}
              <Dialog.Title aria-live="polite">
                {index === 0
                  ? t(fresh ? 'identity.ask.title' : 'guide.title')
                  : index === 1 && heard
                    ? t('guide.heard')
                    : index === 4
                      ? t('guide.ready')
                      : steps[index][0]}
              </Dialog.Title>
              <Dialog.Description>
                {index === 0
                  ? t('guide.product')
                  : index === 1
                    ? t('guide.test')
                    : index === 2
                      ? cloud
                        ? t('privacy.soniox')
                        : t('guide.local')
                      : index === 3
                        ? account
                        : [steps[0][1], steps[1][1], steps[2][1], cloud && account]
                            .filter(Boolean)
                            .join(' · ')}
              </Dialog.Description>
              {index === 0 && (
                <div className="guide-grid">
                  {['', ...LANGS].map((code) => (
                    <button
                      type="button"
                      key={code}
                      lang={code || language}
                      aria-pressed={(draft.language ?? '') === code}
                      onClick={() => edit({ ...draft, language: code || null })}
                    >
                      {code ? langName(code, code) : t('lang.system')}
                    </button>
                  ))}
                </div>
              )}
              {index === 1 && (
                <>
                  {draft.sound !== 'System' && (
                    <MicTest
                      key={device?.id}
                      device={draft.device}
                      status={state.mic_check}
                      t={t}
                      heard={setHeard}
                      checked={setChecked}
                    />
                  )}
                  <div className="guide-devices">
                    {devices.map((item) => (
                      <button
                        type="button"
                        key={item.id}
                        aria-pressed={item.active}
                        onClick={() => {
                          if (item.active) return;
                          setHeard(false);
                          setChecked(false);
                          edit(applyAudioInputChoice(draft, item));
                        }}
                      >
                        {item.label}
                        {item.active && <IconCheck size={16} />}
                      </button>
                    ))}
                  </div>
                </>
              )}
              {index === 2 && (
                <>
                  <div className="guide-modes">
                    <button
                      type="button"
                      aria-pressed={!cloud}
                      onClick={() => edit(setCloudCaptions(draft, false))}
                    >
                      <IconMicrophone size={20} />
                      {t('privacy.record_only')}
                    </button>
                    <button
                      type="button"
                      aria-pressed={cloud}
                      onClick={() => edit(setCloudCaptions(draft, true))}
                    >
                      <IconSubtitles size={20} />
                      {t('privacy.cloud')}
                    </button>
                  </div>

                  {cloud && (
                    <>
                      <input
                        className="field"
                        type="search"
                        value={query}
                        aria-label={t('s.language')}
                        placeholder={t('s.language')}
                        onChange={(e) => search(e.target.value)}
                      />
                      {languages('spoken')}
                      {languages('shown')}
                    </>
                  )}
                </>
              )}
              {index === 3 && (
                <>
                  {!state.me && (
                    <div className="guide-auth">
                      <Button
                        size="sm"
                        disabled={blocked || unsaved}
                        onClick={() => openIdentitySheet('login')}
                      >
                        {t('signin')}
                      </Button>
                      <Pill quiet disabled={blocked || unsaved} onClick={() => openIdentitySheet('create')}>
                        {t('identity.ask.create')}
                      </Pill>
                      <Pill quiet disabled={blocked || unsaved} onClick={() => openIdentitySheet('recover')}>
                        {t('identity.recover.submit')}
                      </Pill>
                    </div>
                  )}
                  <p>{t('guide.immediate')}</p>
                  {(['soniox', 'openrouter'] as const).map((service) => {
                    const label = t(service === 'soniox' ? 'key.soniox' : 'key.openrouter');
                    const configured = state.keys.some(
                      ([key, source]) => key === service && source === 'Own',
                    );
                    return (
                      <form
                        className="guide-key"
                        key={service}
                        onSubmit={(e) => {
                          e.preventDefault();
                          void saveKey(service);
                        }}
                      >
                        <label htmlFor={'guide-' + service}>{label}</label>
                        {configured ? (
                          <strong>
                            <IconCheck size={15} />
                            {t('from.Own')}
                          </strong>
                        ) : (
                          <>
                            <input
                              id={'guide-' + service}
                              className="field"
                              type="password"
                              autoComplete="off"
                              disabled={blocked}
                              placeholder={t('settings.key_placeholder')}
                              value={credentials[service] ?? ''}
                              onChange={(e) => updateKeys({ ...credentials, [service]: e.target.value })}
                            />
                            <Pill
                              type="submit"
                              aria-label={t('save') + ' ' + label}
                              disabled={blocked || !credentials[service]?.trim()}
                            >
                              {t('save')}
                            </Pill>
                          </>
                        )}
                      </form>
                    );
                  })}
                  {keyError && <p role="alert">{t('code.keys.store')}</p>}
                </>
              )}
              {index === 4 && (
                <>
                  {draft.sound !== 'System' && !checked && (
                    <p className="guide-warning">{t('guide.access')}</p>
                  )}
                  {cloud && !own && !state.me && <p className="guide-warning">{t('guide.cloud')}</p>}
                  <ErrorReporting
                    t={t}
                    enabled={draft.error_reporting !== false}
                    change={(error_reporting) => edit({ ...draft, error_reporting })}
                  />
                </>
              )}
            </div>
            {failed && <p role="alert">{t('code.settings')}</p>}
            <footer>
              {index > 0 && (
                <Button variant="ghost" disabled={blocked || unsaved} onClick={() => choose(pages[at - 1])}>
                  {t('identity.back')}
                </Button>
              )}
              <Button
                disabled={blocked || unsaved}
                data-secondary={(index === 1 && !checked && draft.sound !== 'System') || (index === 3 && !state.me && !own)}
                onClick={() => (index === 4 ? void finish() : choose(pages[at + 1]))}
              >
                {t(index === 4 ? 'guide.finish' : 'guide.next')}
              </Button>
            </footer>
          </div>
        </Dialog.Popup>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

function Scene({
  enabled,
  languages,
  label,
  source,
}: {
  enabled: boolean;
  languages: string[];
  label: string;
  source: string;
}) {
  const lines = Array.from(new Set([source, ...languages]));
  return (
    <div className="guide-scene">
      <small>{label}</small>
      <div className="guide-wave" aria-hidden>
        {Array.from({ length: LEVEL_BARS_COUNT }, (_, n) => (
          <i key={n} style={{ animationDelay: -(n * 0.37) + 's' }} />
        ))}
      </div>
      {enabled && (
        <div key={lines.join('|')}>
          {lines.map((lang, i) => (
            <div
              key={lang}
              lang={lang}
              dir="auto"
              className="guide-example"
              style={{ animationDelay: i * 0.72 + 's' }}
            >
              {previewFor(lang).tail}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

function MicTest({
  device,
  status,
  t,
  heard,
  checked,
}: {
  device: string | null;
  status?: string;
  t: (key: Key) => string;
  heard: (v: boolean) => void;
  checked: (v: boolean) => void;
}) {
  const active = useRef(false);
  const samples = useRef(0);
  const level = useSource(levelSource);
  const prior = useRef(level);
  const [showLink, setShowLink] = useState(true);
  const [bars, setBars] = useState(() => levelBarHeights(level, true));
  const running = status === 'checking';
  useEffect(
    () => () => {
      if (active.current) void send({ do: 'MicCheck', on: false, device: null });
    },
    [],
  );
  useEffect(() => {
    if (!running || !active.current || prior.current === level) return;
    prior.current = level;
    checked(true);
    samples.current = level.rms > QUIET_RMS ? samples.current + 1 : 0;
    if (samples.current >= 6) heard(true);
    setBars((prev) => levelBarHeights(level, false, prev));
  }, [level, running, heard, checked]);
  return (
    <>
      <div className="guide-wave" aria-hidden>
        {bars.map((v, i) => (
          <i key={i} style={{ transform: 'scaleY(' + v + ')' }} />
        ))}
      </div>
      <Button
        variant={running ? 'ghost' : 'primary'}
        onClick={() => {
          active.current = !running;
          samples.current = 0;
          prior.current = level;
          if (!running) { checked(false); heard(false); }
          setBars(levelBarHeights(level, true));
          void send({ do: 'MicCheck', on: !running, device: running ? null : device });
        }}
      >
        {t(running ? 'stop' : 'guide.allow')}
      </Button>
      {status && !running && <p role="alert">{status === 'audio.mic.denied' ? t('guide.denied') : (t(('code.' + status) as Key) || status)}</p>}
      {status === 'audio.mic.denied' && showLink && (
        <Button variant="ghost" onClick={() => void microphoneSettings().then(setShowLink)}>{t('guide.settings')}</Button>
      )}
    </>
  );
}
