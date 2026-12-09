// @ts-check
import { chiefConversationSnapshotKey } from "../workspace-query-keys.mjs";

/**
 * Pure guard preventing stale or out-of-order conversation snapshot/stream responses
 * from overwriting the currently selected conversation after rapid switching.
 *
 * @param {{
 *   signal?: AbortSignal | null;
 *   expectedGeneration: number;
 *   currentGeneration: number;
 *   expectedConversationId: string | null;
 *   currentConversationId: string | null;
 * }} params
 * @returns {boolean}
 */
export function canApplyConversationResponse({
  signal,
  expectedGeneration,
  currentGeneration,
  expectedConversationId,
  currentConversationId,
}) {
  if (signal?.aborted) return false;
  if (expectedGeneration !== currentGeneration) return false;
  if (!expectedConversationId || expectedConversationId !== currentConversationId) return false;
  return true;
}

/**
 * Picks the furthest cursor when both cursors belong to the same runtime session,
 * otherwise prefers the incoming session's cursor.
 *
 * @template {{ sessionId?: string; nextIndex: number }} TCursor
 * @param {TCursor | null | undefined} existing
 * @param {TCursor | null | undefined} incoming
 * @returns {TCursor | undefined}
 */
function mergeStreamCursor(existing, incoming) {
  if (!incoming) return existing ?? undefined;
  if (!existing) return incoming;
  if (existing.sessionId === incoming.sessionId) {
    return incoming.nextIndex >= existing.nextIndex ? incoming : existing;
  }
  return incoming;
}

/**
 * Reads a cached Chief conversation snapshot from the shared TanStack QueryClient.
 *
 * @template TSnapshot
 * @param {{ getQueryData: (key: readonly unknown[]) => TSnapshot | undefined }} queryClient
 * @param {string} orgId
 * @param {string} projectId
 * @param {string} userId
 * @param {string | null | undefined} conversationId
 * @returns {TSnapshot | undefined}
 */
export function readCachedConversationSnapshot(queryClient, orgId, projectId, userId, conversationId) {
  if (!conversationId) return undefined;
  return queryClient.getQueryData(chiefConversationSnapshotKey(orgId, projectId, userId, conversationId));
}

/**
 * Merges and writes a fetched Chief conversation snapshot into the shared TanStack QueryClient.
 * Preserves previously streamed events via `mergeEvents` so a slower snapshot never drops newer deltas.
 *
 * @template {{ id: string; events?: any[]; streamCursor?: any; agentSessionId?: string | null; pendingMessages?: any[]; title?: string }} TSnapshot
 * @param {{ getQueryData: (key: readonly unknown[]) => TSnapshot | undefined; setQueryData: (key: readonly unknown[], data: TSnapshot) => unknown }} queryClient
 * @param {string} orgId
 * @param {string} projectId
 * @param {string} userId
 * @param {string} conversationId
 * @param {TSnapshot} incoming
 * @param {(previous: any[], next: any[]) => any[]} [mergeEvents]
 * @returns {TSnapshot}
 */
export function writeCachedConversationSnapshot(
  queryClient,
  orgId,
  projectId,
  userId,
  conversationId,
  incoming,
  mergeEvents,
) {
  const key = chiefConversationSnapshotKey(orgId, projectId, userId, conversationId);
  const existing = queryClient.getQueryData(key);
  const previousEvents = existing?.events || [];
  const nextEvents = incoming.events || [];
  const mergedEvents = mergeEvents ? mergeEvents(previousEvents, nextEvents) : nextEvents;
  const merged = {
    ...existing,
    ...incoming,
    id: conversationId,
    events: mergedEvents,
    streamCursor: mergeStreamCursor(existing?.streamCursor, incoming.streamCursor),
    pendingMessages: incoming.pendingMessages ?? existing?.pendingMessages ?? [],
  };
  queryClient.setQueryData(key, merged);
  return merged;
}

/**
 * Updates cached events/cursor/admissions for an active Chief conversation (e.g. as live SSE events arrive
 * or immediately before switching away to another conversation).
 *
 * @template {{ id: string; events?: any[]; streamCursor?: any; agentSessionId?: string | null; pendingMessages?: any[]; title?: string }} TSnapshot
 * @param {{ getQueryData: (key: readonly unknown[]) => TSnapshot | undefined; setQueryData: (key: readonly unknown[], data: TSnapshot) => unknown }} queryClient
 * @param {string} orgId
 * @param {string} projectId
 * @param {string} userId
 * @param {string | null | undefined} conversationId
 * @param {{ events: any[]; streamCursor?: any; agentSessionId?: string | null; pendingMessages?: any[]; title?: string }} patch
 */
export function updateCachedConversationEvents(queryClient, orgId, projectId, userId, conversationId, patch) {
  if (!conversationId) return;
  const key = chiefConversationSnapshotKey(orgId, projectId, userId, conversationId);
  const existing = queryClient.getQueryData(key);
  const next = /** @type {TSnapshot} */ ({
    ...existing,
    id: conversationId,
    events: patch.events,
    streamCursor: mergeStreamCursor(existing?.streamCursor, patch.streamCursor),
    ...(patch.agentSessionId !== undefined ? { agentSessionId: patch.agentSessionId } : {}),
    ...(patch.pendingMessages !== undefined ? { pendingMessages: patch.pendingMessages } : {}),
    ...(patch.title !== undefined ? { title: patch.title } : {}),
  });
  queryClient.setQueryData(key, next);
}

/**
 * Evicts a cached Chief conversation snapshot (e.g. after 401/403 refusal or 404 not found).
 *
 * @param {{ removeQueries: (filters: { queryKey: readonly unknown[]; exact: boolean }) => unknown }} queryClient
 * @param {string} orgId
 * @param {string} projectId
 * @param {string} userId
 * @param {string | null | undefined} conversationId
 */
export function evictCachedConversationSnapshot(queryClient, orgId, projectId, userId, conversationId) {
  if (!conversationId) return;
  queryClient.removeQueries({
    queryKey: chiefConversationSnapshotKey(orgId, projectId, userId, conversationId),
    exact: true,
  });
}
