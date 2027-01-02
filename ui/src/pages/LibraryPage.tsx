import { useEffect, useMemo, useRef, useState } from 'react';
import { VList, type VListHandle } from 'virtua';
import type { LibraryFilter } from '$proto/LibraryFilter';
import type { LibraryRow } from '$proto/LibraryRow';
import type { LibrarySort } from '$proto/LibrarySort';
import type { LibrarySummary } from '$proto/LibrarySummary';
import type { Progress } from '$proto/Progress';
import type { Query } from '$proto/Query';
import type { SearchHit } from '$proto/SearchHit';
import {
  clock,
  formatMonth,
  go,
  importFiles,
  langName,
  langSource,
  progressSource,
  removeWithUndo,
  stateSource,
  t,
  useQueries,
  useQuery,
  useSource,
  when,
  word,
} from '../bus';
import { Icon } from '../ds/icons';
import { LanguagePickerMenu, Pill, Tag } from '../ds/primitives';
import { findWriting, recordingIssueLabel } from '../ds/stateView';
import { LibraryRowMenu } from './LibraryRowMenu';
import { renameRecording } from './recordingActions';

/** Page size for monthly library queries, matching core LIBRARY_PAGE_DEFAULT_ROWS (P3.md §3.4). */
export const LIBRARY_PAGE_ROWS = 50;

/** Maximum search hits requested by the full library page (P3.md §3.4). */
export const SEARCH_PAGE_MAX_HITS = 100;

/** Initial item height estimate (px) passed to virtua VList for library rows. */
export const LIBRARY_ROW_ESTIMATE_PX = 64;

/** Number of rows from the bottom at which scrolling triggers loading the next page. */
export const LOAD_MORE_THRESHOLD_ROWS = 3;

/** Debounce delay (ms) before firing Query::Search on keystrokes (P3.md §3.4). */
export const LIBRARY_SEARCH_DEBOUNCE_MS = 120;

const COMMON_FILTER_LANGUAGES = ['zh', 'en', 'th'] as const;

/** The orders the library can be read in, as the sort control lists them; the first is the default. */
export const LIBRARY_SORTS: readonly LibrarySort[] = ['Newest', 'Oldest', 'Longest', 'Title'];

const DEFAULT_EXPORTERS: readonly string[] = ['markdown', 'srt', 'vtt', 'audio'];

/** Whether a sort keeps the month rail: the two by time do, the others read the whole library as one list. */
export function sortKeepsMonths(sort: LibrarySort): boolean {
  return sort === 'Newest' || sort === 'Oldest';
}

/** The filter a library query carries for `sort`; the default order adds nothing to it. */
export function filterWithSort(filter: LibraryFilter, sort: LibrarySort): LibraryFilter {
  return sort === 'Newest' ? filter : { ...filter, sort };
}

/** Local timezone offset in minutes east of UTC (e.g. +480 for UTC+8), matching core view/index.rs. */
export function localTzOffsetMin(): number {
  const offset = -new Date().getTimezoneOffset();
  return offset === 0 ? 0 : offset;
}

export type HeatmapCell = {
  day: number | null;
  level: 0 | 1 | 2 | 3;
};

/** Builds a Monday-first calendar heatmap grid for `YYYY-MM` from loaded rows. */
export function buildMonthHeatmap(
  month: string,
  rows: readonly LibraryRow[],
  tzOffsetMin: number,
): HeatmapCell[] {
  const match = /^(\d{4})-(\d{2})$/.exec(month);
  if (!match) return [];
  const year = Number(match[1]);
  const mon = Number(match[2]);
  if (mon < 1 || mon > 12) return [];

  const firstDow = new Date(Date.UTC(year, mon - 1, 1)).getUTCDay();
  const leadingPad = (firstDow + 6) % 7;
  const daysInMonth = new Date(Date.UTC(year, mon, 0)).getUTCDate();

  const counts = new Map<number, number>();
  for (const row of rows) {
    const shifted = new Date(row.started + tzOffsetMin * 60_000);
    if (shifted.getUTCFullYear() === year && shifted.getUTCMonth() + 1 === mon) {
      const d = shifted.getUTCDate();
      counts.set(d, (counts.get(d) ?? 0) + 1);
    }
  }

  const cells: HeatmapCell[] = [];
  for (let i = 0; i < leadingPad; i++) {
    cells.push({ day: null, level: 0 });
  }
  for (let d = 1; d <= daysInMonth; d++) {
    const level = Math.min(3, counts.get(d) ?? 0) as 0 | 1 | 2 | 3;
    cells.push({ day: d, level });
  }
  return cells;
}

