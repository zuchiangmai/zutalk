import { useEffect, useMemo, useRef, useState, type KeyboardEvent, type PointerEvent } from 'react';
import type { Calendar } from '$proto/Calendar';
import type { HostEvent } from '$proto/HostEvent';
import type { RecordingView } from '$proto/RecordingView';
import type { Writing } from '$proto/Writing';
import {
  FILE_GRACE_MS,
  HOLD_TO_FILE_MS,
  cityLoadSource,
  clock,
  estimateAudioMb,
  filePhaseStep,
  langName,
  langSource,
  openIdentitySheet,
  pickNearestEvent,
  progressSource,
  send,
  stateSource,
  t,
  useQuery,
  useSource,
  word,
  type CityLoadState,
  type FilePhase,
} from '../bus';
import { Icon } from '../ds/icons';
import { Button, Card, Pill, Tag } from '../ds/primitives';
import { findWriting } from '../ds/stateView';
import { CityEventPicker } from './CityEventPicker';

/** Countdown display refresh interval during the 8 s undoable grace window (`HostFile.dc.html`). */
const GRACE_COUNTDOWN_TICK_MS = 1_000;

function deriveInitialPhase(
  recording: RecordingView,
  activeFile: Writing | null,
  defaultOpen: boolean,
): FilePhase {
  if (recording.filed?.state === 'city.filed') return 'filed';
  if (activeFile !== null || (recording.filed && recording.filed.state === '')) {
    return 'submitting';
  }
  if (recording.filed && recording.filed.state !== '' && recording.filed.state !== 'city.filed') {
    return 'failed';
  }
  return defaultOpen ? 'review' : 'kept';
}

export type FileArchiveViewProps = {
  recording: RecordingView;
  calendar: Calendar | null;
  progressFile?: Writing | null;
  progressFiles?: readonly Writing[];
  hostEvent?: HostEvent | null;
  defaultOpen?: boolean;
  importing?: boolean;
  refining?: boolean;
  signedIn: boolean;
  defaultCity?: string | null;
  cityLoad?: CityLoadState;
  nowMs?: number;
  onLoadCity: (address: string) => void;
  onConfirmFile: (eventPath: string, audio: boolean) => Promise<boolean> | boolean | void;
  onRequireSignIn: () => void;
};

