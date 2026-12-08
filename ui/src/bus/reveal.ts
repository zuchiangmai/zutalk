import type { Caption } from '$proto/Caption';
import type { Column } from '$proto/Column';

const RTL_LANGS = new Set(['ar', 'fa', 'ur', 'he']);
const UNSPACED_WORD_LANGS = new Set(['th', 'ja']);
const CLAUSE_PAUSE_CHARS = new Set([',', '，', '、', ';', '；', '؛', ':', '：']);
const SENTENCE_STOP_CHARS = new Set(['.', '?', '!', '。', '？', '！', '؟', '۔', '।', '॥', ';']);

const CUE_MAX_BY_LANG: Record<string, number> = {
  zh: 22,
  ja: 14,
  th: 10,
  ko: 10,
  ta: 10,
  ml: 10,
  fi: 10,
  tr: 11,
  hu: 11,
  az: 11,
  uz: 11,
  eu: 11,
  et: 11,
  te: 11,
  kn: 11,
  de: 12,
  nl: 12,
  ru: 12,
  uk: 12,
  bg: 12,
  be: 12,
  sr: 12,
  mk: 12,
  kk: 12,
  pl: 12,
  cs: 12,
  sk: 12,
  hr: 12,
  bs: 12,
  sl: 12,
  sv: 12,
  no: 12,
  da: 12,
  lv: 12,
  lt: 12,
  is: 12,
  af: 12,
  el: 12,
  ar: 12,
  fa: 12,
  ur: 12,
  he: 12,
  hi: 13,
  mr: 13,
  bn: 13,
  pa: 13,
  gu: 13,
};

type WordSegmentPart = { segment: string };
type WordSegmenterLike = { segment(input: string): Iterable<WordSegmentPart> };
type SegmenterCtor = new (
  locales?: string,
  options?: { granularity: 'word' },
) => WordSegmenterLike;

const segmenterCache = new Map<string, WordSegmenterLike | null>();

function primaryTag(lang: string): string {
  return (lang.split(/[-_]/)[0] ?? lang).toLowerCase();
}

function getWordSegmenter(lang: string): WordSegmenterLike | null {
  const tag = primaryTag(lang);
  if (segmenterCache.has(tag)) return segmenterCache.get(tag) ?? null;
  const ctor = (Intl as unknown as { Segmenter?: SegmenterCtor }).Segmenter;
  if (typeof ctor !== 'function') {
    segmenterCache.set(tag, null);
    return null;
  }
  try {
    const seg = new ctor(tag, { granularity: 'word' });
    segmenterCache.set(tag, seg);
    return seg;
  } catch {
    segmenterCache.set(tag, null);
    return null;
  }
}

function unitCost(text: string, units: readonly number[], index: number): number {
  const end = units[index] ?? text.length;
  const prev = index > 0 ? (units[index - 1] ?? 0) : 0;
  let cursor = end - 1;
  while (cursor >= prev) {
    const ch = text[cursor] ?? '';
    if (ch === '"' || ch === "'" || ch === '”' || ch === '’' || ch === '」' || ch === '』' || ch === ')' || ch === '）') {
      cursor--;
      continue;
    }
    if (SENTENCE_STOP_CHARS.has(ch)) return 1.85;
    if (CLAUSE_PAUSE_CHARS.has(ch)) return 1.4;
    break;
  }
  return 1;
}

/** How far a reveal has got `ms` after it stood at `from` units, at `rate` units a second. */
export const reveal = (total: number, from: number, ms: number, rate: number) =>
  rate > 0 ? Math.min(total, from + (Math.max(0, ms) * rate) / 1000) : total;

