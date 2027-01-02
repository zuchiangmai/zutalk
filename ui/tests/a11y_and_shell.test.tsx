/** @vitest-environment jsdom */
export const A11Y_AND_SHELL_SUITE = true;

import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { LibraryRow } from '$proto/LibraryRow';
import type { SearchHit } from '$proto/SearchHit';
import type { Topic } from '$proto/Topic';
import { EMPTY } from '../dev/mock';
import { resetChannel, setTheme } from '../src/bus/channel';
import { ui } from '../src/bus/words';
import { GettingStarted } from '../src/pages/GettingStarted';
import { KnowledgeView } from '../src/pages/KnowledgePage';
import { LibraryView } from '../src/pages/LibraryPage';
import { isRetentionShortened, SettingsView } from '../src/pages/SettingsPage';
import { CommandPaletteView } from '../src/shell/CommandPalette';
import { noticeActionFor } from '../src/shell/noticeActions';
import { NoticeToast } from '../src/shell/NoticeToast';
import { searchSettings } from '../src/shell/settingsIndex';
import { SettingsSidebar } from '../src/shell/SettingsSidebar';
import { installDomMocks } from './dom';

const INTERACTIVE_SELECTOR = [
  'button',
  'a[href]',
  'input:not([type="hidden"])',
  'select',
  'textarea',
  '[role="button"]',
  '[role="switch"]',
  '[role="menuitem"]',
  '[role="menuitemcheckbox"]',
  '[role="menuitemradio"]',
  '[role="option"]',
  '[role="slider"]',
  '[role="tab"]',
  '[role="combobox"]',
].join(', ');

function accessibleName(el: HTMLElement): string {
  const aria = el.getAttribute('aria-label')?.trim();
  if (aria) return aria;
  const labelledBy = el.getAttribute('aria-labelledby');
  if (labelledBy) {
    const resolved = labelledBy
      .split(/\s+/)
      .map((id) => document.getElementById(id)?.textContent?.trim() ?? '')
      .join(' ')
      .trim();
    if (resolved) return resolved;
  }
  const id = el.getAttribute('id');
  if (id) {
    const label = document.querySelector<HTMLLabelElement>(`label[for="${CSS.escape(id)}"]`);
    const labelText = label?.textContent?.trim();
    if (labelText) return labelText;
  }
  const parentLabel = el.closest('label')?.textContent?.trim();
  if (parentLabel) return parentLabel;
  const text = el.textContent?.trim();
  if (text) return text;
  const title = el.getAttribute('title')?.trim();
  if (title) return title;
  return '';
}

function assertInteractiveControlsNamed(root: HTMLElement): void {
  const unnamed: string[] = [];
  for (const el of Array.from(root.querySelectorAll<HTMLElement>(INTERACTIVE_SELECTOR))) {
    if (el.closest('[aria-hidden="true"], [hidden]')) continue;
    if (!accessibleName(el)) {
      unnamed.push(`${el.tagName.toLowerCase()}.${el.className || '(no-class)'}`);
    }
  }
  expect(unnamed, `unnamed interactive controls: ${unnamed.join(', ')}`).toEqual([]);
}

let restoreDom: () => void = () => {};

beforeEach(() => {
  restoreDom = installDomMocks({ viewportWidth: 1024, viewportHeight: 760, reducedMotion: true });
  resetChannel();
  setTheme('light');
  ui.lang = 'en';
});

afterEach(() => {
  cleanup();
  resetChannel();
  restoreDom();
});

