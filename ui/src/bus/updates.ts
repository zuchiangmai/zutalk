import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { say } from './channel';
import { createCell, type Source } from './source';

type Progress = [number, number | null];
type Options = { beta: boolean; selected: boolean; atExit: boolean; progress: Progress };
type Preferences = Options & { saving: boolean; snoozed: string | null };
const REMINDER_MS = 24 * 60 * 60 * 1000;
const STORAGE_KEY = 'zutalk.update.reminder';
const options = createCell<Preferences>({
  beta: false, selected: false, atExit: false, progress: [0, null], saving: false, snoozed: null,
});
export const updateSource: Source<Preferences> = options;
let revision = 0;
let timer: ReturnType<typeof setTimeout> | undefined;

function remind(version: string | null, delay: number) {
  clearTimeout(timer);
  const snoozed = delay > 0 && delay <= REMINDER_MS ? version : null;
  options.update(prev => ({ ...prev, snoozed }));
  if (snoozed) timer = setTimeout(() => remind(null, 0), delay);
}

/** The bell is quiet for this version only. Explicit checks and installation remain available. */
export function postponeUpdate(version: string | null) {
  remind(version, REMINDER_MS);
  try {
    if (version) localStorage.setItem(STORAGE_KEY, JSON.stringify({ version, until: Date.now() + REMINDER_MS }));
    else localStorage.removeItem(STORAGE_KEY);
  } catch {
    say('update');
  }
}

export function showUpdate(version: string | null | undefined, prefs: Preferences) {
  return Boolean(version && version !== prefs.snoozed && !prefs.atExit && prefs.beta === prefs.selected);
}

async function loadUpdateOptions(active: () => boolean) {
  const started = revision;
  const initial = options.getSnapshot();
  try {
    const next = await invoke<Options>('update_options', {});
    if (!active() || started !== revision || initial.saving) return;
    options.update(prev => ({
      ...prev, ...next, progress: prev.progress === initial.progress ? next.progress : prev.progress,
    }));
  } catch {
    if (active() && started === revision) say('update');
  }
}

export async function configureUpdate(change: { beta: boolean } | { atExit: boolean }) {
  if (options.getSnapshot().saving) {
    say('busy');
    return;
  }
  revision += 1;
  options.update(prev => ({ ...prev, saving: true }));
  try {
    const { beta, selected, atExit } = await invoke<Options>('update_options', change);
    options.update(prev => ({ ...prev, beta, selected, atExit, saving: false }));
    if (atExit) postponeUpdate(null);
  } catch {
    options.update(prev => ({ ...prev, saving: false }));
    say('update');
  }
}

function restoreReminder() {
  remind(null, 0);
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return;
    const saved = JSON.parse(raw);
    if (typeof saved?.version === 'string' && Number.isFinite(saved.until)) {
      remind(saved.version, saved.until - Date.now());
      if (options.getSnapshot().snoozed) return;
    }
  } catch {
    if (typeof localStorage === 'undefined') return;
  }
  try {
    localStorage.removeItem(STORAGE_KEY);
  } catch {
    return;
  }
}

export function connectUpdates() {
  restoreReminder();
  let active = true;
  const subscription = isTauri() ? listen<Progress>('update-progress', ({ payload }) => {
    if (active) options.update(prev => ({ ...prev, progress: payload }));
  }).then(stop => {
    if (active) void loadUpdateOptions(() => active);
    return stop;
  }).catch(() => { say('update'); }) : null;
  return () => {
    active = false;
    clearTimeout(timer);
    void subscription?.then(stop => stop?.());
  };
}
