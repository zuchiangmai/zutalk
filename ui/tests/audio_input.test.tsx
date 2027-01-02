/** @vitest-environment jsdom */
export const AUDIO_INPUT_UI_SUITE = true;

import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Device } from '$proto/Device';
import type { State } from '$proto/State';
import { EMPTY } from '../dev/mock';
import { resetChannel } from '../src/bus/channel';
import { LANGS, ui, wordsIn } from '../src/bus/words';
import { AudioInputMenu, buildAudioInputChoices } from '../src/pages/AudioInputMenu';
import { GettingStarted } from '../src/pages/GettingStarted';
import { installDomMocks } from './dom';

const SYSTEM_ONLY = 'Computer audio only (mute microphone)';
const BOTH_DEFAULT = 'Default microphone + computer audio (online meeting)';
const UNAVAILABLE = 'Computer audio needs a newer system (macOS 14.6 or later)';
const DEVICES: Device[] = [{ id: 'built-in', name: 'Built-in Microphone', default: true }];

let restoreDom: () => void = () => {};

beforeEach(() => {
  restoreDom = installDomMocks();
  resetChannel();
  ui.lang = 'en';
});

afterEach(() => {
  cleanup();
  resetChannel();
  restoreDom();
});

describe('audio input choices follow State.system_audio', () => {
  it('offers both computer-audio modes only where the system can capture them', () => {
    const supported = buildAudioInputChoices(EMPTY.setup, DEVICES, true);
    expect(supported.computerModes.map((choice) => choice.kind)).toEqual(['both', 'system']);
    const unsupported = buildAudioInputChoices(EMPTY.setup, DEVICES, false);
    expect(unsupported.computerModes).toEqual([]);
    expect(unsupported.microphones).toEqual(supported.microphones);
  });

  it('the mock core supports computer audio by default', () => {
    expect(EMPTY.system_audio).toBe(true);
  });

  it('hides both modes in the menu and says why on an unsupported system', () => {
    const onSetup = vi.fn();
    render(<AudioInputMenu setup={EMPTY.setup} devices={DEVICES} systemAudio={false} onSetup={onSetup} />);
    fireEvent.click(screen.getByRole('button', { name: 'Audio input' }));
    expect(screen.queryByRole('menuitemradio', { name: SYSTEM_ONLY })).toBeNull();
    expect(screen.queryByRole('menuitemradio', { name: BOTH_DEFAULT })).toBeNull();
    expect(screen.getByRole('note').textContent).toBe(UNAVAILABLE);
    expect(screen.getAllByRole('menuitemradio')).toHaveLength(2);
  });

  it('keeps both modes selectable in the menu on a supported system', () => {
    const onSetup = vi.fn();
    render(<AudioInputMenu setup={EMPTY.setup} devices={DEVICES} systemAudio onSetup={onSetup} />);
    fireEvent.click(screen.getByRole('button', { name: 'Audio input' }));
    expect(screen.queryByRole('note')).toBeNull();
    expect(screen.getByRole('menuitemradio', { name: BOTH_DEFAULT })).toBeTruthy();
    fireEvent.click(screen.getByRole('menuitemradio', { name: SYSTEM_ONLY }));
    expect(onSetup).toHaveBeenCalledWith({ ...EMPTY.setup, sound: 'System', device: null });
  });

  it('the first-run guide offers the same choices as the menu', () => {
    const base: State = {
      ...EMPTY,
      devices: DEVICES,
      setup: { ...EMPTY.setup, language: 'en', shown: ['en'] },
    };
    const options = (state: State) => {
      const view = render(<GettingStarted state={state} fresh dismiss={vi.fn()} save={vi.fn(async () => true)} />);
      fireEvent.click(screen.getByRole('button', { name: 'Next' }));
      fireEvent.click(screen.getByRole('combobox', { name: 'Audio input' }));
      const labels = screen.getAllByRole('option').map((option) => option.textContent);
      view.unmount();
      return labels;
    };
    expect(options(base)).toContain(SYSTEM_ONLY);
    const unsupported = options({ ...base, system_audio: false });
    expect(unsupported).not.toContain(SYSTEM_ONLY);
    expect(unsupported).not.toContain(BOTH_DEFAULT);
    expect(unsupported).toHaveLength(2);
  });

  it('has words for the fallback code and the menu note in every interface language', () => {
    for (const key of ['code.audio.system.unsupported', 'audio.system_unavailable'] as const) {
      const said = LANGS.map((lang) => wordsIn(lang, key));
      expect(said.every((text) => text.length > 0 && text !== key)).toBe(true);
      expect(new Set(said).size).toBe(LANGS.length);
    }
  });
});