describe('noticeActionFor and NoticeToast recovery actions', () => {
  it('maps permission, key, quota, and sign-in error codes to recovery actions', () => {
    expect(noticeActionFor('audio.mic.denied')?.kind).toBe('mic_settings');
    expect(noticeActionFor('captions.no_key')?.kind).toBe('account');
    expect(noticeActionFor('keys.refused')?.kind).toBe('account');
    expect(noticeActionFor('captions.quota')?.kind).toBe('account');
    expect(noticeActionFor('sign_in.first')?.kind).toBe('signin');
    expect(noticeActionFor('copied')).toBeNull();
  });

  it('renders and invokes the one-click recovery pill on actionable errors', () => {
    const onDismiss = vi.fn();
    const onAction = vi.fn();
    const { container } = render(
      <NoticeToast
        notices={[{ n: 1, code: 'audio.mic.denied', at: 1000 }]}
        onDismiss={onDismiss}
        onUndo={vi.fn()}
        onAction={onAction}
      />,
    );
    assertInteractiveControlsNamed(container);
    const btn = screen.getByRole('button', { name: /Open system settings/i });
    fireEvent.click(btn);
    expect(onDismiss).toHaveBeenCalledWith(1);
    expect(onAction).toHaveBeenCalledWith({ kind: 'mic_settings', labelKey: 'guide.settings' });
  });
});

describe('bilingual ⌘K settings search', () => {
  it('matches English keywords even when the UI is in Chinese', () => {
    ui.lang = 'zh-Hans';
    const quotaHits = searchSettings('quota');
    expect(quotaHits.some((e) => e.id === 'account.quota')).toBe(true);
    const venueHits = searchSettings('venue');
    expect(venueHits.some((e) => e.id === 'venue')).toBe(true);
    const zhHits = searchSettings('保留');
    expect(zhHits.some((e) => e.id === 'general.retention')).toBe(true);
  });

  it('navigates settings and recording hits together in CommandPaletteView', () => {
    const onSelect = vi.fn();
    const onSelectSetting = vi.fn();
    const hits: SearchHit[] = [
      {
        recording_id: 'rec-1',
        started: Date.UTC(2026, 10, 2, 10, 0),
        title: 'Weekly sync',
        kind: 'Title',
        key: 'rec-1',
        lang: 'en',
        snippet: 'Weekly sync',
      },
    ];
    const settings = searchSettings('retention');
    const { container } = render(
      <CommandPaletteView
        open
        query="retention"
        onQueryChange={vi.fn()}
        hits={hits}
        settings={settings}
        loading={false}
        error={null}
        onSelect={onSelect}
        onSelectSetting={onSelectSetting}
        onClose={vi.fn()}
      />,
    );
    assertInteractiveControlsNamed(container);
    const dialog = screen.getByRole('dialog');
    fireEvent.keyDown(dialog, { key: 'Enter' });
    expect(onSelectSetting).toHaveBeenCalledWith(settings[0]);

    fireEvent.keyDown(dialog, { key: 'ArrowDown' });
    fireEvent.keyDown(dialog, { key: 'Enter' });
    expect(onSelect).toHaveBeenCalledWith(hits[0]);
  });
});

describe('audio retention shorten confirmation', () => {
  it('detects strictly shorter retention periods', () => {
    expect(isRetentionShortened(null, 30)).toBe(true);
    expect(isRetentionShortened(30, 7)).toBe(true);
    expect(isRetentionShortened(7, 0)).toBe(true);
    expect(isRetentionShortened(7, 30)).toBe(false);
    expect(isRetentionShortened(7, null)).toBe(false);
    expect(isRetentionShortened(30, 30)).toBe(false);
  });

  it('requires confirmation before committing a shorter retention window', () => {
    const onSetup = vi.fn();
    render(
      <SettingsView
        state={{ ...EMPTY, setup: { ...EMPTY.setup, keep: 30 } }}
        topicsCount={0}
        theme="light"
        recording={false}
        section="general"
        onOpenIdentity={vi.fn()}
        onSignOut={vi.fn()}
        onRefreshQuota={vi.fn()}
        onDiscardLocal={vi.fn()}
        onCopyRotation={vi.fn()}
        onRotationSaved={vi.fn()}
        onOwnKey={vi.fn()}
        onSetup={onSetup}
        onThemeChange={vi.fn()}
        onOpenKnowledge={vi.fn()}
        onDiagnose={vi.fn()}
        onTitleModel={vi.fn()}
        onUpdate={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: '7 days' }));
    expect(onSetup).not.toHaveBeenCalled();
    expect(screen.getByRole('alert')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Audio retention?' }));
    expect(onSetup).toHaveBeenCalledWith(expect.objectContaining({ keep: 7 }));
  });
});

