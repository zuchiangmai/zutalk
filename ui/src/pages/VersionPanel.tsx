import { useEffect, useId, useRef, useState } from 'react';
import type { State } from '$proto/State';
import { t } from '../bus';
import { Icon } from '../ds/icons';
import { Button, Pill } from '../ds/primitives';

type UpdateProps = {
  state: State;
  recording: boolean;
  importing: boolean;
  onUpdate: () => void;
  onCheckUpdate: () => void;
};

function readyVersion(state: State) {
  return state.update ?? (state.update_status.is === 'Ready' ? state.update_status.version : null);
}

export function VersionPanel({ state, recording, importing, onUpdate, onCheckUpdate }: UpdateProps) {
  const status = state.update_status;
  const version = readyVersion(state);
  const installing = status.is === 'Installing';
  const busy = state.restart_busy || state.venue.phase !== 'Off';
  const checking = status.is === 'Checking' || status.is === 'Downloading';
  const notes = version ? state.update_notes : state.version === '0.9.40' ? t('release.0_9_40') : null;
  const description = () => {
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
        {version ? (
          <Button disabled={recording || importing || busy || installing} onClick={onUpdate}>
            {installing ? t('code.update.installing') : t('update', version)}
          </Button>
        ) : status.is !== 'Disabled' && (
          <Pill disabled={checking} onClick={onCheckUpdate}>
            {checking ? t('settings.update_checking') : t('settings.check_update')}
          </Pill>
        )}
      </div>
      {notes && (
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
  const version = readyVersion(state);
  const status = state.update_status;
  const title = t('settings.version_title');
  const working = status.is === 'Checking' || status.is === 'Downloading' || status.is === 'Installing';
  const label = () => {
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
