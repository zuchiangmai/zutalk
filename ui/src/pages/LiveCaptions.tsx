import { Fragment, useEffect, useMemo, useRef, useState } from 'react';
import type { Caption } from '$proto/Caption';
import type { Column } from '$proto/Column';
import {
  carry,
  detectScriptLang,
  isRtlLang,
  revealCadence,
  rollAudienceColumnMeta,
  upTo,
  wordBreakChunks,
} from '../bus/reveal';
import { langName, t, word } from '../bus/words';
import { quotaLimit } from '../bus/quota';
import '../captions/live100x.css';
import { Icon } from '../ds/icons';
import { Pill, Tag } from '../ds/primitives';
import { healthView, type HealthPresentation } from '../ds/stateView';

/** Maximum finished lines kept visible per column for each presentation layout. */
export const KEEP_LINES_BY_LAYOUT = {
  Reading: 6,
  Audience: 1,
  Conversation: 2,
} as const;

export type CaptionLayout = keyof typeof KEEP_LINES_BY_LAYOUT;

const MAX_ANIMATED_UNITS = 3;

type RevealMark = {
  rawTail: Caption;
  tail: Caption;
  rolledUnits: number;
  from: number;
  at: number;
  rate: number;
};

type ColumnPair = {
  rawCol: Column;
  col: Column;
  rolledUnits: number;
};

function revealPos(mark: RevealMark, now: number): number {
  return revealCadence(mark.tail.text, mark.tail.units, mark.from, now - mark.at, mark.rate);
}

function prefersReducedMotion(): boolean {
  try {
    return Boolean(globalThis.matchMedia?.('(prefers-reduced-motion: reduce)').matches);
  } catch {
    return false;
  }
}

function renderChunkedText(chunks: readonly string[]) {
  if (chunks.length <= 1) return chunks[0] ?? '';
  return chunks.map((chunk, idx) =>
    idx === 0 ? chunk : (
      <Fragment key={idx}>
        <wbr />
        {chunk}
      </Fragment>
    ),
  );
}

function collectMultiSpeakers(lines: readonly Caption[], tail: Caption | null): boolean {
  const speakers = new Set<string>();
  for (const line of lines) {
    if (line.speaker) speakers.add(line.speaker);
  }
  if (tail?.speaker) speakers.add(tail.speaker);
  return speakers.size > 1;
}

type AlertProps = {
  columns: readonly Column[];
  onReconnect?: () => void;
};

/** Keep the affected languages together with the single session-wide recovery action. */
export function CaptionAlerts({ columns, onReconnect }: AlertProps) {
  const groups = new Map<string, { languages: string[]; health: HealthPresentation }>();
  let reconnect = false;
  for (const { language, health } of columns) {
    if (health.is === 'Live') continue;
    const view = healthView(health);
    const key = view.labelKey + '/' + (view.whyCode ?? '');
    const group = groups.get(key) ?? { languages: [], health: view };
    group.languages.push(language);
    groups.set(key, group);
    reconnect ||= view.canReconnect;
  }
  if (!groups.size) return null;
  return (
    <div className="live-health-bar">
      <div role="status" aria-atomic="true">
        {Array.from(groups, ([key, { languages, health }]) => {
          const limit = quotaLimit(health.whyCode);
          const reason = health.whyCode ? word('code', health.whyCode) : '';
          const label = limit ? t(limit === 'daily' ? 'code.captions.quota.daily' : 'live.quota')
            : t(health.labelKey);
          const detail = !limit && reason ? label + ' · ' + reason : label;
          const names = languages.map(language => langName(language, language)).join(' · ');
          const title = names + ' · ' + detail;
          return (
            <Tag key={key} tone={limit ? 'warn' : health.tone} title={title}>
              <bdi>{names}</bdi>
              <span className="health-compact" role="img" aria-label={title}>
                {languages.join(' · ').toUpperCase()}
                <Icon name={health.canReconnect ? 'captions-off' : health.whyCode ? 'captions-alert' : 'captions-wait'} size="s" />
              </span>
              <span className="health-detail">{detail}</span>
              <span className="health-short">{label}</span>
            </Tag>
          );
        })}
      </div>
      {reconnect && onReconnect && (
        <Pill aria-label={t('reconnect')} title={t('reconnect')} onClick={onReconnect}>
          <Icon name="refresh" size="s" />
          <span>{t('reconnect')}</span>
        </Pill>
      )}
    </div>
  );
}

