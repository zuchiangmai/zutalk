import { useRef, useState } from 'react';
import type { OverviewAnchor } from '$proto/OverviewAnchor';
import { clock, t, useSource, word } from '../bus';
import { LISTEN_SKIP_MS, listenSource, skipListen, toggleListen } from '../bus/listen';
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
  listen?: 'ready' | 'held' | 'none';
};

/**
 * A hover previews a point. Only an explicit selection moves the transcript, and the playback with it.
 * `held` is audio that may not sound now: another recording is under way and its microphone would take it in.
 */
export function RecordingOverview({ data, selectedMs, onJump, listen }: Props) {
  const { bins, width, duration, pending } = data;
  const [preview, setPreview] = useState<number | null>(null);
  const [scrub, setScrub] = useState<number | null>(null);
  const dragging = useRef(false);
  const heard = useSource(listenSource);
  const player = listen === 'ready' && heard.id === data.id ? heard : null;
  const sounding = player?.status === 'playing' || player?.status === 'loading';
  const playhead = scrub ?? (player && player.status !== 'idle' ? player.at : null);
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
  const exact = (x: number, rect: DOMRect) =>
    rect.width ? Math.max(0, Math.min(duration, (x - rect.left) * duration / rect.width)) : null;
  const canJump = listen === 'ready' || bins.some(b => b.anchor);
  const activate = (pos: number, at: number | null = null) => {
    setPreview(pos);
    const end = Math.min(duration, (pos + 1) * width);
    onJump(at ?? (pos * width + end) / 2, nearest(bins, pos));
  };
  const drop = () => {
    dragging.current = false;
    setScrub(null);
  };
  const point = 100 * (index * width + Math.min(width, duration - index * width) / 2) / duration;
  const next = () => activate(issues.find(i => i > (selected ?? -1)) ?? issues[0]);
  const hide = () => setPreview(null);
  return (
    <section className="audio-overview" aria-label={title} aria-busy={pending}
      data-audio={sound || !!pending} data-listening={playhead !== null} onPointerLeave={hide}
      onBlur={e => { if (!e.currentTarget.contains(e.relatedTarget)) hide(); }}
      onKeyDown={e => { if (e.key === 'Escape') hide(); }}>
      {listen === 'held' && (
        <button type="button" className="icon-btn overview-play" data-state="held" disabled
          aria-label={t('listen.play')} aria-describedby={data.id + '-listen-held'} title={t('listen.recording')}>
          <Icon name="play" />
        </button>
      )}
      {listen === 'ready' && (
        <button type="button" className="icon-btn overview-play" data-state={player?.status ?? 'idle'}
          aria-label={t(sounding ? 'listen.pause' : 'listen.play')} aria-busy={player?.status === 'loading'}
          title={t(sounding ? 'listen.pause' : player?.status === 'error' ? 'listen.retry' : 'listen.play')}
          onClick={toggleListen}>
          <Icon name={sounding ? 'pause' : 'play'} />
        </button>
      )}
      <div className="overview-axis" role="slider" tabIndex={0}
        aria-label={title} aria-valuemin={0} aria-valuemax={bins.length - 1}
        aria-valuenow={index} aria-valuetext={time + ' · ' + summary}
        aria-description={canJump ? t('overview.jump') : undefined}
        data-jump={canJump} onFocus={() => setPreview(index)} onPointerLeave={hide}
        onPointerDown={e => {
          if (listen !== 'ready' || e.button !== 0) return;
          dragging.current = true;
          e.currentTarget.setPointerCapture?.(e.pointerId);
        }}
        onPointerUp={drop} onPointerCancel={drop}
        onPointerMove={e => {
          const rect = e.currentTarget.getBoundingClientRect();
          setPreview(position(e.clientX, rect));
          if (dragging.current) setScrub(exact(e.clientX, rect));
        }}
        onClick={e => {
          const rect = e.currentTarget.getBoundingClientRect();
          if (e.detail === 0) activate(index);
          else activate(position(e.clientX, rect), listen === 'ready' ? exact(e.clientX, rect) : null);
        }}
        onKeyDown={e => {
          if (player && playhead !== null && (e.key === 'ArrowLeft' || e.key === 'ArrowRight' || e.key === ' ')) {
            e.preventDefault();
            if (e.key === ' ') toggleListen();
            else skipListen(e.key === 'ArrowLeft' ? -LISTEN_SKIP_MS : LISTEN_SKIP_MS);
            return;
          }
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
              data-evidence={evidence(b)} data-quiet={quiet} data-words={b.words}
              data-played={playhead === null ? undefined : i * width < playhead}>
              <i style={{ height, opacity: b.seen || b.words ? 1 : 0.35 }} />
            </span>
          );
        })}
        {(playhead ?? selectedMs) !== null && (
          <i className="overview-pin" aria-hidden="true" data-playing={playhead !== null}
            style={{ left: Math.min(100, Math.max(0, (playhead ?? selectedMs ?? 0) / duration * 100)) + '%' }} />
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
      {listen === 'ready' && (
        <span className="overview-time num" aria-label={t('listen.position')}>
          {clock(playhead ?? 0)} / {clock(player?.duration || duration)}
        </span>
      )}
      {issues.length > 0 && (
        <button type="button" className="overview-next" aria-label={t('overview.next')}
          title={t('overview.next')} onClick={next} data-lost={issues.every(i => bins[i].lost)}>
          <Icon name="captions-alert" size="s" />
          <Icon name="chevron-right" size="s" />
        </button>
      )}
      {player?.status === 'loading' && <span className="record-sr" role="status">{t('listen.loading')}</span>}
      {player?.status === 'error' && (
        <p className="overview-note" role="alert" data-tone="warn">
          {t('listen.failed', word('code', player.error ?? 'listen.read'))}
        </p>
      )}
      {listen === 'none' && <p className="overview-note" role="note">{t('listen.none')}</p>}
      {listen === 'held' && (
        <p id={data.id + '-listen-held'} className="overview-note" role="note">{t('listen.recording')}</p>
      )}
    </section>
  );
}
