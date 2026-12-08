import { describe, expect, it } from 'vitest';
import {
  carry,
  cueMaxFor,
  detectScriptLang,
  isRtlLang,
  reveal,
  revealCadence,
  rollAudienceColumn,
  rollAudienceColumnMeta,
  upTo,
  wordBreakChunks,
} from '../src/bus/reveal';

// Units as the core cuts them (core/tests/lang.rs).
const shown = (text: string, units: number[], from: number, ms: number, rate: number) =>
  text.slice(0, upTo(units, reveal(units.length, from, ms, rate)));

describe('reveal', () => {
  it('shows Chinese character by character at its rate', () => {
    const text = '他说 好。', units = [1, 2, 4, 5];
    expect(shown(text, units, 0, 0, 7)).toBe('');
    expect(shown(text, units, 0, 300, 7)).toBe('他说');
    expect(shown(text, units, 0, 450, 7)).toBe('他说 好');
    expect(shown(text, units, 0, 5000, 7)).toBe(text);
  });

  it('shows Latin text word by word, the space travelling with the word after it', () => {
    const text = 'we should start', units = [2, 9, 15];
    expect(shown(text, units, 0, 249, 4)).toBe('');
    expect(shown(text, units, 0, 250, 4)).toBe('we');
    expect(shown(text, units, 0, 500, 4)).toBe('we should');
    expect(shown(text, units, 2, 0, 4)).toBe('we should');
  });

  it('shows Thai by dictionary words, never a vowel or tone mark apart from its letter', () => {
    const text = 'ผมคิดว่าเราควรเริ่มใหม่', units = [2, 5, 8, 11, 14, 19, 23];
    expect(shown(text, units, 0, 600, 5)).toBe('ผมคิดว่า');
    expect(shown(text, units, 3, 400, 5)).toBe('ผมคิดว่าเราควร');
    expect(shown(text, units, 0, 10_000, 5)).toBe(text);
  });

  it('shows everything at once when there is no rate', () => {
    expect(reveal(7, 0, 0, 0)).toBe(7);
  });

  it('carries over what was on screen when the next frame comes', () => {
    const next = (text: string, units: number[]) => ({ speaker: '1', text, units });
    expect(carry('we should', 2, next('we should start', [2, 9, 15]))).toBe(2);
    // A word the service took back is revealed again; the words before it stay.
    expect(carry('we should', 2, next('we shoot it', [2, 8, 11]))).toBe(1);
    // A new line starts from nothing.
    expect(carry('we should', 2, next('and then', [3, 8]))).toBe(0);
    expect(carry('他说', 2, next('他说 好。', [1, 2, 4, 5]))).toBe(2);
  });

  it('keeps the part of a unit a frame has not reached, so frames faster than units still reveal', () => {
    const text = 'ผมคิดว่าเราควรเริ่มใหม่', units = [2, 5, 8, 11, 14, 19, 23];
    let at = 0;
    for (let frame = 0; frame < 10; frame++) {
      const was = reveal(units.length, at, 100, 5); // a frame every 100 ms, 5 units a second
      at = carry(text.slice(0, upTo(units, was)), was, { speaker: '1', text, units });
    }
    expect(text.slice(0, upTo(units, at))).toBe('ผมคิดว่าเราควร'); // 1 s: five units
  });

  it('pauses naturally at clause and sentence punctuation in revealCadence', () => {
    const plain = 'one two three';
    const punctuated = 'one, two. three';
    const plainUnits = [3, 7, 13];
    const punctUnits = [4, 9, 15];
    expect(revealCadence(plain, plainUnits, 0, 500, 4)).toBeCloseTo(2, 5);
    expect(revealCadence(punctuated, punctUnits, 0, 500, 4)).toBeLessThan(2);
    expect(revealCadence(punctuated, punctUnits, 0, 2000, 4)).toBe(3);
  });

  it('detects RTL and fallback scripts and splits Thai and Japanese into clean wbr chunks', () => {
    expect(isRtlLang('ar')).toBe(true);
    expect(isRtlLang('he-IL')).toBe(true);
    expect(isRtlLang('th')).toBe(false);
    expect(detectScriptLang('مرحبا بكم', 'en')).toBe('ar');
    expect(detectScriptLang('สวัสดี', 'en')).toBe('th');
    expect(detectScriptLang('Hello world', 'en')).toBe('en');

    const thChunks = wordBreakChunks('ผมคิดว่าเราควร', 'th', [2, 5, 8, 11, 14], 8);
    expect(thChunks).toEqual(['ผม', 'คิด', 'ว่า']);
    expect(thChunks.join('')).not.toContain('\u200b');
    expect(wordBreakChunks('Hello world', 'en', [5, 11])).toEqual(['Hello world']);
  });

  it('rolls overlong nonstop Audience tails into balanced two-line windows', () => {
    const words = Array.from({ length: 34 }, (_, i) => `w${i + 1}`);
    const text = words.join(' ');
    const units: number[] = [];
    let offset = 0;
    for (let i = 0; i < words.length; i++) {
      offset += words[i].length + (i > 0 ? 1 : 0);
      units.push(offset);
    }
    const rolled = rollAudienceColumn(
      {
        language: 'en',
        rate: 4,
        lines: [],
        tail: { speaker: '1', text, units },
        health: { is: 'Live' },
      },
      cueMaxFor('en'),
    );
    expect(rolled.lines.length).toBeGreaterThanOrEqual(1);
    expect(rolled.tail!.units.length).toBeLessThanOrEqual(cueMaxFor('en') * 2);
    expect(rolled.tail!.text.endsWith('w34')).toBe(true);
  });

  it('preserves already-revealed line 2 across rollAudienceColumnMeta boundary without wiping', () => {
    const makeSeries = (count: number) => {
      const words = Array.from({ length: count }, (_, i) => `w${i + 1}`);
      const text = words.join(' ');
      const units: number[] = [];
      let offset = 0;
      for (let i = 0; i < words.length; i++) {
        offset += words[i].length + (i > 0 ? 1 : 0);
        units.push(offset);
      }
      return { speaker: '1', text, units };
    };

    const raw28 = makeSeries(28);
    const rolled28 = rollAudienceColumnMeta(
      { language: 'en', rate: 4, lines: [], tail: raw28, health: { is: 'Live' } },
      cueMaxFor('en'),
    );
    expect(rolled28.rolledUnits).toBe(0);

    const pos28 = 27.5;
    const rawShown = raw28.text.slice(0, upTo(raw28.units, pos28));
    const raw29 = makeSeries(29);
    const rolled29 = rollAudienceColumnMeta(
      { language: 'en', rate: 4, lines: [], tail: raw29, health: { is: 'Live' } },
      cueMaxFor('en'),
    );
    expect(rolled29.rolledUnits).toBeGreaterThan(0);

    const rawCarried = carry(rawShown, pos28, raw29);
    const adjustedFrom = Math.max(0, rawCarried - rolled29.rolledUnits);
    const stillShown = rolled29.column.tail!.text.slice(
      0,
      upTo(rolled29.column.tail!.units, adjustedFrom),
    );
    expect(stillShown).toContain('w15');
    expect(stillShown).toContain('w27');
    expect(Math.floor(adjustedFrom)).toBe(27 - rolled29.rolledUnits);
  });

  it('accelerates revealCadence on large CJK bursts and detects Kanji-first Japanese', () => {
    const chars = Array.from({ length: 28 }, (_, i) => String.fromCharCode(0x4e00 + i)).join('');
    const units = Array.from({ length: 28 }, (_, i) => i + 1);
    const advanced = revealCadence(chars, units, 0, 1_000, 7);
    expect(advanced).toBeGreaterThan(11);

    expect(detectScriptLang('来月から共有キッチンを開きたいです', 'en')).toBe('ja');
    expect(detectScriptLang('来月から共有キッチンを開きたいです', 'zh')).toBe('ja');
    expect(detectScriptLang('共享厨房下周开放', 'en')).toBe('zh');
    expect(detectScriptLang('한국어 漢字', 'en')).toBe('ko');
  });
});