export type LiveCaptionsProps = {
  columns: readonly Column[];
  layout: CaptionLayout;
  keepLines?: number;
  variant?: 'columns' | 'focus' | 'stacked';
  emptyText?: string;
  inactive?: boolean;
  externalAlerts?: boolean;
  onReconnect?: () => void;
};

/** Reusable multi-column progressive caption display with per-language typography & word breaks. */
export function LiveCaptions({
  columns,
  layout,
  keepLines,
  variant = 'columns',
  emptyText,
  inactive = false,
  externalAlerts = false,
  onReconnect,
}: LiveCaptionsProps) {
  const reduced = prefersReducedMotion();
  const lastMarksRef = useRef<Map<string, RevealMark>>(new Map());
  const [now, setNow] = useState<number>(() => performance.now());

  const pairedColumns = useMemo<ColumnPair[]>(
    () =>
      columns.map((rawCol) => {
        if (layout === 'Audience') {
          const rolled = rollAudienceColumnMeta(rawCol);
          return { rawCol, col: rolled.column, rolledUnits: rolled.rolledUnits };
        }
        return { rawCol, col: rawCol, rolledUnits: 0 };
      }),
    [columns, layout],
  );

  const effectiveColumns = useMemo(
    () => pairedColumns.map((pair) => pair.col),
    [pairedColumns],
  );

  const marks = useMemo(() => {
    const at = performance.now();
    const next = new Map<string, RevealMark>();
    for (const { rawCol, col, rolledUnits } of pairedColumns) {
      if (!col.tail || !rawCol.tail) continue;
      const prev = lastMarksRef.current.get(col.language);
      const tailPos = prev ? revealPos(prev, at) : 0;
      const rawPos = prev ? prev.rolledUnits + tailPos : 0;
      const rawFrom = prev
        ? Math.max(
            0,
            carry(
              prev.rawTail.text.slice(0, upTo(prev.rawTail.units, rawPos)),
              rawPos,
              rawCol.tail,
            ) - rolledUnits,
          )
        : 0;
      const tailFrom =
        prev && prev.rolledUnits === rolledUnits
          ? carry(
              prev.tail.text.slice(0, upTo(prev.tail.units, tailPos)),
              tailPos,
              col.tail,
            )
          : 0;
      const end = col.tail.units.length;
      const appended = prev && rawCol.tail.text.startsWith(prev.rawTail.text);
      const progress = Math.max(rawFrom, tailFrom);
      const from = !appended || end - progress > MAX_ANIMATED_UNITS ? end : Math.min(end, progress);
      next.set(col.language, {
        rawTail: rawCol.tail,
        tail: col.tail,
        rolledUnits,
        from,
        at,
        rate: col.rate,
      });
    }
    lastMarksRef.current = next;
    return next;
  }, [pairedColumns]);

  useEffect(() => {
    if (reduced || typeof globalThis.requestAnimationFrame !== 'function') return;
    const anyPending = (tNow: number): boolean => {
      for (const mark of marks.values()) {
        if (
          mark.rate > 0 &&
          mark.tail.units.length > 0 &&
          revealPos(mark, tNow) < mark.tail.units.length
        ) {
          return true;
        }
      }
      return false;
    };
    if (!anyPending(performance.now())) return;
    let id = 0;
    const tick = (rafTs: number) => {
      const frameNow = Math.max(rafTs, performance.now());
      setNow(frameNow);
      if (anyPending(frameNow)) {
        id = globalThis.requestAnimationFrame(tick);
      } else {
        id = 0;
      }
    };
    id = globalThis.requestAnimationFrame(tick);
    return () => {
      if (id) globalThis.cancelAnimationFrame(id);
    };
  }, [reduced, marks]);

  const tailSliceEnd = (col: Column): number => {
    if (!col.tail) return 0;
    if (reduced || col.rate <= 0 || col.tail.units.length === 0) return col.tail.text.length;
    const mark = marks.get(col.language);
    if (!mark) return col.tail.text.length;
    return upTo(mark.tail.units, revealPos(mark, now));
  };

  if (effectiveColumns.length === 0) {
    return (
      <section className={`caps ${layout}${variant === 'stacked' ? ' live-stacked' : ''}`}>
        <p className="k">{emptyText ?? t('listening')}</p>
      </section>
    );
  }

  const keep = keepLines ?? KEEP_LINES_BY_LAYOUT[layout];

  if (variant === 'focus') {
    const col = effectiveColumns[0];
    const visibleLines = keep > 0 ? col.lines.slice(-keep) : [];
    const showSpeakers = collectMultiSpeakers(visibleLines, col.tail);
    const tailLang = col.tail ? detectScriptLang(col.tail.text, col.language) : col.language;
    const tailChunks = col.tail
      ? wordBreakChunks(col.tail.text, tailLang, col.tail.units, tailSliceEnd(col))
      : [];
    const lastLineSpeaker = visibleLines.at(-1)?.speaker ?? '';
    const showTailSpeaker =
      showSpeakers &&
      Boolean(col.tail?.speaker) &&
      (visibleLines.length === 0 || col.tail?.speaker !== lastLineSpeaker);
    return (
      <section
        className="viewer-focus"
        lang={col.language}
        dir={isRtlLang(col.language) ? 'rtl' : undefined}
      >
        {visibleLines.map((line, idx) => {
          const lineLang = detectScriptLang(line.text, col.language);
          const prevSpeaker = idx > 0 ? visibleLines[idx - 1].speaker : '';
          const showLineSpeaker = showSpeakers && Boolean(line.speaker) && line.speaker !== prevSpeaker;
          return (
            <div key={idx} className="cap-item">
              {showLineSpeaker && <span className="cap-speaker">{t('speaker', line.speaker)}</span>}
              <p className="viewer-old" lang={lineLang} dir={isRtlLang(lineLang) ? 'rtl' : 'auto'}>
                {renderChunkedText(wordBreakChunks(line.text, lineLang))}
              </p>
            </div>
          );
        })}
        <div className="cap-item">
          {showTailSpeaker && col.tail && (
            <span className="cap-speaker">{t('speaker', col.tail.speaker)}</span>
          )}
          <p className="viewer-tail" lang={tailLang} dir={isRtlLang(tailLang) ? 'rtl' : 'auto'}>
            {renderChunkedText(tailChunks)}
            {col.tail && <span className="caret" aria-hidden="true" />}
          </p>
        </div>
      </section>
    );
  }

  return (<>
    {!inactive && !externalAlerts && <CaptionAlerts columns={columns} onReconnect={onReconnect} />}
    <section className={`caps ${layout}${variant === 'stacked' ? ' live-stacked' : ''}`}>
      {effectiveColumns.map((col) => {
        const rtl = isRtlLang(col.language);
        const visibleLines = keep > 0 ? col.lines.slice(-keep) : [];
        if (variant === 'stacked' && visibleLines.length === 0 && !col.tail) {
          return null;
        }
        const showSpeakers = collectMultiSpeakers(visibleLines, col.tail);
        const tailLang = col.tail ? detectScriptLang(col.tail.text, col.language) : col.language;
        const tailChunks = col.tail
          ? wordBreakChunks(col.tail.text, tailLang, col.tail.units, tailSliceEnd(col))
          : [];
        const lastLineSpeaker = visibleLines.at(-1)?.speaker ?? '';
        const showTailSpeaker =
          showSpeakers &&
          Boolean(col.tail?.speaker) &&
          (visibleLines.length === 0 || col.tail?.speaker !== lastLineSpeaker);
        return (
          <div
            key={col.language}
            className="cap-col"
            lang={col.language}
            dir={rtl ? 'rtl' : undefined}
          >
            <div className="cap-head">
              <h3 className="cap-h">{langName(col.language, col.language)}</h3>
            </div>

            {visibleLines.map((line, i) => {
              const lineLang = detectScriptLang(line.text, col.language);
              const prevSpeaker = i > 0 ? visibleLines[i - 1].speaker : '';
              const showLineSpeaker = showSpeakers && Boolean(line.speaker) && line.speaker !== prevSpeaker;
              return (
                <div key={`${col.language}:${i}:${line.text}`} className="cap-item">
                  {showLineSpeaker && <span className="cap-speaker">{t('speaker', line.speaker)}</span>}
                  <p
                    className="cap-old"
                    lang={lineLang}
                    dir={isRtlLang(lineLang) ? 'rtl' : 'auto'}
                  >
                    {renderChunkedText(wordBreakChunks(line.text, lineLang))}
                  </p>
                </div>
              );
            })}

            {col.tail && (
              <div className="cap-item">
                {showTailSpeaker && (
                  <span className="cap-speaker">{t('speaker', col.tail.speaker)}</span>
                )}
                <p
                  className="cap-tail"
                  lang={tailLang}
                  dir={isRtlLang(tailLang) ? 'rtl' : 'auto'}
                >
                  {renderChunkedText(tailChunks)}
                  {!inactive && col.health.is !== 'Dead' && col.health.is !== 'Stalled' && (
                    <span className="caret" aria-hidden="true" />
                  )}
                </p>
              </div>
            )}
          </div>
        );
      })}
    </section>
  </>);
}
