// @ts-check
/** @import { ThreadSummary } from "./thread-shapes" */
/** The list loads this many threads at first and per further page. */
export const THREAD_PAGE_SIZE = 50;
/** The server's largest page, which is one request's `limit`: a poll refreshes at most this many loaded threads, and the
 * open scan reads to this many on its own before it leaves the rest to the person's Load more. */
export const THREAD_POLL_LIMIT = 500;

/** How many threads a poll asks for: every loaded one, within the server's limit.
 * @param {number} loaded */
export const pollLimit = loaded => Math.min(Math.max(loaded, THREAD_PAGE_SIZE), THREAD_POLL_LIMIT);

/** The polled first threads, then the loaded threads beyond the poll's reach.
 * @param {ThreadSummary[]} previous
 * @param {ThreadSummary[]} polled
 * @param {number} limit */
export function mergePolledPage(previous, polled, limit) {
  if (previous.length <= limit) return polled;
  const ids = new Set(polled.map(item => item.id));
  return [...polled, ...previous.slice(limit).filter(item => !ids.has(item.id))];
}

/** The list's request: one project's threads (the organization's when no project is open), a page at a time.
 * The server pages by project, so another project's newer threads never crowd this one off a page.
 * @param {{ orgId: string, projectId?: string, limit: number, cursor?: string | null }} scope */
export function threadListUrl({ orgId, projectId, limit, cursor }) {
  const params = new URLSearchParams({ orgId });
  if (projectId) params.set('projectId', projectId);
  params.set('limit', String(limit));
  if (cursor) params.set('cursor', cursor);
  return `/api/v1/threads?${params}`;
}

/** @param {string} orgId
 * @param {string} [projectId] */
const cacheKey = (orgId, projectId) => projectId ? `thread-list:${orgId}:${projectId}` : `thread-list:${orgId}`;
/** The first page this tab last saw of the project, shown at once on reload until the first poll answers.
 * @param {{ getItem(key: string): string | null }} storage
 * @param {string} orgId
 * @param {string} [projectId]
 * @returns {ThreadSummary[]} */
export function readCachedList(storage, orgId, projectId) {
  try {
    const value = JSON.parse(storage.getItem(cacheKey(orgId, projectId)) ?? 'null');
    return Array.isArray(value) && value.every(item => item && typeof item.id === 'string' && typeof item.title === 'string'
      && Array.isArray(item.discussions) && Array.isArray(item.records?.artifacts)) ? value : [];
  } catch { return []; }
}
/** @param {{ setItem(key: string, value: string): void }} storage
 * @param {string} orgId
 * @param {string | undefined} projectId
 * @param {ThreadSummary[]} items */
export function writeCachedList(storage, orgId, projectId, items) {
  try { storage.setItem(cacheKey(orgId, projectId), JSON.stringify(items.slice(0, THREAD_PAGE_SIZE))); } catch { /* blocked or full: the cache is optional */ }
}
