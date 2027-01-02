import { defineConfig } from '@playwright/test';
import { fileURLToPath } from 'node:url';
import {
  MAX_DIFF_PIXELS,
  SAME_PIXEL_THRESHOLD,
  VISUAL_SERVER_PORT,
  WINDOW_HEIGHT_PX,
  WINDOW_WIDTH_PX,
} from './frame.ts';
import type { StageOptions } from './stage.ts';

const UI_DIR = fileURLToPath(new URL('../..', import.meta.url));
const ORIGIN = `http://127.0.0.1:${VISUAL_SERVER_PORT}`;

const PAGE_BUDGET_MS = 60_000;
const ACTION_BUDGET_MS = 8_000;
const PICTURE_BUDGET_MS = 10_000;
const SERVER_START_BUDGET_MS = 120_000;

/** Screenshot regression of the interface on the stand-in bus: every page, light and dark. */
export default defineConfig<StageOptions>({
  testDir: '.',
  testMatch: '*.spec.ts',
  outputDir: './results',
  snapshotPathTemplate: '{testDir}/baseline/{projectName}/{arg}{ext}',
  fullyParallel: true,
  forbidOnly: true,
  retries: 0,
  timeout: PAGE_BUDGET_MS,
  updateSnapshots: 'none',
  reporter: [['./report.ts']],
  globalSetup: './warm.ts',
  expect: {
    timeout: PICTURE_BUDGET_MS,
    toHaveScreenshot: {
      maxDiffPixels: MAX_DIFF_PIXELS,
      threshold: SAME_PIXEL_THRESHOLD,
      animations: 'disabled',
      caret: 'hide',
      scale: 'css',
    },
  },
  use: {
    baseURL: ORIGIN,
    viewport: { width: WINDOW_WIDTH_PX, height: WINDOW_HEIGHT_PX },
    deviceScaleFactor: 1,
    locale: 'zh-CN',
    timezoneId: 'Asia/Shanghai',
    reducedMotion: 'reduce',
    actionTimeout: ACTION_BUDGET_MS,
    trace: 'off',
    video: 'off',
    screenshot: 'off',
  },
  projects: [
    { name: 'light', use: { theme: 'light', colorScheme: 'light' } },
    { name: 'dark', use: { theme: 'dark', colorScheme: 'dark' } },
  ],
  webServer: {
    command: 'npx vite --config tests/visual/vite.config.ts',
    cwd: UI_DIR,
    url: ORIGIN,
    reuseExistingServer: false,
    timeout: SERVER_START_BUDGET_MS,
    stdout: 'ignore',
    stderr: 'pipe',
  },
});