/** Punctuation-paced progressive reveal that pauses naturally at clause and sentence marks. */
export function revealCadence(
  text: string,
  units: readonly number[],
  from: number,
  ms: number,
  rate: number,
): number {
  const total = units.length;
  if (rate <= 0 || total === 0) return total;
  let pos = Math.min(total, Math.max(0, from));
  let budgetMs = Math.max(0, ms);
  const threshold = 1.2 * rate;
  while (pos < total && budgetMs > 0) {
    const idx = Math.floor(pos);
    const remInUnit = idx + 1 - pos;
    const cost = unitCost(text, units, idx);
    const remaining = total - pos;
    const scale =
      remaining > threshold
        ? Math.min(2.5, 1.5 + ((remaining - threshold) / rate) * 0.5)
        : 1;
    const stepRatePerMs = (rate * scale) / 1000;
    const neededMs = (remInUnit * cost) / stepRatePerMs;
    if (budgetMs >= neededMs) {
      budgetMs -= neededMs;
      pos = idx + 1;
    } else {
      pos += (budgetMs * stepRatePerMs) / cost;
      budgetMs = 0;
    }
  }
  return Math.min(total, pos);
}

/** Where the first `n` whole units end, in UTF-16 code units: what the text is sliced by. */
export const upTo = (units: readonly number[], n: number) => {
  const k = Math.min(Math.floor(n), units.length);
  return k > 0 ? units[k - 1] : 0;
};

/** Where the reveal of the next caption starts, when `shown` (`at` units) was on screen. */
export function carry(shown: string, at: number, next: Caption) {
  let same = 0;
  while (same < shown.length && shown[same] === next.text[same]) same++;
  const kept = next.units.filter((u) => u <= same).length;
  return kept >= Math.floor(at) ? Math.min(at, next.units.length) : kept;
}

/** Whether a language tag writes primarily right-to-left. */
export function isRtlLang(lang: string): boolean {
  return RTL_LANGS.has(primaryTag(lang));
}

/** Infers actual script language tag for untranslated fallback lines so `:lang()` matches glyphs. */
export function detectScriptLang(text: string, columnLang: string): string {
  const base = primaryTag(columnLang);
  let sawCjk = false;
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i);
    if (code >= 0x0e00 && code <= 0x0e7f) return 'th';
    if ((code >= 0x0600 && code <= 0x06ff) || (code >= 0x0750 && code <= 0x077f)) {
      return RTL_LANGS.has(base) && base !== 'he' ? columnLang : 'ar';
    }
    if (code >= 0x0590 && code <= 0x05ff) return 'he';
    if (code >= 0x0900 && code <= 0x097f) return base === 'mr' ? columnLang : 'hi';
    if (code >= 0x0980 && code <= 0x09ff) return 'bn';
    if (code >= 0x0a00 && code <= 0x0a7f) return 'pa';
    if (code >= 0x0a80 && code <= 0x0aff) return 'gu';
    if (code >= 0x0b80 && code <= 0x0bff) return 'ta';
    if (code >= 0x0c00 && code <= 0x0c7f) return 'te';
    if (code >= 0x0c80 && code <= 0x0cff) return 'kn';
    if (code >= 0x0d00 && code <= 0x0d7f) return 'ml';
    if (
      (code >= 0xac00 && code <= 0xd7af) ||
      (code >= 0x1100 && code <= 0x11ff) ||
      (code >= 0x3130 && code <= 0x318f)
    ) {
      return 'ko';
    }
    if (code >= 0x3040 && code <= 0x30ff) return 'ja';
    if (code >= 0x0400 && code <= 0x052f) {
      return ['ru', 'uk', 'bg', 'be', 'sr', 'mk', 'kk'].includes(base) ? columnLang : 'ru';
    }
    if (code >= 0x0370 && code <= 0x03ff) return 'el';
    if (code >= 0x4e00 && code <= 0x9fff) sawCjk = true;
  }
  if (sawCjk && base !== 'zh' && base !== 'ja') return 'zh';
  return columnLang;
}

