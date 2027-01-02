import { Channel, invoke } from '@tauri-apps/api/core';
import type { Command } from '$proto/Command';
import type { Event } from '$proto/Event';
import type { Query } from '$proto/Query';
import type { QueryReply } from '$proto/QueryReply';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { resolvedThemeSource, themeSource, type Bus } from './channel';
import { connectUpdates } from './updates';
import { connectCaptionOutputs } from './captionOutputs';

/** The live Tauri core bus; uses Channel for 10 Hz signals instead of plain window events. */
export const tauri: Bus = {
  send: (command: Command) => invoke('dispatch', { command }),
  query: (query: Query) => invoke<QueryReply>('query', { query }),
  listen(on: (event: Event) => void) {
    const win = getCurrentWindow();
    const syncTheme = () => {
      const pref = themeSource.getSnapshot();
      void win.setTheme(pref === 'system' ? null : pref).catch(() => undefined);
    };
    const syncBackground = () => {
      const dark = resolvedThemeSource.getSnapshot() === 'dark';
      void win.setBackgroundColor(dark ? '#1C1E1F' : '#FFFFFF').catch(() => undefined);
    };
    const stopTheme = win.label === 'main' ? themeSource.subscribe(syncTheme) : undefined;
    const stopBackground = win.label === 'main' ? resolvedThemeSource.subscribe(syncBackground) : undefined;
    if (stopTheme) {
      syncTheme();
      syncBackground();
    }
    const stopUpdates = win.label === 'main' ? connectUpdates() : undefined;
    const disconnect = connectCaptionOutputs();
    const channel = new Channel<Event>(on);
    void invoke('subscribe', { channel });
    return () => {
      stopTheme?.();
      stopBackground?.();
      stopUpdates?.();
      disconnect();
      channel.onmessage = () => {};
    };
  },
  drawn(seq: number, gap_ms: number, gaps: number) {
    void invoke('drawn', { seq, gap_ms, gaps }).catch(() => {
      // dropped: best-effort UI telemetry when the core is shutting down
    });
  },
};

export async function microphoneSettings() {
  return invoke<boolean>('microphone_settings').catch(() => false);
}

export * from './act';
export * from './calendar';
export * from './channel';
export * from './feedback';
export * from './filing';
export * from './identity';
export * from './query';
export * from './reveal';
export * from './route';
export * from './source';
export * from './vitals';
export {
  LANGS,
  clock,
  formatMonth,
  langName,
  langSource,
  pick as pickLang,
  setLang,
  system,
  t,
  text,
  ui,
  when,
  word,
  type Key,
} from './words';
