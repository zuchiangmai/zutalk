import { Switch } from '@base-ui/react/switch';
import { previewFor } from './previewSample';
import { Slider } from '@base-ui/react/slider';
import { useState, type CSSProperties } from 'react';
import type { CaptionBg } from '$proto/CaptionBg';
import type { CaptionScene } from '$proto/CaptionScene';
import type { CaptionSize } from '$proto/CaptionSize';
import type { Setup } from '$proto/Setup';
import { go, langName, langSource, send, sessionSource, useQuery, stateSource, t, useSource } from '../bus';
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
import { Button, LanguagePickerMenu, Pill, Seg, Tag, type SegOption } from '../ds/primitives';
import { MAX_CAPTION_COLUMNS } from '../bus/captionSetup';

function Landscape() {
  return (
    <svg preserveAspectRatio="xMidYMid slice" viewBox="0 0 640 400" aria-hidden="true">
      <circle cx="470" cy="102" r="49" fill="var(--live)" opacity=".67" />
      <path
        fill="var(--accent)"
        opacity=".20"
        d="M0 156Q70 130 145 159T266 157T395 150T514 136T640 98V242H0Z"
      />
      <path fill="var(--accent)" opacity=".38" d="M0 109Q99 120 187 172T335 191T462 178T640 144V245H0Z" />
      <path fill="var(--mint)" d="M0 200H640V400H0Z" />
      <path
        fill="var(--c-forest-600)"
        d="M0 157Q88 160 151 185T307 209Q93 238 368 270T372 400H0ZM640 140Q610 151 570 180T389 211Q604 220 640 304Z"
      />
      <path
        fill="var(--c-forest-900)"
        d="M0 224Q43 268 198 283T234 400H0ZM640 216Q562 226 481 246T517 321T550 400H640Z"
      />
      <path fill="var(--c-forest-900)" d="M315 230h49l-8 5h-33Z" />
      <path fill="var(--c-paper)" d="M343 193v34h-19Zm3 7v27h11Z" />
    </svg>
  );
}

type RangeProps = {
  label: string;
  value: number;
  unit: string;
  min: number;
  max: number;
  step: number;
  preview: (value: number) => void;
  commit: (value: number) => void;
};

