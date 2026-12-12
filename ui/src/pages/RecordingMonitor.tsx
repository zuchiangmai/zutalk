import { useEffect, useRef, useState } from 'react';
import type { Status } from '$proto/Status';
import { t, word } from '../bus';
import { captionState, dbfs, type MeterReading } from '../bus/monitor';
import { Icon } from '../ds/icons';

const icons = {
  paused: 'pause', live: 'captions', quiet: 'captions-wait', review: 'captions-alert',
  lost: 'captions-off', connecting: 'refresh', behind: 'captions-wait', off: 'captions-off',
} as const;

type Props = {
  status: Status;
  input: MeterReading;
  device: string;
  system: boolean;
  onReconnect: () => void;
};

/** Input strength, live caption health and a single retry action when the link fails. */
export function RecordingMonitor({ status, input, device, system, onReconnect }: Props) {
  const [detail, setDetail] = useState<'input' | 'caption' | null>(null);
  const root = useRef<HTMLDivElement>(null);
  const state = captionState(status, input);
  const lost = state === 'lost';
  const level = Math.round(dbfs(input.rms));
  const captionTip = state === 'live' ? null : state === 'off' && status.is === 'AudioOnly' && status.why !== 'captions.off'
    ? word('code', status.why)
    : state === 'review' && system ? t('meter.system') : t(`meter.${state}`);
  const soundTip = state === 'paused' ? t('meter.paused')
    : state === 'review' ? captionTip
    : input.quiet ? (system ? t('overview.quiet') : t('meter.low')) : null;
  const open = detail === 'caption' && (!captionTip || lost) ? null : detail;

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
      data-low={input.quiet || state === 'paused'} data-detail={open}
      onBlur={e => { if (!e.currentTarget.contains(e.relatedTarget)) setDetail(null); }}>
      <button type="button" className="monitor-input" aria-label={soundTip ? device + ' · ' + soundTip : device}
        aria-expanded={detail === 'input'} onClick={() => setDetail(detail === 'input' ? null : 'input')}>
        <Icon name={system ? 'waveform' : 'mic'} />
        <span className="meter" aria-hidden="true">
          {input.bars.map((scale, idx) => <i key={idx} style={{ transform: `scaleY(${scale})` }} />)}
        </span>
        <Icon name="chevron-down" size="s" />
      </button>
      {soundTip && <span className="monitor-tip input-tip" role="tooltip">{soundTip}</span>}
      {!captionTip ? (
        <span className="monitor-captions" role="img" aria-label={t('viewer.live')}>
          <Icon name="captions" />
        </span>
      ) : (<>
        <button type="button" className="monitor-captions" aria-label={captionTip}
          aria-expanded={lost ? undefined : detail === 'caption'}
          onClick={() => {
            if (lost) {
              setDetail(null);
              onReconnect();
            } else setDetail(detail === 'caption' ? null : 'caption');
          }}>
          <Icon name={icons[state]} />
          {lost && <Icon name="refresh" className="retry-icon" />}
        </button>
        <span className="monitor-tip caption-tip" role="tooltip">{captionTip}</span>
      </>)}
      <span className="record-sr" aria-live="polite">{state === 'review' ? captionTip : ''}</span>
      {open && (
        <div className="monitor-detail" role="group" aria-label={t('device')}>
          {detail === 'input' && (
            <>
              <strong>{device}</strong>
              <div className="monitor-scale">
                <span>{t('meter.level')}</span>
                <span className="num">{level <= -60 ? '≤ −60' : level} dBFS</span>
              </div>
              <div className="monitor-track" aria-hidden="true">
                <i style={{ width: `${(level + 60) / 0.6}%` }} />
              </div>
            </>
          )}
          {detail === 'input' ? soundTip && <span>{soundTip}</span> : <span>{captionTip}</span>}
        </div>
      )}
    </div>
  );
}
