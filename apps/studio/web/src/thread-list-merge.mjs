// @ts-check
/** @import { ThreadDetail, ThreadSummary } from "./thread-shapes" */
// A row renders statuses that change without bumping the thread's version: a summary's team
// work (`{ attention: { stage, state, waitingFor } }`) moves on its own, and a command's summary
// (`summaryOf`) carries the detail's version with the listed phase, stage and state. So a poll
// compares the whole summary, or an open page never sees work finish or a phase move.
/** @param {ThreadSummary} item */
const summaryKey = item => JSON.stringify(item);

/** Structural equality for JSON-serializable thread payloads so unchanged polls keep the
 * previous object reference and avoid re-rendering Thread Detail or list rows.
 * @param {unknown} a
 * @param {unknown} b
 * @returns {boolean} */
function threadsEqual(a, b) {
  if (Object.is(a, b)) return true;
  if (a === null || b === null || typeof a !== 'object' || typeof b !== 'object') return false;
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) {
      if (!threadsEqual(a[i], b[i])) return false;
    }
    return true;
  }
  const left = /** @type {Record<string, unknown>} */ (a);
  const right = /** @type {Record<string, unknown>} */ (b);
  const keysA = Object.keys(left);
  const keysB = Object.keys(right);
  if (keysA.length !== keysB.length) return false;
  for (const key of keysA) {
    if (!Object.prototype.hasOwnProperty.call(right, key)) return false;
    if (!threadsEqual(left[key], right[key])) return false;
  }
  return true;
}

/** The thread to keep when a response arrives: the one the page holds unless the response is
 * newer, or at the same version with changed fields (e.g. `teamWork` or `phase` moving without
 * bumping `version`). When `version` and all fields match, return `previous` so React bails out.
 * @template {{ version: number }} T
 * @param {T} previous
 * @param {T} incoming */
export function newerThread(previous, incoming) {
  if (previous === incoming) return previous;
  if (previous.version > incoming.version) return previous;
  if (previous.version === incoming.version && threadsEqual(previous, incoming)) return previous;
  return incoming;
}

/** Only accepted response payloads count as fresh observations, never retained rows.
 * Pagination discards already loaded IDs instead of replacing them.
 * @param {ThreadSummary[]} previous
 * @param {ThreadSummary[]} incoming
 * @param {boolean} [append] */
export function acceptedThreadObservations(previous, incoming, append = false) {
  const held = new Map(previous.map(item => [item.id, item]));
  return incoming.filter(item => {
    const current = held.get(item.id);
    return !current || (!append && item.version >= current.version);
  });
}

/** The thread list after a poll: the incoming threads, except one the page already holds at a
 * newer version, and the previous list itself when nothing changed (so nothing re-renders).
 * `createdSince` names threads this page created after the poll was issued: the poll's snapshot
 * predates them, so their absence from it is not a removal and they stay at the top.
 * @param {ThreadSummary[]} previous
 * @param {ThreadSummary[]} incoming
 * @param {string[]} [createdSince] */
export function mergeThreadList(previous, incoming, createdSince = []) {
  const polled = incoming.map(item => {
    const current = previous.find(value => value.id === item.id);
    return current ? newerThread(current, item) : item;
  });
  const kept = previous.filter(item => createdSince.includes(item.id) && !incoming.some(value => value.id === item.id));
  const next = kept.length ? [...kept, ...polled] : polled;
  const unchanged = next.length === previous.length
    && next.every((item, index) => summaryKey(item) === summaryKey(previous[index]));
  return unchanged ? previous : next;
}

/** A thread's detail (a command's or a create's response) as the list's summary of it, which the
 * next list poll replaces. Its statuses (stage, state, phase and team work) stay the listed ones,
 * read from stored state as every row's are, so a command does not change its row's status until
 * the list says so; a thread not listed yet takes them from its detail.
 * @param {ThreadDetail} detail
 * @param {ThreadSummary} [listed]
 * @returns {ThreadSummary} */
export function summaryOf(detail, listed) {
  const { id, orgId, projectId, project, version, runId, title, summary, brief, revision, pinned, viewerId } = detail;
  return {
    id, orgId, projectId, project, version, runId, title, summary, brief, revision, pinned, viewerId,
    phase: listed ? listed.phase : detail.phase,
    stage: listed ? listed.stage : detail.stage,
    state: listed ? listed.state : detail.state,
    teamWork: listed ? listed.teamWork : detail.teamWork ? { attention: detail.teamWork.attention, ...(detail.teamWork.activity === undefined ? {} : { activity: detail.teamWork.activity }) } : { attention: { stage: detail.stage, state: detail.state, waitingFor: null } },
    creatorId: listed?.creatorId ?? null,
    creator: listed?.creator ?? detail.members.find(member => member.role === 'owner')?.name ?? null,
    ...(listed?.updatedAt === undefined ? {} : { updatedAt: listed.updatedAt }),
    lastMessage: detail.messages.at(-1) ?? null,
    discussions: detail.discussions.map(({ id, ownerId, parentId, title, handoff, pinned, messages }) =>
      ({ id, ownerId, parentId, title, handoff, pinned, lastMessage: messages.at(-1) ?? null })),
    records: {
      artifacts: detail.records.artifacts.map(({ id, documentId, threadId, kind, title, path, status, reviews, pinned, revision, version }) =>
        ({ id, documentId, threadId, kind, title, path, status, reviews, pinned, revision, version })),
      prototypes: detail.records.prototypes.map(({ id, threadId, revision, versionId, brief }) => ({ id, threadId, revision, versionId, brief })),
    },
  };
}
