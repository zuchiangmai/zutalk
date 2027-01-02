import { createHash } from 'node:crypto';
import { existsSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';
import type { FullConfig, FullResult, Reporter, Suite, TestCase, TestResult } from '@playwright/test/reporter';
import { SHOT_NOTE } from './stage.ts';

const HERE = fileURLToPath(new URL('.', import.meta.url));
const REPO = fileURLToPath(new URL('../../..', import.meta.url));
const BASELINE = join(HERE, 'baseline');
const WHERE = 'ui/tests/visual';
const UPDATE = 'bash scripts/build/visual.sh --update';

const here = (path: string) => relative(REPO, path);
const gist = (text: string) => {
  const lines = text.replace(/\u001b\[[0-9;]*m/g, '').split('\n').map((line) => line.trim()).filter(Boolean);
  const waiting = lines.find((line) => line.startsWith('- waiting for'));
  return [lines[0] ?? '', waiting?.slice(2)].filter(Boolean).join(' ');
};

function pictures(): Map<string, string> {
  const found = new Map<string, string>();
  if (!existsSync(BASELINE)) return found;
  for (const theme of readdirSync(BASELINE).sort()) {
    const dir = join(BASELINE, theme);
    for (const file of readdirSync(dir).sort()) {
      if (!file.endsWith('.png')) continue;
      found.set(`${theme}/${file.slice(0, -'.png'.length)}`, createHash('sha256').update(readFileSync(join(dir, file))).digest('hex'));
    }
  }
  return found;
}

/**
 * Says which page changed in which theme, and where its actual and difference pictures are; on a
 * whole run (`ZUTALK_VISUAL_WHOLE=1`) it also holds the baseline to exactly the pictures the run
 * takes: a leftover file fails a comparison and is removed by an update.
 */
export default class VisualReport implements Reporter {
  private updating = false;
  private readonly whole = process.env.ZUTALK_VISUAL_WHOLE === '1';
  private before = new Map<string, string>();
  private readonly taken = new Set<string>();
  private readonly problems: string[] = [];
  private tests = 0;

  onBegin(config: FullConfig, suite: Suite): void {
    this.updating = config.updateSnapshots !== 'none';
    this.before = pictures();
    this.tests = suite.allTests().length;
  }

  onTestEnd(test: TestCase, result: TestResult): void {
    const theme = test.parent.project()?.name ?? '';
    const names = result.annotations.filter((note) => note.type === SHOT_NOTE).map((note) => note.description ?? '');
    for (const name of names) this.taken.add(`${theme}/${name}`);
    if (result.status === 'passed' || result.status === 'skipped') return;

    const at = (name: string, kind: string) => result.attachments.find((a) => a.name === `${name}-${kind}.png`)?.path;
    const explained = new Set<string>();
    for (const name of names) {
      const actual = at(name, 'actual');
      const diff = at(name, 'diff');
      if (!actual && !diff) continue;
      const error = result.errors.find((e) => e.message?.includes(`${name}.png`) || e.message?.includes(`${name}-actual.png`));
      if (error?.message) explained.add(error.message);
      const count = error?.message?.match(/(\d+) pixels \(ratio/)?.[1];
      const what = this.before.has(`${theme}/${name}`) ? `changed${count ? ` (${count} px differ)` : ''}` : 'has no baseline picture';
      const seen = [actual && `actual ${here(actual)}`, diff && `diff ${here(diff)}`].filter(Boolean).join(', ');
      this.problems.push(`${WHERE}: ${theme}/${name} ${what} — ${seen}`);
    }
    for (const error of result.errors) {
      if (error.message && explained.has(error.message)) continue;
      const line = gist(error.message ?? error.value ?? '');
      this.problems.push(`${WHERE}: ${theme} › ${test.title} broke — ${line}`);
    }
  }

  async onEnd(result: FullResult): Promise<{ status: FullResult['status'] }> {
    const stale = this.whole && result.status !== 'interrupted' ? [...this.before.keys()].filter((name) => !this.taken.has(name)) : [];
    if (this.updating) {
      for (const name of stale) rmSync(join(BASELINE, `${name}.png`));
      const after = pictures();
      for (const [name, sum] of after) {
        const was = this.before.get(name);
        if (was !== sum) console.log(`${WHERE}: ${name} ${was ? 'rewritten' : 'added'}`);
      }
      for (const name of stale) console.log(`${WHERE}: ${name} removed (no page takes it any more)`);
    } else {
      for (const name of stale) this.problems.push(`${WHERE}: ${name} has a baseline picture and no page that takes it`);
    }

    if (this.problems.length > 0) {
      for (const problem of this.problems) console.error(problem);
      console.error(`  Fix: open the diff picture; if the page is meant to look like the actual one, run '${UPDATE}' and commit ${WHERE}/baseline`);
      return { status: 'failed' };
    }
    if (result.status !== 'passed') {
      console.error(`${WHERE}: the run ended ${result.status} before every page was compared`);
      return { status: result.status };
    }
    const themes = new Set([...this.taken].map((name) => name.split('/')[0])).size;
    console.log(`visual: ${this.taken.size} pictures over ${themes} themes ${this.updating ? 'written to' : 'match'} ${WHERE}/baseline (${this.tests} pages)`);
    return { status: 'passed' };
  }

  printsToStdio(): boolean {
    return true;
  }
}