function formatRowTime(ms: number, tzOffsetMin: number): string {
  const shifted = new Date(ms + tzOffsetMin * 60_000);
  const hh = String(shifted.getUTCHours()).padStart(2, '0');
  const mm = String(shifted.getUTCMinutes()).padStart(2, '0');
  return `${hh}:${mm}`;
}

function formatRowDate(ms: number, tzOffsetMin: number): string {
  const shifted = new Date(ms + tzOffsetMin * 60_000);
  const mm = String(shifted.getUTCMonth() + 1).padStart(2, '0');
  const dd = String(shifted.getUTCDate()).padStart(2, '0');
  return `${shifted.getUTCFullYear()}-${mm}-${dd}`;
}

/**
 * What one search hit shows: its own text, and the recording it came from with the time it
 * started. A recording with no title is named by that time, which is then not repeated.
 */
export function searchHitText(hit: SearchHit): { main: string; from: string | null } {
  const date = when(hit.started);
  if (hit.kind === 'Title') {
    const title = hit.title || hit.snippet;
    return title ? { main: title, from: date } : { main: date, from: null };
  }
  return { main: hit.snippet, from: hit.title ? `${hit.title} · ${date}` : date };
}

export type LibraryViewProps = {
  summary: LibrarySummary | null;
  activeMonth: string | null;
  rows: readonly LibraryRow[];
  progress?: Progress;
  hasMore: boolean;
  loading: boolean;
  error?: string | null;
  filter: LibraryFilter;
  languages: readonly string[];
  searchText: string;
  searchHits: readonly SearchHit[] | null;
  searchPending?: boolean;
  tzOffsetMin: number;
  sort?: LibrarySort;
  exporters?: readonly string[];
  onSortChange?: (sort: LibrarySort) => void;
  onRenameRecording?: (id: string, from: string, to: string) => void;
  onImport?: () => void;
  onSearchChange: (text: string) => void;
  onFilterChange: (next: LibraryFilter) => void;
  onSelectMonth: (month: string) => void;
  onLoadMore: () => void;
  onOpenRecording: (id: string, lineKey?: string, tab?: 'notes') => void;
  onRemoveRecording: (id: string) => void;
};