function PreviewRange({ label, value, unit, min, max, step, preview, commit }: RangeProps) {
  return (
    <Slider.Root
      className="preview-range"
      value={value}
      min={min}
      max={max}
      step={step}
      onValueChange={preview}
      onValueCommitted={commit}
    >
      <Slider.Control className="preview-rail">
        <Slider.Track className="preview-track">
          <Slider.Indicator className="preview-fill" />
        </Slider.Track>
        <Slider.Thumb className="preview-thumb" aria-label={label} aria-valuetext={value + unit} />
      </Slider.Control>
      <span>
        {value}
        {unit}
      </span>
    </Slider.Root>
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
  const scene = audience ? (native?.outputs.audience?.scene ?? presentation) : 'SelfView';
  const prefs: Setup['caption'] = native ? { ...setup.caption, scene } : setup.caption;
  const savedStyle = activeStyle(prefs);
  const [drag, setDrag] = useState<{ scene: CaptionScene; patch: Partial<typeof savedStyle> } | null>(null);
  const style = {
    ...savedStyle,
    ...(native && { fullscreen: scene === 'Stage' }),
    ...(drag?.scene === prefs.scene && drag.patch),
  };
  const summary = sceneSummary(prefs.scene, style);
  const stacked = native ? scene !== 'Band' : summary.stacked;
  const previewLangs = native
    ? selectedLanguages(native, audience)
    : setup.shown.length > 0
      ? setup.shown
      : ['zh', 'en'];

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
    stacked && previewLangs.length > 2 ? 'tiles' : '',
    style.light ? 'light' : '',
    style.sans ? 'sans' : '',
  ]
    .filter(Boolean)
    .join(' ');

  const previewStyle: CSSProperties & Record<string, string> = {
    '--a': native && scene === 'Stage' ? '1' : String(effectiveBgAlpha(style)),
    '--k': String(style.font_px != null ? style.font_px / CAPTION_FONT_DEFAULT_PX : sizeScale(style.size)),
    '--l': String(summary.lines),
    '--cnt': String(Math.max(1, previewLangs.length)),
  };
  const opacityPct = opacityPercent(style);
  const sliderFontPx = style.font_px ?? Math.round((CAPTION_FONT_DEFAULT_PX * sizeScale(style.size)) / 2) * 2;
  const presets: { name: string; bg: CaptionBg; size: CaptionSize; light: boolean }[] = [
    {
      name: t('captions.preset.default'),
      size: 'Auto',
      bg: prefs.scene === 'SelfView' ? 'Half' : 'Solid',
      light: false,
    },
    { name: t('captions.preset.large'), size: 'Large', bg: 'Solid', light: false },
    { name: t('captions.preset.light'), size: 'Auto', bg: 'Solid', light: true },
    ...(!native || scene !== 'Stage'
      ? [{ name: t('captions.preset.clear'), size: 'Auto' as const, bg: 'Clear' as const, light: false }]
      : []),
  ];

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
            aria-expanded={moreOpen}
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
    <div className="output-settings" style={{ flex: 1 }}>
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
        <div className="scenes-context">
          <section className="scenes-preview">
            <div className="preview-label">
              <strong>{t('captions.preview')}</strong>
              <Tag>{t('captions.lines_badge', summary.lines)}</Tag>
            </div>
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
                          {summary.lines > 2 && sample.old && (
                            <span className="o">
                              {langName(lang, lang)}
                              <br />
                            </span>
                          )}
                          {summary.lines > 1 && sample.old && (
                            <span className="o">
                              {sample.old}
                              <br />
                            </span>
                          )}
                          {sample.tail}
                        </span>
                      </p>
                    </div>
                  );
                })}
              </div>
            </div>
          </section>
          <div className="scene-presets">
            {presets.map(({ name, size, bg, light }) => (
              <button
                type="button"
                key={name}
                aria-pressed={
                  style.size === size &&
                  style.bg === bg &&
                  style.light === light &&
                  style.font_px == null &&
                  style.opacity == null
                }
                onClick={() => patchStyle({ size, bg, light, opacity: null, font_px: null })}
              >
                <span
                  data-light={light}
                  data-clear={bg === 'Clear'}
                  data-large={size === 'Large'}
                  aria-hidden
                >
                  Aa
                </span>
                {name}
              </button>
            ))}
          </div>
        </div>
        <div className="scenes-controls">
          <div className="scenes-options">
            {native ? (
              <>
                <OutputStatus {...native} />
                <OutputControls
                  native={native}
                  scene={scene}
                  onScene={setPresentation}
                  personalOpen={captionsOpen}
                  onToggleWindow={onToggleWindow}
                />
                <details className="output-defaults">
                  <summary>{t('captions.next_languages')}</summary>
                  {languagePicker}
                </details>
              </>
            ) : (
              <>
                <div className="scene-setting">
                  <h2 className="h">{t('captions.scene')}</h2>
                  <Seg
                    options={sceneOptions}
                    value={prefs.scene}
                    ariaLabel={t('captions.scene')}
                    onChange={selectScene}
                  />
                </div>
                {languagePicker}
                <span className="private">
                  <Icon name="lock" size="s" />
                  {t('captions.saved_local')}
                </span>
              </>
            )}
          </div>
          <section className="scene-group">
            <h2>{t('captions.text')}</h2>
            <div className="scene-setting">
              <span>{t('captions.lines')}</span>
              <Seg
                options={lineOptions}
                value={String(summary.lines)}
                ariaLabel={t('captions.lines')}
                onChange={(v) => patchStyle({ lines: Number(v) })}
              />
            </div>
            <div className="scene-setting">
              <span>{t('captions.font')}</span>
              <Seg
                options={fontOptions}
                value={style.sans ? 'sans' : 'serif'}
                ariaLabel={t('captions.font')}
                onChange={(v) => patchStyle({ sans: v === 'sans' })}
              />
            </div>
            <div className="scene-setting">
              <span>{t('captions.size')}</span>
            </div>
            <PreviewRange
              label={t('captions.size')}
              unit="px"
              value={sliderFontPx}
              min={CAPTION_FONT_MIN_PX}
              max={CAPTION_FONT_MAX_PX}
              step={CAPTION_FONT_STEP_PX}
              preview={(font_px) => setDrag({ scene: prefs.scene, patch: { font_px } })}
              commit={(font_px) => {
                setDrag(null);
                patchStyle({ font_px });
              }}
            />
            <div className="scene-ticks">
              {sizeOptions.map(({ value, label }) => (
                <button
                  type="button"
                  key={value}
                  aria-pressed={style.font_px == null && style.size === value}
                  onClick={() => patchStyle({ size: value, font_px: null })}
                >
                  {label}
                </button>
              ))}
            </div>
          </section>
          <section className="scene-group">
            <h2>{t('captions.bg')}</h2>
            <div className="scene-setting">
              <span>{t('captions.surface')}</span>
              <div className="scene-tones">
                {toneOptions.map(({ value, label }) => (
                  <button
                    type="button"
                    key={value}
                    title={String(label)}
                    aria-label={String(label)}
                    data-tone={value}
                    aria-pressed={style.light === (value === 'light')}
                    onClick={() => patchStyle({ light: value === 'light' })}
                  />
                ))}
              </div>
            </div>
            {(!native || scene !== 'Stage') && (
              <>
                <div className="scene-setting">
                  <span>{t('captions.bg_opacity')}</span>
                </div>
                <PreviewRange
                  label={t('captions.bg_opacity')}
                  unit="%"
                  value={opacityPct}
                  min={CAPTION_OPACITY_MIN_PCT}
                  max={CAPTION_OPACITY_MAX_PCT}
                  step={2}
                  preview={(opacity) => setDrag({ scene: prefs.scene, patch: { opacity } })}
                  commit={(opacity) => {
                    setDrag(null);
                    patchStyle({ opacity });
                  }}
                />
                <div className="scene-ticks">
                  {bgOptions.map(({ value, label }) => (
                    <button
                      type="button"
                      key={value}
                      aria-pressed={style.opacity == null && style.bg === value}
                      onClick={() => patchStyle({ bg: value, opacity: null })}
                    >
                      {label}
                    </button>
                  ))}
                </div>
              </>
            )}
          </section>
          <section className="scene-group">
            <h2>{t('captions.window')}</h2>
            {prefs.scene === 'Band' && (
              <div className="scene-setting">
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

            <div className="scene-flags">
              {(!native || !audience) && (
                <>
                  <label className="scene-setting">
                    <span>{t('captions.flag.top')}</span>
                    <Switch.Root
                      className="report-switch"
                      checked={style.always_on_top}
                      onCheckedChange={(value) => patchStyle({ always_on_top: value })}
                    >
                      <Switch.Thumb />
                    </Switch.Root>
                  </label>
                  {prefs.scene !== 'Stage' && !style.fullscreen && (
                    <label className="scene-setting">
                      <span>{t('captions.flag.pass')}</span>
                      <Switch.Root
                        className="report-switch"
                        checked={style.click_through}
                        onCheckedChange={(value) => patchStyle({ click_through: value })}
                      >
                        <Switch.Thumb />
                      </Switch.Root>
                    </label>
                  )}
                </>
              )}
              <label className="scene-setting">
                <span>{t('captions.flag.auto_hide')}</span>
                <Switch.Root
                  className="report-switch"
                  checked={style.auto_hide}
                  onCheckedChange={(value) => patchStyle({ auto_hide: value })}
                >
                  <Switch.Thumb />
                </Switch.Root>
              </label>
              {!native && (
                <label className="scene-setting">
                  <span>{t('captions.flag.fullscreen')}</span>
                  <Switch.Root
                    className="report-switch"
                    checked={style.fullscreen}
                    onCheckedChange={(value) => patchStyle({ fullscreen: value })}
                  >
                    <Switch.Thumb />
                  </Switch.Root>
                </label>
              )}
            </div>

            {!native && (
              <>
                {style.click_through && prefs.scene !== 'Stage' && !style.fullscreen && (
                  <div className="banner" role="status">
                    <Icon name="info" size="s" />
                    <span>{t('captions.pass_hint')}</span>
                  </div>
                )}

                <div className="scene-setting">
                  <Pill quiet onClick={() => patchStyle({ geometry: null })}>
                    {t('captions.reset_geo')}
                  </Pill>
                </div>
              </>
            )}
          </section>
        </div>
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
      native={
        outputs
          ? {
              outputs,
              dispatch: captionOutput,
              liveLanguages: shown ?? state.setup.shown,
            }
          : undefined
      }
      setup={state.setup}
      languages={state.languages}
      captionsOpen={state.captions}
      onSetup={(setup) => void send({ do: 'Setup', setup })}
      onToggleWindow={() => void send({ do: 'Captions', show: !state.captions })}
      onBack={embedded ? undefined : () => go({ page: 'settings' })}
    />
  );
}
