import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

const SRC = fileURLToPath(new URL('../src/', import.meta.url));

function cssFiles(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((d) =>
    d.isDirectory() ? cssFiles(join(dir, d.name)) : d.name.endsWith('.css') ? [join(dir, d.name)] : [],
  );
}

/** Splits at commas that are not inside parentheses (`cubic-bezier(…)`, `var(…)`). */
function topLevel(value: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < value.length; i++) {
    if (value[i] === '(') depth++;
    else if (value[i] === ')') depth--;
    else if (value[i] === ',' && depth === 0) {
      parts.push(value.slice(start, i));
      start = i + 1;
    }
  }
  return [...parts, value.slice(start)].map((p) => p.trim()).filter(Boolean);
}

/** Keyframes by name, and whether each states its own end (`to` / `100%`). */
function keyframes(css: string): Map<string, boolean> {
  const out = new Map<string, boolean>();
  for (const m of css.matchAll(/@keyframes\s+([\w-]+)\s*\{/g)) {
    let depth = 1;
    let i = m.index + m[0].length;
    const body0 = i;
    while (depth > 0 && i < css.length) {
      if (css[i] === '{') depth++;
      else if (css[i] === '}') depth--;
      i++;
    }
    const body = css.slice(body0, i - 1);
    const selectors = [...body.matchAll(/([^{}]+)\{/g)].flatMap((s) => s[1].split(',').map((x) => x.trim()));
    out.set(m[1], selectors.some((s) => s === 'to' || s === '100%'));
  }
  return out;
}

const css = cssFiles(SRC)
  .map((f) => readFileSync(f, 'utf8'))
  .join('\n')
  .replace(/\/\*[\s\S]*?\*\//g, '');
const frames = keyframes(css);
const uses = [...css.matchAll(/(?:^|[;{\s])animation\s*:\s*([^;}]+)/g)].flatMap((m) =>
  topLevel(m[1]).map((layer) => {
    const words = layer.split(/\s+/);
    return { layer, name: words.find((w) => frames.has(w)), fill: words.find((w) => /^(none|forwards|backwards|both)$/.test(w)) };
  }),
);

describe('entrance motion', () => {
  it('finds the entrance animations it guards', () => {
    const entrances = uses.filter((u) => u.name && !frames.get(u.name)).map((u) => u.name);
    expect(entrances).toEqual(expect.arrayContaining(['zt-unfold', 'zt-rise', 'zt-band']));
  });

  // A forward fill keeps transform/opacity in effect after the motion ends, so the box stays a
  // stacking context and a popover inside it (the event picker list) paints under later siblings.
  it('never holds the end of a keyframes that ends at the resting style', () => {
    const held = uses.filter((u) => u.name && !frames.get(u.name) && (u.fill === 'both' || u.fill === 'forwards'));
    expect(held.map((u) => u.layer)).toEqual([]);
  });
});
