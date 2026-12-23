// @ts-check
/** @import { ConversationNode, ConversationRow, ThreadSummary, ThreadStatus } from "./thread-shapes" */
/** The rows the threads page lists: each thread's own row. A thread's documents, prototypes, releases and
 * discussions open inside it, never as rows of their own: Threads shows only threads.
 * @template {{ id: string, ownerId: string, parentId: string | null }} T
 * @param {T[]} rows */
export const threadRows = (rows) => rows.filter((row) => row.id === row.ownerId && row.parentId === null);
/** The groups the list sorts its statuses into, in the order it shows them. */
export const STATUS_GROUPS = ['Needs you', 'Waiting on others', 'In progress', 'Done', 'Closed'];
/** @type {Record<string, string>} */
const GROUP_OF = { needs_you: 'Needs you', failed: 'Needs you', waiting: 'Waiting on others', in_progress: 'In progress', idle: 'In progress', not_started: 'In progress', done: 'Done', closed: 'Closed', stopped: 'Closed' };
/** The group a status key belongs to; a key this build does not know reads as In progress.
 * @param {string | undefined} key */
export const statusGroup = (key) => GROUP_OF[key ?? ''] ?? 'In progress';
/** @type {Record<string, import("./components/StatusPill").StatusTone>} */
const TONES = { needs_you: 'waiting', waiting: 'waiting', failed: 'attention', idle: 'attention', done: 'done', closed: 'ended', stopped: 'ended' };
/** The pill tone of a status: a thread closed as finished has the done mark, any other close is muted.
 * @param {string | undefined} key
 * @param {ThreadStatus["closed"]} [closed] */
export const statusTone = (key, closed) => key === 'closed' && closed?.reason === 'finished' ? 'done' : TONES[key ?? ''];
/** Status groups in the fixed order of `STATUS_GROUPS`; a label that is none of them comes last.
 * @param {Map<string, unknown>} grouped */
export function statusGroupOrder(grouped) {
  const rank = (/** @type {string} */ label) => (STATUS_GROUPS.indexOf(label) + 1 || STATUS_GROUPS.length + 1);
  return [...grouped.keys()].sort((left, right) => rank(left) - rank(right));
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
 * @param {ThreadSummary} owner
 * @returns {{ description: string, status: string, statusKey?: string, detail: string, action: ThreadStatus["action"], statusContext?: string, closed?: ThreadStatus["closed"] }} */
export function threadListPresentation(row, node, owner) {
  const kind = row.object?.kind;
  const candidates = row.parentId
    ? [node.handoff]
    : [node.handoff, owner.brief, owner.summary];
  const description = candidates.map((value) => descriptionLine(value, row.title)).find(Boolean) ?? '';
  // An open execution question for the viewer, or team work naming the action it needs
  // (e.g. "Connect a coding subscription"), is shown as it is worded.
  const teamWorkAction = !row.parentId && row.state === 'Needs you' && owner.teamWork.attention.waitingFor?.actionRequired;
  // The server's status (`team_work/status.rs`) names root threads' state, reason and action. An older
  // server sends none: the label then comes from the attention's stage and state.
  const server = row.parentId ? undefined : owner.teamWork?.attention?.status;
  if (server) {
    const names = (server.waitingOn?.members ?? [server.waitingOn]).map(person => person?.name).filter(Boolean);
    const waitingLabel = names.length ? `Waiting on ${names.join(', ')}` : server.label;
    const context = owner.teamWork.attention.waitingFor?.message || server.detail;
    return { description, status: server.label, statusKey: server.key, detail: server.detail === server.label ? '' : server.detail ?? '', action: server.action ?? null,
      ...(server.key === 'waiting' ? { statusContext: [waitingLabel, context].filter(Boolean).join(' · ') } : {}), ...(server.closed ? { closed: server.closed } : {}) };
  }
  return { description, status: statusLabel(row, owner, kind, teamWorkAction), statusKey: undefined, detail: '', action: null };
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
  if (row.state === 'Needs you') {
    if (kind || ['prototype', 'review'].includes(owner.phase)) return 'Review needed';
    return row.stage === 'Waiting for your message' || owner.phase === 'discovery' ? 'Reply' : 'Needs you';
  }
  if (row.state === 'Working') return 'In progress';
  // The server's state key (`workspace::state_key`) says how the work ended; no stage text is matched.
  // An older server sends none: a Done state then reads Done.
  const key = owner.teamWork?.attention?.key;
  // Closed replaced Stopped (decision 3b0dca1d); an older server still sends `stopped`.
  if (key === 'stopped') return 'Closed';
  return key === 'done' || row.state === 'Done' ? 'Done' : 'Open';

}
