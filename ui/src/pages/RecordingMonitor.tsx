import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { Column } from '$proto/Column';
import type { Status } from '$proto/Status';
import { langName, t, word } from '../bus';
import { waveLevel, captionState, type MeterReading } from '../bus/monitor';
import { Icon } from '../ds/icons';
import { healthView } from '../ds/stateView';
import type { WaveStage } from '../ds/VoiceWave';
import { RecordingInput, type AudioInputControl } from './RecordingInput';

const icons = {
  paused: 'pause', live: 'captions', quiet: 'captions-wait', review: 'captions-alert',
  lost: 'captions-off', connecting: 'refresh', behind: 'captions-wait', off: 'captions-off',
} as const;

type Props = {
  status: Status;
  columns?: readonly Column[];
  input: MeterReading;
  sampled: boolean;
  stage?: WaveStage;
  showDevice?: boolean;
  device: string;
  system: boolean;
  audioInput?: AudioInputControl;
};

const NO_COLUMNS: readonly Column[] = [];
const why = (status: Status) => (status.is === 'AudioOnly' ? status.why : null);

function sameMonitor(a: Props, b: Props) {
  return a.status.is === b.status.is && why(a.status) === why(b.status)
    && (a.columns ?? NO_COLUMNS) === (b.columns ?? NO_COLUMNS)
    && a.input.quiet === b.input.quiet && a.input.review === b.input.review
    && a.stage === b.stage
    && a.showDevice === b.showDevice
    && (a.showDevice || (a.input.rms === b.input.rms && a.input.subRms === b.input.subRms))
    && a.sampled === b.sampled && a.device === b.device && a.system === b.system
    && a.audioInput === b.audioInput;
}

/** The waveform always reflects the captured input, independent of caption availability. A new level alone re-renders it only while it draws the waveform. */
export const RecordingMonitor = memo(function RecordingMonitor({
  status, input, sampled, stage, showDevice, device, system, audioInput, columns = NO_COLUMNS,
}: Props) {
  const [detail, setDetail] = useState<'caption' | null>(null);
  const [inputOpen, setInputOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const state = captionState(status, input);
  const subLevels = useMemo(() => input.subRms?.map(waveLevel), [input.subRms]);
  const waveStage: WaveStage = stage ?? (status.is === 'Paused' ? 'paused' : !sampled && input.at === 0 ? 'connecting' : 'recording');
  const openInput = useCallback((next: boolean) => {
    setInputOpen(next);
    if (next) setDetail(null);
  }, []);
  const problems = state === 'lost' || state === 'behind'
    ? columns.filter(c => c.health.is !== 'Live') : [];
  const captionTip = problems.length ? t('live.details')
    : state === 'review' ? t(system ? 'meter.system' : 'meter.review')
    : state === 'connecting' || state === 'behind' ? t(`meter.${state}`) : null;
  const intentionallyOff = status.is === 'AudioOnly' && status.why === 'captions.off';
  const captionLabel = intentionallyOff ? t('meter.off') : state === 'paused' ? t('meter.paused')
    : state === 'quiet' ? t('meter.quiet') : t('viewer.live');
  const soundTip = sampled && input.quiet ? (system ? t('overview.quiet') : t('meter.low')) : null;
  const open = detail === 'caption' && !captionTip ? null : detail;

  useEffect(() => {
    if (!open) {
      if (detail) setDetail(null);
      return;
    }
    const outside = (e: PointerEvent) => {
      if (!root.current?.contains(e.target as Node)) setDetail(null);
    };
    const close = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setDetail(null);
    };
    document.addEventListener('pointerdown', outside);
    document.addEventListener('keydown', close);
    return () => {
      document.removeEventListener('pointerdown', outside);
      document.removeEventListener('keydown', close);
    };
  }, [detail, open]);

  return (
    <div className="record-monitor" ref={root} data-state={state}
      data-low={input.quiet || !sampled} data-detail={open ?? (inputOpen ? 'input' : null)}
      onBlur={e => { if (!e.currentTarget.contains(e.relatedTarget)) setDetail(null); }}>
      <RecordingInput label={soundTip ? device + ' · ' + soundTip : device} device={device}
        level={showDevice ? undefined : waveLevel(input.rms)} subLevels={showDevice ? undefined : subLevels}
        stage={waveStage} live={sampled} paused={status.is === 'Paused'}
        control={audioInput} onOpenChange={openInput} />
      {soundTip && <span className="monitor-tip input-tip" role="tooltip">{soundTip}</span>}
      {!captionTip ? (
        <span className="monitor-captions" role="img" aria-label={captionLabel}
          title={intentionallyOff ? captionLabel : undefined} aria-hidden={status.is === 'AudioOnly' && !intentionallyOff}>
          <Icon name={icons[state]} />
        </span>
      ) : (<>
        <button type="button" className="monitor-captions" aria-label={captionTip}
          aria-expanded={detail === 'caption'}
          onClick={() => setDetail(detail === 'caption' ? null : 'caption')}>
          <Icon name={icons[state]} />
        </button>
        <span className="monitor-tip caption-tip" role="tooltip">{captionTip}</span>
      </>)}
      {open && (
        <div className="monitor-detail" role="group" aria-label={t('live.details')}>
          {problems.length ? problems.map(({ language, health }) => {
              const { labelKey, whyCode } = healthView(health);
              return (
                <div key={language}>
                  <strong>{langName(language, language)}</strong>
                  <div>{whyCode ? `${t(labelKey)} · ${word('code', whyCode)}` : t(labelKey)}</div>
                </div>
              );
            }) : <span>{captionTip}</span>}
        </div>
      )}
    </div>
  );
}, sameMonitor);
