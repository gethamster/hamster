function descriptionLine(value, title) {
  if (typeof value !== 'string') return '';
  return value.split('\n').filter((line) => !/^\s*#{1,6}\s+/.test(line)).map((line) => line
    .replace(/^\s*(?:#{1,6}\s+|[-*]\s+|\d+\.\s+)/, '')
    .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
    .replace(/[*_`]/g, '').trim())
    .find((line) => line && line.toLowerCase() !== title.toLowerCase()) ?? '';
}

/** A display-only summary from existing context; never replaces stored content. */
export function threadListPresentation(row, node, owner) {
  const kind = row.object?.kind;
  const context = owner.title || 'this work';
  const fallback = kind === 'artifact' ? `Document for ${context}.`
    : kind === 'prototype' ? `Try the app for ${context}.`
    : kind === 'release' ? `Release and follow-up for ${context}.`
    : row.parentId ? `Discussion for ${context}.` : 'Define the outcome and next steps.';
  const candidates = row.parentId
    ? [node.description, node.handoff]
    : [node.description, node.handoff, owner.goal, owner.brief, owner.summary];
  const description = candidates.map((value) => descriptionLine(value, row.title)).find(Boolean) || fallback;
  const lifecycleStages = ['Question for you', 'Recovery required', 'Release held', 'Ready to release', 'Verifying release', 'Deploying', 'Verified'];
  const status = lifecycleStages.includes(row.stage) ? row.stage : row.stage === 'New message' ? 'New message'
    : row.state === 'Needs you'
      ? (kind || ['prototype', 'review'].includes(owner.phase) ? 'Review needed' : 'Needs your input')
      : row.state === 'Working'
        ? 'In progress' : 'No action needed';
  return { description, status };
}
