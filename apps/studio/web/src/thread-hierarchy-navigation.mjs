import { parentThreadId, parentThreadIds, threadChildren, threadKind } from './thread-hierarchy.mjs';

export function hierarchyNavigation(conversations, threads) {
  return conversations.map(node => {
    const owner = threads.find(thread => thread.id === node.ownerId);
    return node.id === node.ownerId && owner
      ? { ...node, parentId: parentThreadId(owner) }
      : node;
  });
}
// One table for type groups: it names each group and sets their order.
const typeGroups = { goal: 'Goals', initiative: 'Initiatives', work: 'Briefs', artifact: 'Artifacts', prototype: 'Prototypes', release: 'Releases', thread: 'Threads' };
const typeGroupOrder = Object.values(typeGroups);
export function threadTypeGroup(row) {
  return typeGroups[row.object?.kind] || (row.id === row.ownerId ? typeGroups[threadKind(row)] : typeGroups.thread);
}
/** Native records: measures belong with goals. */
export const recordTypeGroup = (record) => record.kind === 'initiative' ? typeGroups.initiative : typeGroups.goal;
export function compareTypeGroups(left, right) {
  return (typeGroupOrder.indexOf(left) + 1 || typeGroupOrder.length + 1) - (typeGroupOrder.indexOf(right) + 1 || typeGroupOrder.length + 1);
}

// A filtered tree retains the ancestors needed to locate each match. Every
// occurrence holds the original thread; keys distinguish paths, never owners.
export function threadTree(threads, visibleIds = new Set(threads.map(thread => thread.id))) {
  const visible = new Set(visibleIds);
  const visit = (thread, path) => {
    if (path.includes(thread.id)) return [];
    const nextPath = [...path, thread.id];
    const children = threadChildren(threads, thread.id).flatMap(child => visit(child, nextPath));
    if (!visible.has(thread.id) && !children.length) return [];
    return [{ thread, id: thread.id, key: JSON.stringify(nextPath), depth: path.length, context: !visible.has(thread.id) }, ...children];
  };
  const ids = new Set(threads.map(thread => thread.id));
  return threads.filter(thread => !parentThreadIds(thread).some(id => ids.has(id))).flatMap(thread => visit(thread, []));
}
