import { useState, type CSSProperties } from 'react';
import type { CaptionBg } from '$proto/CaptionBg';
import type { CaptionScene } from '$proto/CaptionScene';
import type { CaptionSize } from '$proto/CaptionSize';
import type { Setup } from '$proto/Setup';
import {
  go,
  langName,
  langSource,
  send,
  sessionSource,
  useQuery,
  stateSource,
  t,
  useSource,
} from '../bus';
import {
  activeStyle,
  CAPTION_FONT_DEFAULT_PX,
  CAPTION_FONT_MAX_PX,
  CAPTION_FONT_MIN_PX,
  CAPTION_FONT_STEP_PX,
  CAPTION_OPACITY_MAX_PCT,
  CAPTION_OPACITY_MIN_PCT,
  effectiveBgAlpha,
  opacityPercent,
  sceneClassName,
  sceneSummary,
  sizeScale,
  updateActiveStyle,
} from '../captions/style';
import { captionOutput, captionOutputsSource } from '../bus/captionOutputs';
import { OutputControls, OutputStatus, selectedLanguages, type NativeCaptions } from './CaptionOutputs';
import { Icon } from '../ds/icons';
import { Button, Card, LanguagePickerMenu, Pill, Seg, Tag, type SegOption } from '../ds/primitives';
import { MAX_CAPTION_COLUMNS } from './HomePage';

const PREVIEW_SAMPLE: Record<string, { old: string; tail: string }> = {
  en: { old: 'We set out at dawn.', tail: 'A boat glides by.' },
  zh: { old: '天刚亮，我们就出发了。', tail: '一艘小船缓缓驶过。' },
  ja: { old: '夜明けに出発した。', tail: '小舟がゆっくりと通る。' },
  th: { old: 'เราออกเดินทางตอนรุ่งเช้า', tail: 'เรือลำเล็กแล่นผ่านไป' },
  ko: { old: '새벽에 출발했어요.', tail: '작은 배가 지나가요.' },
  fr: { old: 'Nous partons à l’aube.', tail: 'Une barque passe.' },
  de: { old: 'Wir starten im Morgengrauen.', tail: 'Ein Boot gleitet vorbei.' },
  es: { old: 'Salimos al amanecer.', tail: 'Pasa una barca.' },
  ar: { old: 'انطلقنا عند الفجر.', tail: 'يمر قارب صغير.' },
};

function previewFor(lang: string): { old: string; tail: string } {
  return PREVIEW_SAMPLE[lang.split('-')[0]] ?? { old: '', tail: langName(lang, lang) };
}

function Landscape() {
  return (
    <svg viewBox="0 0 640 400" aria-hidden="true">
      <circle cx="470" cy="102" r="49" fill="var(--live)" opacity=".67" />
      <path fill="var(--accent)" opacity=".20" d="M0 156Q70 130 145 159T266 157T395 150T514 136T640 98V242H0Z" />
      <path fill="var(--accent)" opacity=".38" d="M0 109Q99 120 187 172T335 191T462 178T640 144V245H0Z" />
      <path fill="var(--mint)" d="M0 200H640V400H0Z" />
      <path fill="var(--c-forest-600)" d="M0 157Q88 160 151 185T307 209Q93 238 368 270T372 400H0ZM640 140Q610 151 570 180T389 211Q604 220 640 304Z" />
      <path fill="var(--c-forest-900)" d="M0 224Q43 268 198 283T234 400H0ZM640 216Q562 226 481 246T517 321T550 400H640Z" />
      <path fill="var(--c-forest-900)" d="M315 230h49l-8 5h-33Z" />
      <path fill="var(--c-paper)" d="M343 193v34h-19Zm3 7v27h11Z" />
    </svg>
  );
}

export type CaptionScenesViewProps = {
  setup: Setup;
  languages: readonly string[];
  captionsOpen: boolean;
  onSetup: (setup: Setup) => void;
  onToggleWindow: () => void;
  onBack?: () => void;
  native?: NativeCaptions;
};

