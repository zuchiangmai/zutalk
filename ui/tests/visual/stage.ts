import { expect, test as base, type Locator, type Page } from '@playwright/test';
import { FROZEN_NOW_MS } from './frame.ts';

/** What a project or a file sets before a page opens: the theme, the entry path, and stored preferences. */
export type StageOptions = {
  theme: 'light' | 'dark';
  entry: string;
  stored: Record<string, string>;
};

/**
 * An opened page whose clock stands still: time passes only through `pass`, and `shot` compares
 * the whole window, or with `around` the smallest frame holding those parts (a panel and what it
 * hangs from), so a state that leaves the rest of the page alone does not store the page again.
 */
export type Stage = {
  page: Page;
  pass(ms?: number): Promise<void>;
  shot(name: string, ...around: Locator[]): Promise<void>;
  press(name: string | RegExp, within?: Locator): Promise<void>;
  main: Locator;
  recordings: Locator;
};

/** Annotation type under which a test records each picture it compares, read back by `report.ts`. */
export const SHOT_NOTE = 'shot';

const SLICE_MS = 250;
const BREATH_MS = 20;
const BOOT_MS = 1_000;
const STEP_MS = 500;
const CLIP_MARGIN_PX = 16;
const CLIP_GRID_PX = 8;

async function frameAround(page: Page, around: Locator[]) {
  const window = page.viewportSize() ?? { width: 0, height: 0 };
  let left = window.width;
  let top = window.height;
  let right = 0;
  let bottom = 0;
  for (const part of around) {
    const box = await part.first().boundingBox();
    if (!box) throw new Error(`nothing on the page to frame: ${part}`);
    left = Math.min(left, box.x - CLIP_MARGIN_PX);
    top = Math.min(top, box.y - CLIP_MARGIN_PX);
    right = Math.max(right, box.x + box.width + CLIP_MARGIN_PX);
    bottom = Math.max(bottom, box.y + box.height + CLIP_MARGIN_PX);
  }
  const x = Math.max(0, Math.floor(left / CLIP_GRID_PX) * CLIP_GRID_PX);
  const y = Math.max(0, Math.floor(top / CLIP_GRID_PX) * CLIP_GRID_PX);
  return {
    x,
    y,
    width: Math.min(window.width, Math.ceil(right / CLIP_GRID_PX) * CLIP_GRID_PX) - x,
    height: Math.min(window.height, Math.ceil(bottom / CLIP_GRID_PX) * CLIP_GRID_PX) - y,
  };
}

function freezeSound(): void {
  const nothing = () => undefined;
  const done = () => Promise.resolve();
  class StillAudio {
    destination = {};
    get currentTime(): number {
      return performance.now() / 1000;
    }
    createBuffer(_channels: number, length: number) {
      const data = new Float32Array(length);
      return { getChannelData: () => data };
    }
    createBufferSource() {
      return { buffer: null, connect: nothing, disconnect: nothing, start: nothing, stop: nothing };
    }
    resume = done;
    suspend = done;
    close = done;
  }
  Object.assign(globalThis, { AudioContext: StillAudio, webkitAudioContext: StillAudio });
}

function keep(stored: Record<string, string>): void {
  for (const [key, value] of Object.entries(stored)) localStorage.setItem(key, value);
}

/**
 * The interface on the stand-in bus with everything that moves held still: the wall clock, timers
 * and animation frames are Playwright's and advance only in `pass`; playback follows that clock
 * instead of the sound card; the theme and the one-time notices are decided before the page loads.
 */
export const test = base.extend<StageOptions & { stage: Stage }>({
  theme: ['light', { option: true }],
  entry: ['/', { option: true }],
  stored: [{}, { option: true }],
  stage: async ({ page, theme, entry, stored }, use, info) => {
    const faults: string[] = [];
    page.on('pageerror', (fault) => faults.push(fault.message));
    await page.clock.install({ time: FROZEN_NOW_MS });
    await page.clock.pauseAt(FROZEN_NOW_MS);
    await page.addInitScript(freezeSound);
    await page.addInitScript(keep, { 'zutalk.theme': theme, 'zutalk.reports.v1': 'shown', ...stored });

    const pass = async (ms = STEP_MS) => {
      for (let left = ms; left > 0; left -= SLICE_MS) {
        await page.clock.runFor(Math.min(SLICE_MS, left));
        await page.waitForTimeout(BREATH_MS);
      }
    };
    const shot = async (name: string, ...around: Locator[]) => {
      info.annotations.push({ type: SHOT_NOTE, description: name });
      const clip = around.length > 0 ? await frameAround(page, around) : undefined;
      await expect.soft(page).toHaveScreenshot(`${name}.png`, { clip });
    };
    const main = page.getByRole('main');
    const press = async (name: string | RegExp, within: Locator = main) => {
      await within.getByRole('button', { name, exact: typeof name === 'string' }).first().click();
      await pass();
    };

    await page.goto(entry);
    await page.locator('#root > *').first().waitFor();
    await pass(BOOT_MS);
    await use({ page, pass, shot, press, main, recordings: page.getByRole('navigation', { name: '录音' }) });
    expect.soft(faults, 'uncaught errors on the page').toEqual([]);
  },
});

export { expect };
