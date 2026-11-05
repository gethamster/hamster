// Workspace organization is independent of artifact conversation ownership.
export const threadKinds = ['goal', 'initiative', 'work'];
export const threadKind = thread => thread.threadKind === undefined ? 'work' : thread.threadKind;
export const parentThreadIds = thread => thread.parentThreadIds !== undefined
  ? thread.parentThreadIds : thread.parentThreadId == null ? [] : [thread.parentThreadId];
// A generic back action must not arbitrarily choose among multiple memberships.
export const parentThreadId = thread => parentThreadIds(thread).length === 1 ? parentThreadIds(thread)[0] : null;
const parentKind = { initiative: 'goal', work: 'initiative' };

export function validThreadHierarchy(threads) {
  if (!Array.isArray(threads)) return false;
  const byId = new Map(threads.map(thread => [thread?.id, thread]));
  if (byId.size !== threads.length) return false;
  return threads.every(thread => {
    if (!thread || typeof thread.id !== 'string' || !thread.id.trim() || !threadKinds.includes(threadKind(thread))) return false;
    const ids = parentThreadIds(thread);
    if (!Array.isArray(ids) || new Set(ids).size !== ids.length) return false;
    if (threadKind(thread) === 'goal' && ids.length || threadKind(thread) === 'initiative' && ids.length > 1) return false;
    // Strict level ordering also prohibits all cycles.
    return ids.every(id => typeof id === 'string' && id.trim() && id !== thread.id && byId.has(id) && parentKind[threadKind(thread)] === threadKind(byId.get(id)));
  });
}
export function normalizeThreadHierarchy(thread) {
  const { parentThreadId: legacy, ...rest } = thread;
  return { ...rest, threadKind: threadKind(thread), parentThreadIds: [...parentThreadIds(thread)] };
}
