import { IconLayoutSidebarLeftCollapse } from '@tabler/icons-react';
import { type ReactNode, useState } from 'react';
import type { LibraryRow } from '$proto/LibraryRow';
import type { LibrarySummary } from '$proto/LibrarySummary';
import type { Progress } from '$proto/Progress';
import type { Session } from '$proto/Session';
import { shortDid } from '../bus/identity';
import type { Route } from '../bus/route';
import { clock, formatMonth, langName, t, when, word } from '../bus/words';
import { Icon } from '../ds/icons';
import { Tag } from '../ds/primitives';
import { findWriting, recordingIssueLabel } from '../ds/stateView';

/** Sidebar shows at most 12 recent recordings; older recordings fold into monthly counts (P3.md §3.4). */
export const LIBRARY_SIDEBAR_RECENT_ROWS = 12;

export type RecentGroupKey = 'today' | 'yesterday' | 'week' | 'earlier';

export type RecentGroup = {
  group: RecentGroupKey;
  rows: LibraryRow[];
};

const DAY_MS = 86_400_000;

/** Pure calendar grouping for sidebar recent recordings (Today / Yesterday / This week / Earlier). */
export function groupRecentByDay(rows: readonly LibraryRow[], nowMs: number): RecentGroup[] {
  const nowDate = new Date(nowMs);
  const startOfToday = new Date(nowDate.getFullYear(), nowDate.getMonth(), nowDate.getDate()).getTime();
  const startOfYesterday = startOfToday - DAY_MS;
  const startOfWeek = startOfToday - 6 * DAY_MS;

  const buckets: Record<RecentGroupKey, LibraryRow[]> = {
    today: [],
    yesterday: [],
    week: [],
    earlier: [],
  };

  for (const row of rows) {
    if (row.started >= startOfToday) buckets.today.push(row);
    else if (row.started >= startOfYesterday) buckets.yesterday.push(row);
    else if (row.started >= startOfWeek) buckets.week.push(row);
    else buckets.earlier.push(row);
  }

  const order: RecentGroupKey[] = ['today', 'yesterday', 'week', 'earlier'];
  return order.filter((g) => buckets[g].length > 0).map((group) => ({ group, rows: buckets[group] }));
}

function groupLabel(group: RecentGroupKey): string {
  switch (group) {
    case 'today':
      return t('group.today');
    case 'yesterday':
      return t('group.yesterday');
    case 'week':
      return t('group.week');
    case 'earlier':
      return t('group.earlier');
  }
}

export type SidebarProps = {
  recent: readonly LibraryRow[];
  summary: LibrarySummary | null;
  session: Session | null;
  progress?: Progress;
  liveElapsedMs?: number;
  spokenLanguages?: readonly string[];
  route: Route;
  me: string | null;
  handle?: string | null;
  updateMenu?: ReactNode;
  nowMs?: number;
  onGo: (route: Route) => void;
  onImport?: () => void;
  onOpenSearch: () => void;
  collapsed?: boolean;
  onCollapse?: () => void;
  onOpenIdentity?: () => void;
};

