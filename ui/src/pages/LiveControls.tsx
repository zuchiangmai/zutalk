import { useEffect, useId, useRef, useState, type ReactNode } from 'react';
import type { Column } from '$proto/Column';
import type { Status } from '$proto/Status';
import type { Water } from '$proto/Water';
import { clock, t, word } from '../bus/words';
import { captionsDisabled } from '../bus/monitor';
import { quotaLimit } from '../bus/quota';
import { Icon } from '../ds/icons';
import { Pill } from '../ds/primitives';

type DisclosureProps = {
  label: string;
  trigger: ReactNode;
  placement: 'format' | 'quota';
  onOpen?: () => void;
  children: (close: () => void) => ReactNode;
};

/** A nonmodal group keeps the recording controls usable while inspecting settings. */
export function LiveDisclosure({ label, trigger, placement, onOpen, children }: DisclosureProps) {
  const [open, setOpen] = useState(false);
  const id = useId();
  const root = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const close = () => {
    setOpen(false);
    button.current?.focus();
  };
  useEffect(() => {
    if (!open) return;
    const outside = (event: Event) => {
      if (event.target instanceof Node && !root.current?.contains(event.target)) setOpen(false);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key === 'Escape') close();
    };
    document.addEventListener('pointerdown', outside);
    document.addEventListener('focusin', outside);
    document.addEventListener('keydown', escape);
    return () => {
      document.removeEventListener('pointerdown', outside);
      document.removeEventListener('focusin', outside);
      document.removeEventListener('keydown', escape);
    };
  }, [open]);
  return (
    <div ref={root} className={`live-disclosure live-${placement}`}>
      <button ref={button} className={placement === 'format' ? 'icon-btn' : 'pill'}
        type="button" aria-label={label} title={label} aria-expanded={open} aria-controls={open ? id : undefined}
        onClick={() => {
          if (!open) onOpen?.();
          setOpen(!open);
        }}>
        {trigger}
      </button>
      {open && (
        <div className="pop pop-right" role="group" aria-label={label} id={id}>
          {children(close)}
        </div>
      )}
    </div>
  );
}

type Notice =
  | RecordingProblem
  | { kind: 'quota'; message: string; canResume: boolean; hideEstimate: boolean }
  | { kind: 'review' | 'retrying' | 'reconnect' | 'settings' | 'signin' | 'off'; message: string };

type RecordingProblem = { kind: 'audio' | 'delayed'; message: string; inputStopped: boolean };

type NoticeProps = {
  status: Status;
  columns: readonly Column[];
  audioProblem: RecordingProblem | null;
  sampled: boolean;
  review: boolean;
  signedIn: boolean;
  quotaMs?: number | null;
  dailyBlocked?: boolean;
  quotaRefreshed?: boolean;
  onReconnect: () => void;
  onRefreshQuota?: () => void;
  onOpenSettings?: () => void;
  onSignIn?: () => void;
};

/** An input or disk problem takes precedence over caption recovery. */
export function recordingProblem(water?: Water | null): RecordingProblem | null {
  const input = water?.health.find(([stage]) => stage === 'Capture')?.[1].is;
  const saving = water?.health.find(([stage]) => stage === 'Tape')?.[1].is;
  const inputStopped = input != null && input !== 'Live';
  if (saving === 'Dead') return { kind: 'audio', message: t('code.tape'), inputStopped };
  if (input === 'Dead' || input === 'Stalled') return { kind: 'audio', message: t('code.audio.stalled'), inputStopped };
  if (saving === 'Stalled') return { kind: 'audio', message: t('code.tape.slow'), inputStopped };
  if (input === 'Slow') return { kind: 'delayed', message: t('live.input_delayed'), inputStopped };
  if (saving === 'Slow') return { kind: 'delayed', message: t('code.tape.slow'), inputStopped };
  return null;
}

