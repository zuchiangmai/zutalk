/** Loopback port of the dev server a screenshot run starts; nothing else in the repository listens here. */
export const VISUAL_SERVER_PORT = 5247;

/** Width (CSS px) of the desktop window as the shell opens it (`app/tauri.conf.json`). */
export const WINDOW_WIDTH_PX = 1000;

/** Height (CSS px) of the desktop window as the shell opens it (`app/tauri.conf.json`). */
export const WINDOW_HEIGHT_PX = 720;

/** Width (CSS px) of the narrow window: a little above the shell's 380 px minimum, where layouts fold. */
export const NARROW_WIDTH_PX = 420;

/** Width (CSS px) of the captions window as the shell opens it (`app/tauri.conf.json`). */
export const CAPTIONS_WIDTH_PX = 900;

/** Height (CSS px) of the captions window as the shell opens it (`app/tauri.conf.json`). */
export const CAPTIONS_HEIGHT_PX = 220;

/** The moment every page believes it is (2027-03-10 10:30 at UTC+8): the stand-in recordings are dated from it. */
export const FROZEN_NOW_MS = Date.UTC(2027, 2, 10, 2, 30);

/** Version the stand-in core reports in place of `ui/package.json`, so a release does not repaint every page. */
export const PINNED_VERSION = '0.0.0';

/**
 * Pixels that may differ before a page counts as changed. Two runs on one machine differ by 0;
 * the same pages drawn by the neighbouring Chromium builds differ by at most a few dozen edge
 * pixels, while the smallest change worth catching (an icon one px larger, a panel one px off)
 * moves well over a hundred.
 */
export const MAX_DIFF_PIXELS = 60;

/** Colour distance (0 to 1, YIQ) under which two pixels are the same: absorbs anti-aliasing, not a token change. */
export const SAME_PIXEL_THRESHOLD = 0.2;
