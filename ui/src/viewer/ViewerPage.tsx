import { useEffect, useMemo, useState, type CSSProperties } from 'react';
import type { Column } from '$proto/Column';
import {
  type ResolvedTheme,
  langName,
  langSource,
  resolvedThemeSource,
  t,
  useSource,
  word,
} from '../bus';
import '../captions/live100x.css';
import { Icon } from '../ds/icons';
import { Pill, Tag } from '../ds/primitives';
import { LiveCaptions } from '../pages/LiveCaptions';
import {
  reconnectRoom,
  roomDisconnectedSource,
  roomEndSource,
  roomLiveSource,
  roomStatusSource,
  type ViewerStatus,
} from './room';

/** Number of recent completed sentences retained above the live tail in single-language phone view (`ViewerLive.dc.html`). */
const VIEWER_FOCUS_OLD_LINES = 3;

/** Presbyopia-friendly mobile font bounds (px) and persistence keys. */
export const VIEWER_FONT_MIN_PX = 22;
export const VIEWER_FONT_MAX_PX = 48;
export const VIEWER_FONT_STEP_PX = 3;
export const VIEWER_FONT_DEFAULT_PX = 32;
export const VIEWER_FONT_STORAGE_KEY = 'zutalk.viewer.fontPx';
export const VIEWER_THEME_STORAGE_KEY = 'zutalk.viewer.theme';

function clampViewerFontPx(px: number): number {
  return Math.round(Math.min(VIEWER_FONT_MAX_PX, Math.max(VIEWER_FONT_MIN_PX, px)));
}

function readViewerFontPx(): number {
  try {
    const raw = globalThis.localStorage?.getItem(VIEWER_FONT_STORAGE_KEY);
    const parsed = raw ? Number(raw) : NaN;
    return Number.isFinite(parsed) ? clampViewerFontPx(parsed) : VIEWER_FONT_DEFAULT_PX;
  } catch {
    return VIEWER_FONT_DEFAULT_PX;
  }
}

function writeViewerFontPx(px: number): void {
  try {
    globalThis.localStorage?.setItem(VIEWER_FONT_STORAGE_KEY, String(px));
  } catch {
  }
}

function readViewerTheme(): ResolvedTheme | null {
  try {
    const raw = globalThis.localStorage?.getItem(VIEWER_THEME_STORAGE_KEY);
    return raw === 'light' || raw === 'dark' ? raw : null;
  } catch {
    return null;
  }
}

function writeViewerTheme(theme: ResolvedTheme): void {
  try {
    globalThis.localStorage?.setItem(VIEWER_THEME_STORAGE_KEY, theme);
  } catch {
  }
}

function primaryLang(tag: string): string {
  return (tag.split(/[-_]/)[0] ?? tag).toLowerCase();
}

function matchNavigatorLanguage(live: readonly Column[]): string | null {
  if (live.length <= 1) return null;
  const nav = globalThis.navigator;
  const candidates = nav?.languages?.length
    ? nav.languages
    : nav?.language
      ? [nav.language]
      : [];
  for (const raw of candidates) {
    const lower = raw.toLowerCase();
    const exact = live.find((col) => col.language.toLowerCase() === lower);
    if (exact) return exact.language;
    const base = primaryLang(raw);
    const primaryHit = live.find((col) => primaryLang(col.language) === base);
    if (primaryHit) return primaryHit.language;
  }
  return null;
}

function inferStatus(
  live: readonly Column[],
  endCode: string | null,
  explicit?: ViewerStatus,
): ViewerStatus {
  if (explicit) return explicit;
  if (endCode === 'room.gone') return 'ended';
  if (endCode !== null) return 'error';
  return live.length > 0 ? 'live' : 'waiting';
}

export type ViewerViewProps = {
  live: readonly Column[];
  endCode: string | null;
  status?: ViewerStatus;
  disconnected?: boolean;
  theme: ResolvedTheme;
  onReconnect?: () => void;
};

