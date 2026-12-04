/**
 * Pure window calculation for lightweight list virtualization.
 * Below or equal to `threshold`, virtualization is disabled and the full range renders.
 * Supports both uniform row heights and per-index measured heights for wrapped/variable rows.
 * @param {{
 *   count: number,
 *   threshold: number,
 *   estimateRowHeight: number,
 *   overscan: number,
 *   scrollOffset: number,
 *   viewportHeight: number,
 *   measuredHeights?: ReadonlyMap<number, number>,
 *   averageRowHeight?: number,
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
  measuredHeights,
  averageRowHeight,
}) {
  if (count <= threshold || estimateRowHeight <= 0) {
    return { virtualized: false, start: 0, end: count, topPad: 0, bottomPad: 0 };
  }
  const offset = Math.max(0, scrollOffset);
  const height = viewportHeight > 0 ? viewportHeight : 800;
  const fallbackHeight = averageRowHeight && averageRowHeight > 0 ? averageRowHeight : estimateRowHeight;

  if (!measuredHeights || measuredHeights.size === 0) {
    const rawStart = Math.floor(offset / fallbackHeight) - overscan;
    const rawEnd = Math.ceil((offset + height) / fallbackHeight) + overscan;
    const start = Math.max(0, Math.min(count, rawStart));
    const end = Math.max(start, Math.min(count, rawEnd));
    return {
      virtualized: true,
      start,
      end,
      topPad: Math.round(start * fallbackHeight),
      bottomPad: Math.round((count - end) * fallbackHeight),
    };
  }

  let y = 0;
  let firstVisible = count;
  let lastVisible = count;
  const visibleBottom = offset + height;
  for (let i = 0; i < count; i++) {
    const rowHeight = measuredHeights.get(i) ?? fallbackHeight;
    if (firstVisible === count && y + rowHeight > offset) {
      firstVisible = i;
    }
    y += rowHeight;
    if (lastVisible === count && y >= visibleBottom) {
      lastVisible = i + 1;
      break;
    }
  }

  const start = Math.max(0, Math.min(count, firstVisible - overscan));
  const end = Math.max(start, Math.min(count, lastVisible + overscan));

  let topPad = 0;
  for (let i = 0; i < start; i++) {
    topPad += measuredHeights.get(i) ?? fallbackHeight;
  }
  let bottomPad = 0;
  for (let i = end; i < count; i++) {
    bottomPad += measuredHeights.get(i) ?? fallbackHeight;
  }

  return {
    virtualized: true,
    start,
    end,
    topPad: Math.round(topPad),
    bottomPad: Math.round(bottomPad),
  };
}
