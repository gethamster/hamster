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
  const { parentThreadId: _legacy, ...rest } = thread;
  return { ...rest, threadKind: threadKind(thread), parentThreadIds: [...parentThreadIds(thread)] };
}
export function updateThreadHierarchy(threads, id, changes) {
  const current = threads.find(thread => thread.id === id);
  if (!current) throw new Error('Thread not found.');
  if (!changes || Object.keys(changes).some(key => !['threadKind', 'parentThreadId', 'parentThreadIds'].includes(key))) throw new Error('Invalid thread grouping.');
  if ('threadKind' in changes && changes.threadKind !== threadKind(current)) throw new Error('Thread type is fixed when it is created.');
  if ('parentThreadId' in changes && 'parentThreadIds' in changes) throw new Error('Invalid thread grouping.');
  const parents = 'parentThreadIds' in changes ? changes.parentThreadIds : 'parentThreadId' in changes ? (changes.parentThreadId === null ? [] : [changes.parentThreadId]) : parentThreadIds(current);
  const next = threads.map(thread => thread.id === id ? { ...thread, parentThreadIds: parents } : thread);
  if (!validThreadHierarchy(next)) throw new Error('Group initiatives under one goal and briefs under initiatives.');
  return next.map(thread => thread.id === id ? normalizeThreadHierarchy(thread) : thread);
}
export function addThreadMembership(threads, parentId, childId) {
  const child = threads.find(thread => thread.id === childId);
  if (!child) throw new Error('Thread not found.');
  return updateThreadHierarchy(threads,childId,{parentThreadIds:[...new Set([...parentThreadIds(child),parentId])]});
}
export function removeThreadMembership(threads, parentId, childId) {
  const child = threads.find(thread => thread.id === childId);
  if (!child) throw new Error('Thread not found.');
  return updateThreadHierarchy(threads,childId,{parentThreadIds:parentThreadIds(child).filter(id=>id!==parentId)});
}
export function moveThreadMembership(threads, fromParentId, toParentId, childId) {
  const child = threads.find(thread => thread.id === childId);
  if (!child || !parentThreadIds(child).includes(fromParentId)) throw new Error('Thread membership not found.');
  return updateThreadHierarchy(threads,childId,{parentThreadIds:[...new Set(parentThreadIds(child).map(id=>id===fromParentId?toParentId:id))]});
}
export function hierarchyParentCandidates(threads, id, kind) {
  const thread = threads.find(candidate => candidate.id === id);
  const desiredKind = kind ?? (thread ? threadKind(thread) : 'work');
  return threads.filter(candidate => candidate.id !== id && threadKind(candidate) === parentKind[desiredKind]);
}
export function hierarchyChildCandidates(threads,id) {
  const parent = threads.find(thread=>thread.id===id);
  return parent ? threads.filter(thread=>parentKind[threadKind(thread)]===threadKind(parent) && !parentThreadIds(thread).includes(id) && (threadKind(thread)==='work' || !parentThreadIds(thread).length)) : [];
}
export function threadParents(threads,id) {
  const thread = threads.find(thread=>thread.id===id);
  return thread ? parentThreadIds(thread).map(parent=>threads.find(candidate=>candidate.id===parent)).filter(Boolean) : [];
}
export function threadChildren(threads,id) { return threads.filter(thread=>parentThreadIds(thread).includes(id)); }
export function threadAncestors(threads,id) {
  const visit = (child,seen) => threadParents(threads,child).flatMap(parent=>seen.has(parent.id)?[]:visit(parent.id,new Set([...seen,parent.id])).concat(parent));
  return [...new Map(visit(id,new Set([id])).map(thread=>[thread.id,thread])).values()];
}
