import type { Setup } from '$proto/Setup';
import { createCell, type Source } from './source';

/** Consent schema version for random install-number telemetry. */
export const TELEMETRY_CONSENT_VERSION = 2;

/** Maximum characters allowed in one feedback note (matches core and server). */
export const FEEDBACK_NOTE_MAX_CHARS = 2_000;

/** Returns true when an upgraded user still needs to re-confirm v2 telemetry consent. */
export function telemetryNeedsConfirm(setup: Setup): boolean {
  return setup.error_reporting !== false && (setup.telemetry_consent_v ?? 0) < TELEMETRY_CONSENT_VERSION;
}

/** Returns true when telemetry is actively enabled. */
export function telemetryEnabledV2(setup: Setup): boolean {
  return setup.error_reporting !== false;
}

const feedbackDialogCell = createCell<boolean>(false);

/** Whether the one-click feedback dialog is currently open. */
export const feedbackDialogSource: Source<boolean> = feedbackDialogCell;

/** Opens the one-click feedback dialog. */
export function openFeedbackDialog(): void {
  feedbackDialogCell.set(true);
}

/** Closes the one-click feedback dialog. */
export function closeFeedbackDialog(): void {
  feedbackDialogCell.set(false);
}