/** Splits unspaced dictionary-script text (`th`, `ja`) into word chunks for zero-pollution `<wbr>` wrapping. */
export function wordBreakChunks(
  text: string,
  lang: string,
  units?: readonly number[],
  limitUtf16?: number,
): string[] {
  const sliceEnd = limitUtf16 === undefined ? text.length : Math.min(text.length, Math.max(0, limitUtf16));
  const shown = text.slice(0, sliceEnd);
  if (!shown) return [];
  const tag = primaryTag(lang);
  if (!UNSPACED_WORD_LANGS.has(tag)) return [shown];

  if (units && units.length > 0) {
    const out: string[] = [];
    let prev = 0;
    for (const end of units) {
      const clamped = Math.min(end, sliceEnd);
      if (clamped > prev) {
        out.push(shown.slice(prev, clamped));
        prev = clamped;
      }
      if (end >= sliceEnd) break;
    }
    if (prev < shown.length) out.push(shown.slice(prev));
    return out.length > 0 ? out : [shown];
  }

  const seg = getWordSegmenter(tag);
  if (!seg) return [shown];
  const out: string[] = [];
  for (const part of seg.segment(shown)) {
    if (part.segment) out.push(part.segment);
  }
  return out.length > 0 ? out : [shown];
}

/** Default single-line display unit cap for a language, matching `core::live::lang::Profile.cue_max`. */
export function cueMaxFor(lang: string): number {
  return CUE_MAX_BY_LANG[primaryTag(lang)] ?? 14;
}

export type RolledColumn = {
  column: Column;
  rolledUnits: number;
};

/** Rolls an overlong nonstop live `tail` (> `2 * cueMax` units) into balanced 2-line Audience windows and reports how many prefix units rolled off. */
export function rollAudienceColumnMeta(
  col: Column,
  cueMax = cueMaxFor(col.language),
): RolledColumn {
  const tail = col.tail;
  const maxWindowUnits = Math.max(2, cueMax * 2);
  if (!tail || tail.units.length <= maxWindowUnits) {
    return { column: col, rolledUnits: 0 };
  }

  const units = tail.units;
  const text = tail.text;
  const rolledLines: Caption[] = [...col.lines];
  let startUnit = 0;
  let startOffset = 0;

  while (units.length - startUnit > maxWindowUnits) {
    const minCut = startUnit + cueMax;
    const maxCut = Math.min(startUnit + maxWindowUnits - Math.max(2, Math.floor(cueMax / 2)), units.length - 1);
    let cutUnit = minCut;
    for (let u = maxCut; u >= minCut; u--) {
      const endPos = units[u - 1] ?? 0;
      const lastCh = text[endPos - 1] ?? '';
      if (SENTENCE_STOP_CHARS.has(lastCh) || CLAUSE_PAUSE_CHARS.has(lastCh)) {
        cutUnit = u;
        break;
      }
    }
    const cutOffset = units[cutUnit - 1] ?? startOffset;
    const chunkText = text.slice(startOffset, cutOffset).trim();
    if (chunkText) {
      rolledLines.push({ speaker: tail.speaker, text: chunkText, units: [] });
    }
    startUnit = cutUnit;
    startOffset = cutOffset;
    while (startOffset < text.length && /\s/.test(text[startOffset] ?? '')) {
      startOffset++;
    }
  }

  const activeText = text.slice(startOffset);
  const activeUnits = units
    .slice(startUnit)
    .map((u) => u - startOffset)
    .filter((u) => u > 0 && u <= activeText.length);
  const rolledUnits = Math.max(0, units.length - activeUnits.length);

  return {
    rolledUnits,
    column: {
      ...col,
      lines: rolledLines,
      tail: {
        speaker: tail.speaker,
        text: activeText,
        units: activeUnits,
      },
    },
  };
}

/** Rolls an overlong nonstop live `tail` (> `2 * cueMax` units) into balanced 2-line Audience windows. */
export function rollAudienceColumn(col: Column, cueMax = cueMaxFor(col.language)): Column {
  return rollAudienceColumnMeta(col, cueMax).column;
}
