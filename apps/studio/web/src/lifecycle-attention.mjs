/** Attention is recipient-specific; team members are not selectable identities. */
export function lifecycleAttention(lifecycle, kind, actorId = 'owner') {
  if (!lifecycle) return null;
  const versionId = lifecycle.currentVersionId;
  if ((!kind || kind === 'prototype') && lifecycle.questions.some(q => q.status === 'open' && q.assigneeId === actorId))
    return {state: 'Needs you', stage: 'Question for you'};
  if (!versionId) return null;
  if (kind && !['prototype', 'release'].includes(kind)) return null;
  const release = lifecycle.release;
  if (release.status === 'recovery-required') return {state: 'Needs you', stage: 'Recovery required'};
  if (release.status === 'verified') return {state: 'Done', stage: 'Verified'};
  if (release.status === 'awaiting-approval' && release.requiredReviewerIds.includes(actorId) &&
      !lifecycle.reviews.some(r => r.versionId === versionId && r.actorId === actorId && r.decision === 'approved'))
    return {state: 'Needs you', stage: 'Review needed'};
  if (['held', 'ready'].includes(release.status)) return {state: 'Needs you', stage: release.status === 'held' ? 'Release held' : 'Ready to release'};
  return {state: 'Working', stage: release.status === 'verifying' ? 'Verifying release' : release.status === 'deploying' ? 'Deploying' : 'In progress'};
}
