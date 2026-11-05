import { parentThreadId, threadKind } from './thread-hierarchy.mjs';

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
