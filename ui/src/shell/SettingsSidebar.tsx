import { useLayoutEffect, useRef } from 'react';
import type { Session } from '$proto/Session';
import { clock, go, leaveSettings, t, useQuery, type Route } from '../bus';
import { Icon, type IconName } from '../ds/icons';

export type SettingsSidebarProps = {
  route: Route;
  session: Session | null;
  liveElapsedMs?: number;
  topicsCount: number;
  liveOutbound: boolean;
  hasUpdate: boolean;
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
  venueEnabled = false,
  onGo,
  onBack,
}: SettingsSidebarProps) {
  const activeSection = route.page === 'settings' ? (route.section ?? 'general') : null;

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

  const items: NavEntry[] = [
    {
      key: 'general',
      label: t('settings.nav.general'),
      icon: 'sliders',
      target: { page: 'settings', section: 'general' },
      active: activeSection === 'general',
    },
    {
      key: 'account',
      label: t('settings.account_group'),
      icon: 'user',
      target: { page: 'settings', section: 'account' },
      active: activeSection === 'account' || activeSection === 'quota',
    },
    {
      key: 'captions',
      label: t('captions'),
      icon: 'captions',
      target: { page: 'captions' },
      active: route.page === 'captions',
    },
    {
      key: 'knowledge',
      label: t('knowledge.title'),
      icon: 'book',
      target: { page: 'knowledge' },
      active: route.page === 'knowledge',
      badge: topicsCount > 0 ? String(topicsCount) : null,
    },
    {
      key: 'venue',
      label: t('settings.nav.venue'),
      icon: 'location',
      target: { page: 'settings', section: 'venue' },
      active: activeSection === 'venue',
      badge: venueEnabled ? t('venue.on') : null,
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
      key: 'system',
      label: t('settings.nav.system'),
      icon: 'info',
      target: { page: 'settings', section: 'system' },
      active: activeSection === 'system',
      dot: hasUpdate ? 'update' : null,
    },
  ];

  return (
    <aside className="side settings-side" aria-label={t('nav.settings')}>
      <div className="settings-side-head">
        <button
          type="button"
          className="settings-back-btn"
          onClick={onBack}
          aria-label={t('identity.back')}
          title={t('identity.back')}
        >
          <Icon name="chevron-left" />
        </button>
        <h2 className="settings-side-title">{t('nav.settings')}</h2>
      </div>

      <nav ref={navigation} className="list settings-nav" data-hscroll="" aria-label={t('nav.settings')}>
        {items.map((item) => (
          <button
            key={item.key}
            type="button"
            className={`settings-nav-item${item.active ? ' on' : ''}`}
            aria-current={item.active ? 'page' : undefined}
            onClick={() => onGo(item.target)}
          >
            <Icon name={item.icon} />
            <span className="settings-nav-label">{item.label}</span>
            {item.badge && <span className="settings-nav-meta">{item.badge}</span>}
            {item.dot === 'update' && <span className="side-update-dot" aria-hidden="true" />}
            {item.dot === 'out' && <span className="dot live" aria-hidden="true" />}
          </button>
        ))}
      </nav>

      {session && (
        <div className="side-foot">
          <button type="button" className="row on" onClick={() => onGo({ page: 'live' })}>
            <span className="row-t">{session.event_title || t('nav.live')}</span>
            <span className="row-m">
              <span className={`dot${session.status.is === 'Paused' ? '' : ' live'}`} />
              <span className="num">{clock(liveElapsedMs)}</span>
            </span>
          </button>
        </div>
      )}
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
      venueEnabled={venueEnabled}
      onGo={go}
      onBack={leaveSettings}
    />
  );
}
