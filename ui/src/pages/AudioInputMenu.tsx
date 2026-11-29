import { useEffect, useRef, useState } from 'react';
import type { Device } from '$proto/Device';
import type { Setup } from '$proto/Setup';
import { t } from '../bus';
import { Icon } from '../ds/icons';

export type AudioInputChoice =
  | { kind: 'default'; id: 'mic:default'; label: string; active: boolean }
  | { kind: 'device'; id: string; deviceId: string; label: string; active: boolean }
  | { kind: 'both'; id: 'mode:both'; deviceId: string | null; label: string; active: boolean }
  | { kind: 'system'; id: 'mode:system'; label: string; active: boolean };

/** Resolves the connected hardware microphone selected in setup, or null when following default or unplugged. */
export function resolveConnectedDevice(setup: Setup, devices: readonly Device[]): Device | null {
  if (!setup.device) return null;
  return devices.find((dev) => dev.id === setup.device) ?? null;
}

/** Resolves the summary text and muted-mic warning state shown on the closed audio input trigger. */
export function resolveAudioInputTrigger(
  setup: Setup,
  devices: readonly Device[],
): { label: string; micMuted: boolean } {
  const defaultDevice = devices.find((dev) => dev.default) ?? null;
  const connected = resolveConnectedDevice(setup, devices);
  if (setup.sound === 'System') {
    return { label: t('audio.system_only'), micMuted: true };
  }
  if (setup.sound === 'Both') {
    return {
      label: connected ? t('audio.both_named', connected.name) : t('audio.both_default'),
      micMuted: false,
    };
  }
  if (connected) {
    return { label: connected.name, micMuted: false };
  }
  return {
    label: defaultDevice ? t('device.default_named', defaultDevice.name) : t('device.default'),
    micMuted: false,
  };
}

/** Builds the upper hardware microphone items and lower online-meeting / computer-audio items. */
export function buildAudioInputChoices(
  setup: Setup,
  devices: readonly Device[],
): { microphones: AudioInputChoice[]; computerModes: AudioInputChoice[] } {
  const defaultDevice = devices.find((dev) => dev.default) ?? null;
  const connected = resolveConnectedDevice(setup, devices);
  const defaultLabel = defaultDevice
    ? t('device.default_named', defaultDevice.name)
    : t('device.default');

  const microphones: AudioInputChoice[] = [
    {
      kind: 'default',
      id: 'mic:default',
      label: defaultLabel,
      active: setup.sound === 'Mic' && connected === null,
    },
    ...devices.map((dev) => ({
      kind: 'device' as const,
      id: `mic:${dev.id}`,
      deviceId: dev.id,
      label: dev.name,
      active: setup.sound === 'Mic' && connected?.id === dev.id,
    })),
  ];

  const computerModes: AudioInputChoice[] = [
    {
      kind: 'both',
      id: 'mode:both',
      deviceId: connected?.id ?? null,
      label: connected ? t('audio.both_named', connected.name) : t('audio.both_default'),
      active: setup.sound === 'Both',
    },
    {
      kind: 'system',
      id: 'mode:system',
      label: t('audio.system_only'),
      active: setup.sound === 'System',
    },
  ];

  return { microphones, computerModes };
}

/** Applies a unified audio input menu selection onto Setup. */
export function applyAudioInputChoice(setup: Setup, choice: AudioInputChoice): Setup {
  if (choice.kind === 'default') {
    return { ...setup, sound: 'Mic', device: null };
  }
  if (choice.kind === 'device') {
    return { ...setup, sound: 'Mic', device: choice.deviceId };
  }
  if (choice.kind === 'both') {
    return { ...setup, sound: 'Both', device: choice.deviceId };
  }
  return { ...setup, sound: 'System', device: null };
}

export type AudioInputMenuProps = {
  setup: Setup;
  devices: readonly Device[];
  disabled?: boolean;
  onSetup: (setup: Setup) => void;
  onRefreshDevices?: () => void;
  onOpen?: () => void;
};

/** Single unified dropdown menu for choosing hardware microphones and online-meeting computer audio modes. */
export function AudioInputMenu({
  setup,
  devices,
  disabled = false,
  onSetup,
  onRefreshDevices,
  onOpen,
}: AudioInputMenuProps) {
  const [open, setOpen] = useState(false);
  const wrapRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!open) return;
    const onMouseDown = (event: MouseEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(event.target as Node)) {
        setOpen(false);
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        setOpen(false);
      }
    };
    document.addEventListener('mousedown', onMouseDown);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('mousedown', onMouseDown);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [open]);

  const { label, micMuted } = resolveAudioInputTrigger(setup, devices);
  const { microphones, computerModes } = buildAudioInputChoices(setup, devices);

  const toggleOpen = () => {
    const next = !open;
    setOpen(next);
    if (next) {
      onOpen?.();
      onRefreshDevices?.();
    }
  };

  const selectChoice = (choice: AudioInputChoice) => {
    onSetup(applyAudioInputChoice(setup, choice));
    setOpen(false);
  };

  return (
    <div ref={wrapRef} className="audio-select-wrap">
      <button
        type="button"
        className={`audio-select${micMuted ? ' warn' : ''}${open ? ' open' : ''}`}
        aria-label={t('device')}
        aria-haspopup="menu"
        aria-expanded={open}
        disabled={disabled}
        onClick={toggleOpen}
      >
        <Icon name={micMuted ? 'mic-off' : 'mic'} size="s" />
        <span className="audio-select-label">{label}</span>
        <Icon name="chevron-down" size="s" className="audio-select-caret" />
      </button>

      {open && (
        <div className="pop menu audio-menu" role="menu" aria-label={t('device')}>
          {microphones.map((choice) => (
            <button
              key={choice.id}
              type="button"
              role="menuitemradio"
              aria-checked={choice.active}
              className={`menu-i audio-menu-item${choice.active ? ' on' : ''}`}
              onClick={() => selectChoice(choice)}
            >
              <span className="audio-menu-check" aria-hidden="true">
                {choice.active && <Icon name="check" size="s" />}
              </span>
              <span className="audio-menu-text">{choice.label}</span>
            </button>
          ))}
          <hr />
          {computerModes.map((choice) => (
            <button
              key={choice.id}
              type="button"
              role="menuitemradio"
              aria-checked={choice.active}
              className={`menu-i audio-menu-item${choice.active ? ' on' : ''}${choice.kind === 'system' ? ' muted' : ''}`}
              onClick={() => selectChoice(choice)}
            >
              <span className="audio-menu-check" aria-hidden="true">
                {choice.active ? (
                  <Icon name="check" size="s" />
                ) : choice.kind === 'system' ? (
                  <Icon name="mic-off" size="s" />
                ) : null}
              </span>
              <span className="audio-menu-text">{choice.label}</span>
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
