import { Fragment, useEffect, useMemo, useRef, useState } from 'react';
import type { Caption } from '$proto/Caption';
import type { Column } from '$proto/Column';
import {
  carry,
  detectScriptLang,
  isRtlLang,
  revealCadence,
  rollAudienceColumn,
  upTo,
  wordBreakChunks,
} from '../bus/reveal';
import { langName, t, word } from '../bus/words';
import { Icon } from '../ds/icons';
import { Pill, Tag } from '../ds/primitives';
import { healthView } from '../ds/stateView';

/** Maximum finished lines kept visible per column for each presentation layout. */
export const KEEP_LINES_BY_LAYOUT = {
  Reading: 6,
  Audience: 1,
  Conversation: 2,
} as const;

export type CaptionLayout = keyof typeof KEEP_LINES_BY_LAYOUT;

type RevealMark = {
  tail: Caption;
  from: number;
  at: number;
  rate: number;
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

export type LiveCaptionsProps = {
  columns: readonly Column[];
  layout: CaptionLayout;
  keepLines?: number;
  variant?: 'columns' | 'focus';
  onReconnect?: () => void;
};

/** Reusable multi-column progressive caption display with per-language typography & word breaks. */
export function LiveCaptions({
  columns,
  layout,
  keepLines,
  variant = 'columns',
  onReconnect,
}: LiveCaptionsProps) {
  const reduced = prefersReducedMotion();
  const lastMarksRef = useRef<Map<string, RevealMark>>(new Map());
  const [now, setNow] = useState<number>(() => performance.now());

  const effectiveColumns = useMemo(
    () => (layout === 'Audience' ? columns.map((col) => rollAudienceColumn(col)) : columns),
    [columns, layout],
  );

  const marks = useMemo(() => {
    const at = performance.now();
    const next = new Map<string, RevealMark>();
    for (const col of effectiveColumns) {
      if (!col.tail) continue;
      const prev = lastMarksRef.current.get(col.language);
      const pos = prev ? revealPos(prev, at) : 0;
      const from = prev
        ? carry(prev.tail.text.slice(0, upTo(prev.tail.units, pos)), pos, col.tail)
        : 0;
      next.set(col.language, { tail: col.tail, from, at, rate: col.rate });
    }
    lastMarksRef.current = next;
    return next;
  }, [effectiveColumns]);

  const hasAnimatedTail = effectiveColumns.some(
    (c) => c.tail && c.tail.units.length > 0 && c.rate > 0,
  );

  useEffect(() => {
    if (reduced || !hasAnimatedTail || typeof globalThis.requestAnimationFrame !== 'function') return;
    let id = 0;
    const tick = (at: number) => {
      setNow(at);
      id = globalThis.requestAnimationFrame(tick);
    };
    id = globalThis.requestAnimationFrame(tick);
    return () => globalThis.cancelAnimationFrame(id);
  }, [reduced, hasAnimatedTail]);

  const tailSliceEnd = (col: Column): number => {
    if (!col.tail) return 0;
    if (reduced || col.rate <= 0 || col.tail.units.length === 0) return col.tail.text.length;
    const mark = marks.get(col.language);
    if (!mark) return col.tail.text.length;
    return upTo(mark.tail.units, revealPos(mark, now));
  };

  if (effectiveColumns.length === 0) {
    return (
      <section className={`caps ${layout}`}>
        <p className="k">{t('listening')}</p>
      </section>
    );
  }

  const keep = keepLines ?? KEEP_LINES_BY_LAYOUT[layout];

  if (variant === 'focus') {
    const col = effectiveColumns[0];
    const tailLang = col.tail ? detectScriptLang(col.tail.text, col.language) : col.language;
    const tailChunks = col.tail
      ? wordBreakChunks(col.tail.text, tailLang, col.tail.units, tailSliceEnd(col))
      : [];
    return (
      <section
        className="viewer-focus"
        lang={col.language}
        dir={isRtlLang(col.language) ? 'rtl' : undefined}
      >
        {(keep > 0 ? col.lines.slice(-keep) : []).map((line, idx) => {
          const lineLang = detectScriptLang(line.text, col.language);
          return (
            <p key={idx} className="viewer-old" lang={lineLang} dir="auto">
              {renderChunkedText(wordBreakChunks(line.text, lineLang))}
            </p>
          );
        })}
        <p className="viewer-tail" lang={tailLang} dir="auto">
          {renderChunkedText(tailChunks)}
          {col.tail && <span className="caret" aria-hidden="true" />}
        </p>
      </section>
    );
  }

  return (
    <section className={`caps ${layout}`}>
      {effectiveColumns.map((col) => {
        const health = healthView(col.health);
        const showBadge = col.health.is !== 'Live';
        const reason = health.whyCode ? word('code', health.whyCode) : '';
        const rtl = isRtlLang(col.language);
        const tailLang = col.tail ? detectScriptLang(col.tail.text, col.language) : col.language;
        const tailChunks = col.tail
          ? wordBreakChunks(col.tail.text, tailLang, col.tail.units, tailSliceEnd(col))
          : [];
        return (
          <div
            key={col.language}
            className="cap-col"
            lang={col.language}
            dir={rtl ? 'rtl' : undefined}
          >
            <div className="cap-head">
              <h3 className="cap-h">{langName(col.language, col.language)}</h3>
              {showBadge && (
                <span role={col.health.is === 'Stalled' || col.health.is === 'Dead' ? 'status' : undefined}>
                  <Tag tone={health.tone}>
                    {reason ? `${t(health.labelKey)} · ${reason}` : t(health.labelKey)}
                  </Tag>
                </span>
              )}
              {health.canReconnect && onReconnect && (
                <Pill onClick={onReconnect}>
                  <Icon name="refresh" size="s" />
                  {t('reconnect')}
                </Pill>
              )}
            </div>

            {(keep > 0 ? col.lines.slice(-keep) : []).map((line, i) => {
              const lineLang = detectScriptLang(line.text, col.language);
              return (
                <p
                  key={`${col.language}:${i}:${line.text}`}
                  className="cap-old"
                  lang={lineLang}
                  dir="auto"
                >
                  {renderChunkedText(wordBreakChunks(line.text, lineLang))}
                </p>
              );
            })}

            {col.tail && (
              <p className="cap-tail" lang={tailLang} dir="auto">
                {renderChunkedText(tailChunks)}
                <span className="caret" aria-hidden="true" />
              </p>
            )}
          </div>
        );
      })}
    </section>
  );
}
