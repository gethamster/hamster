// @ts-check
/** @import { ConversationRow } from "./thread-shapes" */
/** The statuses of finished threads, which the Open filter leaves out. The filter reads a row's status key, the server's own
 * key for how the work ended, not the attention object beside it: `done_no_change` is finished work with no change merged,
 * and `stopped` is what an older server sends where a current one sends `closed`. */
export const FINISHED_STATUSES = ['done', 'done_no_change', 'closed', 'stopped'];

/** The status filter after a pick. Open already holds every unfinished status, so it stands alone against the status
 * values: picking Open clears them, and picking another status drops Open. Pinned is not a status and stays picked
 * beside Open, as it does beside every other status.
 * @param {string[]} previous
 * @param {string[]} next */
export function pickStatuses(previous, next) {
 const pinned = next.includes('Pinned'), statuses = next.filter(value => value !== 'Pinned');
 const kept = statuses.includes('open') && !previous.includes('open') ? ['open'] : statuses.length > 1 ? statuses.filter(value => value !== 'open') : statuses;
 return pinned ? ['Pinned', ...kept] : kept;
}

/** The rows a status filter and a search keep.
 * @template {ConversationRow & { description: string, pinned: boolean, statusKey?: string }} Row
 * @param {Row[]} items
 * @param {string | string[]} filter
 * @param {string} query */
export function filterThreads(items, filter, query) {
 const search = query.trim().toLowerCase();
 const filters = Array.isArray(filter) ? filter : filter === 'All' ? [] : [filter];
 return items.filter(item => (!filters.length || filters.some(value => value === 'Pinned' ? item.pinned : value === 'open' ? !FINISHED_STATUSES.includes((item.statusKey ?? item.state).toLowerCase()) : (item.statusKey ?? item.state) === value)) && [item.title,item.project,item.summary,item.description,item.id,item.stage].join(' ').toLowerCase().includes(search));
}

/** The rows an owner filter keeps: the threads whose creator is one of `owners` (none selected keeps all).
 * @template {{ creatorId?: string | null }} Row
 * @param {Row[]} items
 * @param {string[]} owners */
export function filterByOwner(items, owners) {
 return owners.length ? items.filter(item => item.creatorId && owners.includes(item.creatorId)) : items;
}

/** The rows ordered by a displayed column; missing update times stay last.
 * The sort is stable and never changes `items`.
 * @template {{ title: string, status?: string, creator?: string | null, updatedAt?: string }} Row
 * @param {Row[]} items
 * @param {{ key: 'title' | 'status' | 'creator' | 'updated', direction: 'asc' | 'desc' }} sort */
export function sortThreads(items, sort) {
 const sign = sort.direction === 'asc' ? 1 : -1;
 /** @param {Row} row */
 const time = row => (row.updatedAt ? Date.parse(row.updatedAt) : Number.NaN);
 return [...items].sort((left, right) => {
  if (sort.key === 'title') return sign * left.title.localeCompare(right.title);
  if (sort.key === 'status' || sort.key === 'creator') return sign * (left[sort.key] || '').localeCompare(right[sort.key] || '');
  const a = time(left), b = time(right);
  if (Number.isNaN(a) || Number.isNaN(b)) return Number.isNaN(a) === Number.isNaN(b) ? 0 : Number.isNaN(a) ? 1 : -1;
  return sign * (a - b);
 });
}

const UUID = /^[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12}$/i;

/** Parses a thread hash (`#thread=<id>[&doc=<documentId>]`).
 * @param {string} hash
 * @returns {{ thread: string | null, doc: string | null }} */
export function threadRoute(hash) {
 const params = new URLSearchParams(String(hash || '').replace(/^#/, ''));
 const thread = params.get('thread') || null;
 const rawDoc = params.get('doc');
 const doc = thread && rawDoc && UUID.test(rawDoc) ? rawDoc : null;
 return { thread, doc };
}

/** Builds a thread hash (`thread=<id>[&doc=<documentId>]`).
 * @param {{ thread: string, doc?: string | null }} route */
export function threadHash({ thread, doc = null }) {
 const params = new URLSearchParams({ thread });
 if (doc && UUID.test(doc)) params.set('doc', doc);
 return params.toString();
}

/** A thread's update time as a short age (`5m ago`, `3d ago`, then the date) and the full local time for a tooltip.
 * @param {string | undefined} iso
 * @param {number} [now] */
export function formatUpdated(iso, now = Date.now()) {
 const at = iso ? Date.parse(iso) : Number.NaN;
 if (Number.isNaN(at)) return { short: '', full: '' };
 const full = new Date(at).toLocaleString();
 const seconds = Math.max(0, Math.round((now - at) / 1000));
 if (seconds < 60) return { short: 'Just now', full };
 const units = /** @type {const} */ ([[60, 'm'], [3600, 'h'], [86400, 'd']]);
 if (seconds < 86400 * 30) {
  const [size, suffix] = [...units].reverse().find(([size]) => seconds >= size) ?? units[0];
  return { short: `${Math.floor(seconds / size)}${suffix} ago`, full };
 }
 return { short: new Date(at).toLocaleDateString(undefined, { month: 'short', day: 'numeric', ...(seconds > 86400 * 330 ? { year: 'numeric' } : {}) }), full };
}
