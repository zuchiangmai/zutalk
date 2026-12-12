import { useState } from 'react';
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

/** One time axis for sampled input and live text activity. Pointer and arrow keys inspect a span. */
export function RecordingOverview({ data }: { data: Overview }) {
  const { bins, width, duration } = data;
  const [chosen, setChosen] = useState<number | null>(null);
  if (!bins.length) return null;
  const firstIssue = bins.findIndex(b => b.review || b.lost);
  const index = chosen ?? Math.max(0, firstIssue);
  const current = bins[index];
  let start = index;
  let end = index + 1;
  if (current.lost || current.review) {
    while (start > 0 && evidence(bins[start - 1]) === evidence(current)) start--;
    while (end < bins.length && evidence(bins[end]) === evidence(current)) end++;
  }
  const time = `${clock(start * width)} – ${clock(Math.min(duration, end * width))}`;
  const summary = t(`overview.${evidence(current)}`);
  const selectAt = (x: number, rect: DOMRect) => {
    const pos = Math.floor((x - rect.left) * duration / rect.width / width);
    setChosen(Math.max(0, Math.min(bins.length - 1, pos)));
  };

  return (
    <section className="audio-overview" aria-label={t('overview.title')}>
      <div className="overview-head">
        <strong>{t('overview.title')}</strong>
        <span className="num">{time}</span>
        <span data-evidence={evidence(current)}>{summary}</span>
      </div>
      <div className="overview-strip">
        <div className="overview-key" aria-hidden="true">
          <Icon name="mic" size="s" />
          <Icon name="captions" size="s" />
        </div>
        <div className="overview-axis" role="slider" tabIndex={0}
          aria-label={t('overview.title')} aria-valuemin={0} aria-valuemax={bins.length - 1}
          aria-valuenow={index} aria-valuetext={time + ' · ' + summary}
          onPointerMove={e => selectAt(e.clientX, e.currentTarget.getBoundingClientRect())}
          onPointerDown={e => selectAt(e.clientX, e.currentTarget.getBoundingClientRect())}
          onKeyDown={e => {
            const steps: Record<string, number> = {
              ArrowLeft: index - 1, ArrowRight: index + 1, ArrowUp: index + 1,
              ArrowDown: index - 1, Home: 0, End: bins.length - 1,
            };
            if (Object.hasOwn(steps, e.key)) {
              e.preventDefault();
              setChosen(Math.max(0, Math.min(bins.length - 1, steps[e.key])));
            }
          }}>
          {bins.map((b, i) => (
            <span key={i} className="overview-bin" aria-hidden="true"
              style={{ flexGrow: Math.min(width, duration - i * width) / width }}
              data-evidence={evidence(b)} data-current={i === index} data-words={b.words}>
              <i style={{ height: b.seen ? 24 * barScale(b.rms) : 0 }} />
            </span>
          ))}
        </div>
      </div>
      <div className="overview-ticks num">
        <span>{clock(0)}</span>
        <span>{clock(duration / 2)}</span>
        <span>{clock(duration)}</span>
      </div>
    </section>
  );
}
