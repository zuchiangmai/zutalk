import { useState } from 'react';
import type { OverviewAnchor } from '$proto/OverviewAnchor';
import { clock, t } from '../bus';
import { barScale, QUIET_RMS, type Interval, type Overview } from '../bus/monitor';
import { Icon } from '../ds/icons';

function evidence(bin: Interval) {
  if (bin.lost) return 'lost';
  if (bin.review) return 'review';
  if (bin.words) return 'words';
  if (!bin.seen) return 'unknown';
  if (bin.off) return 'off';
  return bin.rms <= QUIET_RMS ? 'quiet' : 'sound';
}

function nearest(bins: Interval[], index: number) {
  for (let offset = 0; offset < bins.length; offset++) {
    const line = bins[index - offset]?.anchor ?? bins[index + offset]?.anchor;
    if (line) return line;
  }
  return null;
}

type Props = {
  data: Overview;
  selectedMs: number | null;
  onJump: (at: number, line: OverviewAnchor | null) => void;
};

/** A hover previews a point. Only an explicit selection moves the transcript. */
export function RecordingOverview({ data, selectedMs, onJump }: Props) {
  const { bins, width, duration, pending } = data;
  const [preview, setPreview] = useState<number | null>(null);
  const sound = bins.some(b => b.seen);
  const text = bins.some(b => b.words || b.lost);
  if (!duration || !bins.length || (!pending && !text && !sound)) return null;
  const issues = bins.flatMap((b, i) =>
    (b.review || b.lost) && (i === 0 || evidence(bins[i - 1]) !== evidence(b)) ? [i] : []);
  const clamp = (i: number) => Math.max(0, Math.min(bins.length - 1, i));
  const selected = selectedMs === null ? null : clamp(Math.floor(selectedMs / width));
  const index = clamp(preview ?? selected ?? issues[0] ?? 0);
  const current = bins[index];
  const instant = selected === index && selectedMs !== null
    ? selectedMs : index * width + Math.min(width, duration - index * width) / 2;
  const time = clock(instant);
  const summary = t(`overview.${evidence(current)}`);
  const title = t(sound || pending ? 'overview.title' : 'overview.textOnly');
  const position = (x: number, rect: DOMRect) =>
    rect.width ? clamp(Math.floor((x - rect.left) * duration / rect.width / width)) : index;
  const canJump = bins.some(b => b.anchor);
  const activate = (pos: number) => {
    setPreview(pos);
    const end = Math.min(duration, (pos + 1) * width);
    onJump((pos * width + end) / 2, nearest(bins, pos));
  };
  const point = 100 * (index * width + Math.min(width, duration - index * width) / 2) / duration;
  const next = () => activate(issues.find(i => i > (selected ?? -1)) ?? issues[0]);
  const hide = () => setPreview(null);
  return (
    <section className="audio-overview" aria-label={title} aria-busy={pending}
      data-audio={sound || !!pending} onPointerLeave={hide}
      onBlur={e => { if (!e.currentTarget.contains(e.relatedTarget)) hide(); }}
      onKeyDown={e => { if (e.key === 'Escape') hide(); }}>
      <div className="overview-axis" role="slider" tabIndex={0}
        aria-label={title} aria-valuemin={0} aria-valuemax={bins.length - 1}
        aria-valuenow={index} aria-valuetext={time + ' · ' + summary}
        aria-description={canJump ? t('overview.jump') : undefined}
        data-jump={canJump} onFocus={() => setPreview(index)} onPointerLeave={hide}
        onPointerMove={e => setPreview(position(e.clientX, e.currentTarget.getBoundingClientRect()))}
        onClick={e => {
          activate(e.detail === 0 ? index : position(e.clientX, e.currentTarget.getBoundingClientRect()));
        }}
        onKeyDown={e => {
          const steps: Record<string, number> = {
            ArrowLeft: index - 1, ArrowRight: index + 1, ArrowUp: index + 1,
            ArrowDown: index - 1, Home: 0, End: bins.length - 1,
          };
          if (Object.hasOwn(steps, e.key)) {
            e.preventDefault();
            setPreview(clamp(steps[e.key]));
          } else if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            activate(index);
          }
        }}>
        {bins.map((b, i) => {
          const quiet = !b.seen || b.rms <= QUIET_RMS;
          const height = b.seen && !quiet ? 2 + 32 * barScale(b.rms) ** 2 : 2;
          return (
            <span key={i} className="overview-bin" aria-hidden="true"
              style={{ flexGrow: Math.min(width, duration - i * width) / width }}
              data-evidence={evidence(b)} data-quiet={quiet} data-words={b.words}>
              <i style={{ height, opacity: b.seen || b.words ? 1 : 0.35 }} />
            </span>
          );
        })}
        {selectedMs !== null && (
          <i className="overview-pin" aria-hidden="true"
            style={{ left: Math.min(100, Math.max(0, selectedMs / duration * 100)) + '%' }} />
        )}
        {preview !== null && (
          <>
            {selected !== index && <i className="overview-cursor" aria-hidden="true" style={{ left: point + '%' }} />}
            <span className="overview-tip" role="tooltip" data-evidence={evidence(current)}
              style={{ left: point + '%', transform: 'translateX(-' + point + '%)' }}>
              <span className="num">{time}</span>
              {(pending || !sound || !current.words || current.lost || current.review) && (
                <span>{pending ? t('overview.pending') : !sound && !current.lost ? t('overview.unavailable') : summary}</span>
              )}
            </span>
          </>
        )}
      </div>
      {issues.length > 0 && (
        <button type="button" className="overview-next" aria-label={t('overview.next')}
          title={t('overview.next')} onClick={next} data-lost={issues.every(i => bins[i].lost)}>
          <Icon name="captions-alert" size="s" />
          <Icon name="chevron-right" size="s" />
        </button>
      )}
    </section>
  );
}