function noticeFor(props: NoticeProps): Notice | null {
  const { status, columns, audioProblem, review, signedIn, quotaMs, dailyBlocked, onRefreshQuota } = props;
  if (audioProblem) return audioProblem;
  if (review) return { kind: 'review', message: t('live.review') };
  if (status.is !== 'AudioOnly' || status.why === 'file') return null;
  const why = status.why;
  if (why === 'captions.off') return { kind: 'off', message: t('meter.off') };
  if (why === 'captions.no_key') {
    return { kind: signedIn ? 'settings' : 'signin', message: word('code', why) };
  }
  const canResume = !captionsDisabled(why);
  if (canResume && columns.length && columns.every(c => c.health.is === 'Stalled')) {
    return { kind: 'retrying', message: t(why === 'silent' ? 'code.silent' : 'live.retrying') };
  }
  const limit = quotaLimit(why) ?? columns.map(c => c.health.is === 'Dead' && quotaLimit(c.health.why)).find(Boolean);
  if (limit) {
    const dailyReset = limit === 'daily' && dailyBlocked === false && (quotaMs ?? 0) > 0;
    if (!canResume && !dailyBlocked && (quotaMs ?? 0) > 0 && (limit === 'balance' || dailyReset)) {
      return { kind: 'off', message: t('live.not_started') };
    }
    const message = dailyReset ? t('live.captions_paused')
      : dailyBlocked || limit === 'daily' ? t('code.captions.quota.daily')
      : canResume ? t('live.quota') : t('code.captions.quota');
    const hideEstimate = dailyBlocked === true || (limit === 'daily' && !dailyReset);
    const allowResume = canResume && !hideEstimate;
    return signedIn && onRefreshQuota ? { kind: 'quota', message, canResume: allowResume, hideEstimate }
      : { kind: allowResume ? 'reconnect' : 'settings', message };
  }
  if (why === 'keys.none' || why === 'id.refused' || why === 'keys.refused' || why === 'key') {
    return { kind: !signedIn && why === 'id.refused' ? 'signin' : 'reconnect', message: word('code', why) };
  }
  const message = why === 'offline' ? `${t('meter.lost')} · ${t('code.offline')}`
    : t(why === 'busy' ? 'code.busy' : 'meter.lost');
  return { kind: 'reconnect', message };
}

/** A single interruption applies to the entire session, including existing scrollback. */
export function RecordingNotice(props: NoticeProps) {
  const notice = noticeFor(props);
  if (!notice) return null;
  const { quotaMs, onReconnect, onRefreshQuota, onSignIn, onOpenSettings } = props;
  return (
    <div className="record-notice" data-kind={notice.kind}>
      <div role={notice.kind === 'audio' ? 'alert' : 'status'} aria-atomic="true">
        <p>{notice.message}</p>
        {props.sampled && !props.audioProblem && <span>{t('live.continues')}</span>}
      </div>
      {notice.kind === 'reconnect' && (
        <div className="live-retry">
          <Pill onClick={onReconnect}>{t('reconnect')}</Pill>
          {onOpenSettings && (
            <button type="button" className="icon-btn" onClick={onOpenSettings}
              title={t('nav.settings')} aria-label={t('nav.settings')}><Icon name="settings" /></button>
          )}
        </div>
      )}
      {notice.kind === 'signin' && onSignIn && <Pill onClick={onSignIn}>{t('signin')}</Pill>}
      {notice.kind === 'settings' && onOpenSettings && <Pill onClick={onOpenSettings}>{t('nav.settings')}</Pill>}
      {notice.kind === 'quota' && (
        <LiveDisclosure label={t('quota.check')} trigger={t('quota.check')} placement="quota" onOpen={onRefreshQuota}>
          {close => (
            <>
              <div className="live-quota-summary">
                <div>
                  <strong>{t(props.quotaRefreshed ? 'code.quota.refreshed' : 'settings.quota_community')}</strong>
                  {!notice.hideEstimate && (
                    <span aria-live="polite" className="num">
                      {quotaMs == null ? '—' : t('quota.estimate', clock(quotaMs))}
                    </span>
                  )}
                </div>
                <button type="button" className="icon-btn" aria-label={t('settings.quota_refresh')}
                  title={t('settings.quota_refresh')} onClick={onRefreshQuota}>
                  <Icon name="refresh" />
                </button>
              </div>
              <div className="live-quota-actions">
                {onOpenSettings && <Pill quiet onClick={onOpenSettings}>{t('nav.settings')}</Pill>}
                {notice.canResume && <Pill active onClick={() => { close(); onReconnect(); }}>
                  {t('live.resume')}
                </Pill>}
              </div>
            </>
          )}
        </LiveDisclosure>
      )}
    </div>
  );
}
