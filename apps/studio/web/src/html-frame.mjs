// HTML media in Studio (decision 8ca7f39e): the rules Studio's frame applies to what the page's
// frame does. The frame holds Studio's shell, an opaque origin; nothing from it is trusted
// except a height, and a second load means the page moved its frame, so it is unloaded.

/** The tallest a page's frame grows, in CSS pixels. */
export const MAX_PAGE_HEIGHT = 4000;
/** The height a frame takes before its page says how tall it is. */
export const START_HEIGHT = 240;
/** The most of a taller page a frame shows until Show more, the height videos and images stop at. */
export const FOLDED_HEIGHT = 400;

/**
 * The height a message gives, or null when it is not one Studio takes: only from `frame` (the
 * frame's own window), only `{ hamsterMediaHeight: <finite number> }` and nothing else, capped
 * at MAX_PAGE_HEIGHT and at least 1.
 */
export function pageHeight(event, frame) {
  if (!frame || event?.source !== frame) return null;
  const data = event.data;
  if (typeof data !== 'object' || data === null || Array.isArray(data)) return null;
  const keys = Object.keys(data);
  if (keys.length !== 1 || keys[0] !== 'hamsterMediaHeight') return null;
  const height = data.hamsterMediaHeight;
  if (typeof height !== 'number' || !Number.isFinite(height)) return null;
  return Math.max(1, Math.min(MAX_PAGE_HEIGHT, Math.ceil(height)));
}

/** Whether a frame that has loaded `loads` times since it was mounted must be unloaded: its
 * page moved it to another address. */
export const leftItsPage = loads => loads >= 2;
