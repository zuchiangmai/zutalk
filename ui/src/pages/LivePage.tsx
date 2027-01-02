import { useEffect, useMemo, useRef, useState, type CSSProperties, type FormEvent } from 'react';
import type { Column } from '$proto/Column';
import type { Setup } from '$proto/Setup';
import type { Frame } from '$proto/Frame';
import type { HostState } from '$proto/HostState';
import type { Level } from '$proto/Level';
import type { Note } from '$proto/Note';
import type { Query } from '$proto/Query';
import type { Said } from '$proto/Said';
import type { Session } from '$proto/Session';
import type { Water } from '$proto/Water';
import type { TranscriptChunk } from '$proto/TranscriptChunk';
import {
  clock,
  detectScriptLang,
  frameSource,
  go,
  isRtlLang,
  langName,
  meterSource,
  recordingInputSource,
  openIdentitySheet,
  say,
  send,
  sessionSource,
  stateSource,
  t,
  useHostCalendarOnFocus,
  useQueries,
  useQuery,
  useSource,
  waterSource,
} from '../bus';
import '../captions/live100x.css';
import { Icon } from '../ds/icons';
import { Button, Pill, Seg, type SegOption } from '../ds/primitives';
import { QrCode } from '../ds/QrCode';
import { sessionStatusView } from '../ds/stateView';
import { TopBar } from '../shell/TopBar';
import { captionLimit, lowQuotaMinutes, quotaRemainingMs, usesCaptionQuota } from '../bus/quota';
import { LiveDisclosure, recordingProblem, RecordingNotice } from './LiveControls';
import { shortenAudienceLink } from './HostPage';
import { CaptionAlerts, LiveCaptions } from './LiveCaptions';
import { resolveAudioInputTrigger } from './AudioInputMenu';
import { RecordingMonitor } from './RecordingMonitor';
import type { AudioInputControl } from './RecordingInput';
import { VoiceWave, useFreshLevel, type WaveStage } from '../ds/VoiceWave';
import { waveLevel, levelBarHeights, QUIET_RMS, type MeterReading } from '../bus/monitor';
export { LEVEL_BARS_COUNT, levelBarHeights } from '../bus/monitor';

/** Stopwatch display interval in ms so live clock seconds tick steadily without jitter (P3.md §3.4). */
export const CLOCK_TICK_MS = 250;

const LIVE_FONT_MIN_PX = 18;
const LIVE_FONT_MAX_PX = 44;
const LIVE_FONT_STEP_PX = 3;
/** Default font size (px) and persistence key for LivePage subtitle zoom. */
export const LIVE_FONT_DEFAULT_PX = 26;
export const LIVE_FONT_STORAGE_KEY = 'zutalk.live.fontPx';

const LIVE_SCROLL_DETACH_PX = 60;

export type LiveAnchor = {
  at_ms: number;
  quote: string;
};

/** Resolves the timestamp and current caption excerpt anchored to a live note or mark. */
export function resolveLiveAnchor(frame: Frame | null, elapsedMs: number): LiveAnchor {
  const column = frame?.columns.find(c => c.health.is === 'Live' || c.health.is === 'Slow');
  const at_ms = column && frame?.t_audio ? frame.t_audio : Math.max(0, Math.round(elapsedMs));
  const quote = column?.tail?.text || column?.lines.at(-1)?.text || '';
  return { at_ms, quote };
}

function clampLiveFontPx(px: number): number {
  return Math.round(Math.min(LIVE_FONT_MAX_PX, Math.max(LIVE_FONT_MIN_PX, px)));
}

function readLiveFontPx(): number {
  try {
    const raw = globalThis.localStorage?.getItem(LIVE_FONT_STORAGE_KEY);
    const parsed = raw ? Number(raw) : NaN;
    return Number.isFinite(parsed) ? clampLiveFontPx(parsed) : LIVE_FONT_DEFAULT_PX;
  } catch {
    return LIVE_FONT_DEFAULT_PX;
  }
}

function writeLiveFontPx(px: number): void {
  try {
    globalThis.localStorage?.setItem(LIVE_FONT_STORAGE_KEY, String(px));
  } catch {
  }
}

function asTranscriptChunk(data: unknown): TranscriptChunk | null {
  if (!data || typeof data !== 'object') return null;
  const candidate = data as Partial<TranscriptChunk>;
  if (!Array.isArray(candidate.lines) || typeof candidate.total_chunks !== 'number') return null;
  return candidate as TranscriptChunk;
}

