import { t, word } from '../bus/words';

const AUDIO_EXPORTER = 'audio';

/** The exporters a recording can use: the audio one only while its audio is kept. */
export function exportersFor(exporters: readonly string[], audioExt: string | null): string[] {
  return exporters.filter((exporter) => exporter !== AUDIO_EXPORTER || audioExt !== null);
}

/** The file ending an exporter writes: the audio's follows its tier, a text format's its name. */
export function exportExtension(exporter: string, audioExt: string | null): string {
  if (exporter === AUDIO_EXPORTER) return audioExt ?? '';
  if (exporter === 'markdown') return 'md';
  return exporter;
}

/** An exporter as the export menu names it. */
export function exportLabel(exporter: string, audioExt: string | null): string {
  return exporter === AUDIO_EXPORTER ? t('format.audio', audioExt ?? '') : word('format', exporter);
}