export function Sidebar({
  recent,
  summary,
  session,
  progress,
  liveElapsedMs = 0,
  spokenLanguages = [],
  route,
  me,
  handle = null,
  updateMenu,
  nowMs = Date.now(),
  onGo,
  onImport,
  onOpenSearch,
  collapsed = false,
  onCollapse,
  onOpenIdentity,
}: SidebarProps) {
  const [mobileOpen, setMobileOpen] = useState(false);
  const filteredRecent = session ? recent.filter((r) => r.id !== session.id) : recent;
  const groups = groupRecentByDay(filteredRecent.slice(0, LIBRARY_SIDEBAR_RECENT_ROWS), nowMs);
  const totalCount = summary?.total ?? recent.length;
  const avatarChar = handle
    ? handle.replace(/^@/, '').slice(0, 1).toUpperCase() || 'Z'
    : me
      ? me.replace(/^did:zu:|^@/, '').slice(0, 1).toUpperCase() || 'Z'
      : 'L';
  const identityLabel = me ? (handle ? `@${handle}` : shortDid(me)) : t('identity.local');
  const importActive = progress?.imports.length ?? 0;
  const importQueued = progress?.queued_imports ?? 0;
  const refineActive = progress?.refines.length || (progress?.refine ? 1 : 0);
  const refineQueued = progress?.queued_refines ?? 0;
  const fileActive = progress?.files.length || (progress?.file ? 1 : 0);
  const fileQueued = progress?.queued_files ?? 0;
  const hasLaneActivity =
    importActive + importQueued + refineActive + refineQueued + fileActive + fileQueued > 0;

  const goAndCloseDrawer = (target: Route) => {
    setMobileOpen(false);
    onGo(target);
  };

  return (
    <aside className={`side${mobileOpen ? ' open' : ''}`} inert={collapsed} aria-hidden={collapsed || undefined}>
      <div className="side-top">
          {onCollapse && <button type="button" className="icon-btn" aria-label={t('nav.collapse')} title={t('nav.collapse') + ' (⌘B / Ctrl+B)'} onClick={onCollapse}>
            <IconLayoutSidebarLeftCollapse size={18} />
          </button>}
        <span className="word"><span className="brand-mark" aria-hidden="true" />ZuTalk</span>
        <div className="side-top-acts">
          <button
            type="button"
            className="icon-btn"
            aria-label={t('import')}
            title={t('import')}
            onClick={() => {
              setMobileOpen(false);
              onImport?.();
            }}
          >
            <Icon name="upload" />
          </button>
          <button
            type="button"
            className="icon-btn"
            aria-label={t('nav.new')}
            title={t('nav.new')}
            onClick={() => goAndCloseDrawer({ page: 'home' })}
          >
            <Icon name="plus" />
          </button>
          <button
            type="button"
            className="icon-btn side-menu-btn"
            aria-label={t('nav.all')}
            aria-expanded={mobileOpen}
            onClick={() => setMobileOpen((prev) => !prev)}
          >
            <Icon name={mobileOpen ? 'x' : 'chevron-down'} />
          </button>
        </div>
      </div>

      <button
        type="button"
        className="search"
        aria-label={t('search')}
        onClick={() => {
          setMobileOpen(false);
          onOpenSearch();
        }}
      >
        <Icon name="search" size="s" />
        <span className="spacer">{t('search')}</span>
        <span className="kbd">⌘K</span>
      </button>

      <nav className="list" aria-label={t('nav.home')}>
        <button
          type="button"
          className={`fold${route.page === 'library' && !route.month ? ' on' : ''}`}
          style={{ marginTop: 8 }}
          onClick={() => goAndCloseDrawer({ page: 'library', month: null })}
        >
          <Icon name="folder" />
          <span>{t('nav.all')}</span>
          <span className="n">{totalCount}</span>
        </button>
        {session && (
          <>
            <div className="day">{t('group.today')}</div>
            <button
              type="button"
              className={`row${route.page === 'live' ? ' on' : ''}`}
              onClick={() => goAndCloseDrawer({ page: 'live' })}
            >
              <span className="row-t">{session.event_title || t('nav.live')}</span>
              <span className="row-m">
                <span className={`dot${session.status.is === 'Paused' ? '' : ' live'}`} />
                <span className="num">{clock(liveElapsedMs)}</span>
                {spokenLanguages.length > 0 && (
                  <span>{spokenLanguages.map((l) => langName(l, l)).join(' · ')}</span>
                )}
                {session.outbound && (
                  <Icon name="arrow-up-right" size="s" label={t('outbound.sidebar_live')} />
                )}
              </span>
            </button>
          </>
        )}

        {groups.map(({ group, rows }) => (
          <div key={group}>
            {!(session && group === 'today') && <div className="day">{groupLabel(group)}</div>}
            {rows.map((r) => {
              const active =
                (route.page === 'reader' || route.page === 'result') && route.id === r.id;
              const activeWork =
                findWriting(progress?.imports, null, r.id) ??
                findWriting(progress?.refines, progress?.refine, r.id);
              return (
                <button
                  key={r.id}
                  type="button"
                  className={`row${active ? ' on' : ''}`}
                  onClick={() => goAndCloseDrawer({ page: 'reader', id: r.id })}
                >
                  <span className="row-t" title={r.title || when(r.started)}>
                    {r.title || when(r.started)}
                  </span>
                  <span className="row-m">
                    {r.length_ms > 0 && <span className="num">{clock(r.length_ms)}</span>}
                    <span>{r.spoken.map((l) => langName(l, l)).join(' · ')}</span>
                    {r.filed && <Icon name="arrow-up-right" size="s" label={t('code.city.filed')} />}
                    {activeWork?.step === 'quota.held' ? (
                      <Tag title={t('step.quota.held')}>{t('quota.waiting')}</Tag>
                    ) : activeWork?.step === 'transcription-timeout' ? (
                      <Tag tone="ok" title={t('step.transcription-timeout')}>{t('transcription.checking')}</Tag>
                    ) : activeWork ? (
                      <Tag tone="ok">{word('step code', activeWork.step)}</Tag>
                    ) : r.refine_failed ? (
                      <Tag tone="warn" title={word('code', r.refine_failed)}>{t(recordingIssueLabel(r.refine_failed))}</Tag>
                    ) : r.draft ? (
                      <Tag>{t('library.filter.draft')}</Tag>
                    ) : null}
                  </span>
                </button>
              );
            })}
          </div>
        ))}

        {!session && totalCount === 0 && groups.length === 0 && (
          <div className="side-empty">
            <Icon name="waveform" size="lg" />
            {t('empty')}
          </div>
        )}

        {summary && summary.months.length > 0 && (
          <div>
            <div className="day">{t('group.earlier')}</div>
            {summary.months.map((m) => {
              const active = route.page === 'library' && route.month === m.month;
              return (
                <button
                  key={m.month}
                  type="button"
                  className={`fold${active ? ' on' : ''}`}
                  onClick={() => goAndCloseDrawer({ page: 'library', month: m.month })}
                >
                  <Icon name="chevron-right" size="s" />
                  <span>{formatMonth(m.month)}</span>
                  <span className="n">{m.count}</span>
                </button>
              );
            })}
          </div>
        )}

      </nav>

      {hasLaneActivity && (
        <div className="side-lanes" role="status">
          {(importActive > 0 || importQueued > 0) && (
            <span className="side-lane">
              <Tag tone="ok">
                {t('import.active')} <span className="num">{importActive}</span>
              </Tag>
              {importQueued > 0 && <span className="k num">{t('progress.queued', importQueued)}</span>}
            </span>
          )}
          {(refineActive > 0 || refineQueued > 0) && (
            <span className="side-lane">
              <Tag tone="ok">
                {t('refine.refining')} <span className="num">{refineActive}</span>
              </Tag>
              {refineQueued > 0 && <span className="k num">{t('progress.queued', refineQueued)}</span>}
            </span>
          )}
          {(fileActive > 0 || fileQueued > 0) && (
            <span className="side-lane">
              <Tag tone="out">
                {t('step.filing')} <span className="num">{fileActive}</span>
              </Tag>
              {fileQueued > 0 && <span className="k num">{t('progress.queued', fileQueued)}</span>}
            </span>
          )}
        </div>
      )}

      <div className="side-foot">
        {updateMenu}
        <div className="side-foot-nav">
          <button
            type="button"
            className={`side-foot-btn${route.page === 'settings' ? ' on' : ''}`}
            aria-label={t('nav.settings')}
            aria-current={route.page === 'settings' ? 'page' : undefined}
            onClick={() => goAndCloseDrawer({ page: 'settings' })}
          >
            <Icon name="settings" size="s" />
            <span className="side-foot-label">{t('nav.settings')}</span>
          </button>
        </div>

        {me ? (
          <button
            type="button"
            className={`side-account${route.page === 'settings' ? ' on' : ''}`}
            title={identityLabel}
            onClick={() => goAndCloseDrawer({ page: 'settings', section: 'account' })}
          >
            <span className="avatar" aria-hidden="true">
              {avatarChar}
            </span>
            <span className={`me${handle ? ' handle' : ''}`}>{identityLabel}</span>
            <Icon name="chevron-right" size="s" />
          </button>
        ) : (
          <button
            type="button"
            className="side-account local"
            aria-label={t('signin')}
            title={t('identity.ask.login')}
            onClick={() => {
              setMobileOpen(false);
              onOpenIdentity?.();
            }}
          >
            <span className="avatar local" aria-hidden="true">
              <Icon name="lock" size="s" />
            </span>
            <span className="me">{t('signin')}</span>
            <Icon name="chevron-right" size="s" />
          </button>
        )}
      </div>
    </aside>
  );
}
