import { afterEach, vi } from 'vitest';

const JSDOM_FRAME_FLUSH_MS = 20;

const restoreRealTimers = vi.useRealTimers.bind(vi);

vi.useRealTimers = () => {
  if (typeof window !== 'undefined' && vi.isFakeTimers()) {
    vi.advanceTimersByTime(JSDOM_FRAME_FLUSH_MS);
  }
  return restoreRealTimers();
};

afterEach(() => {
  const scope = globalThis as typeof globalThis & {
    __TAURI_INTERNALS__?: unknown;
    __TAURI_EVENT_PLUGIN_INTERNALS__?: unknown;
  };
  delete scope.__TAURI_INTERNALS__;
  delete scope.__TAURI_EVENT_PLUGIN_INTERNALS__;
  if (typeof localStorage !== 'undefined') {
    localStorage.clear();
  }
});