/** Pure props hold-to-file (1.4 s) + undoable grace (8 s) archive card (`HostFile.dc.html`). */
export function FileArchiveView({
  recording,
  calendar,
  progressFile = null,
  progressFiles = [],
  hostEvent = null,
  defaultOpen = false,
  importing = false,
  refining = false,
  signedIn,
  defaultCity = null,
  cityLoad,
  nowMs = Date.now(),
  onLoadCity,
  onConfirmFile,
  onRequireSignIn,
}: FileArchiveViewProps) {
  const { row } = recording;
  const activeFile = findWriting(progressFiles, progressFile, row.id);
  const [phase, setPhase] = useState<FilePhase>(() =>
    deriveInitialPhase(recording, activeFile, defaultOpen),
  );
  const [includeAudio, setIncludeAudio] = useState<boolean>(row.audio);
  const [selectedEventPath, setSelectedEventPath] = useState<string | null>(
    hostEvent?.event ?? recording.filed?.event ?? null,
  );
  const [graceRemainingSec, setGraceRemainingSec] = useState<number>(
    Math.ceil(FILE_GRACE_MS / 1_000),
  );
  const [showHoldHint, setShowHoldHint] = useState(false);

  const activeIdRef = useRef(row.id);
  activeIdRef.current = row.id;
  const prevRowIdRef = useRef(row.id);
  const holdStartedAtRef = useRef<number | null>(null);
  const ignoreNextClickHintRef = useRef(false);

  const confirmRef = useRef(onConfirmFile);
  confirmRef.current = onConfirmFile;

  const events = calendar?.events ?? [];
  const nearestEvent = useMemo(() => pickNearestEvent(events, nowMs), [events, nowMs]);

  const resolvedEvent: { path: string; title: string; city: string } | null = useMemo(() => {
    if (selectedEventPath) {
      const fromCal = events.find((e) => e.path === selectedEventPath);
      if (fromCal && calendar) {
        return { path: fromCal.path, title: fromCal.title, city: calendar.address };
      }
      if (hostEvent && hostEvent.event === selectedEventPath) {
        return { path: hostEvent.event, title: hostEvent.title, city: hostEvent.city };
      }
      if (recording.filed && recording.filed.event === selectedEventPath) {
        return {
          path: recording.filed.event,
          title: recording.filed.title,
          city: recording.filed.city,
        };
      }
    }
    if (hostEvent) {
      return { path: hostEvent.event, title: hostEvent.title, city: hostEvent.city };
    }
    if (nearestEvent && calendar) {
      return { path: nearestEvent.path, title: nearestEvent.title, city: calendar.address };
    }
    return null;
  }, [selectedEventPath, events, calendar, hostEvent, nearestEvent, recording.filed]);

  const canSubmitEvent =
    calendar !== null &&
    resolvedEvent !== null &&
    calendar.events.some((e) => e.path === resolvedEvent.path);
  const busy = importing || refining;
  const canHold = canSubmitEvent;

  const effectiveAudio = row.audio && includeAudio;
  const payloadRef = useRef({ path: resolvedEvent?.path ?? null, audio: effectiveAudio });
  payloadRef.current = { path: resolvedEvent?.path ?? null, audio: effectiveAudio };

  useEffect(() => {
    if (prevRowIdRef.current === row.id) return;
    prevRowIdRef.current = row.id;
    holdStartedAtRef.current = null;
    setShowHoldHint(false);
    setPhase(deriveInitialPhase(recording, activeFile, defaultOpen));
    setIncludeAudio(row.audio);
    setSelectedEventPath(hostEvent?.event ?? recording.filed?.event ?? null);
    setGraceRemainingSec(Math.ceil(FILE_GRACE_MS / 1_000));
  }, [row.id, row.audio, recording, activeFile, defaultOpen, hostEvent]);

  useEffect(() => {
    const filedState = recording.filed?.state;
    if (filedState === 'city.filed') {
      setPhase((p) => filePhaseStep(p, { is: 'ServerFiled' }));
    } else if (activeFile !== null || filedState === '') {
      setPhase((p) => (p === 'kept' || p === 'review' || p === 'filed' ? 'submitting' : p));
    } else if (filedState !== undefined && filedState !== '' && filedState !== 'city.filed') {
      setPhase((p) => filePhaseStep(p, { is: 'ServerFailed' }));
    }
  }, [recording.filed?.state, activeFile]);

  useEffect(() => {
    if (!row.audio) setIncludeAudio(false);
  }, [row.audio]);

  useEffect(() => {
    if (phase !== 'holding') return;
    const id = setTimeout(() => {
      holdStartedAtRef.current = null;
      setShowHoldHint(false);
      setPhase((p) => filePhaseStep(p, { is: 'HoldComplete' }));
    }, HOLD_TO_FILE_MS);
    return () => clearTimeout(id);
  }, [phase, row.id]);

  useEffect(() => {
    if (phase !== 'grace') return;
    const targetRowId = row.id;
    const totalSec = Math.ceil(FILE_GRACE_MS / 1_000);
    setGraceRemainingSec(totalSec);
    const tickId = setInterval(() => {
      setGraceRemainingSec((prev) => Math.max(1, prev - 1));
    }, GRACE_COUNTDOWN_TICK_MS);
    const expireId = setTimeout(() => {
      if (activeIdRef.current !== targetRowId) return;
      const { path, audio } = payloadRef.current;
      setPhase((p) => filePhaseStep(p, { is: 'GraceExpire' }));
      if (path) {
        void Promise.resolve(confirmRef.current(path, audio)).then(
          (ok) => {
            if (ok === false && activeIdRef.current === targetRowId) {
              setPhase((p) => filePhaseStep(p, { is: 'SubmitRejected' }));
            }
          },
          () => {
            if (activeIdRef.current === targetRowId) {
              setPhase((p) => filePhaseStep(p, { is: 'SubmitRejected' }));
            }
          },
        );
      }
    }, FILE_GRACE_MS);
    return () => {
      clearInterval(tickId);
      clearTimeout(expireId);
    };
  }, [phase, row.id]);

  const startHold = () => {
    if (!canHold) return;
    if (!signedIn) {
      onRequireSignIn();
      return;
    }
    holdStartedAtRef.current = Date.now();
    ignoreNextClickHintRef.current = true;
    setShowHoldHint(false);
    setPhase((p) => filePhaseStep(p, { is: 'HoldStart' }));
  };

  const cancelHold = () => {
    const startedAt = holdStartedAtRef.current;
    holdStartedAtRef.current = null;
    if (phase === 'holding' && startedAt !== null && Date.now() - startedAt < HOLD_TO_FILE_MS) {
      setShowHoldHint(true);
    }
    setPhase((p) => filePhaseStep(p, { is: 'HoldCancel' }));
  };

  const handleHoldPointerDown = (e: PointerEvent<HTMLButtonElement>) => {
    if (typeof e.currentTarget.setPointerCapture === 'function') {
      try {
        e.currentTarget.setPointerCapture(e.pointerId);
      } catch {
        return;
      }
    }
    startHold();
  };

  const handleHoldPointerEnd = (e: PointerEvent<HTMLButtonElement>) => {
    if (
      typeof e.currentTarget.hasPointerCapture === 'function' &&
      typeof e.currentTarget.releasePointerCapture === 'function'
    ) {
      try {
        if (e.currentTarget.hasPointerCapture(e.pointerId)) {
          e.currentTarget.releasePointerCapture(e.pointerId);
        }
      } catch {
        return;
      }
    }
    cancelHold();
  };

  const handleHoldKeyDown = (e: KeyboardEvent<HTMLButtonElement>) => {
    if (e.key !== ' ' && e.key !== 'Enter') return;
    e.preventDefault();
    if (e.repeat) return;
    startHold();
  };

  const handleHoldKeyUp = (e: KeyboardEvent<HTMLButtonElement>) => {
    if (e.key !== ' ' && e.key !== 'Enter') return;
    e.preventDefault();
    cancelHold();
  };

  const handleHoldClick = () => {
    if (ignoreNextClickHintRef.current) {
      ignoreNextClickHintRef.current = false;
      return;
    }
    if (!canHold) return;
    if (!signedIn) {
      onRequireSignIn();
      return;
    }
    if (phase === 'review') {
      setShowHoldHint(true);
    }
  };

  const summaryText = effectiveAudio
    ? t('file.summary_with_audio')
    : t('file.summary_text_only');
  const eventDisplay = resolvedEvent
    ? [resolvedEvent.city, resolvedEvent.title].filter(Boolean).join(' · ')
    : '';

  if (phase === 'kept') {
    return (
      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          gap: 10,
          marginTop: 14,
          color: 'var(--ink3)',
          fontSize: 12.5,
        }}
      >
        <Icon name="lock" size="s" />
        <span>{t('file.kept')}</span>
        <Pill quiet onClick={() => setPhase((p) => filePhaseStep(p, { is: 'Reopen' }))}>
          {t('file.reopen')}
        </Pill>
      </div>
    );
  }

  if (phase === 'grace') {
    return (
      <Card className="file-status-card">
        <div
          style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 12, width: '100%', color: 'var(--accent)' }}
          role="status"
        >
          <svg className="ring" viewBox="0 0 22 22" aria-hidden="true">
            <circle className="bg" cx="11" cy="11" r="9" />
            <circle className="fg" cx="11" cy="11" r="9" />
          </svg>
          <span style={{ fontSize: 15, fontWeight: 600, color: 'var(--ink)' }}>
            {t('file.grace_countdown', graceRemainingSec)}
          </span>
          <Tag>{summaryText}</Tag>
          <span className="spacer" />
          <Button
            variant="ghost"
            onClick={() => setPhase((p) => filePhaseStep(p, { is: 'GraceUndo' }))}
          >
            <Icon name="undo" size="s" />
            {t('undo')}
          </Button>
        </div>
      </Card>
    );
  }

  if (phase === 'submitting') {
    const activeProg = activeFile;
    const pct =
      activeProg && activeProg.of > 0
        ? Math.min(100, Math.round((activeProg.done / activeProg.of) * 100))
        : 20;
    const stepLabel =
      activeProg?.step === 'audio'
        ? t('file.uploading_audio')
        : activeProg
          ? word('step code', activeProg.step)
          : busy
            ? t('file.waiting_refine')
            : t('file.submitting');
    return (
      <Card className="file-status-card">
        <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 12, width: '100%' }} role="status">
          <span className="bar" style={{ width: 96 }}>
            <i style={{ width: `${pct}%` }} />
          </span>
          <span className="shimmer" style={{ fontSize: 13 }}>
            {stepLabel}
          </span>
          {activeProg && activeProg.of > 0 && (
            <span className="k num">
              {activeProg.done} / {activeProg.of}
            </span>
          )}
        </div>
      </Card>
    );
  }

  if (phase === 'filed') {
    const filedInfo = recording.filed;
    const label = filedInfo
      ? [filedInfo.city, filedInfo.title].filter(Boolean).join(' · ')
      : eventDisplay;
    const filedSummary = filedInfo
      ? filedInfo.audio
        ? t('file.summary_with_audio')
        : t('file.summary_text_only')
      : summaryText;
    return (
      <Card className="file-status-card">
        <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 10, width: '100%' }} role="status">
          <Tag tone="out">
            <Icon name="arrow-up-right" size="s" />
            {t('file.filed_badge')}
          </Tag>
          {label && (
            <span className="read" style={{ fontSize: 15 }}>
              {label}
            </span>
          )}
          <Tag>{filedSummary}</Tag>
          <Pill quiet onClick={() => setPhase((p) => filePhaseStep(p, { is: 'Reopen' }))}>
            {t('file.rearchive')}
          </Pill>
        </div>
      </Card>
    );
  }

  if (phase === 'failed') {
    const errCode = recording.filed?.state ?? '';
    return (
      <Card className="file-status-card">
        <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 10, width: '100%' }} role="status">
          <Tag tone="warn">{t('file.failed_badge')}</Tag>
          {errCode && <span className="k">{word('code', errCode)}</span>}
          <span className="spacer" />
          <Pill onClick={() => setPhase((p) => filePhaseStep(p, { is: 'Reopen' }))}>
            {t('file.retry')}
          </Pill>
        </div>
      </Card>
    );
  }

  const holding = phase === 'holding';
  const estMb = estimateAudioMb(row.length_ms);

  return (
    <Card className="file-card">
      <h2 className="h" style={{ margin: 0 }}>
        {t('file.title')}
      </h2>

      <div className="file-grid">
        <span className="k">{t('city.event')}</span>
        <CityEventPicker
          calendar={calendar}
          selectedPath={resolvedEvent?.path ?? null}
          fallbackTitle={resolvedEvent?.title ?? null}
          fallbackCity={hostEvent?.city ?? recording.filed?.city ?? null}
          defaultCity={defaultCity}
          cityLoad={cityLoad}
          nowMs={nowMs}
          onSelect={(ev) => setSelectedEventPath(ev?.path ?? null)}
          onLoadCity={(address) => {
            setSelectedEventPath(null);
            onLoadCity(address);
          }}
        />

        <span className="k">{t('file.transcript')}</span>
        <div className="set-v">
          {recording.shown.map((lang) => (
            <Tag key={lang}>{langName(lang, lang)}</Tag>
          ))}
          <Tag>{t('file.speakers')}</Tag>
        </div>

        {row.audio && (
          <>
            <span className="k">{t('file.full_audio')}</span>
            <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 12 }}>
              <Pill
                active={includeAudio}
                aria-pressed={includeAudio}
                onClick={() => setIncludeAudio((prev) => !prev)}
              >
                <Icon name="waveform" size="s" />
                {includeAudio ? t('file.audio_include') : t('file.audio_skip')}
              </Pill>
              <span className="k num">
                {t('file.audio_estimate', clock(row.length_ms), estMb)}
              </span>
            </div>
          </>
        )}
      </div>

      <div className="banner">
        <Icon name="info" />
        <span>{t('file.public_warning')}</span>
      </div>

      <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 10 }}>
        <button
          type="button"
          className={`btn lg hold${holding ? ' holding' : ''}`}
          disabled={!canHold}
          onPointerDown={handleHoldPointerDown}
          onPointerUp={handleHoldPointerEnd}
          onPointerCancel={handleHoldPointerEnd}
          onKeyDown={handleHoldKeyDown}
          onKeyUp={handleHoldKeyUp}
          onClick={handleHoldClick}
          onBlur={cancelHold}
        >
          <span className="fill" aria-hidden="true" />
          <span className="lbl">{t('file.hold_to_submit')}</span>
        </button>
        <Pill quiet onClick={() => setPhase((p) => filePhaseStep(p, { is: 'Keep' }))}>
          {t('file.skip')}
        </Pill>
        {busy && <span className="k">{t('file.waiting_refine')}</span>}
        {!busy && !canSubmitEvent && calendar === null && (
          <span className="k">{word('code', 'city.none')}</span>
        )}
        {showHoldHint && (
          <span className="k hold-hint" role="status">
            {t('file.hold_hint')}
          </span>
        )}
      </div>
    </Card>
  );
}

