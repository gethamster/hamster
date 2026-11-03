/** How close to the bottom (px) a transcript reader counts as following new messages. */
export const PIN_OFFSET_PX = 48;
/** True while the scroll container shows its bottom edge (within `offset`), so new content should keep it there. */
export function isNearBottom({ scrollHeight, scrollTop, clientHeight }, offset = PIN_OFFSET_PX) {
  return scrollHeight - scrollTop - clientHeight < offset;
}
