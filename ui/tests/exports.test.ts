import { afterEach, describe, expect, it } from 'vitest';
import { exportExtension, exportLabel, exportersFor } from '../src/pages/exports';
import { ui } from '../src/bus/words';

const CORE = ['markdown', 'srt', 'vtt', 'audio'];

describe('export menu', () => {
  afterEach(() => {
    ui.lang = 'en';
  });

  it('offers the audio only while the recording keeps it', () => {
    expect(exportersFor(CORE, null)).toEqual(['markdown', 'srt', 'vtt']);
    expect(exportersFor(CORE, 'flac')).toEqual(CORE);
  });

  it('names the file by what the tape keeps and the text formats by their row', () => {
    expect(['opus', 'flac', 'wav'].map((ext) => exportExtension('audio', ext))).toEqual(['opus', 'flac', 'wav']);
    expect(['markdown', 'srt', 'vtt'].map((exp) => exportExtension(exp, 'opus'))).toEqual(['md', 'srt', 'vtt']);
  });

  it('says the audio with its ending, in the interface language', () => {
    ui.lang = 'zh-Hans';
    expect(exportLabel('audio', 'opus')).toBe('音频 (.opus)');
    expect(exportLabel('vtt', 'opus')).toBe('WebVTT (.vtt)');
  });
});