/** Pure presentational All Recordings library page with monthly rail, heatmap, and virtua VList (Library.dc.html). */
export function LibraryView({
  summary,
  activeMonth,
  rows,
  progress,
  hasMore,
  loading,
  error = null,
  filter,
  languages,
  searchText,
  searchHits,
  searchPending = false,
  tzOffsetMin,
  sort = 'Newest',
  exporters = DEFAULT_EXPORTERS,
  onSortChange,
  onRenameRecording,
  onImport,
  onSearchChange,
  onFilterChange,
  onSelectMonth,
  onLoadMore,
  onOpenRecording,
  onRemoveRecording,
}: LibraryViewProps) {
  const vlistRef = useRef<VListHandle | null>(null);
  const [langMenuOpen, setLangMenuOpen] = useState(false);
  const [renaming, setRenaming] = useState<{ id: string; draft: string } | null>(null);
  const renameSettledRef = useRef(false);
  const byMonth = sortKeepsMonths(sort);
  const months = useMemo(() => {
    const list = summary?.months ?? [];
    return sort === 'Oldest' ? [...list].reverse() : list;
  }, [summary, sort]);
  const commitRename = (row: LibraryRow) => {
    if (renaming?.id === row.id) onRenameRecording?.(row.id, row.title, renaming.draft);
    setRenaming(null);
  };
  const heatCells = useMemo(
    () => (activeMonth ? buildMonthHeatmap(activeMonth, rows, tzOffsetMin) : []),
    [activeMonth, rows, tzOffsetMin],
  );

  const filterLangs = useMemo(() => {
    const base: string[] = [...COMMON_FILTER_LANGUAGES];
    for (const l of languages) {
      if (base.length >= 5) break;
      if (!base.includes(l)) base.push(l);
    }
    if (filter.language && !base.includes(filter.language)) {
      base.push(filter.language);
    }
    return base;
  }, [languages, filter.language]);

  const extraFilterLangs = useMemo(
    () => languages.filter((l) => !filterLangs.includes(l)),
    [languages, filterLangs],
  );

  const isSearching = searchText.trim().length > 0;
  const totalCount = summary?.total ?? rows.length;
  const libraryEmpty = summary?.total === 0;

  const handleScroll = () => {
    if (!hasMore || isSearching) return;
    const h = vlistRef.current;
    if (!h) return;
    if (h.scrollOffset + h.viewportSize >= h.scrollSize - LIBRARY_ROW_ESTIMATE_PX * LOAD_MORE_THRESHOLD_ROWS) {
      onLoadMore();
    }
  };

  return (
    <div className="lib-page">
      <header className="top" style={{ padding: '0 28px', gap: 10 }}>
        <h1 className="read" style={{ margin: 0, fontSize: 22, fontWeight: 700 }}>
          {t('nav.library')}
        </h1>
        <span className="num" style={{ fontSize: 14, color: 'var(--ink3)' }}>
          {totalCount}
        </span>
        <span className="spacer" />
        <Pill quiet onClick={onImport}>
          <Icon name="import-audio" size="s" />
          {t('import')}
        </Pill>
      </header>

      <div className="lib-top">
        <label className="search" style={{ height: 40, margin: 0, width: '100%' }}>
          <Icon name="search" />
          <input
            type="search"
            aria-label={t('search')}
            placeholder={t('search.placeholder')}
            value={searchText}
            onChange={(e) => onSearchChange(e.target.value)}
            style={{ fontSize: 14 }}
          />
          <span className="kbd">⌘K</span>
        </label>

        <div className="set-v">
          <Pill
            active={filter.filed_only}
            aria-pressed={filter.filed_only}
            onClick={() => onFilterChange({ ...filter, filed_only: !filter.filed_only })}
          >
            {t('library.filter.filed')}
          </Pill>
          <Pill
            active={filter.draft_only}
            aria-pressed={filter.draft_only}
            onClick={() => onFilterChange({ ...filter, draft_only: !filter.draft_only })}
          >
            {t('library.filter.draft')}
          </Pill>
          <Pill
            active={filter.audio_only}
            aria-pressed={filter.audio_only}
            onClick={() => onFilterChange({ ...filter, audio_only: !filter.audio_only })}
          >
            {t('library.filter.audio')}
          </Pill>
          {filterLangs.map((lang) => {
            const on = filter.language === lang;
            return (
              <Pill
                key={lang}
                active={on}
                aria-pressed={on}
                onClick={() => onFilterChange({ ...filter, language: on ? null : lang })}
              >
                {langName(lang, lang)}
              </Pill>
            );
          })}
          {extraFilterLangs.length > 0 && (
            <span style={{ position: 'relative', display: 'inline-flex' }}>
              <Pill
                add
                aria-label={t('lang.add', t('s.language'))}
                aria-expanded={langMenuOpen}
                onPointerDown={(e) => e.stopPropagation()}
                onMouseDown={(e) => e.stopPropagation()}
                onClick={() => setLangMenuOpen((prev) => !prev)}
              >
                <Icon name="plus" size="s" />
              </Pill>
              {langMenuOpen && (
                <LanguagePickerMenu
                  items={extraFilterLangs.map((code) => ({
                    code,
                    nativeName: langName(code, code),
                    localizedName: langName(code),
                  }))}
                  searchLabel={t('s.language')}
                  onSelect={(code) => {
                    onFilterChange({ ...filter, language: code });
                    setLangMenuOpen(false);
                  }}
                  onClose={() => setLangMenuOpen(false)}
                />
              )}
            </span>
          )}
          {filter.tag && (
            <Pill
              active
              aria-label={t('library.filter.tag_clear', filter.tag)}
              onClick={() => onFilterChange({ ...filter, tag: null })}
            >
              {filter.tag}
              <Icon name="x" size="s" />
            </Pill>
          )}
          {onSortChange && (
            <select
              className="field lib-sort"
              aria-label={t('library.sort')}
              title={t('library.sort')}
              value={sort}
              onChange={(e) => onSortChange(e.target.value as LibrarySort)}
            >
              {LIBRARY_SORTS.map((option) => (
                <option key={option} value={option}>
                  {t(`library.sort.${option}`)}
                </option>
              ))}
            </select>
          )}
        </div>
      </div>

      <div className="lib">
        {byMonth && (
        <nav className="rail" aria-label={t('library.all_months')}>
          {months.map((m) => (
            <button
              key={m.month}
              type="button"
              className={`month${m.month === activeMonth ? ' on' : ''}`}
              aria-current={m.month === activeMonth ? 'true' : undefined}
              onClick={() => onSelectMonth(m.month)}
            >
              <span>{formatMonth(m.month)}</span>
              <span className="n">{m.count}</span>
            </button>
          ))}

          {heatCells.length > 0 && (
            <div className="heat" role="img" aria-label={t('library.heatmap')}>
              {heatCells.map((cell, idx) => (
                <i
                  key={idx}
                  className={
                    cell.day === null
                      ? 'pad'
                      : cell.level === 1
                        ? 'a'
                        : cell.level === 2
                          ? 'b'
                          : cell.level === 3
                            ? 'c'
                            : ''
                  }
                />
              ))}
            </div>
          )}
        </nav>
        )}

        <section className="days" aria-label={t('nav.library')}>
          {isSearching ? (
            searchHits && searchHits.length > 0 ? (
              <VList
                className="lib-vlist"
                style={{ height: undefined }}
                data={searchHits}
                itemSize={LIBRARY_ROW_ESTIMATE_PX}
                aria-busy={searchPending}
              >
                {(hit, index) => {
                  const shown = searchHitText(hit);
                  return (
                    <div
                      key={`${hit.recording_id}:${hit.kind}:${hit.key}:${index}`}
                      data-lib-hit-index={index}
                      className="lrow"
                    >
                      <Tag>{t(`search.kind.${hit.kind}`)}</Tag>
                      <button
                        type="button"
                        className="lrow-main"
                        onClick={() =>
                          onOpenRecording(
                            hit.recording_id,
                            hit.kind === 'Line' || hit.kind === 'Translation' ? hit.key : undefined,
                            hit.kind === 'Note' ? 'notes' : undefined,
                          )
                        }
                      >
                        <span className="lrow-t">{shown.main}</span>
                        {shown.from && (
                          <span className="lrow-s" title={shown.from}>
                            {shown.from}
                          </span>
                        )}
                      </button>
                      <span className="k">{hit.lang ? langName(hit.lang, hit.lang) : ''}</span>
                      <span />
                      <span />
                    </div>
                  );
                }}
              </VList>
            ) : error ? (
              <p
                className="read"
                role="status"
                style={{ margin: '48px 0', fontSize: 17, color: 'var(--danger)' }}
              >
                {word('code', error)}
              </p>
            ) : (
              <p
                className="read"
                role={searchPending || searchHits === null ? 'status' : undefined}
                style={{ margin: '48px 0', fontSize: 17, color: 'var(--ink3)' }}
              >
                {searchPending || searchHits === null
                  ? t('reader.loading')
                  : libraryEmpty
                    ? t('library.empty')
                    : t('nomatch')}
              </p>
            )
          ) : rows.length === 0 ? (
            error ? (
              <p
                className="read"
                role="status"
                style={{ margin: '48px 0', fontSize: 17, color: 'var(--danger)' }}
              >
                {word('code', error)}
              </p>
            ) : (
              <p className="read" style={{ margin: '48px 0', fontSize: 17, color: 'var(--ink3)' }}>
                {loading ? t('reader.loading') : libraryEmpty ? t('library.empty') : t('nomatch')}
              </p>
            )
          ) : (
            <>
              <VList
                key={sort}
                ref={vlistRef}
                className="lib-vlist"
                style={{ height: undefined }}
                data={rows}
                itemSize={LIBRARY_ROW_ESTIMATE_PX}
                onScroll={handleScroll}
              >
                {(row, index) => {
                  const activeImport = findWriting(progress?.imports, null, row.id);
                  const activeRefine = findWriting(progress?.refines, progress?.refine, row.id);
                  return (
                    <div key={row.id} data-lib-row-index={index} className={byMonth ? 'lrow' : 'lrow flat'}>
                      <span className="num">
                        {byMonth ? formatRowTime(row.started, tzOffsetMin) : formatRowDate(row.started, tzOffsetMin)}
                      </span>
                      <div className="lrow-main">
                        {renaming?.id === row.id ? (
                          <input
                            className="field lrow-rename"
                            type="text"
                            aria-label={t('title')}
                            placeholder={when(row.started)}
                            value={renaming.draft}
                            autoFocus
                            onChange={(e) => setRenaming({ id: row.id, draft: e.target.value })}
                            onKeyDown={(e) => {
                              if (e.nativeEvent.isComposing || e.keyCode === 229) return;
                              if (e.key === 'Enter') {
                                e.preventDefault();
                                renameSettledRef.current = true;
                                commitRename(row);
                              } else if (e.key === 'Escape') {
                                e.preventDefault();
                                renameSettledRef.current = true;
                                setRenaming(null);
                              }
                            }}
                            onBlur={() => {
                              if (!renameSettledRef.current) commitRename(row);
                            }}
                          />
                        ) : (
                        <button
                          type="button"
                          className="lrow-title-btn"
                          title={row.title || when(row.started)}
                          onClick={() => onOpenRecording(row.id)}
                        >
                          <span className="lrow-t">{row.title || when(row.started)}</span>
                        </button>
                        )}
                        {row.tags.length > 0 ? (
                          <div className="lrow-s lrow-tags">
                            {row.tags.map((tag, tagIdx) => (
                              <span key={`${tag.label}:${tag.at_ms}:${tagIdx}`} style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}>
                                {tagIdx > 0 && <span aria-hidden="true">·</span>}
                                <button
                                  type="button"
                                  className="lrow-tag-btn"
                                  onClick={() =>
                                    onFilterChange({
                                      ...filter,
                                      tag: filter.tag === tag.label ? null : tag.label,
                                    })
                                  }
                                >
                                  {tag.label}
                                </button>
                              </span>
                            ))}
                          </div>
                        ) : (
                          row.title && row.preview && <span className="lrow-s">{row.preview}</span>
                        )}
                      </div>
                      <span className="set-v">
                        <span className="k">
                          {row.spoken.map((l) => langName(l, l)).join(' · ')}
                        </span>
                        {row.filed && <Tag tone="out">{t('code.city.filed')}</Tag>}
                        {activeImport ? (
                          <Tag tone="ok" title={word('step code', activeImport.step)}>
                            {t('import.active')}
                          </Tag>
                        ) : activeRefine?.step === 'quota.held' ? (
                          <Tag title={t('step.quota.held')}>{t('quota.waiting')}</Tag>
                        ) : activeRefine ? (
                          <Tag tone="ok" title={word('step code', activeRefine.step)}>
                            {t('refine.refining')}
                          </Tag>
                        ) : row.refine_failed ? (
                          <Tag tone="warn" title={word('code', row.refine_failed)}>
                            {t(recordingIssueLabel(row.refine_failed))}
                          </Tag>
                        ) : row.draft ? (
                          <Tag>{t('library.filter.draft')}</Tag>
                        ) : null}
                      </span>
                      <span className="num" style={{ textAlign: 'right' }}>
                        {row.length_ms > 0 && clock(row.length_ms)}
                      </span>
                      <LibraryRowMenu
                        row={row}
                        exporters={exporters}
                        onRename={() => {
                          renameSettledRef.current = false;
                          setRenaming({ id: row.id, draft: row.title });
                        }}
                        onRemove={() => onRemoveRecording(row.id)}
                      />
                    </div>
                  );
                }}
              </VList>

              {hasMore && (
                <div style={{ display: 'flex', justifyContent: 'center', marginTop: 12 }}>
                  <Pill onClick={onLoadMore}>{t('library.load_more')}</Pill>
                </div>
              )}
            </>
          )}
        </section>
      </div>
    </div>
  );
}

