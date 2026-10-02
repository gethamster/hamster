import { parentThreadId, threadKind } from './thread-hierarchy.mjs';

export function hierarchyNavigation(conversations, threads) {
  return conversations.map(node => {
    const owner = threads.find(thread => thread.id === node.ownerId);
    return node.id === node.ownerId && owner
      ? { ...node, parentId: parentThreadId(owner) }
      : node;
  });
}
export function threadTypeGroup(row) {
  const artifactType = { artifact: 'Artifacts', prototype: 'Prototypes', release: 'Releases' }[row.object?.kind];
  return artifactType || (row.id === row.ownerId
    ? { goal: 'Goals', initiative: 'Initiatives', work: 'Briefs' }[threadKind(row)]
    : 'Threads');
}
