import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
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
  microphoneSettings,
  noticesSource,
  openFeedbackDialog,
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
  setTheme,
  setVenueSelected,
  stateSource,
  t,
  toggleOverlay,
  useQuery,
  useSource,
  venueSelectedSource,
} from '../bus';
import { showUpdate, updateSource } from '../bus/updates';
import { captionOutputsSource } from '../bus/captionOutputs';
import { importableDrops } from '../bus/diagnostics';
import { activeStyle, updateActiveStyle } from '../captions/style';
import { Icon } from '../ds/icons';
import { Pill } from '../ds/primitives';
import { CaptionScenesPage } from '../pages/CaptionScenesPanel';
import { UpdateMenu } from '../pages/VersionPanel';
import { GettingStarted, guideSeen, rememberGuide } from '../pages/GettingStarted';
import { identitySheetSource } from '../bus/identity';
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
import { cloudCaptions } from '../bus/captionSetup';
import { lowQuotaMinutes } from '../bus/quota';
import { VenuePage } from '../pages/VenuePage';
import { CommandPalette } from './CommandPalette';
import { FeedbackDialog } from './FeedbackDialog';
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
  const shellRef = useRef<HTMLDivElement>(null);
  const previousTheme = useRef(theme);
  useLayoutEffect(() => {
    const shell = shellRef.current;
    if (!shell || previousTheme.current === theme) return;
    previousTheme.current = theme;
    shell.classList.add('theme-changing');
    void shell.offsetWidth;
    shell.classList.remove('theme-changing');
  }, [theme]);
  const overlayOpen = useSource(overlaySource);
  useSource(langSource);

  const [guide, setGuide] = useState<'auto' | 'fresh' | 'open' | 'off'>(() => guideSeen() ? 'off' : 'auto');
  const identitySheet = useSource(identitySheetSource);
  const [collapsed, setCollapsed] = useState(() => {
    try { return localStorage.getItem('zutalk.sidebar.hidden') === '1'; } catch { return false; }
  });
  useEffect(() => {
    try { localStorage.setItem('zutalk.sidebar.hidden', collapsed ? '1' : '0'); } catch { return; }
  }, [collapsed]);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [dropHover, setDropHover] = useState(false);
  const dragDepthRef = useRef(0);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const venueSelected = useSource(venueSelectedSource);
  const inSettings = isSettingsRoute(route);
  const diagnosticsVisible = overlayOpen || (route.page === 'settings' && route.section === 'system');
  const venueCapturing = state?.venue.phase === 'Capturing';
  const resetAt = state?.quota && state.quota.resets_at > nowMs ? state.quota.resets_at : null;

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
      if (e.defaultPrevented || identitySheet !== 'closed' || document.querySelector('[role="dialog"], .guide-dialog')) return;
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setPaletteOpen((prev) => !prev);
      } else if ((e.metaKey || e.ctrlKey) && (e.key === '\\' || e.key.toLowerCase() === 'b')
        && !(e.target instanceof Element && e.target.closest('input, textarea, [contenteditable], [role="dialog"], [role="listbox"]'))
        && !inSettings && route.page !== 'venue'
        && !paletteOpen && !overlayOpen) {
        e.preventDefault();
        setCollapsed(previous => !previous);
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
            target.closest('input, textarea, select, [role="dialog"], [role="menu"], [role="listbox"], [aria-expanded="true"]')
          )
        ) {
          e.preventDefault();
          leaveSettings();
        }
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [inSettings, paletteOpen, identitySheet, overlayOpen, route.page]);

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
  const updates = useSource(updateSource);
  const hasUpdate = showUpdate(
    state?.update ?? (state?.update_status.is === 'Ready' ? state.update_status.version : null), updates,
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
  const guideAllowed = !session && !importing && !venueRunning && host.is === 'Idle' && !overlayOpen && !paletteOpen;
  const eligible = Boolean(state?.first_run && !state.me && !state.local_shelf.recordings
    && !state.setup.venue.enabled && route.page === 'home' && recentQuery.data?.rows.length === 0);
  useLayoutEffect(() => {
    if (!guideAllowed && (guide === 'open' || guide === 'fresh')) setGuide('off');
    if (guide === 'auto' && eligible && guideAllowed && identitySheet === 'closed') setGuide('fresh');
  }, [guide, eligible, guideAllowed, identitySheet]);
  useEffect(() => routeSource.subscribe(() => {
    if (isSettingsRoute(routeSource.getSnapshot()) && identitySheetSource.getSnapshot() === 'closed') {
      setGuide(current => current === 'fresh' || current === 'open' ? 'off' : current);
      setPaletteOpen(false);
    }
  }), []);
  const showGuide = guideAllowed && (guide === 'open' || guide === 'fresh');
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
      ? state?.setup.venue.city || null
      : null;

  return (
    <div
      ref={shellRef}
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
          updateMenu={!collapsed && state && (
            <UpdateMenu state={state} recording={session !== null} importing={importing}
              onCheckUpdate={() => void send({ do: 'CheckUpdate' })}
              onUpdate={() => void send({ do: 'Update' })} />
          )}
          nowMs={nowMs}
          onGo={go}
          onImport={() => void importFiles()}
          collapsed={collapsed}
          onCollapse={() => setCollapsed(true)}
          onOpenSearch={() => setPaletteOpen(true)}
        />
      )}

      <main className="main">
        {collapsed && !inSettings && !venueFullWindow && (
          <div className="compact-nav">
            <button type="button" className="icon-btn" aria-label={t('nav.expand')} title={t('nav.expand') + ' (⌘B / Ctrl+B)'} onClick={() => setCollapsed(false)}>
              <Icon name="sidebar-expand" />
            </button>
            <button type="button" className="icon-btn" aria-label={t('search')} title={t('search')} onClick={() => setPaletteOpen(true)}>
              <Icon name="search" />
            </button>
            <button type="button" className="icon-btn" aria-label={t('nav.new')} title={t('nav.new')} onClick={() => go({ page: 'home' })}>
              <Icon name="plus" />
            </button>
            <span className="spacer" />
            <button type="button" className="icon-btn" aria-label={t('nav.settings')} title={t('nav.settings')} onClick={() => go({ page: 'settings' })}>
              <Icon name="settings" />
            </button>
          </div>
        )}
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
            venueCity={homeVenueCity}
            lowQuotaMinutes={state && cloudCaptions(state.setup, venueRunning || Boolean(state.setup.venue.enabled && venueSelected && route.page === 'home')) ? lowQuotaMinutes(state, nowMs) : null}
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
            {route.page === 'home' && !venueRunning && (
              <button
                type="button"
                className="icon-btn"
                title={t(theme === 'dark' ? 'theme.light' : 'theme.dark')}
                aria-label={t(theme === 'dark' ? 'theme.light' : 'theme.dark')}
                onClick={() => setTheme(theme === 'dark' ? 'light' : 'dark')}
              >
                <Icon name={theme === 'dark' ? 'sun' : 'moon'} />
              </button>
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
          <SettingsPage section={route.section ?? 'general'} nowMs={nowMs} onGuide={guideAllowed ? () => setGuide('open') : undefined} />
        )}

        <NoticeToast
          notices={notices}
          liveStatus={route.page === 'live' ? session?.status : undefined}
          onDismiss={seen}
          onShowDiagnostics={diagnosticsVisible ? undefined : () => go({ page: 'settings', section: 'system' })}
          onOpenRecording={(id) => go({ page: 'reader', id })}
          onAction={(action) => {
            if (action.kind === 'mic_settings') {
              void microphoneSettings();
            } else if (action.kind === 'account') {
              go({ page: 'settings', section: 'account' });
            } else if (action.kind === 'signin') {
              openIdentitySheet('login');
            }
          }}
          onOpenFeedback={openFeedbackDialog}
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
      <FeedbackDialog />
      {state && showGuide && (
        <GettingStarted state={state} fresh={guide === 'fresh'}
          dismiss={() => { rememberGuide(); setGuide('off'); }}
          save={setup => send({ do: 'Setup', setup })}
        />
      )}

      {overlayOpen && (
        <HealthOverlayConnected
          onClose={() => setOverlay(false)}
          onDiagnose={() => void diagnose()}
        />
      )}
    </div>
  );
}
