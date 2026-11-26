/** How close to the bottom (px) a transcript reader counts as following new messages. */
export const PIN_OFFSET_PX = 48;
/** True while the scroll container shows its bottom edge (within `offset`), so new content should keep it there. */
export function isNearBottom({ scrollHeight, scrollTop, clientHeight }, offset = PIN_OFFSET_PX) {
  return scrollHeight - scrollTop - clientHeight < offset;
}

/** Keys that scroll a focused transcript up. */
const SCROLL_UP_KEYS = new Set(["ArrowUp", "PageUp", "Home"]);

/** True when an input event shows the reader means to scroll up: it releases the pin before the scroll lands. */
export function isScrollUpIntent(event) {
  if (event.type === "wheel") return event.deltaY < 0;
  if (event.type === "keydown") return SCROLL_UP_KEYS.has(event.key) || (event.key === " " && event.shiftKey === true);
  return event.type === "touchmove";
}

/**
 * Whether the reader still follows the latest after a scroll: moving up (away from the very
 * bottom) lets go, reaching the bottom again takes it back, anything else keeps what it was.
 * A container that shrank clamps its offset to the bottom, which is not moving away.
 */
export function followsAfterScroll(pinned, previousTop, metrics) {
  const distance = metrics.scrollHeight - metrics.scrollTop - metrics.clientHeight;
  if (metrics.scrollTop < previousTop - 1 && distance > 1) return false;
  if (isNearBottom(metrics)) return true;
  return pinned;
}
