// @ts-check
import { PRODUCT_NAME } from "./product-name.mjs";
/** Studio-wide search (Cmd+K): what each kind of result matches on and how results group. */

/** Words the text must all contain, case-insensitive.
 * @param {string} text @param {string} query */
export function matches(text, query) {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  const haystack = text.toLowerCase();
  return words.every(word => haystack.includes(word));
}

/** A short time since `at`: "just now", "12 min ago", "3 h ago", then the date.
 * @param {string} at @param {number} [now] */
export function relativeTime(at, now = Date.now()) {
  const time = new Date(at).getTime();
  if (Number.isNaN(time)) return "";
  const minutes = Math.round((now - time) / 60_000);
  if (minutes < 1) return "just now";
  if (minutes < 60) return `${minutes} min ago`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours} h ago`;
  return new Date(at).toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

/** Who started a conversation, in plain words.
 * @param {string} startedBy @param {string | null | undefined} client */
export function starterLabel(startedBy, client) {
  if (startedBy === "studio") return `You, in ${PRODUCT_NAME}`;
  if (startedBy === "own_agent") return client ? `Your agent (${client})` : "Your agent";
  if (startedBy === "teammate_agent") return client ? `A teammate's agent (${client})` : "A teammate's agent";
  return "An automation";
}

export const SEARCH_KINDS = /** @type {const} */ (["conversation", "thread", "knowledge", "change"]);
const LABELS = { conversation: "Conversations", thread: "Threads", knowledge: "Knowledge", change: "Changes" };

/** Results grouped by kind in a fixed order, at most `perGroup` each; conversations that wait
 * for an answer come first. Empty groups are left out.
 * @template {{ kind: "conversation" | "thread" | "knowledge" | "change"; waiting?: number }} R
 * @param {R[]} results @param {number} [perGroup] */
export function groupResults(results, perGroup = 5) {
  return SEARCH_KINDS.map(kind => {
    const items = results.filter(result => result.kind === kind);
    const ordered = kind === "conversation"
      ? [...items.filter(item => (item.waiting ?? 0) > 0), ...items.filter(item => !((item.waiting ?? 0) > 0))]
      : items;
    return { kind, label: LABELS[kind], items: ordered.slice(0, perGroup) };
  }).filter(group => group.items.length > 0);
}
