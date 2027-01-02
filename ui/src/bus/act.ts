import { getCurrentWebview } from '@tauri-apps/api/webview';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { open, save } from '@tauri-apps/plugin-dialog';
import type { Command } from '$proto/Command';
import { beginCityLoad, failCityLoad, getBus, say, stateSource } from './channel';
import { usesCaptionQuota } from './quota';
import { navigate } from './route';

function ignoreDragError(): void {}

function refusalCode(err: unknown): string {
  if (typeof err === 'string') return err;
  if (err instanceof Error && err.message) return err.message;
  return 'busy';
}

/** Sends a command to the active bus; returns true on success, or surfaces a notice code and returns false. */
export async function send(command: Command): Promise<boolean> {
  const bus = getBus();
  if (!bus) {
    if (command.do === 'City') failCityLoad(command.address, 'starting');
    else say('starting');
    return false;
  }
  if (command.do === 'City') {
    beginCityLoad(command.address);
  }
  try {
    await bus.send(command);
    return true;
  } catch (err) {
    const code = refusalCode(err);
    if (command.do === 'City') failCityLoad(command.address, code);
    else say(code);
    return false;
  }
}

/** A direct quota check refreshes the community balance without restarting any work. */
export function checkQuota(): void {
  navigate({ is: 'Go', route: { page: 'settings', section: 'quota' } });
  if (usesCaptionQuota(stateSource.getSnapshot())) void send({ do: 'RefreshQuota' });
}

/** Picks a file to import, or a save target path when `name` is provided. */
export function pick(name?: string): Promise<string | null> {
  if (!('__TAURI_INTERNALS__' in globalThis)) return Promise.resolve(null);
  return name === undefined
    ? open({ multiple: false, directory: false })
    : save({ defaultPath: name });
}

const IMPORT_EXTENSIONS = ['wav', 'mp3', 'm4a', 'mp4', 'mov', 'aac', 'flac', 'ogg', 'oga'] as const;

/** Opens a multi-file selection dialog for audio imports in Tauri; returns chosen paths or `[]`. */
export async function pickImportPaths(): Promise<string[]> {
  if (!('__TAURI_INTERNALS__' in globalThis)) return [];
  const selected = await open({ multiple: true, directory: false, filters: [{ name: 'Audio', extensions: [...IMPORT_EXTENSIONS] }] });
  if (!selected) return [];
  return Array.isArray(selected) ? selected.filter(Boolean) : [selected];
}

/** Prompts for one or more audio files and dispatches `Command::Import` when non-empty. */
export async function importFiles(): Promise<boolean> {
  const paths = await pickImportPaths();
  if (paths.length === 0) return false;
  return send({ do: 'Import', paths });
}

/** Subscribes to native Tauri webview file drag-and-drop events; returns an unlisten cleanup callback. */
export function listenFileDrop(
  onHover: (hovering: boolean) => void,
  onDrop: (paths: string[]) => void,
): () => void {
  if (!('__TAURI_INTERNALS__' in globalThis)) return () => {};
  let active = true;
  let unlisten: (() => void) | null = null;
  void getCurrentWebview()
    .onDragDropEvent((event) => {
      if (!active) return;
      const payload = event.payload;
      if (payload.type === 'enter' || payload.type === 'over') {
        onHover(true);
      } else if (payload.type === 'leave') {
        onHover(false);
      } else if (payload.type === 'drop') {
        onHover(false);
        const paths = payload.paths.filter(Boolean);
        if (paths.length > 0) onDrop(paths);
      }
    })
    .then((fn) => {
      if (active) {
        unlisten = fn;
      } else {
        fn();
      }
    })
    .catch(ignoreDragError);
  return () => {
    active = false;
    if (unlisten) {
      unlisten();
      unlisten = null;
    }
  };
}

/** Soft-deletes a recording; only leaves its page and posts an 8 s undo notice if Remove succeeds. */
export async function removeWithUndo(id: string): Promise<boolean> {
  const ok = await send({ do: 'Remove', id });
  if (!ok) return false;
  navigate({ is: 'RecordingRemoved', id });
  say('remove', { do: 'Restore', id });
  return true;
}

/** Exports a privacy-safe diagnostic bundle via the core. */
export function diagnose(): Promise<boolean> {
  return send({ do: 'Diagnose' });
}

/** Starts native OS window dragging for the current undecorated window when running in Tauri. */
export function startWindowDrag(): void {
  if (!('__TAURI_INTERNALS__' in globalThis)) return;
  void getCurrentWindow().startDragging().catch(ignoreDragError);
}