describe('accessibility gate: every interactive control has a name', () => {
  it('passes across SettingsView, SettingsSidebar, LibraryView, KnowledgeView, and GettingStarted', () => {
    const sampleRow: LibraryRow = {
      id: 'rec-1',
      started: Date.UTC(2026, 10, 2, 10, 0),
      length_ms: 90_000,
      title: 'Design sync',
      title_by: 'Hand',
      tags: [],
      topics: [],
      preview: 'Hello world',
      spoken: ['en'],
      draft: false,
      audio: true,
      filed: false,
      refine_failed: null,
    };
    const sampleTopic: Topic = {
      id: 'always',
      name: 'Always',
      pinned: true,
      domain: '',
      background: '',
      facts: [],
      terms: [],
      suggested_terms: [],
      translation_terms: [],
      source_file: null,
      updated_at: 0,
    };

    const views = [
      <SettingsView
        key="settings"
        state={EMPTY}
        topicsCount={1}
        theme="light"
        recording={false}
        section="all"
        landingAnchor="retention"
        onOpenIdentity={vi.fn()}
        onSignOut={vi.fn()}
        onRefreshQuota={vi.fn()}
        onDiscardLocal={vi.fn()}
        onCopyRotation={vi.fn()}
        onRotationSaved={vi.fn()}
        onOwnKey={vi.fn()}
        onSetup={vi.fn()}
        onThemeChange={vi.fn()}
        onOpenKnowledge={vi.fn()}
        onDiagnose={vi.fn()}
        onTitleModel={vi.fn()}
        onUpdate={vi.fn()}
      />,
      <SettingsSidebar
        key="sidebar"
        route={{ page: 'settings', section: 'general' }}
        session={null}
        topicsCount={1}
        liveOutbound={false}
        hasUpdate={false}
        onGo={vi.fn()}
        onBack={vi.fn()}
      />,
      <LibraryView
        key="library"
        summary={{ total: 1, months: [{ month: '2026-11', count: 1 }] }}
        activeMonth="2026-11"
        rows={[sampleRow]}
        hasMore={false}
        loading={false}
        filter={{ draft_only: false, audio_only: false, filed_only: false, language: null, tag: null }}
        languages={['en', 'zh']}
        searchText=""
        searchHits={null}
        tzOffsetMin={0}
        onSearchChange={vi.fn()}
        onFilterChange={vi.fn()}
        onSelectMonth={vi.fn()}
        onLoadMore={vi.fn()}
        onOpenRecording={vi.fn()}
        onRemoveRecording={vi.fn()}
      />,
      <KnowledgeView
        key="knowledge"
        topics={[{ id: 'always', name: 'Always', domain: '', pinned: true, terms_count: 0, size_chars: 6, updated_at: 0 }]}
        selectedId="always"
        topic={sampleTopic}
        languages={['en', 'zh']}
        onSelectTopic={vi.fn()}
        onCreateTopic={vi.fn()}
        onSaveTopic={vi.fn()}
        onRemoveTopic={vi.fn()}
        onImportFile={vi.fn()}
      />,
      <GettingStarted
        key="guide"
        state={EMPTY}
        fresh
        dismiss={vi.fn()}
        save={vi.fn().mockResolvedValue(true)}
      />,
    ];

    for (const view of views) {
      const { container, unmount } = render(view);
      assertInteractiveControlsNamed(container);
      unmount();
    }
  });
});
