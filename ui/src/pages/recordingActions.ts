import { pick, send } from '../bus/act';
import { exportExtension } from './exports';

const UNSAFE_FILE_NAME_CHARS = /[\\/:*?"<>|]/g;

type Exportable = { id: string; title: string; audio_ext: string | null };

/**
 * Gives a recording the title `to`, trimmed; an empty one clears it, and the recording is then
 * named by when it started. Nothing is sent when the title would not change. False when refused.
 */
export async function renameRecording(id: string, from: string, to: string): Promise<boolean> {
  const text = to.trim();
  if (text === from) return true;
  return send({ do: 'Change', id, change: { what: 'Title', text } });
}

/**
 * Asks where to save and exports there. False when the person picked no place or the export was
 * refused; a refusal is said as a notice by `send`.
 */
export async function exportRecording(
  recording: Exportable,
  exporter: string,
  languages: string[],
): Promise<boolean> {
  const base = (recording.title || recording.id).replace(UNSAFE_FILE_NAME_CHARS, '_');
  const to = await pick(`${base}.${exportExtension(exporter, recording.audio_ext)}`);
  if (!to) return false;
  return send({ do: 'Export', id: recording.id, exporter, languages, to });
}
