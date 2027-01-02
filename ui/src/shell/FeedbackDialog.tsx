import { Dialog } from '@base-ui/react/dialog';
import { useEffect, useId, useState } from 'react';
import type { FeedbackState } from '$proto/FeedbackState';
import {
  FEEDBACK_NOTE_MAX_CHARS,
  closeFeedbackDialog,
  diagnose,
  feedbackDialogSource,
  go,
  langSource,
  resolvedThemeSource,
  send,
  stateSource,
  t,
  telemetryEnabledV2,
  useSource,
  word,
} from '../bus';
import { Icon } from '../ds/icons';
import { Button, Pill } from '../ds/primitives';

const COPY_FEEDBACK_MS = 2_500;

type FeedbackDialogViewProps = {
  open: boolean;
  feedback: FeedbackState;
  telemetryOn: boolean;
  theme: 'light' | 'dark';
  onClose: () => void;
  onSend: (note: string, includeDiagnostics: boolean) => void;
  onCopyReceipt: (receipt: string) => void;
  onExportFallback: () => void;
  onReset: () => void;
};

/** Pure presentational one-click feedback dialog with clear privacy disclosures and fallback export. */
export function FeedbackDialogView({
  open,
  feedback,
  telemetryOn,
  theme,
  onClose,
  onSend,
  onCopyReceipt,
  onExportFallback,
  onReset,
}: FeedbackDialogViewProps) {
  const [note, setNote] = useState('');
  const [includeDiagnostics, setIncludeDiagnostics] = useState(true);
  const [copied, setCopied] = useState(false);
  const noteId = useId();
  const diagId = useId();

  useEffect(() => {
    if (!copied) return;
    const id = window.setTimeout(() => setCopied(false), COPY_FEEDBACK_MS);
    return () => window.clearTimeout(id);
  }, [copied]);

  if (!open) return null;

  const sending = feedback.is === 'Sending';
  const sent = feedback.is === 'Sent';
  const failed = feedback.is === 'Failed';
  const charCount = [...note].length;
  const overLimit = charCount > FEEDBACK_NOTE_MAX_CHARS;
  const empty = note.trim().length === 0 && !includeDiagnostics;
  const canSend = !sending && !overLimit && !empty;

  const close = () => {
    if (sending) return;
    if (sent || failed) {
      setNote('');
      setIncludeDiagnostics(true);
      onReset();
    }
    setCopied(false);
    onClose();
  };

  return (
    <Dialog.Root
      open={open}
      onOpenChange={(next) => {
        if (!next) close();
      }}
    >
      <Dialog.Portal className="zt" data-theme={theme}>
        <Dialog.Backdrop className="scrim center" />
        <Dialog.Popup className="dialog wide feedback-dialog" role="dialog" aria-modal="true">
          <button
            type="button"
            className="icon-btn dialog-x"
            aria-label={t('close')}
            disabled={sending}
            onClick={close}
          >
            <Icon name="x" />
          </button>

          <Dialog.Title className="dialog-t">{t('feedback.title')}</Dialog.Title>
          <Dialog.Description className="dialog-d">{t('feedback.desc')}</Dialog.Description>

          {sent ? (
            <div className="feedback-sent">
              <div className="feedback-sent-head" role="status">
                <Icon name="check" />
                <span>{t('feedback.sent_title')}</span>
              </div>
              <p className="k">{t('feedback.sent_hint')}</p>
              <div className="feedback-receipt-row">
                <code className="feedback-receipt" data-testid="feedback-receipt">
                  {feedback.receipt}
                </code>
                <Pill
                  onClick={() => {
                    onCopyReceipt(feedback.receipt);
                    setCopied(true);
                  }}
                >
                  <Icon name={copied ? 'check' : 'copy'} size="s" />
                  {t(copied ? 'code.copied' : 'feedback.copy_receipt')}
                </Pill>
              </div>
              <div className="dialog-a">
                <Button onClick={close}>{t('feedback.done')}</Button>
              </div>
            </div>
          ) : (
            <form
              className="feedback-form"
              onSubmit={(e) => {
                e.preventDefault();
                if (canSend) onSend(note, includeDiagnostics);
              }}
            >
              <div className="feedback-field">
                <div className="feedback-label-row">
                  <label htmlFor={noteId}>{t('feedback.note_label')}</label>
                  <span className={`k num${overLimit ? ' feedback-over' : ''}`}>
                    {charCount} / {FEEDBACK_NOTE_MAX_CHARS}
                  </span>
                </div>
                <textarea
                  id={noteId}
                  className="field feedback-textarea"
                  rows={4}
                  maxLength={FEEDBACK_NOTE_MAX_CHARS}
                  disabled={sending}
                  placeholder={t('feedback.note_placeholder')}
                  value={note}
                  onChange={(e) => setNote(e.target.value)}
                />
                <p className="k feedback-secret-warn">{t('feedback.no_secrets')}</p>
              </div>

              <label className="feedback-check" htmlFor={diagId}>
                <input
                  id={diagId}
                  type="checkbox"
                  checked={includeDiagnostics}
                  disabled={sending}
                  onChange={(e) => setIncludeDiagnostics(e.target.checked)}
                />
                <span>{t('feedback.include_diagnostics')}</span>
              </label>

              <div className="feedback-disclosure">
                <div className="feedback-disclosure-col">
                  <strong>{t('feedback.will_send_title')}</strong>
                  <ul>
                    <li>{t('feedback.will_send_basic')}</li>
                    {includeDiagnostics && <li>{t('feedback.will_send_bundle')}</li>}
                    <li>
                      {t(telemetryOn ? 'feedback.will_send_install' : 'feedback.will_send_no_install')}
                    </li>
                  </ul>
                </div>
                <div className="feedback-disclosure-col">
                  <strong>{t('feedback.wont_send_title')}</strong>
                  <ul>
                    <li>{t('feedback.wont_send_content')}</li>
                    <li>{t('feedback.wont_send_identity')}</li>
                  </ul>
                </div>
              </div>

              {failed && (
                <div className="feedback-error" role="alert">
                  <Icon name="alert" size="s" />
                  <span>{word('code', feedback.code)}</span>
                </div>
              )}

              <div className="dialog-a between">
                <Pill
                  quiet
                  type="button"
                  disabled={sending}
                  onClick={() => {
                    onExportFallback();
                    close();
                  }}
                >
                  <Icon name="download" size="s" />
                  {t('feedback.export_fallback')}
                </Pill>
                <div className="dialog-a-group">
                  <Button variant="ghost" type="button" disabled={sending} onClick={close}>
                    {t('reader.cancel')}
                  </Button>
                  <Button type="submit" disabled={!canSend} aria-busy={sending}>
                    {t(sending ? 'feedback.sending' : failed ? 'refine.retry' : 'feedback.send')}
                  </Button>
                </div>
              </div>
            </form>
          )}
        </Dialog.Popup>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

/** Bus-connected one-click feedback dialog mounted once inside Shell. */
export function FeedbackDialog() {
  const open = useSource(feedbackDialogSource);
  const state = useSource(stateSource);
  const theme = useSource(resolvedThemeSource);
  useSource(langSource);

  if (!state) return null;

  return (
    <FeedbackDialogView
      open={open}
      feedback={state.feedback}
      telemetryOn={telemetryEnabledV2(state.setup)}
      theme={theme}
      onClose={closeFeedbackDialog}
      onSend={(note, include_diagnostics) =>
        void send({ do: 'SendFeedback', note, include_diagnostics })
      }
      onCopyReceipt={(receipt) => {
        void send({ do: 'CopyFeedbackReceipt' });
        if (globalThis.navigator?.clipboard?.writeText) {
          void globalThis.navigator.clipboard.writeText(receipt).catch(() => undefined);
        }
      }}
      onExportFallback={() => {
        void diagnose();
        go({ page: 'settings', section: 'system' });
      }}
      onReset={() => void send({ do: 'ClearFeedback' })}
    />
  );
}
