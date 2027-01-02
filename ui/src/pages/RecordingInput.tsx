import { Menu } from '@base-ui/react/menu';
import { memo, useEffect, useRef, useState, type CSSProperties } from 'react';
import type { Device } from '$proto/Device';
import type { Setup } from '$proto/Setup';
import { resolvedThemeSource, t, useSource } from '../bus';
import { levelSource, type RecordingInput as Hearing } from '../bus/channel';
import {
  METER_FLOOR_DB, METER_LOUD_DB, METER_LOW_DB, METER_READOUT_MS, METER_SAMPLE_MS,
  meterPosition, meterReadout, meterSettled, meterTarget, meterVerdict, restingMeter, stepMeter,
  type MeterMotion, type MeterTarget, type MeterVerdict,
} from '../bus/monitor';
import { Icon } from '../ds/icons';
import { VoiceWave, type WaveStage } from '../ds/VoiceWave';
import { applyAudioInputChoice, buildAudioInputChoices, type AudioInputChoice } from './AudioInputMenu';

const FRAME_LIMIT_MS = 100;
const PANEL_GAP_PX = 12;
const PANEL_EDGE_PX = 12;
const SCALE_MARKS_DB = [METER_FLOOR_DB, METER_LOW_DB, -20, 0];
const EMPTY_FILL = 'scaleX(0)';
const EMPTY_HOLD = 'translateX(-100%)';
const NO_READING = '—';
const MINUS = '−';
const percent = (db: number) => `${meterPosition(db) * 100}%`;
const ZONES = { '--meter-low': percent(METER_LOW_DB), '--meter-loud': percent(METER_LOUD_DB) } as CSSProperties;
const signed = (db: number) => (db < 0 ? MINUS + -db : String(db));

/** What the recording page needs to offer the same input choices as the home page. */
export type AudioInputControl = {
  setup: Setup;
  inUse: Hearing;
  devices: readonly Device[];
  systemAudio: boolean;
  onSetup: (setup: Setup) => void;
  onRefreshDevices?: () => void;
};

function InputLevelMeter({ live, paused }: { live: boolean; paused: boolean }) {
  const meter = useRef<HTMLDivElement>(null);
  const fill = useRef<HTMLElement>(null);
  const hold = useRef<HTMLElement>(null);
  const number = useRef<HTMLSpanElement>(null);
  const [heard, setHeard] = useState<MeterVerdict>('none');
  const verdict = live ? heard : 'none';

  useEffect(() => {
    const parts = { meter: meter.current, fill: fill.current, hold: hold.current, number: number.current };
    if (!live || !parts.meter || !parts.fill || !parts.hold || !parts.number) return;
    const still = globalThis.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? false;
    let motion: MeterMotion = restingMeter();
    let frame = 0;
    let drawnAt = 0;
    let readAt = -METER_READOUT_MS;
    const draw = (now: number, elapsedMs: number) => {
      const to: MeterTarget = meterTarget(levelSource.getSnapshot());
      motion = stepMeter(motion, to, elapsedMs);
      parts.fill!.style.transform = `scaleX(${meterPosition(motion.level)})`;
      parts.hold!.style.transform = `translateX(${(meterPosition(motion.peak) - 1) * 100}%)`;
      const settled = meterSettled(motion, to);
      if (settled || now - readAt >= METER_READOUT_MS) {
        readAt = now;
        const whole = meterReadout(motion);
        parts.number!.textContent = `${whole === null ? '≤ ' + signed(METER_FLOOR_DB) : signed(whole)} dBFS`;
        parts.meter!.setAttribute('aria-valuenow', String(whole ?? METER_FLOOR_DB));
        setHeard(meterVerdict(motion));
      }
      return settled;
    };
    const run = (now: number) => {
      frame = 0;
      const settled = draw(now, Math.min(FRAME_LIMIT_MS, Math.max(0, now - drawnAt)));
      drawnAt = now;
      if (!settled) frame = requestAnimationFrame(run);
    };
    const sample = () => {
      if (still) draw(performance.now(), METER_SAMPLE_MS);
      else if (!frame) {
        drawnAt = performance.now();
        frame = requestAnimationFrame(run);
      }
    };
    sample();
    const stop = levelSource.subscribe(sample);
    return () => {
      stop();
      if (frame) cancelAnimationFrame(frame);
      parts.fill!.style.transform = EMPTY_FILL;
      parts.hold!.style.transform = EMPTY_HOLD;
      parts.number!.textContent = NO_READING;
      parts.meter!.removeAttribute('aria-valuenow');
    };
  }, [live]);

  const said = verdict === 'none' ? t(paused ? 'status.Paused' : 'meter.none') : t(`meter.verdict.${verdict}`);
  return (
    <div className="input-meter" data-verdict={verdict}>
      <div className="monitor-scale">
        <span className="input-meter-verdict" role="status">{said}</span>
        <span className="num" ref={number}>{NO_READING}</span>
      </div>
      <div className="input-meter-track" ref={meter} role="meter" aria-label={t('meter.level')}
        aria-valuemin={METER_FLOOR_DB} aria-valuemax={0} aria-valuetext={said} style={ZONES}>
        <i className="input-meter-fill" ref={fill} style={{ transform: EMPTY_FILL }} />
        <i className="input-meter-hold" ref={hold} style={{ transform: EMPTY_HOLD }} />
      </div>
      <div className="input-meter-marks" aria-hidden="true">
        {SCALE_MARKS_DB.map(db => <span key={db} style={{ left: percent(db) }}>{signed(db)}</span>)}
      </div>
    </div>
  );
}