function isEditableTarget(target: EventTarget | null): boolean {
  if (!target || !(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || target.isContentEditable;
}

type ArrangeMode = 'stacked' | 'side';

function collectRecentSaidTexts(lines: readonly [string, Said][]): Set<string> {
  const texts = new Set<string>();
  const slice = lines.slice(-16);
  for (const [, said] of slice) {
    const main = said.text.trim();
    if (main) texts.add(main);
    for (const tr of Object.values(said.translations)) {
      const cleaned = tr?.trim();
      if (cleaned) texts.add(cleaned);
    }
  }
  return texts;
}

function collectFrameLineTexts(columns: readonly Column[]): Set<string> {
  const texts = new Set<string>();
  for (const col of columns) {
    for (const line of col.lines) {
      const cleaned = line.text.trim();
      if (cleaned) texts.add(cleaned);
    }
  }
  return texts;
}

export type LiveViewProps = {
  session: Session;
  frame: Frame | null;
  level: Level;
  reading?: MeterReading | null;
  device?: string;
  system?: boolean;
  audioInput?: AudioInputControl;
  notes: readonly Note[];
  elapsedMs: number;
  captionsOpen: boolean;
  host: HostState;
  transcriptLines?: readonly [string, Said][];
  shownLangs?: readonly string[];
  signedIn?: boolean;
  lowQuotaMins?: number | null;
  quotaMs?: number | null;
  dailyBlocked?: boolean;
  quotaRefreshed?: boolean;
  water?: Water | null;
  onRefreshQuota?: () => void;
  hasMoreHistory?: boolean;
  initialNotesOpen?: boolean;
  onPause: () => void;
  onResume: () => void;
  onStop: (id: string) => void;
  onReconnect: () => void;
  onToggleCaptions: () => void;
  onAddNote: (at_ms: number, text: string) => void;
  onRemoveNote: (key: string) => void;
  onStopOutbound?: () => void;
  onCopyHostLink?: (link: string) => void;
  onOpenCaptionSettings?: () => void;
  onLoadMoreHistory?: () => void;
  onSignIn?: () => void;
  onOpenSettings?: () => void;
};

/** Pure props Live recording view with paired bilingual scrollback, A-/A+ zoom, M hotkey, and LiveNotes rail. */
export function LiveView({
  session,
  frame,
  level,
  reading,
  device = t('device.default'),
  system = false,
  audioInput,
  notes,
  elapsedMs,
  captionsOpen,
  host,
  transcriptLines = [],
  shownLangs,
  signedIn = false,
  lowQuotaMins = null,
  quotaMs,
  dailyBlocked,
  quotaRefreshed,
  water,
  onRefreshQuota,
  hasMoreHistory = false,
  initialNotesOpen = false,
  onPause,
  onResume,
  onStop,
  onReconnect,
  onToggleCaptions,
  onAddNote,
  onRemoveNote,
  onStopOutbound,
  onCopyHostLink,
  onOpenCaptionSettings,
  onLoadMoreHistory,
  onSignIn,
  onOpenSettings,
}: LiveViewProps) {
  const [notesOpen, setNotesOpen] = useState(initialNotesOpen);
  const [draft, setDraft] = useState('');
  const [lockedAnchor, setLockedAnchor] = useState<LiveAnchor | null>(null);
  const [qrOpen, setQrOpen] = useState(false);
  const [arrange, setArrange] = useState<ArrangeMode>('side');
  const [fontPx, setFontPx] = useState<number>(readLiveFontPx);
  const [following, setFollowing] = useState(true);
  const scrollRef = useRef<HTMLDivElement | null>(null);

  const hostLink = host.is === 'Live' && host.outbound ? host.link : null;

  const audioOnly = session.status.is === 'AudioOnly';
  const localOnly = session.status.is === 'AudioOnly' && session.status.why === 'captions.off';
  const paused = session.status.is === 'Paused';
  const audioProblem = recordingProblem(water);
  const input = reading ?? {
    bars: levelBarHeights(level, paused), quiet: !!level.at_ms && level.rms <= QUIET_RMS,
    at: level.at_ms ?? 0, review: false, rms: paused ? 0 : level.rms,
    subRms: paused ? undefined : level.sub_rms,
  };
  const captured = !paused && (input.sampled ?? input.at > 0);
  const sampled = useFreshLevel(input.at, captured && !audioProblem?.inputStopped);
  const connecting = !paused && !audioProblem && !captured;
  const recording = sampled && !audioProblem;
  const waveStage: WaveStage = paused
    ? 'paused'
    : audioProblem?.kind === 'audio'
      ? 'failed'
      : connecting
        ? 'connecting'
        : 'recording';
  const subLevels = useMemo(() => input.subRms?.map(waveLevel), [input.subRms]);
  const review = session.status.is === 'Recording' && input.review;
  const noteFrame = audioOnly || review ? null : frame;

  const updateFontPx = (nextPx: number) => {
    const clamped = clampLiveFontPx(nextPx);
    setFontPx(clamped);
    writeLiveFontPx(clamped);
  };

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && !e.altKey) {
        if (e.key === '=' || e.key === '+') {
          e.preventDefault();
          setFontPx((prev) => {
            const next = clampLiveFontPx(prev + LIVE_FONT_STEP_PX);
            writeLiveFontPx(next);
            return next;
          });
          return;
        }
        if (e.key === '-' || e.key === '_') {
          e.preventDefault();
          setFontPx((prev) => {
            const next = clampLiveFontPx(prev - LIVE_FONT_STEP_PX);
            writeLiveFontPx(next);
            return next;
          });
          return;
        }
      }
      if (e.metaKey || e.ctrlKey || e.altKey) return;
      if (e.key.toLowerCase() !== 'm') return;
      if (isEditableTarget(e.target)) return;
      e.preventDefault();
      const anchor = resolveLiveAnchor(noteFrame, elapsedMs);
      onAddNote(anchor.at_ms, '');
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [noteFrame, elapsedMs, onAddNote]);

  const columns = frame?.columns ?? NO_COLUMNS;
  const showAlerts = !paused && !audioOnly && columns.some(c => c.health.is !== 'Live');
  const monitorStatus: Session['status'] = showAlerts && session.status.is === 'Recording'
    ? { is: 'Behind' } : session.status;
  const hasAnyCaptions =
    transcriptLines.length > 0 ||
    columns.some((col) => col.lines.length > 0 || Boolean(col.tail?.text));

  const recentTranscriptTexts = useMemo(
    () => collectRecentSaidTexts(transcriptLines),
    [transcriptLines],
  );
  const frameLineTexts = useMemo(() => collectFrameLineTexts(columns), [columns]);

  const pendingColumns = useMemo<Column[]>(
    () =>
      columns.map((col) => ({
        ...col,
        lines: col.lines.filter((line) => {
          const text = line.text.trim();
          return Boolean(text) && !recentTranscriptTexts.has(text);
        }),
      })),
    [columns, recentTranscriptTexts],
  );

  const canPairPending =
    pendingColumns.length > 0 &&
    pendingColumns[0].lines.length > 0 &&
    pendingColumns.every((col) => col.lines.length === pendingColumns[0].lines.length);

  const tailOnlyColumns = useMemo<Column[]>(
    () => columns.map((col) => ({ ...col, lines: [] })),
    [columns],
  );

  const targetLangs = useMemo(
    () => (shownLangs && shownLangs.length > 0 ? shownLangs : columns.map((c) => c.language)),
    [shownLangs, columns],
  );

  const sideScrollbackLines = useMemo(
    () =>
      transcriptLines.filter(([, said]) => {
        const text = said.text.trim();
        if (text && frameLineTexts.has(text)) return false;
        for (const tr of Object.values(said.translations)) {
          if (tr && frameLineTexts.has(tr.trim())) return false;
        }
        return true;
      }),
    [transcriptLines, frameLineTexts],
  );

  useEffect(() => {
    const el = scrollRef.current;
    if (!following || !el || typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(() => { el.scrollTop = el.scrollHeight; });
    observer.observe(el);
    if (el.firstElementChild) observer.observe(el.firstElementChild);
    return () => observer.disconnect();
  }, [following]);

  const handleScroll = () => {
    const el = scrollRef.current;
    if (!el) return;
    const distanceFromBottom = Math.max(0, el.scrollHeight - el.clientHeight - el.scrollTop);
    if (distanceFromBottom > LIVE_SCROLL_DETACH_PX) {
      setFollowing(false);
    } else {
      setFollowing(true);
    }
    if (el.scrollTop < 120 && hasMoreHistory) {
      onLoadMoreHistory?.();
    }
  };

  const jumpToLive = () => {
    setFollowing(true);
    const el = scrollRef.current;
    if (el) {
      el.scrollTop = el.scrollHeight;
    }
  };

  const handleDraftChange = (next: string) => {
    if (draft.length === 0 && next.length > 0 && !lockedAnchor) {
      setLockedAnchor(resolveLiveAnchor(noteFrame, elapsedMs));
    } else if (next.length === 0 && lockedAnchor) {
      setLockedAnchor(null);
    }
    setDraft(next);
  };

  const handleSubmit = (e: FormEvent) => {
    e.preventDefault();
    const trimmed = draft.trim();
    if (!trimmed) return;
    const anchor = lockedAnchor ?? resolveLiveAnchor(noteFrame, elapsedMs);
    onAddNote(anchor.at_ms, trimmed);
    setDraft('');
    setLockedAnchor(null);
  };

  const handleMark = () => {
    const anchor = resolveLiveAnchor(noteFrame, elapsedMs);
    onAddNote(anchor.at_ms, '');
  };

  const arrangeOptions: SegOption<ArrangeMode>[] = [
    { value: 'side', label: t('captions.arrange.side') },
    { value: 'stacked', label: t('captions.arrange.stacked') },
  ];

  const liveStageStyle = { '--live-font-px': `${fontPx}px` } as CSSProperties;
  const featureInput = !notesOpen && !hasAnyCaptions;
  const showColumns = !featureInput && (columns.length > 0 || (!audioOnly && !paused));

  return (
    <div className={`main${paused ? ' paused' : ''}`} style={{ flex: 1 }}>
      <TopBar
        host={host}
        session={session}
        lowQuotaMinutes={audioOnly || paused || audioProblem ? null : lowQuotaMins}
        onStopOutbound={onStopOutbound}
        onCopyHostLink={onCopyHostLink}
        onShowHostQr={hostLink ? () => setQrOpen(true) : undefined}
      >
        <div className="live-tools">
          <Pill
            quiet={!notesOpen}
            active={notesOpen}
            className="live-tool"
            aria-label={t('notes')}
            title={t('notes')}
            aria-pressed={notesOpen}
            onClick={() => setNotesOpen((prev) => !prev)}
          >
            <Icon name="notes" size="s" />
            <span>{t('notes')}</span>
          </Pill>
          <Pill
            quiet={!captionsOpen}
            active={captionsOpen}
            className="live-tool"
            aria-label={t('captions')}
            title={t('captions')}
            aria-pressed={captionsOpen}
            onClick={onToggleCaptions}
          >
            <Icon name="captions" size="s" />
            <span>{t('captions')}</span>
          </Pill>
          <LiveDisclosure placement="format" label={t('live.display')} trigger={<Icon name="text-size" />}>
            {() => (
              <>
                <Seg
                  options={arrangeOptions}
                  value={arrange}
                  ariaLabel={t('captions.layout')}
                  onChange={setArrange}
                />
                <div className="live-font-ctrl">
                  <button
                    type="button"
                    className="live-font-btn"
                    aria-label={t('captions.font_smaller')}
                    disabled={fontPx <= LIVE_FONT_MIN_PX}
                    onClick={() => updateFontPx(fontPx - LIVE_FONT_STEP_PX)}
                  >
                    <Icon name="text-smaller" />
                  </button>
                  <span className="live-font-readout num" aria-hidden="true">
                    {fontPx}px
                  </span>
                  <button
                    type="button"
                    className="live-font-btn"
                    aria-label={t('captions.font_larger')}
                    disabled={fontPx >= LIVE_FONT_MAX_PX}
                    onClick={() => updateFontPx(fontPx + LIVE_FONT_STEP_PX)}
                  >
                    <Icon name="text-larger" />
                  </button>
                </div>
                {onOpenCaptionSettings && (
                  <button type="button" className="menu-i" onClick={onOpenCaptionSettings}>
                    <Icon name="settings" />
                    {t('captions.settings')}
                  </button>
                )}
              </>
            )}
          </LiveDisclosure>
        </div>
      </TopBar>

      <div className="split">
        <div className="left live-stage" style={liveStageStyle}>
          <div ref={scrollRef} className="live-scroll" onScroll={handleScroll}>
            {featureInput && (
              <VoiceWave
                className="meter"
                size="feature"
                stage={waveStage}
                active={sampled}
                level={waveLevel(input.rms)}
                subLevels={subLevels}
              />
            )}
            <div className="live-scroll-inner">
              {arrange === 'stacked' ? (
                <>
                  {transcriptLines.length > 0 && (
                    <div className="live-history-list">
                      {transcriptLines.map(([key, said]) => {
                        const saidLang = detectScriptLang(said.text, said.language || 'en');
                        const trLangs = targetLangs.filter(
                          (lang) => lang !== said.language && Boolean(said.translations[lang]?.trim()),
                        );
                        const hasTranslations = trLangs.length > 0;
                        return (
                          <article key={key} className="live-paired-card">
                            <div className="live-paired-meta">
                              {said.speaker && (
                                <span className="cap-speaker">{t('speaker', said.speaker)}</span>
                              )}
                              <span className="num">{clock(said.t0)}</span>
                            </div>
                            {hasTranslations ? (
                              <>
                                {said.text && (
                                  <p
                                    className="live-paired-said"
                                    lang={saidLang}
                                    dir={isRtlLang(saidLang) ? 'rtl' : 'auto'}
                                  >
                                    {said.text}
                                  </p>
                                )}
                                {trLangs.map((lang) => {
                                  const trText = said.translations[lang] ?? '';
                                  const trLang = detectScriptLang(trText, lang);
                                  return (
                                    <p
                                      key={lang}
                                      className="live-paired-tr"
                                      lang={trLang}
                                      dir={isRtlLang(trLang) ? 'rtl' : 'auto'}
                                    >
                                      {trLangs.length > 1 && (
                                        <span className="live-paired-tr-lang">
                                          {langName(lang, lang)}
                                        </span>
                                      )}
                                      {trText}
                                    </p>
                                  );
                                })}
                              </>
                            ) : (
                              <p
                                className="live-paired-tr"
                                lang={saidLang}
                                dir={isRtlLang(saidLang) ? 'rtl' : 'auto'}
                              >
                                {said.text}
                              </p>
                            )}
                          </article>
                        );
                      })}
                    </div>
                  )}

                  {canPairPending && (
                    <div className="live-history-list">
                      {pendingColumns[0].lines.map((_, lineIdx) => {
                        const lead = pendingColumns[0].lines[lineIdx];
                        const rest = pendingColumns.slice(1);
                        const leadLang = detectScriptLang(lead.text, pendingColumns[0].language);
                        return (
                          <article key={`pending-${lineIdx}`} className="live-paired-card">
                            {lead.speaker && (
                              <div className="live-paired-meta">
                                <span className="cap-speaker">{t('speaker', lead.speaker)}</span>
                              </div>
                            )}
                            <p
                              className={rest.length > 0 ? 'live-paired-said' : 'live-paired-tr'}
                              lang={leadLang}
                              dir={isRtlLang(leadLang) ? 'rtl' : 'auto'}
                            >
                              {lead.text}
                            </p>
                            {rest.map((col) => {
                              const trLine = col.lines[lineIdx];
                              if (!trLine?.text) return null;
                              const trLang = detectScriptLang(trLine.text, col.language);
                              return (
                                <p
                                  key={col.language}
                                  className="live-paired-tr"
                                  lang={trLang}
                                  dir={isRtlLang(trLang) ? 'rtl' : 'auto'}
                                >
                                  {rest.length > 1 && (
                                    <span className="live-paired-tr-lang">
                                      {langName(col.language, col.language)}
                                    </span>
                                  )}
                                  {trLine.text}
                                </p>
                              );
                            })}
                          </article>
                        );
                      })}
                    </div>
                  )}

                  {showColumns && (
                    <LiveCaptions
                      columns={canPairPending ? tailOnlyColumns : pendingColumns}
                      layout="Reading"
                      keepLines={canPairPending ? 0 : 6}
                      variant="stacked"
                      inactive={audioOnly || paused}
                      externalAlerts
                    />
                  )}
                </>
              ) : (
                <>
                  {sideScrollbackLines.length > 0 && (
                    <div className="live-history-list">
                      {sideScrollbackLines.map(([key, said]) => {
                        const saidLang = detectScriptLang(said.text, said.language || 'en');
                        const trLangs = targetLangs.filter(
                          (lang) => lang !== said.language && Boolean(said.translations[lang]?.trim()),
                        );
                        return (
                          <article key={key} className="live-paired-card">
                            <div className="live-paired-meta">
                              {said.speaker && (
                                <span className="cap-speaker">{t('speaker', said.speaker)}</span>
                              )}
                              <span className="num">{clock(said.t0)}</span>
                            </div>
                            {said.text && (
                              <p
                                className={trLangs.length > 0 ? 'live-paired-said' : 'live-paired-tr'}
                                lang={saidLang}
                                dir={isRtlLang(saidLang) ? 'rtl' : 'auto'}
                              >
                                {said.text}
                              </p>
                            )}
                            {trLangs.map((lang) => {
                              const trText = said.translations[lang] ?? '';
                              const trLang = detectScriptLang(trText, lang);
                              return (
                                <p
                                  key={lang}
                                  className="live-paired-tr"
                                  lang={trLang}
                                  dir={isRtlLang(trLang) ? 'rtl' : 'auto'}
                                >
                                  {trText}
                                </p>
                              );
                            })}
                          </article>
                        );
                      })}
                    </div>
                  )}

                  {showColumns && (
                    <LiveCaptions
                      columns={columns}
                      layout="Reading"
                      variant="columns"
                      inactive={audioOnly || paused}
                      externalAlerts
                    />
                  )}
                </>
              )}
            </div>
          </div>

          {!following && (
            <Pill size="lg" active className="live-follow-btn" onClick={jumpToLive}>
              {t('captions.follow_live')}
            </Pill>
          )}

          <div className="capsule">
            {showAlerts && <CaptionAlerts columns={columns} onReconnect={onReconnect} />}
            <RecordingNotice status={session.status} columns={columns} audioProblem={audioProblem}
              sampled={sampled} review={review}
              signedIn={signedIn} quotaMs={quotaMs} dailyBlocked={dailyBlocked}
              quotaRefreshed={quotaRefreshed} onRefreshQuota={onRefreshQuota}
              onReconnect={onReconnect} onOpenSettings={onOpenSettings} onSignIn={onSignIn} />
            <div className="record-time">
              <span className={recording ? 'dot live' : connecting ? 'dot connecting' : 'dot'} />
              <span className="record-readout">
                {(recording || paused || connecting) && (
                  <span className="record-label" aria-hidden="true">
                    {t(paused ? 'status.Paused' : connecting ? 'live.connecting' : 'status.Recording')}
                  </span>
                )}
                <span className="clock">{clock(elapsedMs)}</span>
              </span>
              {(!audioOnly || (localOnly && (recording || connecting))) && !showAlerts && !audioProblem && !review && (
                <span className="record-sr" role="status">
                  {t(localOnly ? (connecting ? 'live.connecting' : 'status.Recording') : sessionStatusView(session.status).labelKey)}
                </span>
              )}
            </div>
            <RecordingMonitor status={monitorStatus} input={input} device={device} columns={columns}
              sampled={sampled} stage={waveStage} showDevice={featureInput} system={system} audioInput={audioInput} />
            <div className="record-actions">
              <Pill className="record-mark" aria-label={t('mark')} title={t('mark')} onClick={handleMark}>
                <Icon name="flag" size="s" />
                <span>{t('mark')}</span>
              </Pill>

              {paused ? (
                <Pill onClick={onResume}><Icon name="play" size="s" />{t('resume')}</Pill>
              ) : (
                <Pill onClick={onPause}><Icon name="pause" size="s" />{t('pause')}</Pill>
              )}

              <Button onClick={() => onStop(session.id)}>
                <Icon name="stop" size="s" filled />
                {t('stop')}
              </Button>
            </div>
          </div>
        </div>

        {notesOpen && (
          <aside className="notes" aria-label={t('notes')}>
            <div className="top" style={{ minHeight: 44, padding: 0 }}>
              <h2 className="h" style={{ margin: 0 }}>
                {t('notes')}
              </h2>
              <span className="spacer" />
              <span className="private">
                <Icon name="lock" size="s" />
                {t('notes.private')}
              </span>
            </div>

            <div className="nlist">
              {notes.length === 0 && <div className="k">{t('notes.empty')}</div>}
              {notes.map((n) => (
                <div key={n.key} className="nrow">
                  <span className="at">{clock(n.at_ms)}</span>
                  {n.text ? (
                    <span className="tx">{n.text}</span>
                  ) : (
                    <span className="tx bare">
                      <Icon name="flag" size="s" />
                      {t('mark')}
                    </span>
                  )}
                  <button
                    type="button"
                    className="icon-btn"
                    aria-label={t('remove')}
                    onClick={() => onRemoveNote(n.key)}
                  >
                    <Icon name="x" size="s" />
                  </button>
                </div>
              ))}
            </div>

            <div className="anchor">
              {lockedAnchor && (
                <>
                  <span className="num" style={{ color: 'var(--accent)' }}>
                    {clock(lockedAnchor.at_ms)}
                  </span>
                  {lockedAnchor.quote && <span className="q">{lockedAnchor.quote}</span>}
                </>
              )}
            </div>

            <form className="composer" onSubmit={handleSubmit}>
              <input
                name="note"
                autoComplete="off"
                value={draft}
                placeholder={t('notes.placeholder')}
                aria-label={t('notes.placeholder')}
                onChange={(e) => handleDraftChange(e.target.value)}
              />
              <button
                type="submit"
                className="icon-btn"
                aria-label={t('notes.submit')}
                style={{ background: 'var(--accent)', color: 'var(--on-accent)' }}
              >
                <Icon name="arrow-up" size="s" />
              </button>
            </form>
          </aside>
        )}
      </div>

      {qrOpen && hostLink && (
        <div
          className="scrim center"
          onClick={(e) => {
            if (e.target === e.currentTarget) setQrOpen(false);
          }}
        >
          <div className="dialog" role="dialog" aria-modal="true" aria-label={t('qr')}>
            <button
              type="button"
              className="icon-btn dialog-x"
              aria-label={t('close')}
              onClick={() => setQrOpen(false)}
            >
              <Icon name="x" />
            </button>
            <h2 className="dialog-t">{t('host.audience_captions')}</h2>
            {session.event_title && <p className="dialog-d">{session.event_title}</p>}
            <div className="qr-dialog-body">
              <QrCode value={hostLink} label={t('qr')} size={240} />
              <span className="mono k">{shortenAudienceLink(hostLink)}</span>
            </div>
            <div className="dialog-a">
              {onCopyHostLink && (
                <Button variant="ghost" onClick={() => onCopyHostLink(hostLink)}>
                  {t('link.copy')}
                </Button>
              )}
              <Button onClick={() => setQrOpen(false)}>{t('close')}</Button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

const NO_COLUMNS: Column[] = [];
const saveSetup = (setup: Setup) => void send({ do: 'Setup', setup });
const refreshDevices = () => void send({ do: 'RefreshDevices' });

/** Bus-connected LivePage container. */
export function LivePage({ nowMs, quotaRefreshed }: { nowMs?: number; quotaRefreshed?: boolean }) {
  const state = useSource(stateSource);
  useHostCalendarOnFocus(state?.host.is === 'Live' ? state.host.event?.city : null);
  const session = useSource(sessionSource);
  const frame = useSource(frameSource);
  const reading = useSource(meterSource);
  const water = useSource(waterSource);
  const inUse = useSource(recordingInputSource);
  const audioInput = useMemo<AudioInputControl | undefined>(() => state ? {
    setup: state.setup, inUse: inUse ?? state.setup, devices: state.devices, systemAudio: state.system_audio,
    onSetup: saveSetup, onRefreshDevices: refreshDevices,
  } : undefined, [state, inUse]);
  const [extraBackChunks, setExtraBackChunks] = useState<{ id: string; count: number }>({
    id: '',
    count: 1,
  });

  const recQuery = useQuery(session ? { view: 'Recording', id: session.id } : null);
  const chunk0Query = useQuery(
    session ? { view: 'Transcript', id: session.id, take: 0, chunk: 0 } : null,
  );
  const chunk0 = asTranscriptChunk(chunk0Query.data);
  const totalChunks = chunk0?.total_chunks ?? 0;
  const latestChunk = totalChunks > 0 ? totalChunks - 1 : 0;
  const backCount =
    session && extraBackChunks.id === session.id ? extraBackChunks.count : 1;
  const earliestLoadedChunk =
    totalChunks <= 1 ? 0 : Math.max(0, latestChunk - backCount);

  const extraChunkIndices = useMemo(() => {
    if (!session || totalChunks <= 1) return [];
    const start = Math.max(1, earliestLoadedChunk);
    const indices: number[] = [];
    for (let c = start; c <= latestChunk; c++) {
      indices.push(c);
    }
    return indices;
  }, [session, totalChunks, earliestLoadedChunk, latestChunk]);

  const extraChunkQueries = useMemo<readonly Extract<Query, { view: 'Transcript' }>[]>(
    () =>
      session
        ? extraChunkIndices.map((chunk) => ({ view: 'Transcript', id: session.id, take: 0, chunk }))
        : [],
    [session, extraChunkIndices],
  );
  const extraChunkStates = useQueries(extraChunkQueries);

  const transcriptLines = useMemo<[string, Said][]>(() => {
    if (!session) return [];
    const merged: [string, Said][] = [];
    const seenKeys = new Set<string>();
    const appendChunk = (chunk: TranscriptChunk | null) => {
      if (!chunk) return;
      for (const [k, said] of chunk.lines) {
        if (!seenKeys.has(k)) {
          seenKeys.add(k);
          merged.push([k, said]);
        }
      }
    };
    if (earliestLoadedChunk === 0) {
      appendChunk(chunk0);
    }
    for (const st of extraChunkStates) {
      appendChunk(asTranscriptChunk(st?.data));
    }
    return merged;
  }, [session, earliestLoadedChunk, chunk0, extraChunkStates]);

  if (!session) {
    return (
      <section className="stage">
        <p className="k">{t('code.recording.none')}</p>
        <Pill onClick={() => go({ page: 'home' })}>{t('nav.new')}</Pill>
      </section>
    );
  }

  const elapsedMs = reading?.at ?? 0;
  const source = state && resolveAudioInputTrigger(inUse ?? state.setup, state.devices);
  const recording = recQuery.data?.row?.id === session.id ? recQuery.data : null;
  const shown = recording?.shown ?? (frame?.columns.length ? frame.columns.map(c => c.language) : state?.setup.shown);

  return (
    <LiveView
      session={session}
      frame={frame}
      level={{ rms: reading?.rms ?? 0, peak: 0 }}
      reading={reading}
      device={source?.label}
      system={source?.micMuted}
      audioInput={audioInput}
      notes={recording?.notes ?? []}
      elapsedMs={elapsedMs}
      captionsOpen={state?.captions ?? false}
      host={state?.host ?? { is: 'Idle' }}
      transcriptLines={transcriptLines}
      shownLangs={shown}
      signedIn={Boolean(state?.me)}
      water={water}
      lowQuotaMins={lowQuotaMinutes(state, nowMs, shown)}
      quotaRefreshed={quotaRefreshed}
      dailyBlocked={state?.quota && nowMs != null && (quotaRefreshed || nowMs >= state.quota.resets_at || captionLimit(state, nowMs) === 'daily') ? captionLimit(state, nowMs) === 'daily' : undefined}
      quotaMs={state?.left != null && shown?.length ? quotaRemainingMs(state.left, shown, state.quota?.micros_per_second) : null}
      onRefreshQuota={usesCaptionQuota(state) ? () => void send({ do: 'RefreshQuota' }) : undefined}
      hasMoreHistory={earliestLoadedChunk > 0}
      onLoadMoreHistory={() =>
        setExtraBackChunks((prev) => ({
          id: session.id,
          count: prev.id === session.id ? prev.count + 1 : 2,
        }))
      }
      onSignIn={() => openIdentitySheet('ask')}
      onOpenSettings={() => go({ page: 'settings', section: 'quota' })}
      onPause={() => void send({ do: 'Pause' })}
      onResume={() => void send({ do: 'Resume' })}
      onStop={(id) => {
        const hostEvent = state?.host.is === 'Live' ? (state.host.event ?? undefined) : undefined;
        void send({ do: 'Stop' });
        go(hostEvent ? { page: 'result', id, hostEvent } : { page: 'result', id });
      }}
      onReconnect={() => void send({ do: 'Reconnect' })}
      onToggleCaptions={() => void send({ do: 'Captions', show: !(state?.captions ?? false) })}
      onAddNote={(at_ms, text) =>
        void send({ do: 'Note', id: session.id, op: { op: 'Add', at_ms, text, anchor: null } })
      }
      onRemoveNote={(key) =>
        void send({ do: 'Note', id: session.id, op: { op: 'Remove', key } })
      }
      onStopOutbound={() => void send({ do: 'StopOutbound' })}
      onOpenCaptionSettings={() => go({ page: 'captions' })}
      onCopyHostLink={(link) => {
        if (globalThis.navigator?.clipboard?.writeText) {
          void globalThis.navigator.clipboard.writeText(link).then(
            () => say('link'),
            () => say('clip'),
          );
        } else {
          say('link');
        }
      }}
    />
  );
}