/** Native outputs share style presets with the standalone caption window on other desktops. */
export function CaptionScenesView({
  setup,
  languages,
  captionsOpen,
  onSetup,
  onToggleWindow,
  onBack,
  native,
}: CaptionScenesViewProps) {
  const [role, setRole] = useState<'personal' | 'audience'>('personal');
  const [presentation, setPresentation] = useState<'Band' | 'Stage'>('Band');
  const audience = role === 'audience';
  const scene = audience ? native?.outputs.audience?.scene ?? presentation : 'SelfView';
  const prefs: Setup['caption'] = native ? { ...setup.caption, scene } : setup.caption;
  const savedStyle = activeStyle(prefs);
  const style = native ? { ...savedStyle, fullscreen: scene === 'Stage' } : savedStyle;
  const summary = sceneSummary(prefs.scene, style);
  const stacked = native ? scene !== 'Band' : summary.stacked;
  const previewLangs = native
    ? selectedLanguages(native, audience)
    : setup.shown.length > 0 ? setup.shown : ['zh', 'en'];

  const sceneOptions: SegOption<CaptionScene>[] = [
    { value: 'SelfView', label: t('captions.scene.SelfView') },
    { value: 'Band', label: t('captions.scene.Band') },
    { value: 'Stage', label: t('captions.scene.Stage') },
  ];

  const lineOptions: SegOption<string>[] = [
    { value: '1', label: '1' },
    { value: '2', label: '2' },
    { value: '3', label: '3' },
  ];

  const sizeOptions: SegOption<CaptionSize>[] = [
    { value: 'Small', label: t('captions.size.Small') },
    { value: 'Auto', label: t('captions.size.Auto') },
    { value: 'Large', label: t('captions.size.Large') },
  ];

  const bgOptions: SegOption<CaptionBg>[] = [
    { value: 'Clear', label: t('captions.bg.Clear') },
    { value: 'Half', label: t('captions.bg.Half') },
    { value: 'Solid', label: t('captions.bg.Solid') },
  ];

  const toneOptions: SegOption<'dark' | 'light'>[] = [
    { value: 'dark', label: t('captions.surface.dark') },
    { value: 'light', label: t('captions.surface.light') },
  ];

  const fontOptions: SegOption<'serif' | 'sans'>[] = [
    { value: 'serif', label: t('captions.font.serif') },
    { value: 'sans', label: t('captions.font.sans') },
  ];

  const posOptions: SegOption<'bottom' | 'top'>[] = [
    { value: 'bottom', label: t('captions.position.bottom') },
    { value: 'top', label: t('captions.position.top') },
  ];

  const selectScene = (nextScene: CaptionScene) => {
    if (nextScene === 'Stage') {
      onSetup({
        ...setup,
        caption: {
          ...prefs,
          scene: 'Stage',
          scenes: {
            ...prefs.scenes,
            stage: {
              ...prefs.scenes.stage,
              click_through: false,
              fullscreen: true,
            },
          },
        },
      });
      return;
    }
    onSetup({
      ...setup,
      caption: { ...prefs, scene: nextScene },
    });
  };

  const patchStyle = (patch: Partial<typeof style>) => {
    if (native && !audience && patch.click_through !== undefined) {
      void send({ do: 'CaptionLock', locked: patch.click_through });
      return;
    }
    const normalized = patch.fullscreen ? { ...patch, click_through: false } : patch;
    onSetup({
      ...setup,
      caption: { ...setup.caption, scenes: updateActiveStyle(prefs, normalized).scenes },
    });
  };

  const toggleLanguage = (lang: string) => {
    const isOn = setup.shown.includes(lang);
    if (isOn) {
      if (setup.shown.length <= 1) return;
      const next = setup.shown.filter((x) => x !== lang);
      onSetup({ ...setup, shown: next });
    } else {
      if (setup.shown.length >= MAX_CAPTION_COLUMNS) return;
      const next = [...setup.shown, lang];
      onSetup({ ...setup, shown: next });
    }
  };

  const capwinClasses = [
    'capwin',
    style.fullscreen ? 'sc-stage' : sceneClassName(prefs.scene),
    !style.fullscreen && prefs.scene === 'Band' && style.top ? 'top' : '',
    stacked ? 'rows' : '',
    native && stacked && previewLangs.length > 2 ? 'tiles' : '',
    style.light ? 'light' : '',
    style.sans ? 'sans' : '',
  ]
    .filter(Boolean)
    .join(' ');

  const previewStyle: CSSProperties & Record<string, string> = {
    '--a': native && scene === 'Stage' ? '1' : String(effectiveBgAlpha(style)),
    '--k': String(
      style.font_px != null ? style.font_px / CAPTION_FONT_DEFAULT_PX : sizeScale(style.size),
    ),
    '--l': String(summary.lines),
    '--cnt': String(Math.max(1, previewLangs.length)),
  };
  const opacityPct = opacityPercent(style);
  const sliderFontPx = style.font_px ?? CAPTION_FONT_DEFAULT_PX;

  const [moreOpen, setMoreOpen] = useState(false);
  const allLangs = languages.length > 0 ? languages : ['zh', 'en', 'th'];
  const displayedLangs: string[] = [...setup.shown];
  for (const code of allLangs) {
    if (displayedLangs.length >= 8) break;
    if (!displayedLangs.includes(code)) displayedLangs.push(code);
  }
  const extraLangs = allLangs.filter((code) => !displayedLangs.includes(code));

  const languagePicker = (
    <div>
      <h2 className="h">{t('s.language')}</h2>
      <div className="set-v" role="group" aria-label={t('s.language')}>
        {displayedLangs.map((lang) => {
          const isOn = setup.shown.includes(lang);
          const isLast = isOn && setup.shown.length <= 1;
          const atCap = !isOn && setup.shown.length >= MAX_CAPTION_COLUMNS;
          return (
            <Pill
              key={lang}
              active={isOn}
              aria-pressed={isOn}
              disabled={isLast || atCap}
              onClick={() => toggleLanguage(lang)}
            >
              {langName(lang, lang)}
            </Pill>
          );
        })}
        {extraLangs.length > 0 && setup.shown.length < MAX_CAPTION_COLUMNS && (
          <Pill
            add
            aria-label={t('lang.add', t('s.language'))}
            onClick={() => setMoreOpen((prev) => !prev)}
          >
            <Icon name="plus" size="s" />
          </Pill>
        )}
        {moreOpen && extraLangs.length > 0 && setup.shown.length < MAX_CAPTION_COLUMNS && (
          <LanguagePickerMenu
            items={extraLangs.map((code) => ({
              code,
              nativeName: langName(code, code),
              localizedName: langName(code),
            }))}
            searchLabel={t('s.language')}
            onSelect={(code) => {
              toggleLanguage(code);
              setMoreOpen(false);
            }}
            onClose={() => setMoreOpen(false)}
          />
        )}
      </div>
    </div>
  );

  return (
    <div className={native ? 'output-settings' : 'main'} style={{ flex: 1 }}>
      <header className="top" style={onBack ? undefined : { padding: '16px 28px 0' }}>
        {onBack ? (
          <Pill quiet onClick={onBack}>
            <Icon name="chevron-left" size="s" />
            {t('nav.settings')}
          </Pill>
        ) : (
          <h1 className="page-t" style={{ margin: 0 }}>
            {native ? t('live.display') : t('captions.settings')}
          </h1>
        )}
        <span className="spacer" />
        {native ? (
          <Seg
            ariaLabel={t('live.display')}
            options={[
              { value: 'personal', label: t('captions.personal') },
              { value: 'audience', label: t('host.audience') },
            ]}
            value={role}
            onChange={setRole}
          />
        ) : (
          <Button size="sm" variant={captionsOpen ? 'ghost' : 'primary'} onClick={onToggleWindow}>
            <Icon name="captions" size="s" />
            {captionsOpen ? t('captions.close') : t('captions.open')}
          </Button>
        )}
      </header>

      <div className="scenes-layout">
        <section className="scenes-preview">
          {native && <OutputStatus {...native} />}
          <div className="screen" aria-label={t('captions.settings')}>
            <Landscape />

            <div className={capwinClasses} style={previewStyle} data-scene={prefs.scene}>
              {previewLangs.slice(0, MAX_CAPTION_COLUMNS).map((lang) => {
                const sample = previewFor(lang);
                return (
                  <div key={lang} className="col" lang={lang}>
                    <span className="lg">{langName(lang, lang)}</span>
                    <p className="roll" dir="auto">
                      <span>
                        {summary.lines > 1 && sample.old && <span className="o">{sample.old}<br /></span>}
                        {sample.tail}
                      </span>
                    </p>
                  </div>
                );
              })}
            </div>
          </div>

          {native ? (
            <OutputControls
              native={native}
              scene={scene}
              onScene={setPresentation}
              personalOpen={captionsOpen}
              onToggleWindow={onToggleWindow}
            />
          ) : (
            <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 8 }}>
              <Tag>
                {summary.stacked ? t('captions.arrange.stacked') : t('captions.arrange.side')}
              </Tag>
              <Tag>{t('captions.lines_badge', summary.lines)}</Tag>
              <Tag>{t('captions.size_follows')}</Tag>
              <span className="spacer" />
              <span className="private">
                <Icon name="lock" size="s" />
                {t('captions.saved_local')}
              </span>
            </div>
          )}
        </section>

        <Card className="scenes-controls">
          {!native && (
            <>
              <div>
                <h2 className="h">{t('captions.scene')}</h2>
                <Seg
                  options={sceneOptions}
                  value={prefs.scene}
                  ariaLabel={t('captions.scene')}
                  onChange={selectScene}
                />
              </div>
              {languagePicker}
            </>
          )}

          <div className="scenes-row">
            <div>
              <h2 className="h">{t('captions.lines')}</h2>
              <Seg
                options={lineOptions}
                value={String(summary.lines)}
                ariaLabel={t('captions.lines')}
                onChange={(v) => patchStyle({ lines: Number(v) })}
              />
            </div>
            <div>
              <h2 className="h">{t('captions.size')}</h2>
              <Seg
                options={sizeOptions}
                value={style.size}
                ariaLabel={t('captions.size')}
                onChange={(v) => patchStyle({ size: v, font_px: null })}
              />
            </div>
          </div>

          <div className="scenes-row">
            <div style={{ flex: '1 1 120px' }}>
              <h2 className="h">
                {t('captions.size')} · {style.font_px == null ? t('captions.size.Auto') : `${sliderFontPx}px`}
              </h2>
              <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                <input
                  type="range"
                  min={CAPTION_FONT_MIN_PX}
                  max={CAPTION_FONT_MAX_PX}
                  step={CAPTION_FONT_STEP_PX}
                  value={sliderFontPx}
                  aria-label={t('captions.size')}
                  onChange={(e) => patchStyle({ font_px: Number(e.target.value) })}
                />
                {style.font_px != null && (
                  <Pill quiet onClick={() => patchStyle({ font_px: null, size: 'Auto' })}>
                    {t('captions.size.Auto')}
                  </Pill>
                )}
              </div>
            </div>
            {(!native || scene !== 'Stage') && (
              <div style={{ flex: '1 1 120px' }}>
                <h2 className="h">
                  {t('captions.bg_opacity')} · {opacityPct}%
                </h2>
                <input
                  type="range"
                  min={CAPTION_OPACITY_MIN_PCT}
                  max={CAPTION_OPACITY_MAX_PCT}
                  step={2}
                  value={opacityPct}
                  aria-label={t('captions.bg_opacity')}
                  onChange={(e) => patchStyle({ opacity: Number(e.target.value) })}
                />
              </div>
            )}
          </div>

          <div className="scenes-row">
            {(!native || scene !== 'Stage') && (
              <div>
                <h2 className="h">{t('captions.bg')}</h2>
                <Seg
                  options={bgOptions}
                  value={style.bg}
                  ariaLabel={t('captions.bg')}
                  onChange={(v) => patchStyle({ bg: v, opacity: null })}
                />
              </div>
            )}
            <div>
              <h2 className="h">{t('captions.surface')}</h2>
              <Seg
                options={toneOptions}
                value={style.light ? 'light' : 'dark'}
                ariaLabel={t('captions.surface')}
                onChange={(v) => patchStyle({ light: v === 'light' })}
              />
            </div>
            <div>
              <h2 className="h">{t('captions.font')}</h2>
              <Seg
                options={fontOptions}
                value={style.sans ? 'sans' : 'serif'}
                ariaLabel={t('captions.font')}
                onChange={(v) => patchStyle({ sans: v === 'sans' })}
              />
            </div>
          </div>

          {prefs.scene === 'Band' && (
            <div>
              <h2 className="h">{t('captions.position')}</h2>
              <Seg
                options={posOptions}
                value={style.top ? 'top' : 'bottom'}
                ariaLabel={t('captions.position')}
                onChange={(v) => {
                  const topEdge = v === 'top';
                  patchStyle({ top: topEdge, geometry: null });
                }}
              />
            </div>
          )}

          <div
            className="set-v"
            style={{ paddingTop: 14, borderTop: '1px solid var(--line)' }}
          >
            {(!native || !audience) && (
              <>
                <Pill
                  active={style.always_on_top}
                  aria-pressed={style.always_on_top}
                  onClick={() => patchStyle({ always_on_top: !style.always_on_top })}
                >
                  {t('captions.flag.top')}
                </Pill>
                {prefs.scene !== 'Stage' && !style.fullscreen && (
                  <Pill
                    active={style.click_through}
                    aria-pressed={style.click_through}
                    onClick={() => patchStyle({ click_through: !style.click_through })}
                  >
                    {t('captions.flag.pass')}
                  </Pill>
                )}
              </>
            )}
            <Pill
              active={style.auto_hide}
              aria-pressed={style.auto_hide}
              onClick={() => patchStyle({ auto_hide: !style.auto_hide })}
            >
              {t('captions.flag.auto_hide')}
            </Pill>
            {!native && (
              <Pill
                active={style.fullscreen}
                aria-pressed={style.fullscreen}
                onClick={() => patchStyle({ fullscreen: !style.fullscreen })}
              >
                {t('captions.flag.fullscreen')}
              </Pill>
            )}
          </div>

          {native ? (
            <details className="output-defaults">
              <summary>{t('captions.next_languages')}</summary>
              {languagePicker}
            </details>
          ) : (
            <>
              {style.click_through && prefs.scene !== 'Stage' && !style.fullscreen && (
                <div className="banner" role="status">
                  <Icon name="info" size="s" />
                  <span>{t('captions.pass_hint')}</span>
                </div>
              )}

              <div
                style={{
                  display: 'flex',
                  flexWrap: 'wrap',
                  alignItems: 'center',
                  gap: 8,
                  paddingTop: 10,
                  borderTop: '1px solid var(--line)',
                }}
              >
                <Pill onClick={onToggleWindow}>
                  <Icon name="captions" size="s" />
                  {captionsOpen ? t('captions.close') : t('captions.open')}
                </Pill>
                <Pill quiet onClick={() => patchStyle({ geometry: null })}>
                  {t('captions.reset_geo')}
                </Pill>
              </div>
            </>
          )}
        </Card>
      </div>
    </div>
  );
}

/** Bus-connected CaptionScenesPage container. */
export function CaptionScenesPage({ embedded = false }: { embedded?: boolean } = {}) {
  const state = useSource(stateSource);
  useSource(langSource);
  const outputs = useSource(captionOutputsSource);
  const session = useSource(sessionSource);
  const recording = useQuery(outputs && session ? { view: 'Recording', id: session.id } : null);
  const shown = session && recording.data?.row?.id === session.id ? recording.data.shown : null;

  if (!state) {
    return (
      <div className="page">
        <p className="k">{t('code.starting')}</p>
      </div>
    );
  }

  return (
    <CaptionScenesView
      native={outputs ? {
        outputs,
        dispatch: captionOutput,
        liveLanguages: shown ?? state.setup.shown,
      } : undefined}
      setup={state.setup}
      languages={state.languages}
      captionsOpen={state.captions}
      onSetup={(setup) => void send({ do: 'Setup', setup })}
      onToggleWindow={() => void send({ do: 'Captions', show: !state.captions })}
      onBack={embedded ? undefined : () => go({ page: 'settings' })}
    />
  );
}
