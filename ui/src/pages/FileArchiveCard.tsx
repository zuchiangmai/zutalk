import { useCallback, useEffect, useRef, useState, type KeyboardEvent, type PointerEvent } from 'react';
import type { Calendar } from '$proto/Calendar';
import type { HostEvent } from '$proto/HostEvent';
import type { RecordingView } from '$proto/RecordingView';
import type { Writing } from '$proto/Writing';
import {
  FILE_CANCELLED_CODES,
  FILE_GRACE_MS,
  FILE_RETRY_TICK_MS,
  HOLD_TO_FILE_MS,
  clock,
  estimateAudioMb,
  filePhaseStep,
  langName,
  langSource,
  openIdentitySheet,
  progressSource,
  retryCountdown,
  send,
  showFilingOutcome,
  stateSource,
  t,
  useCalendarEvents,
  useCityCalendar,
  useSource,
  word,
  type CityLoadState,
  type FilePhase,
} from '../bus';
import { Icon } from '../ds/icons';
import { Button, Card, Pill, Seg, Tag } from '../ds/primitives';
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
  hasText?: boolean;
  signedIn: boolean;
  defaultCity?: string | null;
  cityLoad?: CityLoadState;
  nowMs?: number;
  onLoadCity: (address: string) => void;
  onConfirmFile: (eventPath: string, audio: boolean) => Promise<boolean> | boolean | void;
  onRequireSignIn: () => void;
  onReview?: () => void;
  onTranscribe?: () => void;
  onCancelFile?: () => void;
  onRetryNow?: () => void;
  onPhase?: (phase: FilePhase) => void;
};

/**
 * Pure props hold-to-file (1.5 s) + undoable grace (8 s) archive card (`HostFile.dc.html`).
 * The review card shows one step at a time: a recording without a transcript only says what is
 * missing; the contents, the public warning and the hold button appear once an event is chosen.
 * While it goes, the card says how far it is or, when the city cannot be reached, when it tries
 * again, and offers to try now or to take the filing back.
 */
