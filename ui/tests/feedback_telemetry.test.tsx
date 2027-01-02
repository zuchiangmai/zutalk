/** @vitest-environment jsdom */
export const FEEDBACK_TELEMETRY_SUITE = true;

import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { setLang, t } from '../src/bus/words';
import { ErrorReporting } from '../src/pages/ErrorReporting';
import { FeedbackDialogView } from '../src/shell/FeedbackDialog';
import { NoticeToast } from '../src/shell/NoticeToast';
import { isFeedbackEligibleNotice } from '../src/shell/noticeActions';

describe('FeedbackDialogView', () => {
  beforeEach(() => setLang('en'));
  afterEach(() => cleanup());

  it('defaults to attaching diagnostics, shows privacy disclosures, and submits note', () => {
    const onSend = vi.fn();
    render(
      <FeedbackDialogView
        open
        feedback={{ is: 'Idle' }}
        telemetryOn
        theme="light"
        onClose={vi.fn()}
        onSend={onSend}
        onCopyReceipt={vi.fn()}
        onExportFallback={vi.fn()}
        onReset={vi.fn()}
      />,
    );
    const checkbox = screen.getByRole('checkbox', { name: /Attach diagnostics/i }) as HTMLInputElement;
    expect(checkbox.checked).toBe(true);
    expect(screen.getByText(/Do not include passwords/i)).toBeTruthy();
    expect(screen.getByText(/Random install number/i)).toBeTruthy();
    expect(screen.getByText(/Audio, transcripts, titles, or notes/i)).toBeTruthy();

    fireEvent.change(screen.getByRole('textbox'), { target: { value: 'Captions froze on switch' } });
    fireEvent.click(screen.getByRole('button', { name: 'Send feedback' }));
    expect(onSend).toHaveBeenCalledWith('Captions froze on switch', true);
  });

  it('discloses no install number when telemetry is off', () => {
    render(
      <FeedbackDialogView
        open
        feedback={{ is: 'Idle' }}
        telemetryOn={false}
        theme="dark"
        onClose={vi.fn()}
        onSend={vi.fn()}
        onCopyReceipt={vi.fn()}
        onExportFallback={vi.fn()}
        onReset={vi.fn()}
      />,
    );
    expect(screen.getByText(/No install number/i)).toBeTruthy();
  });

  it('displays 8-character receipt with one-click copy on success', () => {
    const onCopy = vi.fn();
    render(
      <FeedbackDialogView
        open
        feedback={{ is: 'Sent', receipt: '7K3P9W2M' }}
        telemetryOn
        theme="light"
        onClose={vi.fn()}
        onSend={vi.fn()}
        onCopyReceipt={onCopy}
        onExportFallback={vi.fn()}
        onReset={vi.fn()}
      />,
    );
    expect(screen.getByTestId('feedback-receipt').textContent).toBe('7K3P9W2M');
    fireEvent.click(screen.getByRole('button', { name: /Copy receipt/i }));
    expect(onCopy).toHaveBeenCalledWith('7K3P9W2M');
  });

  it('shows failure reason, retry button, and export-to-file fallback', () => {
    const onExport = vi.fn();
    const onSend = vi.fn();
    render(
      <FeedbackDialogView
        open
        feedback={{ is: 'Failed', code: 'feedback.network' }}
        telemetryOn={false}
        theme="light"
        onClose={vi.fn()}
        onSend={onSend}
        onCopyReceipt={vi.fn()}
        onExportFallback={onExport}
        onReset={vi.fn()}
      />,
    );
    expect(screen.getByRole('alert').textContent).toContain('Couldn’t reach the feedback server');
    fireEvent.click(screen.getByRole('button', { name: 'Try Again' }));
    expect(onSend).toHaveBeenCalledWith('', true);
    fireEvent.click(screen.getByRole('button', { name: /Export to file/i }));
    expect(onExport).toHaveBeenCalledTimes(1);
  });
});

describe('ErrorReporting & NoticeToast feedback entry', () => {
  beforeEach(() => setLang('en'));
  afterEach(() => cleanup());

  it('renders a single clean error-reporting toggle without extra confirmation boxes', () => {
    const onChange = vi.fn();
    render(<ErrorReporting enabled change={onChange} t={t} />);
    const toggle = screen.getByRole('switch', { name: t('reports.title') });
    expect(toggle.getAttribute('aria-checked')).toBe('true');
    expect(screen.queryByText('Confirm updated diagnostics reporting')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Reset install number' })).toBeNull();
    fireEvent.click(toggle);
    expect(onChange.mock.calls[0]?.[0]).toBe(false);
  });

  it('offers Feedback button on error notices and hides it on info notices', () => {
    expect(isFeedbackEligibleNotice('disk')).toBe(true);
    expect(isFeedbackEligibleNotice('transcription.failed')).toBe(true);
    expect(isFeedbackEligibleNotice('copied')).toBe(false);
    expect(isFeedbackEligibleNotice('telemetry.reset')).toBe(false);

    const onOpenFeedback = vi.fn();
    const onDismiss = vi.fn();
    const { rerender } = render(
      <NoticeToast
        notices={[{ n: 1, code: 'disk', at: 0 }]}
        onDismiss={onDismiss}
        onUndo={vi.fn()}
        onOpenFeedback={onOpenFeedback}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: 'Feedback' }));
    expect(onOpenFeedback).toHaveBeenCalledTimes(1);
    expect(onDismiss).toHaveBeenCalledWith(1);

    rerender(
      <NoticeToast
        notices={[{ n: 2, code: 'copied', at: 0 }]}
        onDismiss={vi.fn()}
        onUndo={vi.fn()}
        onOpenFeedback={onOpenFeedback}
      />,
    );
    expect(screen.queryByRole('button', { name: 'Feedback' })).toBeNull();
  });
});
