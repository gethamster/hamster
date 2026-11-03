/** Goal and initiative states, worded like the thread statuses beside them. */
export const recordStateLabels = { active: 'In progress', achieved: 'Achieved', abandoned: 'Abandoned', at_risk: 'At risk' };
export const recordTypeGroup = (record) => record.kind === 'initiative' ? 'Initiatives' : 'Goals';

// One stable order for list groups: what needs you first, then progress, then types.
const groupOrder = ['Question for you', 'Recovery required', 'Review needed', 'Needs your input', 'New message', 'In progress', 'No action needed',
  'Goals', 'Initiatives', 'Briefs', 'Artifacts', 'Prototypes', 'Releases', 'Threads'];
export function compareThreadGroups(left, right) {
  return (groupOrder.indexOf(left) + 1 || groupOrder.length + 1) - (groupOrder.indexOf(right) + 1 || groupOrder.length + 1);
}

/** The first prose line of Markdown, without headings, list markers or link syntax. */
export function descriptionLine(value, title) {
  if (typeof value !== 'string') return '';
  return value.split('\n').filter((line) => !/^\s*#{1,6}\s+/.test(line)).map((line) => line
    .replace(/^\s*(?:#{1,6}\s+|[-*]\s+|\d+\.\s+)/, '')
    .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
    .replace(/[*_`]/g, '').trim())
    .find((line) => line && line.toLowerCase() !== title.toLowerCase()) ?? '';
}

/** A display-only summary from existing context; never replaces stored content.
 * Rows without real context get no description rather than a generic line. */
export function threadListPresentation(row, node, owner) {
  const kind = row.object?.kind;
  const candidates = row.parentId
    ? [node.description, node.handoff]
    : [node.description, node.handoff, owner.goal, owner.brief, owner.summary];
  const description = candidates.map((value) => descriptionLine(value, row.title)).find(Boolean) ?? '';
  const lifecycleStages = ['Question for you', 'Recovery required', 'Release held', 'Ready to release', 'Verifying release', 'Deploying', 'Verified'];
  // Team work names the action it needs, e.g. "Connect a coding subscription".
  const teamWorkAction = !row.parentId && row.state === 'Needs you' && owner.teamWork?.attention?.waitingFor?.actionRequired;
  const status = lifecycleStages.includes(row.stage) || teamWorkAction ? row.stage : row.stage === 'New message' ? 'New message'
    : row.state === 'Needs you'
      ? (kind || ['prototype', 'review'].includes(owner.phase) ? 'Review needed' : 'Needs your input')
      : row.state === 'Working'
        ? 'In progress' : 'No action needed';
  return { description, status };
}
