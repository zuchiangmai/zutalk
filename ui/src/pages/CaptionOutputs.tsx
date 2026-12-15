import { useState } from 'react';
import type { CaptionScene } from '$proto/CaptionScene';
import { langName, t } from '../bus';
import type { CaptionOutputAction, CaptionOutputs } from '../bus/captionOutputs';
import { Icon } from '../ds/icons';
import { Button, Pill, Seg } from '../ds/primitives';

export type NativeCaptions = {
  outputs: CaptionOutputs;
  liveLanguages: readonly string[];
  dispatch: (action: CaptionOutputAction) => void;
};

/** A filter for an unavailable language must not accidentally expose all languages. */
export function selectedLanguages({ outputs, liveLanguages }: NativeCaptions, audience: boolean) {
  const filter = audience ? outputs.audienceLanguages : outputs.personalLanguages;
  return filter.length ? filter.filter(lang => liveLanguages.includes(lang)) : [...liveLanguages];
}

type ControlsProps = {
  native: NativeCaptions;
  scene: CaptionScene;
  onScene: (scene: 'Band' | 'Stage') => void;
  personalOpen: boolean;
  onToggleWindow: () => void;
};

function DisplayPicker({ native, scene, onScene }: ControlsProps & { scene: 'Band' | 'Stage' }) {
  const { outputs, dispatch } = native;
  const [choice, setChoice] = useState('');
  const selected = outputs.screens.find(d => String(d.id) === choice);
  const allowed = selectedLanguages(native, true);
  return (
    <div className="output-options">
      <div className="output-actions">
        <Seg
          ariaLabel={t('captions.scene')}
          value={scene}
          options={[
            { value: 'Band', label: t('captions.strip') },
            { value: 'Stage', label: t('captions.full') },
          ]}
          onChange={onScene}
        />
      </div>
      <div className="output-actions">
        <select
          className="field"
          aria-label={t('captions.display')}
          value={selected ? choice : ''}
          onChange={event => setChoice(event.currentTarget.value)}
        >
          <option value="" disabled>{t('captions.choose_display')}</option>
          {outputs.screens.map((display, index) => (
            <option key={display.id} value={display.id}>{index + 1} · {display.name}</option>
          ))}
        </select>
        <Button
          disabled={!selected || !allowed.length}
          onClick={() => {
            if (selected && allowed.length) {
              dispatch({ op: 'present', screen: selected.id, scene, languages: outputs.audienceLanguages });
            }
          }}
        >
          <Icon name="play" size="s" />
          {t('captions.start_presentation')}
        </Button>
      </div>
      {outputs.screens.length === 1 && <span className="output-warning">{t('captions.single_display')}</span>}
    </div>
  );
}

function DisplayLanguages({ native, scene }: ControlsProps) {
  const audience = scene !== 'SelfView';
  const selected = selectedLanguages(native, audience);
  const toggle = (lang: string) => {
    const languages = selected.includes(lang)
      ? selected.filter(code => code !== lang)
      : [...selected, lang];
    if (languages.length) native.dispatch({ op: 'languages', audience, languages });
  };

  return (
    <div>
      <h2 className="h">{t('captions.display_languages')}</h2>
      <div className="set-v" role="group" aria-label={t('captions.display_languages')}>
        {native.liveLanguages.length === 0 && <span>{t('meter.off')}</span>}
        {native.liveLanguages.map(lang => (
          <Pill
            key={lang}
            active={selected.includes(lang)}
            aria-pressed={selected.includes(lang)}
            disabled={selected.length === 1 && selected.includes(lang)}
            onClick={() => toggle(lang)}
          >
            {langName(lang, lang)}
          </Pill>
        ))}
        {selected.length > 1 && (
          <Pill quiet onClick={() => native.dispatch({
            op: 'languages', audience, languages: [...selected.slice(1), selected[0]],
          })}>
            <Icon name="refresh" size="s" />
            {t('captions.switch_languages')}
          </Pill>
        )}
      </div>
    </div>
  );
}

/** Projection status and stop remain available while editing either output. */
export function OutputStatus({ outputs, dispatch }: NativeCaptions) {
  const { audience, screens, suspended } = outputs;
  if (suspended) return <span role="status" className="output-warning">{t('captions.disconnected')}</span>;
  if (!audience) return null;
  const display = screens.find(screen => screen.id === audience.screen);
  return (
    <div className="output-actions presenting">
      <span role="status">
        {display && t('captions.presenting', display.name)}
        {' · '}{audience.scene === 'Stage' ? t('captions.full') : t('captions.strip')}
      </span>
      <Button size="sm" variant="ghost" onClick={() => dispatch({ op: 'stop' })}>
        <Icon name="stop" size="s" />
        {t('captions.stop_presentation')}
      </Button>
    </div>
  );
}

/** Display selection never launches a projection or changes recording languages. */
export function OutputControls(props: ControlsProps) {
  const { scene, personalOpen, native, onToggleWindow } = props;
  const { outputs, dispatch } = native;
  const hidden = outputs.audience && outputs.screens.length === 1;
  return (
    <div className="output-options">
      {scene === 'SelfView'
        ? hidden
          ? <span className="output-warning">{t('captions.personal_hidden')}</span>
          : (
            <div className="output-actions">
              <Button variant={personalOpen ? 'ghost' : 'primary'} onClick={onToggleWindow}>
                <Icon name={personalOpen ? 'eye-off' : 'captions'} size="s" />
                {personalOpen ? t('captions.hide') : t('captions.show')}
              </Button>
              {personalOpen && (
                <Pill quiet onClick={() => dispatch({ op: 'recover' })}>
                  <Icon name="undo" size="s" />
                  {t('captions.recover')}
                </Pill>
              )}
            </div>
          )
        : !outputs.audience && (
          <DisplayPicker {...props} scene={scene} key={outputs.screens.map(d => d.id).join()} />
        )}
      <DisplayLanguages {...props} />
    </div>
  );
}
