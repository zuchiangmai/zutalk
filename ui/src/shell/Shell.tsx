import { useEffect, useMemo, useRef, useState } from 'react';
import type { LibraryFilter } from '$proto/LibraryFilter';
import {
  clock,
  diagnose,
  elapsedSource,
  go,
  importFiles,
  isSettingsRoute,
  langSource,
  leaveSettings,
  listenFileDrop,
  noticesSource,
  openIdentitySheet,
  overlaySource,
  progressSource,
  resolvedThemeSource,
  routeSource,
  say,
  seen,
  send,
  sessionSource,
  setOverlay,
  setVenueSelected,
  stateSource,
  t,
  toggleOverlay,
  useQuery,
  useSource,
  venueSelectedSource,
} from '../bus';
import { captionOutputsSource } from '../bus/captionOutputs';
import { importableDrops } from '../bus/diagnostics';
import { activeStyle, updateActiveStyle } from '../captions/style';
import { Icon } from '../ds/icons';
import { Pill } from '../ds/primitives';
import { CaptionScenesPage } from '../pages/CaptionScenesPanel';
import { HomePage } from '../pages/HomePage';
import { HostPage } from '../pages/HostPage';
import { IdentitySheet } from '../pages/IdentitySheet';
import { KnowledgePage } from '../pages/KnowledgePage';
import { LibraryPage } from '../pages/LibraryPage';
import { LivePage } from '../pages/LivePage';
import { OutboundPage } from '../pages/OutboundPage';
import { ReaderPage } from '../pages/ReaderPage';
import { ResultPage } from '../pages/ResultPage';
import { SettingsPage } from '../pages/SettingsPage';
import { captionLimit, lowQuotaMinutes } from '../bus/quota';
import { VenuePage } from '../pages/VenuePage';
import { CommandPalette } from './CommandPalette';
import { HealthOverlayConnected } from './HealthOverlay';
import { NoticeToast } from './NoticeToast';
import { SettingsSidebarConnected } from './SettingsSidebar';
import { LIBRARY_SIDEBAR_RECENT_ROWS, Sidebar } from './Sidebar';
import { TopBar } from './TopBar';

const EMPTY_FILTER: LibraryFilter = {
  draft_only: false,
  audio_only: false,
  filed_only: false,
  language: null,
  tag: null,
};

/** Elapsed-time tick for the sidebar live indicator (P3.md §3.4). */
const SIDEBAR_CLOCK_TICK_MS = 1_000;

const MAX_RESET_WAIT_MS = 24 * 60 * 60_000;

function hasDraggedFiles(dt: DataTransfer | null | undefined): boolean {
  if (!dt) return false;
  if (dt.types && Array.from(dt.types).includes('Files')) return true;
  if (dt.files && dt.files.length > 0) return true;
  if (dt.items && Array.from(dt.items).some((item) => item.kind === 'file')) return true;
  return false;
}

function extractDroppedPaths(dt: DataTransfer | null | undefined): string[] {
  if (!dt?.files) return [];
  const out: string[] = [];
  for (const file of Array.from(dt.files)) {
    const withPath = file as File & { path?: string };
    const raw = (typeof withPath.path === 'string' && withPath.path.trim()) || file.name.trim();
    if (raw) out.push(raw);
  }
  return out;
}