export type FileArchiveCardProps = {
  recording: RecordingView;
  hostEvent?: HostEvent | null;
  defaultOpen?: boolean;
};

/** Bus-connected archive filing card mounted on ResultPage and ReaderPage. */
export function FileArchiveCard({
  recording,
  hostEvent = null,
  defaultOpen = false,
}: FileArchiveCardProps) {
  const state = useSource(stateSource);
  const progress = useSource(progressSource);
  const cityLoad = useSource(cityLoadSource);
  useSource(langSource);
  const calendarQuery = useQuery({ view: 'Calendar' });
  const loadedCityRef = useRef<string | null>(null);
  const targetCity = (
    hostEvent?.city ??
    recording.filed?.city ??
    state?.setup.city ??
    ''
  ).trim();

  useEffect(() => {
    if (calendarQuery.data || !targetCity || loadedCityRef.current === targetCity) return;
    loadedCityRef.current = targetCity;
    void send({ do: 'City', address: targetCity });
  }, [calendarQuery.data, targetCity]);

  const activeFile = findWriting(progress.files, progress.file, recording.row.id);
  const importing = findWriting(progress.imports, null, recording.row.id) !== null;
  const refining =
    recording.refine.is === 'Refining' ||
    findWriting(progress.refines, progress.refine, recording.row.id) !== null;

  return (
    <FileArchiveView
      recording={recording}
      calendar={calendarQuery.data}
      progressFile={activeFile}
      progressFiles={progress.files}
      hostEvent={hostEvent}
      defaultOpen={defaultOpen}
      importing={importing}
      refining={refining}
      signedIn={Boolean(state?.me)}
      defaultCity={state?.setup.city ?? null}
      cityLoad={cityLoad}
      onLoadCity={(address) => {
        loadedCityRef.current = address;
        if (state && state.setup.city !== address) {
          void send({ do: 'Setup', setup: { ...state.setup, city: address } });
        }
        void send({ do: 'City', address });
      }}
      onConfirmFile={(event, audio) => send({ do: 'File', id: recording.row.id, event, audio })}
      onRequireSignIn={() => openIdentitySheet('ask')}
    />
  );
}
