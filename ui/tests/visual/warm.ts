import { chromium } from '@playwright/test';
import { VISUAL_SERVER_PORT } from './frame.ts';

/**
 * Loads each entry once before any picture is taken, so the dev server has bundled its
 * dependencies and transformed every module: the first page of a run is as fast as the last.
 */
export default async function warm(): Promise<void> {
  const browser = await chromium.launch();
  try {
    const page = await browser.newPage();
    for (const [path, ready] of [['/', '.zt-shell'], ['/captions.html', '#root > *']] as const) {
      await page.goto(`http://127.0.0.1:${VISUAL_SERVER_PORT}${path}`);
      await page.locator(ready).first().waitFor();
      await page.waitForLoadState('networkidle');
    }
  } finally {
    await browser.close();
  }
}