const EMPTY_FILTER: LibraryFilter = {
  draft_only: false,
  audio_only: false,
  filed_only: false,
  language: null,
  tag: null,
};

/** Bus-connected All Recordings library page. */
export function LibraryPage({ initialMonth = null }: { initialMonth?: string | null }) {
  const state = useSource(stateSource);
  const progress = useSource(progressSource);
  useSource(langSource);
  const tzOffsetMin = useMemo(() => localTzOffsetMin(), []);
  const summaryQuery = useQuery({ view: 'LibrarySummary', tz_offset_min: tzOffsetMin });

  const [selectedMonth, setSelectedMonth] = useState<string | null>(initialMonth);
  const [filter, setFilter] = useState<LibraryFilter>(EMPTY_FILTER);
  const [sort, setSort] = useState<LibrarySort>('Newest');
  const [pageCount, setPageCount] = useState(1);
  const [searchText, setSearchText] = useState('');
  const [debouncedSearch, setDebouncedSearch] = useState('');

  useEffect(() => {
    setSelectedMonth(initialMonth);
    setPageCount(1);
  }, [initialMonth]);

  const byMonth = sortKeepsMonths(sort);
  const summaryMonths = summaryQuery.data?.months ?? [];
  const edgeMonth = (sort === 'Oldest' ? summaryMonths[summaryMonths.length - 1] : summaryMonths[0])?.month;
  const activeMonth = byMonth ? (selectedMonth ?? edgeMonth ?? null) : null;

  useEffect(() => {
    const trimmed = searchText.trim();
    if (!trimmed) {
      setDebouncedSearch('');
      return;
    }
    const timer = setTimeout(() => setDebouncedSearch(trimmed), LIBRARY_SEARCH_DEBOUNCE_MS);
    return () => clearTimeout(timer);
  }, [searchText]);

  const pageQueries = useMemo<readonly Extract<Query, { view: 'LibraryMonth' | 'LibraryRecent' }>[]>(
    () =>
      Array.from({ length: byMonth && !activeMonth ? 0 : pageCount }, (_, i) =>
        activeMonth
          ? {
              view: 'LibraryMonth' as const,
              month: activeMonth,
              tz_offset_min: tzOffsetMin,
              filter: filterWithSort(filter, sort),
              limit: LIBRARY_PAGE_ROWS,
              offset: i * LIBRARY_PAGE_ROWS,
            }
          : {
              view: 'LibraryRecent' as const,
              filter: filterWithSort(filter, sort),
              limit: LIBRARY_PAGE_ROWS,
              offset: i * LIBRARY_PAGE_ROWS,
            },
      ),
    [activeMonth, byMonth, pageCount, tzOffsetMin, filter, sort],
  );

  const pageStates = useQueries(pageQueries);

  const rows = useMemo(() => {
    const merged: LibraryRow[] = [];
    const seen = new Set<string>();
    for (const st of pageStates) {
      for (const row of st.data?.rows ?? []) {
        if (!seen.has(row.id)) {
          seen.add(row.id);
          merged.push(row);
        }
      }
    }
    return merged;
  }, [pageStates]);

  const hasMore = Boolean(pageStates[pageStates.length - 1]?.data?.has_more);
  const browseLoading =
    pageStates.length > 0 &&
    (pageStates[0].status === 'idle' || pageStates[0].status === 'loading') &&
    rows.length === 0;
  const browseError =
    pageStates.find((st) => st.status === 'error')?.error ?? summaryQuery.error;

  const searchQuery = useQuery(
    debouncedSearch
      ? {
          view: 'Search',
          query: debouncedSearch,
          limit: SEARCH_PAGE_MAX_HITS,
          tz_offset_min: tzOffsetMin,
        }
      : null,
  );
  const typedSearch = searchText.trim();
  const searchPending =
    typedSearch.length > 0 &&
    (typedSearch !== debouncedSearch ||
      searchQuery.status === 'idle' ||
      searchQuery.status === 'loading');
  const settledHits = searchPending ? null : (searchQuery.data?.hits ?? null);
  const [lastHits, setLastHits] = useState<readonly SearchHit[] | null>(null);
  useEffect(() => {
    if (!typedSearch) {
      setLastHits(null);
    } else if (settledHits) {
      setLastHits(settledHits);
    }
  }, [typedSearch, settledHits]);

  const handleSelectMonth = (month: string) => {
    setSelectedMonth(month);
    setPageCount(1);
  };

  const handleFilterChange = (next: LibraryFilter) => {
    setFilter(next);
    setPageCount(1);
  };

  const handleSortChange = (next: LibrarySort) => {
    setSort(next);
    setPageCount(1);
  };

  const handleLoadMore = () => {
    if (hasMore) {
      setPageCount((prev) => prev + 1);
    }
  };

  return (
    <LibraryView
      summary={summaryQuery.data}
      activeMonth={activeMonth}
      rows={rows}
      progress={progress}
      hasMore={hasMore}
      loading={browseLoading}
      error={typedSearch ? (searchPending ? null : searchQuery.error) : browseError}
      filter={filter}
      languages={state?.languages ?? []}
      searchText={searchText}
      searchHits={typedSearch ? (searchPending ? lastHits : (searchQuery.data?.hits ?? [])) : null}
      searchPending={searchPending}
      tzOffsetMin={tzOffsetMin}
      sort={sort}
      exporters={state?.exporters}
      onSortChange={handleSortChange}
      onRenameRecording={(id, from, to) => void renameRecording(id, from, to)}
      onImport={() => void importFiles()}
      onSearchChange={setSearchText}
      onFilterChange={handleFilterChange}
      onSelectMonth={handleSelectMonth}
      onLoadMore={handleLoadMore}
      onOpenRecording={(id, lineKey, tab) => go({ page: 'reader', id, lineKey, tab })}
      onRemoveRecording={(id) => void removeWithUndo(id)}
    />
  );
}
