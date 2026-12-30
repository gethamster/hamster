// A short date, a date with its time, a clock time and a short age, in the browser's locale, or `locale` where a
// decision card's host names one.
const DAY = { month: "short", day: "numeric" };
const CLOCK = { hour: "numeric", minute: "2-digit" };

/** @param {string | Date | null | undefined} at @param {string | undefined} locale @param {Intl.DateTimeFormatOptions} options */
function written(at, locale, options) {
  const date = new Date(at ?? NaN);
  return Number.isNaN(date.getTime()) ? "" : date.toLocaleString(locale, options);
}

/** The year, only for a date outside this one.
 * @param {string | Date | null | undefined} at @param {Date} now @returns {Intl.DateTimeFormatOptions} */
const yearApart = (at, now) => new Date(at ?? NaN).getFullYear() === now.getFullYear() ? {} : { year: "numeric" };

/** "Nov 5", or "Nov 5, 2025" in another year; "" for a missing or bad time.
 * @param {string | Date | null | undefined} at @param {string} [locale] */
export const shortDate = (at, locale, now = new Date()) => written(at, locale, { ...DAY, ...yearApart(at, now) });

/** "Nov 5, 5:32 PM", with the year as in `shortDate`. `more` adds a part, such as the seconds or the weekday.
 * @param {string | Date | null | undefined} at @param {string} [locale] @param {Intl.DateTimeFormatOptions} [more] */
export const dateAndTime = (at, locale, now = new Date(), more = {}) =>
  written(at, locale, { ...DAY, ...CLOCK, ...yearApart(at, now), ...more });

/** "Nov 5, 5:32:05 PM", for a time a person compares with a log, such as a delivery.
 * @param {string | Date | null | undefined} at */
export const dateAndSeconds = at => dateAndTime(at, undefined, undefined, { second: "2-digit" });

/** "5:32 PM". @param {string | Date | null | undefined} at @param {string} [locale] */
export const clockTime = (at, locale) => written(at, locale, CLOCK);

/** How long ago, for a list: "Just now", "5m ago", "3h ago", "3d ago", then the short date after 30 days. A unit shows
 * only once it has passed in full. "" for a missing or bad time.
 * @param {string | null | undefined} at @param {number} [now] */
export function relativeTime(at, now = Date.now()) {
  const minutes = Math.floor((now - Date.parse(at ?? "")) / 60_000);
  if (Number.isNaN(minutes)) return "";
  if (minutes < 1) return "Just now";
  if (minutes < 60) return `${minutes}m ago`;
  if (minutes < 60 * 24) return `${Math.floor(minutes / 60)}h ago`;
  if (minutes < 60 * 24 * 30) return `${Math.floor(minutes / (60 * 24))}d ago`;
  return shortDate(at, undefined, new Date(now));
}
