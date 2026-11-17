// iMessage-style time separators, ported from Studio's chat (message-grouping + chat-timestamp).
const GAP_MS = 5 * 60 * 1000;
const DAY_MS = 24 * 60 * 60 * 1000;

const dayStart = (date) => new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
const calendarDays = (later, earlier) => Math.round((dayStart(later) - dayStart(earlier)) / DAY_MS);
const clock = (date) => date.toLocaleTimeString("en-US", { hour: "numeric", minute: "2-digit" });

/** The separator text above a message, or null when it follows the previous one within five minutes. */
export function timestampBefore(at, previousAt, now = new Date()) {
  const date = new Date(at);
  if (Number.isNaN(date.getTime())) return null;
  const previous = previousAt ? new Date(previousAt) : null;
  if (previous && !Number.isNaN(previous.getTime())) {
    if (date.getTime() - previous.getTime() < GAP_MS) return null;
    if (calendarDays(date, previous) === 0) return clock(date);
  }
  const age = calendarDays(now, date);
  if (age === 0) return `Today at ${clock(date)}`;
  if (age === 1) return `Yesterday at ${clock(date)}`;
  if (age >= 2 && age < 7) return `${date.toLocaleDateString("en-US", { weekday: "long" })} ${clock(date)}`;
  const weekday = date.toLocaleDateString("en-US", { weekday: "short" });
  const month = date.toLocaleDateString("en-US", { month: "short" });
  return `${weekday} ${date.getDate()} ${month}, ${clock(date)}`;
}
