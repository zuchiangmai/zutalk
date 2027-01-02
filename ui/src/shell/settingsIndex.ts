import en from '../../lang/en.json';
import type { Route } from '../bus/route';
import { createCell, type Source } from '../bus/source';
import { t, type Key } from '../bus/words';

/** Duration in ms that a setting row stays highlighted after jumping from ⌘K search. */
export const SETTING_LANDING_MS = 1800;

/** One searchable setting or workspace destination indexed in ⌘K. */
export type SettingEntry = {
  id: string;
  titleKey: Key;
  sectionKey: Key;
  route: Route;
  anchor?: string;
  keywords: readonly string[];
};

const SETTING_ENTRIES: readonly SettingEntry[] = [
  {
    id: 'general.language',
    titleKey: 'settings.app_language',
    sectionKey: 'settings.nav.general',
    route: { page: 'settings', section: 'general' },
    anchor: 'language',
    keywords: ['language', 'locale', 'interface', 'zh', 'en', 'ja', 'ko', 'th'],
  },
  {
    id: 'general.appearance',
    titleKey: 'settings.appearance',
    sectionKey: 'settings.nav.general',
    route: { page: 'settings', section: 'general' },
    anchor: 'appearance',
    keywords: ['theme', 'dark', 'light', 'appearance', 'color'],
  },
  {
    id: 'general.quality',
    titleKey: 'quality.title',
    sectionKey: 'settings.nav.general',
    route: { page: 'settings', section: 'general' },
    anchor: 'quality',
    keywords: ['audio', 'quality', 'opus', 'flac', 'bitrate', 'meeting', 'podcast', 'master'],
  },
  {
    id: 'general.retention',
    titleKey: 'home.keep',
    sectionKey: 'settings.nav.general',
    route: { page: 'settings', section: 'general' },
    anchor: 'retention',
    keywords: ['keep', 'retention', 'storage', 'delete audio', 'expire', 'days'],
  },
  {
    id: 'general.titles',
    titleKey: 'titles.local',
    sectionKey: 'settings.nav.general',
    route: { page: 'settings', section: 'general' },
    anchor: 'titles',
    keywords: ['title', 'qwen', 'model', 'auto title', 'ai title', 'local model'],
  },
  {
    id: 'account.identity',
    titleKey: 's.identity',
    sectionKey: 'settings.account_group',
    route: { page: 'settings', section: 'account' },
    anchor: 'identity',
    keywords: ['account', 'sign in', 'login', 'sign out', 'did', 'handle', 'recovery'],
  },
  {
    id: 'account.quota',
    titleKey: 'settings.quota_section',
    sectionKey: 'settings.account_group',
    route: { page: 'settings', section: 'account' },
    anchor: 'quota',
    keywords: ['quota', 'credit', 'soniox', 'openrouter', 'api key', 'own key', 'keys'],
  },
  {
    id: 'captions',
    titleKey: 'captions',
    sectionKey: 'captions',
    route: { page: 'captions' },
    keywords: ['captions', 'subtitle', 'overlay', 'font', 'click through', 'band', 'stage'],
  },
  {
    id: 'knowledge',
    titleKey: 'knowledge.title',
    sectionKey: 'knowledge.title',
    route: { page: 'knowledge' },
    keywords: ['knowledge', 'glossary', 'terms', 'vocabulary', 'topic', 'dictionary'],
  },
  {
    id: 'venue',
    titleKey: 'settings.nav.venue',
    sectionKey: 'settings.nav.venue',
    route: { page: 'settings', section: 'venue' },
    anchor: 'venue',
    keywords: ['venue', 'city', 'space', 'stage', 'quiet hours', 'schedule'],
  },
  {
    id: 'outbound',
    titleKey: 'outbound.title',
    sectionKey: 'outbound.title',
    route: { page: 'outbound' },
    keywords: ['outbound', 'share', 'room', 'audience', 'qr', 'broadcast'],
  },
  {
    id: 'system.updates',
    titleKey: 'settings.version_title',
    sectionKey: 'settings.nav.system',
    route: { page: 'settings', section: 'system' },
    anchor: 'updates',
    keywords: ['update', 'version', 'beta', 'stable', 'channel', 'upgrade'],
  },
  {
    id: 'system.diagnostics',
    titleKey: 'settings.diagnostics',
    sectionKey: 'settings.nav.system',
    route: { page: 'settings', section: 'system' },
    anchor: 'diagnostics',
    keywords: ['diagnostics', 'logs', 'export', 'zip', 'health', 'debug', 'report'],
  },
];

function scoreEntry(entry: SettingEntry, tokens: readonly string[]): number {
  const localizedTitle = t(entry.titleKey).toLowerCase();
  const englishTitle = en[entry.titleKey].toLowerCase();
  const localizedSection = t(entry.sectionKey).toLowerCase();
  const englishSection = en[entry.sectionKey].toLowerCase();
  const haystack = [localizedTitle, englishTitle, localizedSection, englishSection, ...entry.keywords]
    .join(' ')
    .toLowerCase();

  let score = 0;
  for (const token of tokens) {
    if (!haystack.includes(token)) return 0;
    if (localizedTitle.startsWith(token) || englishTitle.startsWith(token)) {
      score += 4;
    } else if (localizedTitle.includes(token) || englishTitle.includes(token)) {
      score += 3;
    } else if (entry.keywords.some((kw) => kw.includes(token))) {
      score += 2;
    } else {
      score += 1;
    }
  }
  return score;
}

/** Searches settings against both the active UI language and English source/keyword terms. */
export function searchSettings(query: string): SettingEntry[] {
  const tokens = query
    .trim()
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean);
  if (tokens.length === 0) return [];
  return SETTING_ENTRIES.map((entry) => ({ entry, score: scoreEntry(entry, tokens) }))
    .filter((item) => item.score > 0)
    .sort((a, b) => b.score - a.score)
    .map((item) => item.entry);
}

const landingCell = createCell<string | null>(null);

/** Publishes the currently highlighted setting anchor when jumping from ⌘K. */
export const settingLandingSource: Source<string | null> = landingCell;

/** Sets or clears the highlighted setting anchor. */
export function setSettingLanding(anchor: string | null): void {
  landingCell.set(anchor);
}
