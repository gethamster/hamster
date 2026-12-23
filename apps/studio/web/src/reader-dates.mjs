// Every date and clock time Studio shows, in the order and the 12 or 24 hour clock of the reader's
// own locale: the browser's, or `locale` where a card's host names one.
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

/** "5:32 PM". @param {string | Date | null | undefined} at @param {string} [locale] */
export const clockTime = (at, locale) => written(at, locale, CLOCK);
