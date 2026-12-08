import type { Column } from '$proto/Column';
import { say } from '../bus/channel';
import { createCell, type Source } from '../bus/source';

/** Explicit viewer connection & slot lifecycle state machine (`P5.md` §3.6). */
export type ViewerStatus = 'connecting' | 'waiting' | 'live' | 'ended' | 'error';

export type ViewerStatusEvent =
  | { is: 'Reset' }
  | { is: 'SlotEmpty' }
  | { is: 'SlotLive' }
  | { is: 'Gone' }
  | { is: 'BadKey' }
  | { is: 'RoomFull' }
  | { is: 'Offline' };

/** Exponential backoff delays (ms) between automatic SSE reconnect probes. */
export const RECONNECT_BACKOFF_MS = [1_000, 2_000, 4_000, 8_000] as const;

/** Pure transition function for the audience mobile viewer (`P5-05`). */
export function viewerStatusStep(status: ViewerStatus, event: ViewerStatusEvent): ViewerStatus {
  switch (event.is) {
    case 'Reset':
      return 'connecting';
    case 'Gone':
      return 'ended';
    case 'BadKey':
    case 'RoomFull':
    case 'Offline':
      return 'error';
    case 'SlotEmpty':
      return status === 'ended' || status === 'error' ? status : 'waiting';
    case 'SlotLive':
      return status === 'ended' || status === 'error' ? status : 'live';
  }
}

const bytes = (b64: string) =>
  Uint8Array.from(atob(b64.replace(/-/g, '+').replace(/_/g, '/')), (c) => c.charCodeAt(0));

/** The room key from a link's fragment: 32 bytes, base64url. */
export async function roomKey(fragment: string) {
  const raw = bytes(fragment);
  if (raw.length !== 32) throw new Error('key');
  return crypto.subtle.importKey('raw', raw, 'AES-GCM', false, ['decrypt']);
}

/** A frame is base64 of nonce(12) ‖ ciphertext ‖ tag; what it seals is JSON. */
export async function openFrame<T>(key: CryptoKey, data: string): Promise<T> {
  const b = bytes(data);
  const plain = await crypto.subtle.decrypt(
    { name: 'AES-GCM', iv: b.slice(0, 12) },
    key,
    b.slice(12),
  );
  return JSON.parse(new TextDecoder().decode(plain));
}

const roomLiveCell = createCell<Column[]>([]);
const roomEndCell = createCell<string | null>(null);
const roomStatusCell = createCell<ViewerStatus>('connecting');
const roomDisconnectedCell = createCell<boolean>(false);

let activeReconnect: (() => void) | null = null;

export const roomLiveSource: Source<Column[]> = roomLiveCell;
export const roomEndSource: Source<string | null> = roomEndCell;
export const roomStatusSource: Source<ViewerStatus> = roomStatusCell;
export const roomDisconnectedSource: Source<boolean> = roomDisconnectedCell;

/** Resets all room viewer sources to their initial connecting state. */
export function resetRoom(): void {
  activeReconnect = null;
  roomLiveCell.set([]);
  roomEndCell.set(null);
  roomStatusCell.set('connecting');
  roomDisconnectedCell.set(false);
}

/** Immediately retries the active room stream after a transient disconnect. */
export function reconnectRoom(): void {
  activeReconnect?.();
}