function sameInput(a: Hearing, b: Hearing) {
  return a.sound === b.sound && a.device === b.device;
}

function unplugged({ sound, device }: Hearing, devices: readonly Device[]) {
  return sound !== 'System' && device !== null && !devices.some(each => each.id === device);
}

function activeChoice(setup: Hearing, devices: readonly Device[], systemAudio: boolean) {
  const { microphones, computerModes } = buildAudioInputChoices(setup, devices, systemAudio);
  return [...microphones, ...computerModes].find(choice => choice.active)?.id ?? null;
}

type PanelProps = { device: string; live: boolean; paused: boolean; control?: AudioInputControl };

const InputPanel = memo(function InputPanel({ device, live, paused, control }: PanelProps) {
  const choices = control && buildAudioInputChoices(control.setup, control.devices, control.systemAudio);
  const all = choices ? [...choices.microphones, ...choices.computerModes] : [];
  const inUse = control ? activeChoice(control.inUse, control.devices, control.systemAudio) : null;
  const waiting = control ? !sameInput(control.setup, control.inUse) : false;
  const fallen = control ? !waiting && unplugged(control.inUse, control.devices) : false;
  const item = (choice: AudioInputChoice) => (
    <Menu.RadioItem key={choice.id} value={choice.id} closeOnClick={false}
      className={`menu-i audio-menu-item${choice.active ? ' on' : ''}`}>
      <span className="audio-menu-check" aria-hidden="true">
        <Menu.RadioItemIndicator><Icon name="check" size="s" /></Menu.RadioItemIndicator>
      </span>
      <span className="audio-menu-text">{choice.label}</span>
      {waiting && choice.id === inUse && <span className="input-panel-tag">{t('input.in_use')}</span>}
    </Menu.RadioItem>
  );
  return (
    <>
      <div className="input-panel-head">
        <strong>{device}</strong>
        <InputLevelMeter live={live} paused={paused} />
      </div>
      {control && choices && (
        <Menu.RadioGroup aria-label={t('device')} value={all.find(choice => choice.active)?.id ?? ''}
          onValueChange={(id: string) => {
            const choice = all.find(each => each.id === id);
            if (!choice || choice.active) return;
            control.onSetup(applyAudioInputChoice(control.setup, choice));
            control.onRefreshDevices?.();
          }}>
          <Menu.Separator className="input-panel-rule" />
          {choices.microphones.map(item)}
          <Menu.Separator className="input-panel-rule" />
          {!control.systemAudio && <p className="audio-menu-note" role="note">{t('audio.system_unavailable')}</p>}
          {choices.computerModes.map(item)}
        </Menu.RadioGroup>
      )}
      {waiting && <p className="input-panel-next" role="note">{t('input.next', device)}</p>}
      {fallen && <p className="input-panel-next" role="note">{t('input.fallback', device)}</p>}
    </>
  );
});

type Props = PanelProps & {
  label: string;
  level?: number;
  subLevels?: readonly number[];
  stage?: WaveStage;
  onOpenChange?: (open: boolean) => void;
};

/** The recording bar's input button; its panel is anchored to the button and lists the inputs. Its meter draws between the 10 Hz samples on its own nodes, so a new level renders nothing outside the meter. */
export const RecordingInput = memo(function RecordingInput({ label, level, subLevels, stage, onOpenChange, ...panel }: Props) {
  const theme = useSource(resolvedThemeSource);
  const refresh = panel.control?.onRefreshDevices;
  return (
    <Menu.Root modal={false} onOpenChange={open => {
      if (open) refresh?.();
      onOpenChange?.(open);
    }}>
      <Menu.Trigger className="monitor-input" aria-label={label}>
        {level === undefined ? <span className="monitor-device">{panel.device}</span>
          : <VoiceWave className="meter" active={panel.live} level={level} subLevels={subLevels} stage={stage} />}
        <Icon name="chevron-down" size="s" />
      </Menu.Trigger>
      <Menu.Portal className="zt" data-theme={theme}>
        <Menu.Positioner className="input-panel-position" side="top" align="center"
          sideOffset={PANEL_GAP_PX} collisionPadding={PANEL_EDGE_PX}>
          <Menu.Popup className="input-panel" aria-label={t('device')}>
            <InputPanel {...panel} />
          </Menu.Popup>
        </Menu.Positioner>
      </Menu.Portal>
    </Menu.Root>
  );
});
