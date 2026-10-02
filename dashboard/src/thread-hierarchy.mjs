// Workspace organization is independent of artifact conversation ownership.
export const threadKinds = ['goal', 'initiative', 'work'];
export const threadKind = thread => thread.threadKind === undefined ? 'work' : thread.threadKind;
export const parentThreadId = thread => thread.parentThreadId === undefined ? null : thread.parentThreadId;
const parentKind = { initiative: 'goal', work: 'initiative' };

export function validThreadHierarchy(threads) {
  if (!Array.isArray(threads)) return false;
  const byId = new Map(threads.map(thread => [thread?.id, thread]));
  if (byId.size !== threads.length) return false;
  return threads.every(thread => {
    if (!thread || typeof thread.id !== 'string' || !thread.id.trim() || !threadKinds.includes(threadKind(thread))) return false;
    const parentId = parentThreadId(thread);
    if (parentId === null) return true;
    if (typeof parentId !== 'string' || parentId === thread.id) return false;
    const parent = byId.get(parentId);
    // Strict level ordering also prohibits all cycles.
    return Boolean(parent && parentKind[threadKind(thread)] === threadKind(parent));
  });
}

export function updateThreadHierarchy(threads, id, changes) {
  if (!threads.some(thread => thread.id === id)) throw new Error('Thread not found.');
  if (!changes || Object.keys(changes).some(key => !['threadKind', 'parentThreadId'].includes(key))) throw new Error('Invalid thread grouping.');
  const next = threads.map(thread => thread.id === id ? { ...thread, ...changes } : thread);
  if (!validThreadHierarchy(next)) throw new Error('Group initiatives under goals and work under initiatives. Existing child threads must keep a valid parent.');
  return next;
}

export function hierarchyParentCandidates(threads, id, kind) {
  const thread = threads.find(candidate => candidate.id === id);
  const desiredKind = kind ?? (thread ? threadKind(thread) : 'work');
  return threads.filter(candidate => candidate.id !== id && threadKind(candidate) === parentKind[desiredKind]);
}

export function threadChildren(threads, id) {
  return threads.filter(thread => parentThreadId(thread) === id);
}

export function threadAncestors(threads, id) {
  const byId = new Map(threads.map(thread => [thread.id, thread]));
  const ancestors = [];
  const seen = new Set([id]);
  let current = byId.get(id);
  while (current && parentThreadId(current) !== null) {
    const parent = byId.get(parentThreadId(current));
    if (!parent || seen.has(parent.id)) break;
    seen.add(parent.id);
    ancestors.unshift(parent);
    current = parent;
  }
  return ancestors;
}