/** Reads an ephemeral slot-only live room with exponential-backoff reconnect and visibility/online recovery. */
export function read(events: string, fragment: string): () => void {
  resetRoom();
  let closed = false;
  let source: EventSource | null = null;
  let retryTimer: ReturnType<typeof setTimeout> | null = null;
  let activeProbeController: AbortController | null = null;
  let probing = false;
  let attempt = 0;

  const clearRetryTimer = () => {
    if (retryTimer !== null) {
      clearTimeout(retryTimer);
      retryTimer = null;
    }
  };

  const cleanupListeners = () => {
    clearRetryTimer();
    activeProbeController?.abort();
    activeProbeController = null;
    globalThis.window?.removeEventListener?.('online', handleOnline);
    globalThis.document?.removeEventListener?.('visibilitychange', handleVisibility);
    if (activeReconnect === triggerImmediateReconnect) {
      activeReconnect = null;
    }
  };

  const finish = (code: string, event: ViewerStatusEvent) => {
    if (closed) return;
    closed = true;
    cleanupListeners();
    roomDisconnectedCell.set(false);
    if (event.is !== 'Gone') {
      roomLiveCell.set([]);
    }
    roomEndCell.set(code);
    roomStatusCell.update((prev) => viewerStatusStep(prev, event));
    say(code);
    source?.close();
    source = null;
  };

  let queue: Promise<CryptoKey | null> = roomKey(fragment).catch(() => {
    finish('room.bad', { is: 'BadKey' });
    return null;
  });

  const frame =
    <T>(then: (it: T | null) => void) =>
    (m: MessageEvent<string>) => {
      if (closed) return;
      queue = queue.then(async (key) => {
        if (closed || !key) return null;
        try {
          const decoded =
            m.data === '-' || m.data === '' ? null : await openFrame<T>(key, m.data);
          if (closed) return null;
          then(decoded);
          return key;
        } catch {
          finish('room.bad', { is: 'BadKey' });
          return null;
        }
      });
    };

  const scheduleReconnect = () => {
    if (closed || retryTimer !== null) return;
    const delay = RECONNECT_BACKOFF_MS[Math.min(attempt, RECONNECT_BACKOFF_MS.length - 1)];
    attempt++;
    retryTimer = setTimeout(() => {
      retryTimer = null;
      void probeAndOpen();
    }, delay);
  };

  const probeAndOpen = async () => {
    if (closed || probing) return;
    if (typeof globalThis.fetch !== 'function') {
      openStream();
      return;
    }
    probing = true;
    const controller = typeof AbortController === 'function' ? new AbortController() : null;
    activeProbeController = controller;
    try {
      const res = await globalThis.fetch(events, {
        method: 'GET',
        cache: 'no-store',
        signal: controller?.signal,
      });
      if (closed) {
        controller?.abort();
        return;
      }
      if (res.status === 404) {
        finish('room.bad', { is: 'BadKey' });
        return;
      }
      if (res.status === 410) {
        finish('room.gone', { is: 'Gone' });
        return;
      }
      if (res.status === 429 || res.status === 503) {
        finish('room.viewers', { is: 'RoomFull' });
        return;
      }
      if (res.ok) {
        controller?.abort();
        void res.body?.cancel?.().catch(() => {});
        openStream();
        return;
      }
      scheduleReconnect();
    } catch {
      if (!closed) {
        scheduleReconnect();
      }
    } finally {
      if (activeProbeController === controller) {
        activeProbeController = null;
      }
      probing = false;
    }
  };

  function openStream() {
    if (closed) return;
    clearRetryTimer();
    source?.close();
    const nextSource = new EventSource(events);
    source = nextSource;

    nextSource.onopen = () => {
      if (closed || source !== nextSource) return;
      attempt = 0;
      roomDisconnectedCell.set(false);
    };

    nextSource.addEventListener(
      'slot',
      frame<Column[]>((live) => {
        attempt = 0;
        roomDisconnectedCell.set(false);
        const cols = live ?? [];
        roomLiveCell.set(cols);
        roomStatusCell.update((prev) =>
          viewerStatusStep(prev, cols.length > 0 ? { is: 'SlotLive' } : { is: 'SlotEmpty' }),
        );
      }),
    );

    nextSource.addEventListener('gone', () => finish('room.gone', { is: 'Gone' }));

    nextSource.onerror = () => {
      if (closed || source !== nextSource) return;
      nextSource.close();
      source = null;
      roomDisconnectedCell.set(true);
      if (attempt === 0) {
        attempt = 1;
        void probeAndOpen();
      } else {
        scheduleReconnect();
      }
    };
  }

  function triggerImmediateReconnect() {
    if (closed) return;
    clearRetryTimer();
    attempt = 0;
    void probeAndOpen();
  }

  function handleOnline() {
    if (closed) return;
    if (roomDisconnectedCell.getSnapshot() || source === null) {
      triggerImmediateReconnect();
    }
  }

  function handleVisibility() {
    if (closed || globalThis.document?.visibilityState !== 'visible') return;
    if (roomDisconnectedCell.getSnapshot() || source === null) {
      triggerImmediateReconnect();
    }
  }

  activeReconnect = triggerImmediateReconnect;
  globalThis.window?.addEventListener?.('online', handleOnline);
  globalThis.document?.addEventListener?.('visibilitychange', handleVisibility);
  openStream();

  return () => {
    closed = true;
    cleanupListeners();
    source?.close();
    source = null;
  };
}
