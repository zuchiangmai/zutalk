import { useEffect, useId, useRef, useState } from 'react';
import type { State } from '$proto/State';
import { t, useSource } from '../bus';
import { configureUpdate, postponeUpdate, showUpdate, updateSource } from '../bus/updates';
import { Icon } from '../ds/icons';
import { Button, Pill } from '../ds/primitives';

type UpdateProps = {
  state: State;
  recording: boolean;
  importing: boolean;
  onUpdate: () => void;
  onCheckUpdate: () => void;
};

const BYTES_PER_MEGABYTE = 1_000_000;

function readyVersion(state: State) {
  return state.update ?? (state.update_status.is === 'Ready' ? state.update_status.version : null);
}

export function VersionPanel({ state, recording, importing, onUpdate, onCheckUpdate }: UpdateProps) {
  const prefs = useSource(updateSource);
  const pending = prefs.selected !== prefs.beta;
  const status = state.update_status;
  const version = readyVersion(state);
  const installing = status.is === 'Installing';
  const busy = state.restart_busy || state.venue.phase !== 'Off';
  const checking = status.is === 'Checking';
  const notes = version ? state.update_notes : state.version === '0.9.40' ? t('release.0_9_40') : null;
  const [received, total] = prefs.progress;
  const percent = total ? Math.min(100, Math.floor(100 * received / total)) : undefined;
  const description = () => {
    if (pending) return t('settings.channel_restart');
    if (installing) return null;
    if (version) {
      if (recording) return t('settings.update_recording_wait', version);
      if (importing) return t('settings.update_importing_wait', version);
      return busy ? t('code.update.busy') : t('settings.update_ready', version);
    }
    switch (status.is) {
      case 'Disabled': return t('settings.update_disabled');
      case 'Downloading': return t('settings.update_downloading', status.version);
      case 'UpToDate': return t('settings.update_up_to_date');
      case 'Failed': return t('settings.update_failed');
      default: return null;
    }
  };
  return (
    <div className="version-panel">
      <div className="line">
        <div className="grow" aria-live="polite">
          <div className="num">{t('settings.current_version', state.version ? `v${state.version}` : '—')}</div>
          <div className="k">{description()}</div>
        </div>
        {pending ? null : version ? (
          <Button disabled={recording || importing || busy || installing || prefs.saving} onClick={onUpdate}>
            {installing ? t('code.update.installing') : t('update', version)}
          </Button>
        ) : status.is !== 'Disabled' && status.is !== 'Downloading' && (
          <Pill disabled={checking} onClick={onCheckUpdate}>
            {checking ? t('settings.update_checking') : t('settings.check_update')}
          </Pill>
        )}
      </div>
      {!pending && status.is === 'Downloading' && (
        <div className="update-progress">
          <progress max={100} value={percent} aria-label={t('settings.update_downloading', status.version)} />
          <span className="num">{percent === undefined ? `${(received / BYTES_PER_MEGABYTE).toFixed(1)} MB` : `${percent}%`}</span>
        </div>
      )}
      {version && !pending && !installing && (
        <div className="update-actions">
          <Pill disabled={prefs.saving || prefs.atExit} active={prefs.snoozed === version}
            aria-pressed={prefs.snoozed === version}
            onClick={() => postponeUpdate(prefs.snoozed === version ? null : version)}>
            {prefs.snoozed === version ? t('settings.reminder_cancel') : t('settings.reminder')}
          </Pill>
          <Pill disabled={prefs.saving} active={prefs.atExit} aria-pressed={prefs.atExit}
            onClick={() => void configureUpdate({ atExit: !prefs.atExit })}>
            {prefs.atExit ? t('settings.exit_cancel') : t('settings.exit_update')}
          </Pill>
        </div>
      )}
      {!pending && notes && (
        <section className="release-notes">
          <h3>{t('settings.release_notes', version ?? state.version)}</h3>
          <p>{notes}</p>
        </section>
      )}
    </div>
  );
}

export function UpdateMenu(props: UpdateProps) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const id = useId();
  const { state } = props;
  const prefs = useSource(updateSource);
  const available = readyVersion(state);
  const version = showUpdate(available, prefs) ? available : null;
  const status = state.update_status;
  const title = t('settings.version_title');
  const working = status.is === 'Checking' || status.is === 'Downloading' || status.is === 'Installing';
  const label = () => {
    if (prefs.selected !== prefs.beta) return title;
    switch (status.is) {
      case 'Checking': return t('settings.update_checking');
      case 'Downloading': return t('settings.update_downloading', status.version);
      case 'Installing': return t('code.update.installing');
      default: return version ? t('settings.update_ready', version) : title;
    }
  };

  useEffect(() => {
    if (!open) return;
    const outside = (event: PointerEvent) => {
      if (event.target instanceof Node && !root.current?.contains(event.target)) setOpen(false);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.defaultPrevented || event.isComposing) return;
      event.preventDefault();
      setOpen(false);
      trigger.current?.focus();
    };
    document.addEventListener('pointerdown', outside);
    document.addEventListener('keydown', escape);
    return () => {
      document.removeEventListener('pointerdown', outside);
      document.removeEventListener('keydown', escape);
    };
  }, [open]);

  return (
    <div className="update-menu" ref={root}
      onBlur={event => {
        if (event.relatedTarget && !event.currentTarget.contains(event.relatedTarget)) setOpen(false);
      }}
      onKeyDown={event => {
        if (open && !event.nativeEvent.isComposing && event.key === 'Escape') {
          event.preventDefault();
          setOpen(false);
          trigger.current?.focus();
        }
      }}>
      <button type="button" ref={trigger} className="update-trigger" aria-expanded={open}
        aria-controls={open ? id : undefined} data-ready={Boolean(version)} data-working={working}
        aria-label={label()} title={label()} onClick={() => setOpen(!open)}>
        <Icon name={working ? 'refresh' : 'update'} />
        {!working && (version || state.version) && <span className="num">v{version || state.version}</span>}
      </button>
      {open && (
        <section id={id} className="update-pop" aria-label={title}>
          <header>
            <h2>{title}</h2>
            <button type="button" className="icon-btn" aria-label={t('close')}
              onClick={() => { setOpen(false); trigger.current?.focus(); }}>
              <Icon name="x" />
            </button>
          </header>
          <VersionPanel {...props} />
        </section>
      )}
    </div>
  );
}