/** Two-column shell connecting dsh bus sources to pure presentational shell & page views. */
export function Shell() {
  const state = useSource(stateSource);
  const session = useSource(sessionSource);
  const liveElapsedMs = useSource(elapsedSource);
  const progress = useSource(progressSource);
  const route = useSource(routeSource);
  const notices = useSource(noticesSource);
  const theme = useSource(resolvedThemeSource);
  const overlayOpen = useSource(overlaySource);
  useSource(langSource);

  const [paletteOpen, setPaletteOpen] = useState(false);
  const [dropHover, setDropHover] = useState(false);
  const dragDepthRef = useRef(0);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const venueSelected = useSource(venueSelectedSource);
  const inSettings = isSettingsRoute(route);
  const diagnosticsVisible = overlayOpen || (route.page === 'settings' && route.section === 'system');
  const venueCapturing = state?.venue.phase === 'Capturing';
  const resetAt = state && captionLimit(state, nowMs) === 'daily' ? state.quota?.resets_at : null;

  const tzOffsetMin = useMemo(() => -new Date().getTimezoneOffset(), []);
  const recentQuery = useQuery({
    view: 'LibraryRecent',
    filter: EMPTY_FILTER,
    limit: LIBRARY_SIDEBAR_RECENT_ROWS,
    offset: 0,
  });
  const summaryQuery = useQuery({ view: 'LibrarySummary', tz_offset_min: tzOffsetMin });

  useEffect(() => {
    if (!venueCapturing) return;
    const id = setInterval(() => setNowMs(Date.now()), SIDEBAR_CLOCK_TICK_MS);
    return () => clearInterval(id);
  }, [venueCapturing]);

  useEffect(() => {
    if (venueCapturing || resetAt == null) return;
    const delay = Math.min(MAX_RESET_WAIT_MS, Math.max(0, resetAt - Date.now()));
    const id = setTimeout(() => setNowMs(Date.now()), delay);
    return () => clearTimeout(id);
  }, [venueCapturing, resetAt, nowMs]);

  useEffect(() => {
    if (state && !state.setup.venue.enabled && venueSelected) {
      setVenueSelected(false);
    }
    if (route.page === 'venue' && state && !state.setup.venue.enabled && state.venue.phase === 'Off') {
      go({ page: 'home' });
    }
  }, [route.page, state, venueSelected]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setPaletteOpen((prev) => !prev);
      } else if (e.altKey && e.key.toLowerCase() === 'h') {
        e.preventDefault();
        toggleOverlay();
      } else if (e.key === 'Escape' && paletteOpen) {
        e.preventDefault();
        setPaletteOpen(false);
      } else if (e.key === 'Escape' && inSettings && !paletteOpen && !e.defaultPrevented) {
        const target = e.target;
        if (
          !(
            target instanceof Element &&
            target.closest('input, textarea, select, [role="dialog"], [role="menu"]')
          )
        ) {
          e.preventDefault();
          leaveSettings();
        }
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [inSettings, paletteOpen]);

  useEffect(() => {
    return listenFileDrop(setDropHover, (input) => {
      const paths = importableDrops(input);
      if (paths.length > 0) void send({ do: 'Import', paths });
    });
  }, []);

  useEffect(() => {
    if ('__TAURI_INTERNALS__' in globalThis) return;
    const onDragEnter = (e: DragEvent) => {
      if (!hasDraggedFiles(e.dataTransfer)) return;
      e.preventDefault();
      dragDepthRef.current += 1;
      setDropHover(true);
    };
    const onDragOver = (e: DragEvent) => {
      if (!hasDraggedFiles(e.dataTransfer)) return;
      e.preventDefault();
      setDropHover(true);
    };
    const onDragLeave = (e: DragEvent) => {
      if (dragDepthRef.current > 0) {
        dragDepthRef.current -= 1;
      }
      if (dragDepthRef.current === 0 || e.relatedTarget === null) {
        dragDepthRef.current = 0;
        setDropHover(false);
      }
    };
    const onDrop = (e: DragEvent) => {
      const hadFiles = hasDraggedFiles(e.dataTransfer);
      dragDepthRef.current = 0;
      setDropHover(false);
      if (!hadFiles) return;
      e.preventDefault();
      const paths = importableDrops(extractDroppedPaths(e.dataTransfer));
      if (paths.length > 0) {
        void send({ do: 'Import', paths });
      }
    };
    window.addEventListener('dragenter', onDragEnter);
    window.addEventListener('dragover', onDragOver);
    window.addEventListener('dragleave', onDragLeave);
    window.addEventListener('drop', onDrop);
    return () => {
      window.removeEventListener('dragenter', onDragEnter);
      window.removeEventListener('dragover', onDragOver);
      window.removeEventListener('dragleave', onDragLeave);
      window.removeEventListener('drop', onDrop);
    };
  }, []);

  const nativeCaptions = useSource(captionOutputsSource);
  const windowStyle = state && (nativeCaptions
    ? state.setup.caption.scenes.self_view
    : activeStyle(state.setup.caption));
  const captionsClickThrough = state?.captions && windowStyle?.click_through;
  const host = state?.host ?? { is: 'Idle' };
  const liveOutbound = Boolean(
    session?.outbound ||
      (host.is === 'Live' && host.outbound) ||
      (host.is === 'Armed' && host.captions),
  );
  const hasUpdate = Boolean(
    state?.update || state?.update_status.is === 'Ready',
  );

  const unlockCaptionsClickThrough = () => {
    if (!state) return;
    const caption = state.setup.caption;
    if (nativeCaptions) {
      void send({ do: 'CaptionLock', locked: false });
      return;
    }
    void send({
      do: 'Setup',
      setup: {
        ...state.setup,
        caption: updateActiveStyle(caption, { click_through: false }),
      },
    });
  };

  const importing = progress.imports.length > 0 || progress.queued_imports > 0;
  const venueRunning = Boolean(state && state.venue.phase !== 'Off');
  const onVenuePage = !inSettings && route.page === 'venue';
  const venueFullWindow = onVenuePage;
  const venueSpaceName =
    state?.venue.space_name || state?.setup.venue.space_name || t('venue.entry');
  const venueElapsedMs =
    state?.venue.phase === 'Capturing' && state.venue.reel_started_ms !== null
      ? Math.max(state.venue.elapsed_ms, nowMs - state.venue.reel_started_ms)
      : (state?.venue.elapsed_ms ?? 0);
  const homeVenueCity =
    route.page === 'home' && Boolean(state?.setup.venue.enabled) && venueSelected
      ? state?.setup.venue.city || state?.setup.city || 'zuchiangmai.com'
      : null;

  return (
    <div
      className="zt zt-shell"
      data-theme={theme}
      data-page={route.page}
      data-workspace={inSettings ? 'settings' : venueFullWindow ? 'venue' : 'app'}
      data-drop={dropHover ? 'on' : undefined}
    >
      {inSettings ? (
        <SettingsSidebarConnected
          route={route}
          session={session}
          liveElapsedMs={liveElapsedMs}
          liveOutbound={liveOutbound}
          hasUpdate={hasUpdate}
          version={state?.version ?? null}
          me={state?.me ?? null}
          handle={state?.handle ?? null}
          venueEnabled={Boolean(state?.setup.venue.enabled)}
        />
      ) : venueFullWindow ? null : (
        <Sidebar
          recent={recentQuery.data?.rows ?? []}
          summary={summaryQuery.data}
          session={session}
          progress={progress}
          liveElapsedMs={liveElapsedMs}
          spokenLanguages={state?.setup.spoken ?? []}
          route={route}
          me={state?.me ?? null}
          handle={state?.handle ?? null}
          hasUpdate={hasUpdate}
          nowMs={nowMs}
          onGo={go}
          onImport={() => void importFiles()}
          onOpenSearch={() => setPaletteOpen(true)}
          onOpenIdentity={() => openIdentitySheet('ask')}
        />
      )}

      <main className="main">
        {captionsClickThrough && (
          <div className="pass-unlock-bar" role="status">
            <Icon name="info" size="s" />
            <span>{t('captions.pass_hint')}</span>
            <span className="spacer" />
            <Pill active onClick={unlockCaptionsClickThrough}>
              {t('captions.unlock_pass')}
            </Pill>
          </div>
        )}
        {!inSettings && !onVenuePage && route.page !== 'live' && route.page !== 'host' && (
          <TopBar
            host={host}
            session={session}
            liveElapsedMs={liveElapsedMs}
            update={state?.update ?? null}
            recording={session !== null || importing || venueRunning}
            venueCity={homeVenueCity}
            lowQuotaMinutes={state?.setup.shown.length ? lowQuotaMinutes(state, nowMs) : null}
            onUpdate={() => void send({ do: 'Update' })}
            onGoLive={() => go({ page: 'live' })}
            onStopOutbound={() => void send({ do: 'StopOutbound' })}
            onCancelHost={() => void send({ do: 'HostCancel' })}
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
          >
            {venueRunning && (
              <>
                <Pill active onClick={() => go({ page: 'venue' })}>
                  <span className={`dot${venueCapturing ? ' live' : ''}`} />
                  {venueCapturing && <span className="num">{clock(venueElapsedMs)}</span>}
                  <span>{venueSpaceName}</span>
                  <span>·</span>
                  <span>{t('venue.back')}</span>
                </Pill>
                <Pill quiet onClick={() => void send({ do: 'VenueStop' })}>
                  <Icon name="stop" size="s" />
                  <span>{t('venue.stop')}</span>
                </Pill>
              </>
            )}
          </TopBar>
        )}

        {route.page === 'venue' ? (
          <VenuePage />
        ) : route.page === 'home' ? (
          <HomePage nowMs={nowMs} />
        ) : route.page === 'host' ? (
          <HostPage />
        ) : route.page === 'live' ? (
          <LivePage nowMs={nowMs} quotaRefreshed={notices.at(-1)?.code === 'quota.refreshed'} />
        ) : route.page === 'result' ? (
          <ResultPage id={route.id} hostEvent={route.hostEvent} />
        ) : route.page === 'reader' ? (
          <ReaderPage
            id={route.id}
            tab={route.tab}
            take={route.take}
            lineKey={route.lineKey}
          />
        ) : route.page === 'library' ? (
          <LibraryPage initialMonth={route.month ?? null} />
        ) : route.page === 'outbound' ? (
          <OutboundPage embedded />
        ) : route.page === 'captions' ? (
          <CaptionScenesPage embedded />
        ) : route.page === 'knowledge' ? (
          <KnowledgePage initialTopicId={route.topicId} embedded />
        ) : (
          <SettingsPage section={route.section ?? 'account'} nowMs={nowMs} />
        )}

        <NoticeToast
          notices={notices}
          liveStatus={route.page === 'live' ? session?.status : undefined}
          onDismiss={seen}
          onShowDiagnostics={diagnosticsVisible ? undefined : () => go({ page: 'settings', section: 'system' })}
          onUndo={(item) => {
            if (item.undo) void send(item.undo);
          }}
        />
      </main>

      <CommandPalette
        open={paletteOpen}
        recentRows={recentQuery.data?.rows ?? []}
        onClose={() => setPaletteOpen(false)}
      />

      <IdentitySheet />

      {overlayOpen && (
        <HealthOverlayConnected
          onClose={() => setOverlay(false)}
          onDiagnose={() => void diagnose()}
        />
      )}
    </div>
  );
}