/** Pure props mobile-friendly audience viewer for slot-only live rooms (`ViewerLive.dc.html` + `ViewerEnded.dc.html`). */
export function ViewerView({
  live,
  endCode,
  status: explicitStatus,
  disconnected = false,
  theme,
  onReconnect,
}: ViewerViewProps) {
  const [langChoice, setLangChoice] = useState<'auto' | 'all' | string>('auto');
  const [fontPx, setFontPx] = useState<number>(readViewerFontPx);
  const [themeOverride, setThemeOverride] = useState<ResolvedTheme | null>(readViewerTheme);

  const status = inferStatus(live, endCode, explicitStatus);
  const effectiveTheme = themeOverride ?? theme;

  useEffect(() => {
    const active = status === 'waiting' || status === 'live';
    if (!active) return;
    let sentinel: { release?: () => Promise<void> } | null = null;
    let disposed = false;

    const acquire = () => {
      if (disposed) return;
      const wakeLock = globalThis.navigator?.wakeLock as
        | { request?: (type: 'screen') => Promise<{ release?: () => Promise<void> }> }
        | undefined;
      if (typeof wakeLock?.request !== 'function') return;
      void wakeLock
        .request('screen')
        .then((next) => {
          if (disposed) {
            void next?.release?.().catch(() => {});
            return;
          }
          sentinel = next;
        })
        .catch(() => {});
    };

    const onVisibilityChange = () => {
      if (globalThis.document?.visibilityState === 'visible') {
        acquire();
      }
    };

    acquire();
    globalThis.document?.addEventListener?.('visibilitychange', onVisibilityChange);
    return () => {
      disposed = true;
      globalThis.document?.removeEventListener?.('visibilitychange', onVisibilityChange);
      void sentinel?.release?.().catch(() => {});
      sentinel = null;
    };
  }, [status]);

  const autoMatchedLang = useMemo(() => matchNavigatorLanguage(live), [live]);
  const selectedLang: string | null =
    live.length <= 1
      ? null
      : langChoice === 'all'
        ? null
        : langChoice === 'auto'
          ? autoMatchedLang
          : live.some((c) => c.language === langChoice)
            ? langChoice
            : autoMatchedLang;

  const focusedCol: Column | null =
    live.length === 1
      ? live[0]
      : selectedLang
        ? (live.find((c) => c.language === selectedLang) ?? null)
        : null;

  const updateFontPx = (nextPx: number) => {
    const clamped = clampViewerFontPx(nextPx);
    setFontPx(clamped);
    writeViewerFontPx(clamped);
  };

  const toggleTheme = () => {
    const next: ResolvedTheme = effectiveTheme === 'dark' ? 'light' : 'dark';
    setThemeOverride(next);
    writeViewerTheme(next);
  };

  const showEndedCaptions = status === 'ended' && live.length > 0;
  const showCaptionsBody = status === 'live' || showEndedCaptions;

  return (
    <div
      className="zt viewer-shell"
      style={{ '--viewer-font-px': `${fontPx}px` } as CSSProperties}
      data-theme={effectiveTheme}
      data-window="viewer"
      data-status={status}
    >
      <header className="viewer-top">
        <span className="word">ZuTalk</span>
        <span className="spacer" />
        <div className="viewer-top-actions">
          <button
            type="button"
            className="viewer-ctrl-btn"
            aria-label={t('captions.font_smaller')}
            disabled={fontPx <= VIEWER_FONT_MIN_PX}
            onClick={() => updateFontPx(fontPx - VIEWER_FONT_STEP_PX)}
          >
            A-
          </button>
          <button
            type="button"
            className="viewer-ctrl-btn"
            aria-label={t('captions.font_larger')}
            disabled={fontPx >= VIEWER_FONT_MAX_PX}
            onClick={() => updateFontPx(fontPx + VIEWER_FONT_STEP_PX)}
          >
            A+
          </button>
          <button
            type="button"
            className="viewer-ctrl-btn"
            aria-label={
              effectiveTheme === 'dark' ? t('captions.surface.light') : t('captions.surface.dark')
            }
            onClick={toggleTheme}
          >
            <Icon name={effectiveTheme === 'dark' ? 'sun' : 'moon'} size="s" />
          </button>
        </div>
        {status === 'live' && !disconnected && (
          <Tag>
            <span className="dot live" style={{ width: 7, height: 7 }} />
            {t('viewer.live')}
          </Tag>
        )}
        {(status === 'waiting' || status === 'connecting') && !disconnected && (
          <Tag>{t('viewer.waiting')}</Tag>
        )}
      </header>

      {disconnected && status !== 'ended' && status !== 'error' && (
        <div className="viewer-banner" role="status">
          <div className="viewer-banner-text">
            <strong>{word('code', 'offline')}</strong>
          </div>
          <Pill
            size="lg"
            active
            className="viewer-reconnect-btn"
            onClick={() => onReconnect?.()}
          >
            <Icon name="refresh" size="s" />
            {t('reconnect')}
          </Pill>
        </div>
      )}

      {status === 'ended' && live.length === 0 && (
        <section className="viewer-ended" role="status">
          <span className="result-badge" style={{ width: 64, height: 64 }} aria-hidden="true">
            <Icon name="lock" size="lg" />
          </span>
          <p className="read" style={{ margin: 0, fontSize: 26, fontWeight: 700 }}>
            {t('viewer.ended')}
          </p>
          <p style={{ margin: 0, fontSize: 14, color: 'var(--ink3)' }}>
            {word('code', endCode ?? 'room.gone')}
          </p>
        </section>
      )}

      {showEndedCaptions && (
        <div className="viewer-banner ended" role="status">
          <div className="viewer-banner-text">
            <strong>{t('viewer.ended')}</strong>
            <span style={{ fontSize: 13, color: 'var(--ink3)' }}>
              {word('code', endCode ?? 'room.gone')}
            </span>
          </div>
        </div>
      )}

      {status === 'error' && (
        <section className="viewer-ended" role="status">
          <span className="result-badge" style={{ width: 64, height: 64 }} aria-hidden="true">
            <Icon name="info" size="lg" />
          </span>
          <p className="read" style={{ margin: 0, fontSize: 24, fontWeight: 700 }}>
            {t('viewer.error_title')}
          </p>
          <p style={{ margin: 0, fontSize: 14, color: 'var(--ink3)' }}>
            {word('code', endCode ?? 'offline')}
          </p>
          {(disconnected || endCode === 'offline') && (
            <Pill
              size="lg"
              active
              className="viewer-reconnect-btn"
              onClick={() => onReconnect?.()}
            >
              <Icon name="refresh" size="s" />
              {t('reconnect')}
            </Pill>
          )}
        </section>
      )}

      {(status === 'waiting' || status === 'connecting') && (
        <section className="viewer-ended" role="status">
          <span className="dot live" style={{ width: 10, height: 10 }} />
          <p className="read" style={{ margin: 0, fontSize: 22, fontWeight: 600 }}>
            {t('viewer.waiting')}
          </p>
          <p style={{ margin: 0, fontSize: 14, color: 'var(--ink3)' }}>
            {t('viewer.waiting_detail')}
          </p>
        </section>
      )}

      {showCaptionsBody && (
        <>
          {live.length > 1 && (
            <div className="viewer-langs">
              <Pill
                size="lg"
                active={selectedLang === null}
                aria-pressed={selectedLang === null}
                onClick={() => setLangChoice('all')}
              >
                {t('viewer.all_langs')}
              </Pill>
              {live.map((col) => {
                const active = selectedLang === col.language;
                return (
                  <Pill
                    key={col.language}
                    size="lg"
                    active={active}
                    aria-pressed={active}
                    onClick={() => setLangChoice(active ? 'all' : col.language)}
                  >
                    {langName(col.language, col.language)}
                  </Pill>
                );
              })}
            </div>
          )}

          {focusedCol ? (
            <LiveCaptions
              columns={[focusedCol]}
              layout="Audience"
              keepLines={VIEWER_FOCUS_OLD_LINES}
              variant="focus"
            />
          ) : (
            <LiveCaptions columns={live} layout="Audience" />
          )}
        </>
      )}
    </div>
  );
}

/** Room-connected ViewerPage container; preserves AES-256-GCM decryption in room.ts. */
export function ViewerPage() {
  const live = useSource(roomLiveSource);
  const endCode = useSource(roomEndSource);
  const status = useSource(roomStatusSource);
  const disconnected = useSource(roomDisconnectedSource);
  const theme = useSource(resolvedThemeSource);
  useSource(langSource);

  return (
    <ViewerView
      live={live}
      endCode={endCode}
      status={status}
      disconnected={disconnected}
      theme={theme}
      onReconnect={reconnectRoom}
    />
  );
}
