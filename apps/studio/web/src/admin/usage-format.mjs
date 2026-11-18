// Numbers for the Usage page's tables and summary. The page says once that every figure is an
// estimate, so cells carry plain amounts; `money` in work-summary-text.mjs keeps "about" for
// the thread line, which stands alone.

/** A dollar cell: an em dash for nothing, "<$0.01" for a fraction of a cent. */
export const usd = (value) => !(value > 0) ? '—' : value < 0.01 ? '<$0.01' : `$${value.toFixed(2)}`;

/** `YYYY-MM` of the month before `month`. */
export function previousMonth(month) {
  const [year, number] = month.split('-').map(Number);
  return number === 1 ? `${year - 1}-12` : `${year}-${String(number - 1).padStart(2, '0')}`;
}

/**
 * The month's total at its current daily rate, or null when `month` is not the current UTC
 * month or less than a day of it has passed, when a rate means little.
 */
export function projected(total, month, now = new Date()) {
  const start = Date.UTC(Number(month.slice(0, 4)), Number(month.slice(5, 7)) - 1, 1);
  const end = Date.UTC(Number(month.slice(0, 4)), Number(month.slice(5, 7)), 1);
  const elapsed = now.getTime() - start;
  if (elapsed < 86_400_000 || now.getTime() >= end) return null;
  return total * (end - start) / elapsed;
}
