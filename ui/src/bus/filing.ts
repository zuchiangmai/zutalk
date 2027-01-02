/** Required press duration before entering the undoable grace window (`HostFile.dc.html`). */
export const HOLD_TO_FILE_MS = 1_500;

/** Undoable grace window before dispatching `Command::File` (`HostFile.dc.html`). */
export const FILE_GRACE_MS = 8_000;

/** How often the "retrying in N" countdown of a waiting filing is redrawn. */
export const FILE_RETRY_TICK_MS = 1_000;

/** Waits shorter than this are counted in seconds, longer ones in whole minutes. */
export const FILE_RETRY_SECONDS_BELOW_MS = 90_000;

/** The states a filing the person took back is kept in (`core/src/out/city.rs`). */
export const FILE_CANCELLED_CODES: readonly string[] = ['city.cancelled', 'city.cancelled.sent'];

/** How long a waiting filing still waits, as the number to show and whether it counts minutes. */
export function retryCountdown(retryAtMs: number, nowMs: number): { n: number; minutes: boolean } {
  const left = Math.max(0, retryAtMs - nowMs);
  return left < FILE_RETRY_SECONDS_BELOW_MS
    ? { n: Math.max(1, Math.ceil(left / 1_000)), minutes: false }
    : { n: Math.ceil(left / 60_000), minutes: true };
}

const shownOutcomes = new Map<string, number>();

/** Says a card on screen shows how filing recording `id` goes; returns how to take that back. */
export function showFilingOutcome(id: string): () => void {
  shownOutcomes.set(id, (shownOutcomes.get(id) ?? 0) + 1);
  return () => {
    const left = (shownOutcomes.get(id) ?? 1) - 1;
    if (left > 0) shownOutcomes.set(id, left);
    else shownOutcomes.delete(id);
  };
}

/** Whether a card on screen already shows how filing recording `id` goes. */
export function filingOutcomeShown(id: string): boolean {
  return shownOutcomes.has(id);
}

/** Forgets every card, for a fresh channel. */
export function resetFilingOutcomes(): void {
  shownOutcomes.clear();
}

/** Uncompressed 16 kHz mono WAV archive size estimate in MB per hour (`DESIGN.md` §5.11). */
export const ESTIMATED_WAV_MB_PER_HOUR = 115;

/** Explicit state machine for the post-recording archive filing card (`P5.md` §3.6). */
export type FilePhase =
  | 'review'
  | 'holding'
  | 'grace'
  | 'submitting'
  | 'filed'
  | 'failed'
  | 'kept';

export type FilePhaseEvent =
  | { is: 'HoldStart' }
  | { is: 'HoldCancel' }
  | { is: 'HoldComplete' }
  | { is: 'GraceUndo' }
  | { is: 'GraceExpire' }
  | { is: 'Keep' }
  | { is: 'Reopen' }
  | { is: 'SubmitRejected' }
  | { is: 'ServerFiled' }
  | { is: 'ServerFailed' };

/** Pure state-machine transition for hold-to-file + 8 s undoable grace (`P5-04`). */
export function filePhaseStep(phase: FilePhase, event: FilePhaseEvent): FilePhase {
  switch (event.is) {
    case 'HoldStart':
      return phase === 'review' || phase === 'failed' ? 'holding' : phase;
    case 'HoldCancel':
      return phase === 'holding' ? 'review' : phase;
    case 'HoldComplete':
      return phase === 'holding' ? 'grace' : phase;
    case 'GraceUndo':
      return phase === 'grace' ? 'review' : phase;
    case 'GraceExpire':
      return phase === 'grace' ? 'submitting' : phase;
    case 'Keep':
      return phase === 'review' || phase === 'holding' || phase === 'failed' ? 'kept' : phase;
    case 'Reopen':
      return phase === 'kept' || phase === 'failed' || phase === 'filed' ? 'review' : phase;
    case 'SubmitRejected':
      return phase === 'submitting' ? 'review' : phase;
    case 'ServerFiled':
      return 'filed';
    case 'ServerFailed':
      return phase === 'submitting' || phase === 'review' ? 'failed' : phase;
  }
}

/** Estimates archived full-audio size in MB from recording duration in milliseconds. */
export function estimateAudioMb(lengthMs: number): number {
  const safeMs = Math.max(0, lengthMs);
  return Math.max(1, Math.round((safeMs / 3_600_000) * ESTIMATED_WAV_MB_PER_HOUR));
}