export function FileArchiveView({
  recording,
  calendar,
  progressFile = null,
  progressFiles = [],
  hostEvent = null,
  defaultOpen = false,
  importing = false,
  refining = false,
  hasText = true,
  signedIn,
  defaultCity = null,
  cityLoad,
  nowMs,
  onLoadCity,
  onConfirmFile,
  onRequireSignIn,
  onReview,
  onTranscribe,
  onCancelFile,
  onRetryNow,
  onPhase,
}: FileArchiveViewProps) {
  const { row } = recording;
  const activeFile = findWriting(progressFiles, progressFile, row.id);
  const [phase, setPhase] = useState<FilePhase>(() =>
    deriveInitialPhase(recording, activeFile, defaultOpen),
  );
  const [textOnly, setTextOnly] = useState(false);
  const [target, setTarget] = useState<{ city: string; event: string; did?: string } | null>(
    recording.filed ?? hostEvent,
  );
  const [graceRemainingSec, setGraceRemainingSec] = useState<number>(
    Math.ceil(FILE_GRACE_MS / 1_000),
  );
  const [showHoldHint, setShowHoldHint] = useState(false);
  const [asked, setAsked] = useState<'cancel' | 'retry' | null>(null);
  const [tickMs, setTickMs] = useState(() => nowMs ?? Date.now());
  const retryAtMs = activeFile?.retry_at_ms;

  useEffect(() => {
    onPhase?.(phase);
  }, [phase, onPhase]);

  useEffect(() => {
    setAsked(null);
  }, [phase, row.id, activeFile?.step, retryAtMs]);

  useEffect(() => {
    if (phase !== 'submitting' || retryAtMs === undefined) return;
    setTickMs(nowMs ?? Date.now());
    const id = setInterval(() => setTickMs(nowMs ?? Date.now()), FILE_RETRY_TICK_MS);
    return () => clearInterval(id);
  }, [phase, retryAtMs, nowMs]);

  const activeIdRef = useRef(row.id);
  activeIdRef.current = row.id;
  const prevRowIdRef = useRef(row.id);
  const holdStartedAtRef = useRef<number | null>(null);
  const ignoreNextClickHintRef = useRef(false);

  const confirmRef = useRef(onConfirmFile);
  confirmRef.current = onConfirmFile;

  const eventFor = useCalendarEvents(calendar);
  const resolvedEvent = eventFor(target);
  const busy = importing || refining;
  const calendarSettled = !cityLoad || cityLoad.status === 'idle';
  const canHold = hasText && !!resolvedEvent && !busy && calendarSettled;
  const effectiveAudio = row.audio && !textOnly;
  const consent = canHold && signedIn && resolvedEvent && calendar
    ? JSON.stringify([row.id, recording.take, calendar.did, calendar.address,
        resolvedEvent.path, resolvedEvent.title, resolvedEvent.start, resolvedEvent.end,
        resolvedEvent.place, resolvedEvent.tz, effectiveAudio])
    : null;
  const approved = useRef<string | null>(null);
  const current = useRef(consent);
  current.current = consent;

  useEffect(() => {
    if (phase !== 'holding' && phase !== 'grace') return;
    if (!consent || approved.current !== consent) {
      holdStartedAtRef.current = null;
      setPhase('review');
    }
  }, [phase, consent]);

  useEffect(() => {
    if (prevRowIdRef.current === row.id) return;
    prevRowIdRef.current = row.id;
    holdStartedAtRef.current = null;
    setShowHoldHint(false);
    setPhase(deriveInitialPhase(recording, activeFile, defaultOpen));
    setTextOnly(false);
    setTarget(recording.filed ?? hostEvent);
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
    if (phase !== 'holding') return;
    const id = setTimeout(() => {
      holdStartedAtRef.current = null;
      setShowHoldHint(false);
      setPhase((p) => filePhaseStep(p, { is: 'HoldComplete' }));
    }, HOLD_TO_FILE_MS);
    return () => clearTimeout(id);
  }, [phase, row.id]);

  useEffect(() => {
    if (phase !== 'grace' || !resolvedEvent || !consent || approved.current !== consent) return;
    const path = resolvedEvent.path;
    const targetRowId = row.id;
    const totalSec = Math.ceil(FILE_GRACE_MS / 1_000);
    setGraceRemainingSec(totalSec);
    const tickId = setInterval(() => {
      setGraceRemainingSec((prev) => Math.max(1, prev - 1));
    }, GRACE_COUNTDOWN_TICK_MS);
    const expireId = setTimeout(() => {
      if (activeIdRef.current !== targetRowId || current.current !== consent) return;
      setPhase((p) => filePhaseStep(p, { is: 'GraceExpire' }));
      const rejected = () => {
        if (activeIdRef.current === targetRowId) {
          setPhase((p) => filePhaseStep(p, { is: 'SubmitRejected' }));
        }
      };
      void Promise.resolve(confirmRef.current(path, effectiveAudio)).then(ok => {
        if (ok === false) rejected();
      }, rejected);
    }, FILE_GRACE_MS);
    return () => {
      clearInterval(tickId);
      clearTimeout(expireId);
    };
  }, [phase, row.id, consent]);

  const reopen = () => {
    if (phase !== 'failed') setTextOnly(false);
    setTarget(recording.filed ?? hostEvent);
    if (hasText) onReview?.();
    setPhase(p => filePhaseStep(p, { is: 'Reopen' }));
  };

  const startHold = () => {
    if (!canHold) return;
    if (!signedIn) {
      onRequireSignIn();
      return;
    }
    approved.current = consent;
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
    ? [calendar?.address, resolvedEvent.title].filter(Boolean).join(' · ')
    : '';

  if (phase === 'kept') {
    return (
      <Pill className="reader-file" aria-label={t('file.reopen')} onClick={reopen}>
        <Icon name="archive" size="s" />
        {t('file.reopen')}
        <span className="record-sr">{t('file.kept')}</span>
      </Pill>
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
          <span className="file-destination">{eventDisplay}</span>
          <Tag>{summaryText}</Tag>
          <span className="spacer" />
          <Button variant="ghost" onClick={() => setPhase((p) => filePhaseStep(p, { is: 'GraceUndo' }))}>
            <Icon name="undo" size="s" />
            {t('undo')}
          </Button>
        </div>
      </Card>
    );
  }

  if (phase === 'submitting') {
    const activeProg = activeFile;
    const cancel = onCancelFile && (
      <Pill
        quiet
        disabled={asked === 'cancel'}
        onClick={() => {
          setAsked('cancel');
          onCancelFile();
        }}
      >
        {t('file.cancel')}
      </Pill>
    );
    if (activeProg && retryAtMs !== undefined) {
      const left = retryCountdown(retryAtMs, tickMs);
      const why = activeProg.step === 'city.unreachable' ? t('file.wait_unreachable') : t('file.wait_busy');
      return (
        <Card className="file-status-card">
          <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 10, width: '100%' }}>
            <Tag tone="warn">{t('file.waiting_badge')}</Tag>
            <span className="k" role="status">
              {left.minutes ? t('file.retry_in_minutes', why, left.n) : t('file.retry_in_seconds', why, left.n)}
            </span>
            <span className="spacer" />
            {onRetryNow && (
              <Pill
                disabled={asked !== null}
                onClick={() => {
                  setAsked('retry');
                  onRetryNow();
                }}
              >
                {t('file.retry_now')}
              </Pill>
            )}
            {cancel}
          </div>
        </Card>
      );
    }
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
          {cancel && (
            <>
              <span className="spacer" />
              {activeProg?.step === 'audio' && <span className="k">{t('file.cancel_audio_hint')}</span>}
              {cancel}
            </>
          )}
        </div>
      </Card>
    );
  }

  if (phase === 'filed') {
    const filedInfo = recording.filed;
    const label = filedInfo
      ? [filedInfo.city, eventFor(filedInfo)?.title ?? filedInfo.title].filter(Boolean).join(' · ')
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
          <Pill quiet onClick={reopen}>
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
          <Tag tone="warn">
            {FILE_CANCELLED_CODES.includes(errCode) ? t('file.cancelled_badge') : t('file.failed_badge')}
          </Tag>
          {errCode && <span className="k">{word('code', errCode)}</span>}
          <span className="spacer" />
          <Pill onClick={reopen}>
            {t('file.retry')}
          </Pill>
        </div>
      </Card>
    );
  }

  const holding = phase === 'holding';
  const keep = (
    <Pill quiet onClick={() => setPhase((p) => filePhaseStep(p, { is: 'Keep' }))}>
      {t('file.skip')}
    </Pill>
  );

  if (!hasText) {
    return (
      <Card className="file-card">
        <h2 className="h" style={{ margin: 0 }}>
          {t('file.title')}
        </h2>
        <p className="k" role="status" style={{ margin: 0 }}>
          {busy ? t('file.waiting_refine') : t('file.need_text')}
        </p>
        <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 10 }}>
          {!busy && row.audio && onTranscribe && (
            <Pill active onClick={onTranscribe}>
              {t('transcription.action')}
            </Pill>
          )}
          {keep}
        </div>
      </Card>
    );
  }

  const cityNamed = Boolean(
    (calendar?.address ?? cityLoad?.address ?? target?.city ?? defaultCity ?? '').trim(),
  );
  const holdBlocked = busy
    ? t('file.waiting_refine')
    : !calendarSettled
      ? t('file.need_calendar')
      : null;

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
          fallbackCity={cityLoad?.address ?? target?.city ?? null}
          defaultCity={defaultCity}
          cityLoad={cityLoad}
          nowMs={nowMs}
          recordedAt={recording.source === 'file' ? null : row.started}
          onSelect={(ev) => {
            setTarget(ev && calendar ? { city: calendar.address, did: calendar.did, event: ev.path } : null);
          }}
          onLoadCity={(address) => {
            if (target?.city !== address) setTarget(null);
            onLoadCity(address);
          }}
        />

        {resolvedEvent && (
          <>
            <span className="k">{t('file.transcript')}</span>
            <div className="set-v">
              {recording.shown.map((lang) => (
                <Tag key={lang}>{langName(lang, lang)}</Tag>
              ))}
              <Tag>{t('file.speakers')}</Tag>
            </div>
          </>
        )}

        {resolvedEvent && row.audio && (
          <>
            <span className="k">{t('file.full_audio')}</span>
            <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 12 }}>
              <Seg
                ariaLabel={t('file.full_audio')}
                options={[
                  { value: 'text', label: t('file.audio_skip') },
                  { value: 'audio', label: t('file.audio_include') },
                ]}
                value={effectiveAudio ? 'audio' : 'text'}
                onChange={value => setTextOnly(value === 'text')}
              />
              {effectiveAudio && (
                <span className="k num">
                  {t('file.audio_estimate', clock(row.length_ms), estimateAudioMb(row.length_ms))}
                </span>
              )}
            </div>
          </>
        )}
      </div>

      {resolvedEvent && (
        <div className="banner">
          <Icon name="alert" />
          <span>{t('file.public_warning')}{effectiveAudio && <> {t('file.audio_warning')}</>}</span>
        </div>
      )}

      <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 10 }}>
        {resolvedEvent && <button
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
        </button>}
        {keep}
        {resolvedEvent && holdBlocked && <span className="k" role="status">{holdBlocked}</span>}
        {!resolvedEvent && busy && <span className="k" role="status">{t('file.waiting_refine')}</span>}
        {!resolvedEvent && !busy && !cityNamed && (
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
  useSource(langSource);
  const city = state?.setup.city?.trim();
  const targetCity = recording.filed?.city ?? hostEvent?.city ?? city;
  const autoRefresh = recording.filed
    ? recording.filed.state === 'city.filed' && (targetCity === city || targetCity === hostEvent?.city)
    : defaultOpen;
  const { calendar, cityLoad, refresh } = useCityCalendar(autoRefresh ? targetCity : null);

  const activeFile = findWriting(progress.files, progress.file, recording.row.id);
  const importing = findWriting(progress.imports, null, recording.row.id) !== null;
  const refining =
    recording.refine.is === 'Refining' ||
    findWriting(progress.refines, progress.refine, recording.row.id) !== null;
  const hasText = recording.takes.some(take => take.take === recording.take && take.lines > 0);
  const [shown, setShown] = useState(false);
  const setPhaseShown = useCallback((phase: FilePhase) => setShown(phase !== 'kept'), []);
  const rowId = recording.row.id;

  useEffect(() => (shown ? showFilingOutcome(rowId) : undefined), [shown, rowId]);

  return (
    <FileArchiveView
      key={state?.me ?? ''}
      onReview={() => { if (targetCity) refresh(targetCity); }}
      recording={recording}
      calendar={calendar}
      progressFile={activeFile}
      progressFiles={progress.files}
      hostEvent={hostEvent}
      defaultOpen={defaultOpen}
      importing={importing}
      refining={refining}
      hasText={hasText}
      onTranscribe={() => void send({ do: 'Refine', id: recording.row.id })}
      signedIn={Boolean(state?.me)}
      defaultCity={state?.setup.city ?? null}
      cityLoad={cityLoad}
      onLoadCity={(address) => {
        if (state && state.setup.city !== address) {
          void send({ do: 'Setup', setup: { ...state.setup, city: address } });
        }
        refresh(address);
      }}
      onConfirmFile={(event, audio) => send({ do: 'File', id: recording.row.id, event, audio })}
      onCancelFile={() => void send({ do: 'CancelFile', id: recording.row.id })}
      onRetryNow={() => void send({ do: 'RetryFile', id: recording.row.id })}
      onPhase={setPhaseShown}
      onRequireSignIn={() => openIdentitySheet('ask')}
    />
  );
}
