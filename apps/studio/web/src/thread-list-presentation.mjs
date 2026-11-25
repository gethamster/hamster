// @ts-check
/** @import { ConversationNode, ConversationRow, ThreadSummary } from "./thread-shapes" */
/** The rows the threads page lists: each thread's own row. A thread's documents, prototypes, releases and
 * discussions open inside it, never as rows of their own: Threads shows only threads.
 * @template {{ id: string, ownerId: string, parentId: string | null }} T
 * @param {T[]} rows */
export const threadRows = (rows) => rows.filter((row) => row.id === row.ownerId && row.parentId === null);
// Attention states in the order the filter tabs present them (summaries and conversationState emit these).
/** @type {(string | undefined)[]} */
const stateOrder = ['Needs you', 'Working', 'Open', 'Done'];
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
  return { description, status: statusLabel(row, owner, kind, teamWorkAction) };
}

/** The list label for a row, from the server's attention (`team_work/attention.rs`): what the viewer
 * is asked for, or how the work ended. Done (key `done` or `done_no_change`: nothing merged) needs no change open; completed work with a change still open never reads Done. A state no rule names reads Open.
 * @param {ConversationRow} row
 * @param {ThreadSummary} owner
 * @param {string | undefined} kind
 * @param {unknown} teamWorkAction */
function statusLabel(row, owner, kind, teamWorkAction) {
  if (row.stage === 'Question for you' || teamWorkAction) return row.stage;
  if (row.stage === 'New message') return 'New message';
  // Completed work whose branch was never raised as a change: the key, not the stage text, says so.
  if (owner.teamWork?.attention?.key === 'not_raised') return 'Not raised';
  if (row.state === 'Needs you') {
    if (kind || ['prototype', 'review'].includes(owner.phase)) return 'Review needed';
    return row.stage === 'Waiting for your message' || owner.phase === 'discovery' ? 'Reply' : 'Needs you';
  }
  if (row.state === 'Working') return 'In progress';
  // The server's state key (`workspace::state_key`) says how the work ended; no stage text is matched.
  // An older server sends none: a Done state then reads Done.
  const key = owner.teamWork?.attention?.key;
  if (key === 'stopped') return 'Stopped';
  return key === 'done' || row.state === 'Done' ? 'Done' : 'Open';

}
