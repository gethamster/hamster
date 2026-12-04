/**
 * Pure window calculation for lightweight list virtualization.
 * Below or equal to `threshold`, virtualization is disabled and the full range renders.
 * @param {{
 *   count: number,
 *   threshold: number,
 *   estimateRowHeight: number,
 *   overscan: number,
 *   scrollOffset: number,
 *   viewportHeight: number,
 * }} input
 * @returns {{ virtualized: boolean, start: number, end: number, topPad: number, bottomPad: number }}
 */
export function computeVirtualWindow({
  count,
  threshold,
  estimateRowHeight,
  overscan,
  scrollOffset,
  viewportHeight,
}) {
  if (count <= threshold || estimateRowHeight <= 0) {
    return { virtualized: false, start: 0, end: count, topPad: 0, bottomPad: 0 };
  }
  const offset = Math.max(0, scrollOffset);
  const height = viewportHeight > 0 ? viewportHeight : 800;
  const rawStart = Math.floor(offset / estimateRowHeight) - overscan;
  const rawEnd = Math.ceil((offset + height) / estimateRowHeight) + overscan;
  const start = Math.max(0, Math.min(count, rawStart));
  const end = Math.max(start, Math.min(count, rawEnd));
  return {
    virtualized: true,
    start,
    end,
    topPad: start * estimateRowHeight,
    bottomPad: (count - end) * estimateRowHeight,
  };
}
