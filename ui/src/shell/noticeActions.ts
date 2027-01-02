import type { Key } from '../bus/words';

type NoticeActionKind = 'mic_settings' | 'account' | 'signin';

/** Actionable next-step button descriptor derived purely from a core error code. */
export type NoticeAction = {
  kind: NoticeActionKind;
  labelKey: Key;
};

const ACTIONS: Readonly<Record<string, NoticeAction>> = {
  'audio.mic.denied': { kind: 'mic_settings', labelKey: 'guide.settings' },
  'captions.no_key': { kind: 'account', labelKey: 'settings.own_keys' },
  'keys.none': { kind: 'account', labelKey: 'settings.own_keys' },
  'keys.refused': { kind: 'account', labelKey: 'settings.own_keys' },
  'keys.async_refused': { kind: 'account', labelKey: 'settings.own_keys' },
  'keys.store': { kind: 'account', labelKey: 'settings.own_keys' },
  'captions.quota': { kind: 'account', labelKey: 'settings.quota_section' },
  'captions.quota.daily': { kind: 'account', labelKey: 'settings.quota_section' },
  'quota.daily': { kind: 'account', labelKey: 'settings.quota_section' },
  'keys.quota.daily': { kind: 'account', labelKey: 'settings.quota_section' },
  'refine.quota': { kind: 'account', labelKey: 'settings.quota_section' },
  'sign_in.first': { kind: 'signin', labelKey: 'signin' },
};

const NON_ERROR_NOTICES = new Set([
  'copied',
  'diagnose.done',
  'quota.refreshed',
  'update.none',
  'update.ready',
  'link',
  'topic.remembered',
  'local.discarded',
  'host.stopped',
  'telemetry.reset',
  'reports.notice',
  'remove',
  'city.filed',
  'city.cancelled',
  'city.cancelled.sent',
]);

/** Maps a stable error code to an optional one-click recovery action. */
export function noticeActionFor(code: string): NoticeAction | null {
  return ACTIONS[code] ?? null;
}

/** Returns true when a notice toast represents a failure where offering one-click feedback helps. */
export function isFeedbackEligibleNotice(code: string): boolean {
  return Boolean(code) && !NON_ERROR_NOTICES.has(code);
}
