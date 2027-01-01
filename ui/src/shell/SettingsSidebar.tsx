import { Fragment, useLayoutEffect, useRef } from 'react';
import type { Session } from '$proto/Session';
import { clock, go, leaveSettings, shortDid, t, useQuery, type Route } from '../bus';
import { Icon, type IconName } from '../ds/icons';

export type SettingsSidebarProps = {
  route: Route;
  session: Session | null;
  liveElapsedMs?: number;
  topicsCount: number;
  liveOutbound: boolean;
  hasUpdate: boolean;
  version: string | null;
  me: string | null;
  handle: string | null;
  venueEnabled?: boolean;
  onGo: (route: Route) => void;
  onBack: () => void;
};

type NavEntry = {
  key: string;
  label: string;
  icon: IconName;
  target: Route;
  active: boolean;
  badge?: string | null;
  dot?: 'update' | 'out' | null;
};

/** Left category navigation rail for the dedicated full-page Settings workspace. */
export function SettingsSidebar({
  route,
  session,
  liveElapsedMs = 0,
  topicsCount,
  liveOutbound,
  hasUpdate,
  version,
  me,
  handle,
  venueEnabled = false,
  onGo,
  onBack,
}: SettingsSidebarProps) {
  const activeSection = route.page === 'settings' ? (route.section ?? 'general') : null;
  const accountBadge = me ? (handle ? `@${handle}` : shortDid(me)) : t('identity.local');

  const navigation = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    const bar = navigation.current;
    if (!bar) return;
    const reveal = () => {
      if (bar.scrollWidth <= bar.clientWidth) return;
      const active = bar.querySelector('button[aria-current="page"]');
      active?.scrollIntoView({ block: 'nearest', inline: 'center' });
    };
    reveal();
    const resize = new ResizeObserver(reveal);
    resize.observe(bar);
    return () => resize.disconnect();
  }, [route.page, activeSection]);

  const groups: { heading: string; hidden?: boolean; items: NavEntry[] }[] = [
    {
      heading: t('settings.nav.general'),
      hidden: true,
      items: [
        {
          key: 'general',
          label: t('settings.nav.general'),
          icon: 'settings',
          target: { page: 'settings', section: 'general' },
          active: activeSection === 'general',
        },
        {
          key: 'captions',
          label: t('captions'),
          icon: 'captions',
          target: { page: 'captions' },
          active: route.page === 'captions',
        },
      ],
    },
    {
      heading: t('settings.record_group'),
      hidden: false,
      items: [
        {
          key: 'knowledge',
          label: t('knowledge.title'),
          icon: 'book',
          target: { page: 'knowledge' },
          active: route.page === 'knowledge',
          badge: topicsCount > 0 ? String(topicsCount) : null,
        },
        {
          key: 'outbound',
          label: t('outbound.title'),
          icon: 'broadcast',
          target: { page: 'outbound' },
          active: route.page === 'outbound',
          dot: liveOutbound ? 'out' : null,
        },
        {
          key: 'venue',
          label: t('settings.nav.venue'),
          icon: 'mic',
          target: { page: 'settings', section: 'venue' },
          active: activeSection === 'venue',
          badge: venueEnabled ? t('venue.on') : null,
        },
      ],
    },
    {
      heading: t('settings.account_group'),
      hidden: true,
      items: [
        {
          key: 'account',
          label: t('settings.account_group'),
          icon: 'users',
          target: { page: 'settings', section: 'account' },
          active: activeSection === 'account' || activeSection === 'quota',
          badge: accountBadge,
        },
      ],
    },
    {
      heading: t('settings.system_group'),
      hidden: true,
      items: [
        {
          key: 'system',
          label: t('settings.nav.system'),
          icon: 'activity',
          target: { page: 'settings', section: 'system' },
          active: activeSection === 'system',
          dot: hasUpdate ? 'update' : null,
        },
      ],
    },
  ];

  return (
    <aside className="side settings-side" aria-label={t('nav.settings')}>
      <div className="settings-side-head">
        <button type="button" className="settings-back-btn" onClick={onBack}>
          <Icon name="chevron-left" size="s" />
          <span>{t('identity.back')}</span>
        </button>
        <h2 className="settings-side-title">{t('nav.settings')}</h2>
      </div>

      <nav ref={navigation} className="list settings-nav" data-hscroll="" aria-label={t('nav.settings')}>
        {groups.map(({ heading, hidden, items }, index) => (
          <Fragment key={heading}>
            <span
              id={'settings-group-' + index}
              className={hidden ? 'settings-nav-hidden' : 'settings-nav-group'}
            >
              {heading}
            </span>
            <div className="settings-nav-block" role="group" aria-labelledby={'settings-group-' + index}>
              {items.map((item) => (
                <button
                  key={item.key}
                  type="button"
                  className={`settings-nav-item${item.active ? ' on' : ''}`}
                  aria-current={item.active ? 'page' : undefined}
                  onClick={() => onGo(item.target)}
                >
                  <Icon name={item.icon} size="s" />
                  <span className="settings-nav-label">{item.label}</span>
                  {item.badge && <span className="settings-nav-meta">{item.badge}</span>}
                  {item.dot === 'update' && <span className="side-update-dot" aria-hidden="true" />}
                  {item.dot === 'out' && <span className="dot live" aria-hidden="true" />}
                </button>
              ))}
            </div>
          </Fragment>
        ))}
      </nav>

      <div className="side-foot">
        {session && (
          <button type="button" className="row on" onClick={() => onGo({ page: 'live' })}>
            <span className="row-t">{session.event_title || t('nav.live')}</span>
            <span className="row-m">
              <span className={`dot${session.status.is === 'Paused' ? '' : ' live'}`} />
              <span className="num">{clock(liveElapsedMs)}</span>
            </span>
          </button>
        )}
        {version && <div className="settings-side-ver num">v{version}</div>}
      </div>
    </aside>
  );
}

/** Bus-connected SettingsSidebar querying topic count only while inside the Settings workspace. */
export function SettingsSidebarConnected({
  route,
  session,
  liveElapsedMs,
  liveOutbound,
  hasUpdate,
  version,
  me,
  handle,
  venueEnabled,
}: Omit<SettingsSidebarProps, 'topicsCount' | 'onGo' | 'onBack'>) {
  const topicsQuery = useQuery({ view: 'Topics' });
  const topicsCount = Array.isArray(topicsQuery.data) ? topicsQuery.data.length : 0;

  return (
    <SettingsSidebar
      route={route}
      session={session}
      liveElapsedMs={liveElapsedMs}
      topicsCount={topicsCount}
      liveOutbound={liveOutbound}
      hasUpdate={hasUpdate}
      version={version}
      me={me}
      handle={handle}
      venueEnabled={venueEnabled}
      onGo={go}
      onBack={leaveSettings}
    />
  );
}
