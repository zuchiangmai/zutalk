import { useEffect, useRef, useState } from 'react';
import type { Column } from '$proto/Column';
import type { Status } from '$proto/Status';
import { langName, t, word } from '../bus';
import { barScale, captionState, dbfs, type MeterReading } from '../bus/monitor';
import { Icon } from '../ds/icons';
import { healthView } from '../ds/stateView';

const icons = {
  paused: 'pause', live: 'captions', quiet: 'captions-wait', review: 'captions-alert',
  lost: 'captions-off', connecting: 'refresh', behind: 'captions-wait', off: 'captions-off',
} as const;

type Props = {
  status: Status;
  columns?: readonly Column[];
  input: MeterReading;
  inputStopped?: boolean;
  device: string;
  system: boolean;
};

/** The waveform always reflects the captured input, independent of caption availability. */
export function RecordingMonitor({ status, input, inputStopped, device, system, columns = [] }: Props) {
  const [detail, setDetail] = useState<'input' | 'caption' | null>(null);
  const root = useRef<HTMLDivElement>(null);
  const state = captionState(status, input);
  const sampled = !inputStopped && state !== 'paused' && (input.sampled ?? input.at > 0);
  const level = sampled ? Math.round(dbfs(input.rms)) : null;
  const problems = state === 'lost' ? columns.filter(c => c.health.is === 'Dead' || c.health.is === 'Stalled') : [];
  const captionTip = problems.length ? t('live.details')
    : state === 'review' ? t(system ? 'meter.system' : 'meter.review')
    : state === 'connecting' || state === 'behind' ? t(`meter.${state}`) : null;
  const captionLabel = state === 'paused' ? t('meter.paused') : state === 'quiet' ? t('meter.quiet') : t('viewer.live');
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
      data-low={input.quiet || !sampled} data-detail={open}
      onBlur={e => { if (!e.currentTarget.contains(e.relatedTarget)) setDetail(null); }}>
      <button type="button" className="monitor-input" aria-label={soundTip ? device + ' · ' + soundTip : device}
        aria-expanded={detail === 'input'} onClick={() => setDetail(detail === 'input' ? null : 'input')}>
        <Icon name={system ? 'waveform' : 'mic'} />
        <span className="meter" aria-hidden="true">
          {input.bars.map((scale, idx) => <i key={idx} style={{ transform: `scaleY(${sampled ? scale : barScale(0)})` }} />)}
        </span>
        <Icon name="chevron-down" size="s" />
      </button>
      {soundTip && <span className="monitor-tip input-tip" role="tooltip">{soundTip}</span>}
      {!captionTip ? (
        <span className="monitor-captions" role="img" aria-label={captionLabel} aria-hidden={status.is === 'AudioOnly'}>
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
        <div className="monitor-detail" role="group" aria-label={t(open === 'input' ? 'device' : 'live.details')}>
          {detail === 'input' && (
            <>
              <strong>{device}</strong>
              <div className="monitor-scale">
                <span>{t('meter.level')}</span>
                <span className="num">{level === null ? '—' : (level <= -60 ? '≤ −60' : level) + ' dBFS'}</span>
              </div>
              {level !== null && <div className="monitor-track" aria-hidden="true">
                <i style={{ width: `${(level + 60) / 0.6}%` }} />
              </div>}
            </>
          )}
          {detail === 'input' ? soundTip && <span>{soundTip}</span>
            : problems.length ? problems.map(({ language, health }) => {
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
}
