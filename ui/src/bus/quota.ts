import type { State } from '$proto/State';

const LIVE_MICROS_PER_LANE_SECOND = 50;
const LOW_QUOTA_WARN_MS = 30 * 60_000;

/** One bidirectional stream or three concurrent translation streams. */
export function captionLanesFor(shown: readonly string[]): 1 | 3 {
  return shown.length >= 3 ? 3 : 1;
}

/** Unreserved balance in caption time at the current rate, excluding active reservations. */
export function quotaRemainingMs(leftMicros: number, shown: readonly string[], microsPerSecond?: number): number {
  const price = microsPerSecond && microsPerSecond > 0 ? microsPerSecond : LIVE_MICROS_PER_LANE_SECOND;
  const rate = price * captionLanesFor(shown);
  return Math.floor(Math.max(0, leftMicros) / rate) * 1000;
}

/** A balance is relevant only when the city supplies live captions. */
export function usesCaptionQuota(state: State | null) {
  return !!state?.me && state.keys.some(([name, from]) => name === 'soniox' && from === 'Granted');
}

/** Whether a service currently has confirmed community quota available. */
export function hasGrantedQuota(state: State, service: string, nowMs?: number): boolean {
  if (!state.me || state.left === null || state.left <= 0) return false;
  if (state.quota !== null && (nowMs == null || nowMs < state.quota.resets_at)) {
    return !state.quota.services.some((s) => s.service === service && s.limit > 0 && s.remaining === 0);
  }
  return true;
}

/** Daily caps on new sessions expire at the instant supplied by the community. */
export function captionLimit(state: State, nowMs?: number) {
  if (!usesCaptionQuota(state)) return null;
  if (state.left === 0) return 'balance';
  const quota = state.quota;
  if (!quota || (nowMs != null && nowMs >= quota.resets_at)) return null;
  return quota.services.some(s => s.service === 'soniox' && s.limit > 0 && s.remaining === 0)
    ? 'daily' : null;
}

/** Captions may still be running on a reservation when this estimate reaches zero. */
export function lowQuotaMinutes(state: State | null, nowMs?: number, shown: readonly string[] = state?.setup.shown ?? []) {
  if (!state || !usesCaptionQuota(state) || state.left === null || state.left <= 0) return null;
  if (captionLimit(state, nowMs)) return null;
  const ms = quotaRemainingMs(state.left, shown, state.quota?.micros_per_second);
  return ms >= LOW_QUOTA_WARN_MS ? null : Math.max(1, Math.ceil(ms / 60_000));
}

/** A held reservation is temporary and does not imply a quota rejection. */
export function quotaLimit(code?: string) {
  switch (code) {
    case 'captions.quota':
    case 'keys.quota':
    case 'quota': return 'balance';
    case 'captions.quota.daily':
    case 'keys.quota.daily':
    case 'quota.daily': return 'daily';
    default: return null;
  }
}
