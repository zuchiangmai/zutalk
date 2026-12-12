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

type Props = { data: Overview; onJump: (line: OverviewAnchor) => void };

/** Inspect one shared clock. Only explicit activation scrolls the transcript. */
export function RecordingOverview({ data, onJump }: Props) {
  const { bins, width, duration, pending } = data;
  const [chosen, setChosen] = useState<number | null>(null);
  const [inspecting, setInspecting] = useState(false);
  const sound = bins.some(b => b.seen);
  const text = bins.some(b => b.words || b.lost);
  if (!bins.length || (!pending && !text && !sound)) return null;
  const issues = bins.flatMap((b, i) =>
    (b.review || b.lost) && (i === 0 || evidence(bins[i - 1]) !== evidence(b)) ? [i] : []);
  const index = Math.min(bins.length - 1, chosen ?? issues[0] ?? 0);
  const current = bins[index];
  let start = index;
  let end = index + 1;
  if (current.lost || current.review) {
    while (start > 0 && evidence(bins[start - 1]) === evidence(current)) start--;
    while (end < bins.length && evidence(bins[end]) === evidence(current)) end++;
  }
  const time = clock(start * width) + ' – ' + clock(Math.min(duration, end * width));
  const summary = t(`overview.${evidence(current)}`);
  const title = t(sound || pending ? 'overview.title' : 'overview.textOnly');
  const position = (x: number, rect: DOMRect) => {
    if (!rect.width) return index;
    const pos = Math.floor((x - rect.left) * duration / rect.width / width);
    return Math.max(0, Math.min(bins.length - 1, pos));
  };
  const canJump = bins.some(b => b.anchor);
  const activate = (pos: number) => {
    setChosen(pos);
    const target = nearest(bins, pos);
    if (target) onJump(target);
  };
  const point = 100 * Math.min(duration, (index + 0.5) * width) / duration;
  const select = (pos: number) => {
    setChosen(pos);
    setInspecting(true);
  };
  const next = () => select(chosen === null && !inspecting ? issues[0] : issues.find(i => i > index) ?? issues[0]);
  return (
    <section className="audio-overview" aria-label={title} aria-busy={pending}
      data-audio={sound || !!pending} onPointerLeave={() => setInspecting(false)}
      onBlur={e => { if (!e.currentTarget.contains(e.relatedTarget)) setInspecting(false); }}
      onKeyDown={e => { if (e.key === 'Escape') setInspecting(false); }}>
      <div className="overview-axis" role="slider" tabIndex={0}
        aria-label={title} aria-valuemin={0} aria-valuemax={bins.length - 1}
        aria-valuenow={index} aria-valuetext={time + ' · ' + summary}
        aria-description={canJump ? t('overview.jump') : undefined}
        data-jump={canJump} onFocus={() => setInspecting(true)}
        onPointerMove={e => select(position(e.clientX, e.currentTarget.getBoundingClientRect()))}
        onClick={e => {
          setInspecting(true);
          activate(e.detail === 0 ? index : position(e.clientX, e.currentTarget.getBoundingClientRect()));
        }}
        onKeyDown={e => {
          const steps: Record<string, number> = {
            ArrowLeft: index - 1, ArrowRight: index + 1, ArrowUp: index + 1,
            ArrowDown: index - 1, Home: 0, End: bins.length - 1,
          };
          if (Object.hasOwn(steps, e.key)) {
            e.preventDefault();
            select(Math.max(0, Math.min(bins.length - 1, steps[e.key])));
          } else if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            activate(index);
          }
        }}>
        {bins.map((b, i) => {
          const quiet = !b.seen || b.rms <= QUIET_RMS;
          const height = b.seen && !quiet ? 3 + 34 * barScale(b.rms) ** 2 : 3;
          return (
            <span key={i} className="overview-bin" aria-hidden="true"
              style={{ flexGrow: Math.min(width, duration - i * width) / width }}
              data-evidence={evidence(b)} data-quiet={quiet} data-words={b.words}>
              <i style={{ height, opacity: b.seen || b.words ? 1 : 0.35 }} />
            </span>
          );
        })}
        {inspecting && (
          <>
            <i className="overview-cursor" aria-hidden="true" style={{ left: point + '%' }} />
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
