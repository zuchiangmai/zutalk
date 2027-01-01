import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { say, sessionSource, stateSource } from './channel';
import { send } from './act';
import { identitySheetSource } from './identity';
import { go } from './route';
import { createCell, type Source } from './source';

type Display = { id: number; name: string };
type Presentation = { screen: number; scene: 'Band' | 'Stage' };

/** Runtime-only local outputs. An empty language filter follows all current caption columns. */
export type CaptionOutputs = {
  screens: Display[];
  audience: Presentation | null;
  suspended: boolean;
  personalLanguages: string[];
  audienceLanguages: string[];
};

/** Only an explicit presentation request may put captions on a display. */
export type CaptionOutputAction =
  | { op: 'inspect' }
  | { op: 'showMain' }
  | { op: 'recover' }
  | { op: 'stop' }
  | ({ op: 'present'; languages: string[] } & Presentation)
  | { op: 'languages'; audience: boolean; languages: string[] };

const empty: CaptionOutputs = {
  screens: [], audience: null, suspended: false, personalLanguages: [], audienceLanguages: [],
};
const outputs = createCell<CaptionOutputs | null>(null);

export const captionOutputsSource: Source<CaptionOutputs | null> = outputs;

function languages(value: unknown): value is string[] {
  return Array.isArray(value) && value.every(lang => typeof lang === 'string');
}

function parseOutputs(data: unknown): CaptionOutputs | null {
  if (!data || typeof data !== 'object'
    || !('screens' in data) || !Array.isArray(data.screens)
    || !data.screens.every(d => d && Number.isInteger(d.id) && typeof d.name === 'string')
    || !('personalLanguages' in data) || !languages(data.personalLanguages)
    || !('audienceLanguages' in data) || !languages(data.audienceLanguages)
    || !('suspended' in data) || typeof data.suspended !== 'boolean') return null;
  const active = 'audience' in data ? data.audience : null;
  let audience: Presentation | null = null;
  if (active != null) {
    if (data.suspended || typeof active !== 'object'
      || !('screen' in active) || typeof active.screen !== 'number'
      || !('scene' in active) || (active.scene !== 'Band' && active.scene !== 'Stage')) return null;
    audience = { screen: active.screen, scene: active.scene };
  }
  return {
    screens: data.screens, audience, suspended: data.suspended,
    personalLanguages: data.personalLanguages, audienceLanguages: data.audienceLanguages,
  };
}

function outputError() {
  say('captions.output');
}

/** Native AppKit state is authoritative and arrives on the output event. */
export function captionOutput(action: CaptionOutputAction) {
  void invoke<void>('caption_output', { action }).catch(outputError);
}

/** Register once for the main window, including while the settings page is closed. */
export function connectCaptionOutputs(): () => void {
  if (!isTauri() || !navigator.platform.startsWith('Mac') || document.body.dataset.window) {
    return () => {};
  }
  outputs.set(empty);
  let active = true;
  const subscriptions = [
    listen<unknown>('caption-outputs', ({ payload }) => {
      if (!active) return;
      const snapshot = parseOutputs(payload);
      if (snapshot) outputs.set(snapshot);
      else outputError();
    }).then(stop => {
      if (active) captionOutput({ op: 'inspect' });
      return stop;
    }),
    listen('tray-start', () => {
      if (!active || sessionSource.getSnapshot()) return;
      const state = stateSource.getSnapshot();
      if (!state || state.mic_check === 'checking' || state.venue.phase !== 'Off'
          || identitySheetSource.getSnapshot() !== 'closed' || document.querySelector('.guide-dialog')) {
        captionOutput({ op: 'showMain' });
        return;
      }
      void send({ do: 'Start' }).then(ok => {
        if (!ok && active) captionOutput({ op: 'showMain' });
      });
    }),
    listen('general-settings', () => {
      if (active) go({ page: 'settings', section: 'general' });
    }),
    listen('caption-settings', () => {
      if (active) go({ page: 'captions' });
    }),
  ].map(subscription => subscription.catch(outputError));
  return () => {
    active = false;
    outputs.set(null);
    for (const subscription of subscriptions) void subscription.then(stop => stop?.());
  };
}
