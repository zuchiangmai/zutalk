import { invoke } from '@tauri-apps/api/core';
import type { DiagnosticFile } from '$proto/DiagnosticFile';
import type { Key } from './words';

export type FileAction = 'drag' | 'copy' | 'save';

/** The ZIP stays in native storage. The renderer names only its current receipt, never a path. */
export async function handoff(file: DiagnosticFile, action: FileAction): Promise<Key | null> {
  if (!('__TAURI_INTERNALS__' in globalThis)) return 'diagnostics.desktop';
  try {
    const done = await invoke<unknown>('diagnostic_file', { stamp: file.report.created_ms, action });
    if (done === false) return null;
    if (done !== true) return 'code.diagnose';
    return action === 'copy' ? 'code.copied' : action === 'save' ? 'diagnostics.saved' : null;
  } catch (reason) {
    switch (reason) {
      case 'diagnose.missing': return 'code.diagnose.missing';
      case 'diagnose.copy': return 'code.diagnose.copy';
      case 'diagnose.save': return 'code.diagnose.save';
      case 'diagnose.drag': return 'code.diagnose.drag';
      case 'busy': return 'code.busy';
      default: return 'code.diagnose';
    }
  }
}

/** Never feed a diagnostic ZIP back into the audio import pipeline. */
export function importableDrops(paths: string[]): string[] {
  return paths.filter((path) => !/(?:^|[\\/])ZuTalk-\d{8}-\d{6}-\d{3}Z\.zip$/i.test(path));
}
