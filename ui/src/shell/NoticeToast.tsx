import { useEffect } from 'react';
import type { Status } from '$proto/Status';
import {
  NOTICE_AUTO_DISMISS_MS,
  NOTICE_UNDO_DISMISS_MS,
  type NoticeItem,
} from '../bus/channel';
import { t, word } from '../bus/words';
import { Icon } from '../ds/icons';
import {
  isFeedbackEligibleNotice,
  noticeActionFor,
  type NoticeAction,
} from './noticeActions';

export type NoticeToastProps = {
  notices: readonly NoticeItem[];
  onDismiss: (n: number) => void;
  liveStatus?: Status;
  onUndo: (item: NoticeItem) => void;
  onShowDiagnostics?: () => void;
  onOpenRecording?: (id: string) => void;
  onAction?: (action: NoticeAction) => void;
  onOpenFeedback?: () => void;
};

/** Displays the newest notice as a floating pill; ordinary notices dismiss in 5 s, undo in 8 s. */
export function NoticeToast({
  notices,
  onDismiss,
  onUndo,
  onShowDiagnostics,
  onOpenRecording,
  onAction,
  onOpenFeedback,
  liveStatus,
}: NoticeToastProps) {
  const current = notices.length > 0 ? notices[notices.length - 1] : null;
  const alreadyVisible = !current?.undo && (
    (liveStatus?.is === 'AudioOnly' && current?.code === liveStatus.why)
    || (current?.code === 'diagnose.done' && !onShowDiagnostics)
  );

  useEffect(() => {
    if (!current) return;
    if (alreadyVisible) {
      onDismiss(current.n);
      return;
    }
    const timeoutMs = current.undo ? NOTICE_UNDO_DISMISS_MS : NOTICE_AUTO_DISMISS_MS;
    const id = setTimeout(() => onDismiss(current.n), timeoutMs);
    return () => clearTimeout(id);
  }, [current, onDismiss, alreadyVisible]);

  if (!current || alreadyVisible) return null;
  if (liveStatus && current.code === 'quota.refreshed' && !current.undo) {
    return <span className="record-sr" role="status">{t('code.quota.refreshed')}</span>;
  }
  const action =
    !current.undo && !current.rec && current.code !== 'diagnose.done' && onAction
      ? noticeActionFor(current.code)
      : null;
  const showFeedback =
    Boolean(onOpenFeedback) && !current.undo && isFeedbackEligibleNotice(current.code);

  return (
    <div className="toast" role="status" aria-live="polite">
      <span>{word('code', current.code)}</span>
      {action && (
        <button
          type="button"
          className="pill"
          onClick={() => {
            onDismiss(current.n);
            onAction?.(action);
          }}
        >
          {t(action.labelKey)}
        </button>
      )}
      {current.code === 'diagnose.done' && onShowDiagnostics && (
        <button
          type="button"
          className="pill"
          onClick={() => {
            onDismiss(current.n);
            onShowDiagnostics();
          }}
        >
          {t('settings.diagnostics')}
        </button>
      )}
      {current.rec && onOpenRecording && (
        <button
          type="button"
          className="pill"
          onClick={() => {
            const rec = current.rec;
            onDismiss(current.n);
            if (rec) onOpenRecording(rec);
          }}
        >
          {t('file.open')}
        </button>
      )}
      {showFeedback && onOpenFeedback && (
        <button
          type="button"
          className="pill"
          onClick={() => {
            onDismiss(current.n);
            onOpenFeedback();
          }}
        >
          {t('feedback.open')}
        </button>
      )}
      {current.undo && (
        <button
          type="button"
          className="pill"
          onClick={() => {
            onUndo(current);
            onDismiss(current.n);
          }}
        >
          <Icon name="undo" size="s" />
          {t('undo')}
        </button>
      )}
      <button
        type="button"
        className="icon-btn"
        aria-label={t('close')}
        onClick={() => onDismiss(current.n)}
      >
        <Icon name="x" size="s" />
      </button>
    </div>
  );
}
