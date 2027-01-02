import type { Setup } from '$proto/Setup';

/** Core enforces at most four simultaneous live caption columns. */
export const MAX_CAPTION_COLUMNS = 4;

export function cloudCaptions(setup: Setup, venue = false) {
  return setup.shown.length > 0 && (venue ? setup.venue.live_captions : !setup.record_only);
}

/** A legacy empty column list means audio-only. Enabling venue captions must not opt personal recordings in. */
export function setCloudCaptions(setup: Setup, enabled: boolean, venue = false): Setup {
  const restore = enabled && !setup.shown.length;
  const shown = restore
    ? (setup.spoken.length ? setup.spoken.slice(0, MAX_CAPTION_COLUMNS) : ['zh', 'en'])
    : setup.shown;
  return venue
    ? { ...setup, shown, record_only: setup.record_only || restore, venue: { ...setup.venue, live_captions: enabled } }
    : { ...setup, shown, record_only: !enabled };
}
