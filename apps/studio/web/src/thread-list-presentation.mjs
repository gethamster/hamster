// @ts-check
/** @import { ConversationNode, ConversationRow, ThreadSummary } from "./thread-shapes" */
/** @import { IntelligenceRecord } from "./agent-intelligence" */
/** Goal and initiative states, worded like the thread statuses beside them.
 * @type {Record<string, string>} */
export const recordStateLabels = { active: 'In progress', achieved: 'Achieved', abandoned: 'Abandoned', at_risk: 'At risk' };
/** A record's attention state, as the filter tabs read it (Working = active, Done = achieved or abandoned).
 * @param {IntelligenceRecord} record */
export const recordAttentionState = (record) => (/** @type {Record<string, string>} */ ({ active: 'Working', at_risk: 'Working', achieved: 'Done', abandoned: 'Done' }))[record.data?.state] ?? 'Done';
/** The status group a record joins: its state label, else the threads' own fallback status.
 * @param {IntelligenceRecord} record */
export const recordStatusGroup = (record) => recordStateLabels[record.data?.state] ?? 'No action needed';

// Attention states in the order the filter tabs present them (summaries and conversationState emit these).
/** @type {(string | undefined)[]} */
const stateOrder = ['Needs you', 'Working', 'Done'];
/** @param {string | undefined} state */
const stateRank = (state) => (stateOrder.indexOf(state) + 1 || stateOrder.length + 1);
/** Status groups ordered by the most urgent attention state among their rows; ties keep list order.
 * @param {Map<string, { state?: string }[]>} grouped */
export function statusGroupOrder(grouped) {
  /** @param {{ state?: string }[]} rows */
  const rank = (rows) => Math.min(...rows.map((row) => stateRank(row.state)));
  return [...grouped.entries()].sort(([, left], [, right]) => rank(left) - rank(right)).map(([label]) => label);
}

/** The first prose line of Markdown, without headings, list markers or link syntax.
 * @param {unknown} value
 * @param {string} title */
export function descriptionLine(value, title) {
  if (typeof value !== 'string') return '';
  return value.split('\n').filter((line) => !/^\s*#{1,6}\s+/.test(line)).map((line) => line
    .replace(/^\s*(?:#{1,6}\s+|[-*]\s+|\d+\.\s+)/, '')
    .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
    .replace(/[*_`]/g, '').trim())
    .find((line) => line && line.toLowerCase() !== title.toLowerCase()) ?? '';
}

/** A display-only summary from existing context; never replaces stored content.
 * Rows without real context get no description rather than a generic line.
 * @param {ConversationRow} row
 * @param {ConversationNode} node
 * @param {ThreadSummary} owner */
export function threadListPresentation(row, node, owner) {
  const kind = row.object?.kind;
  const candidates = row.parentId
    ? [node.handoff]
    : [node.handoff, owner.brief, owner.summary];
  const description = candidates.map((value) => descriptionLine(value, row.title)).find(Boolean) ?? '';
  // An open execution question for the viewer, or team work naming the action it needs
  // (e.g. "Connect a coding subscription"), is shown as it is worded.
  const teamWorkAction = !row.parentId && row.state === 'Needs you' && owner.teamWork.attention.waitingFor?.actionRequired;
  const status = row.stage === 'Question for you' || teamWorkAction ? row.stage : row.stage === 'New message' ? 'New message'
    : row.state === 'Needs you'
      ? (kind || ['prototype', 'review'].includes(owner.phase) ? 'Review needed' : 'Needs your input')
      : row.state === 'Working'
        ? 'In progress' : 'No action needed';
  return { description, status };
}
