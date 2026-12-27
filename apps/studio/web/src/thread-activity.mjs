import { workSummaryText } from './work-summary-text.mjs';
import { threadListPresentation } from './thread-list-presentation.mjs';

export const THREAD_ACTIVITY_FRESHNESS_MS = 15_000;

const labels = {
  starting: 'Starting…',
  machine: 'Waiting for a free machine',
  asleep: 'Paused',
  queued: 'Queued',
  unknown: 'Activity unavailable',
  stale: 'Status may be out of date',
};

const outcomeLabels = {
  completed: 'Execution complete',
  stopped: 'Execution stopped',
  failed: 'Execution failed',
  merged: 'Merged',
  cancelled: 'Execution cancelled',
};

const waitingLabels = {
  failed_turn: 'Execution needs attention',
  blocked: 'Execution needs attention',
  exhausted: 'Execution needs attention',
  question: 'Waiting for an answer',
  ready: 'Waiting for a message',
  waiting: 'Waiting for a message',
  knowledge_acceptance: 'Review needed',
  coding_subscription: 'Waiting for a coding subscription',
};

const nonWaitingStages = new Set([
  'Execution in progress', 'In progress', 'No action needed', 'Released', ...Object.values(outcomeLabels),
]);

function executionKey(execution) {
  return execution ? JSON.stringify([execution.conversationId, execution.sessionId, execution.retryId, execution.generation]) : null;
}

function activityLabel(activity, work, presentation) {
  const summary = workSummaryText(work).headline;
  const status = presentation && threadListPresentation(presentation.row, presentation.node, presentation.owner).status;
  if (activity?.kind === 'terminal' && outcomeLabels[activity.reason]) {
    return summary && [outcomeLabels[activity.reason], outcomeLabels.merged].includes(work?.attention?.stage)
      ? summary : outcomeLabels[activity.reason];
  }
  if (activity?.kind === 'starting' && activity.reason === 'machine') return labels.machine;
  if (['starting', 'asleep', 'queued'].includes(activity?.kind)) return labels[activity.kind];
  if (activity?.kind === 'waiting') {
    const stage = work?.attention?.stage || presentation?.owner?.teamWork?.attention?.stage;
    if (!stage || nonWaitingStages.has(stage)) return waitingLabels[activity.reason] || waitingLabels.waiting;
    return summary || stage;
  }
  return summary || status || labels.unknown;
}

/**
 * Pass the returned state back for this thread only. response describes the latest refresh
 * attempt; receivedAt is the wall-clock time (Date.now(), which advances across sleep) of its
 * successful response in this page, or null before the first success. A pending refresh keeps the
 * preceding response. Failure sets failed (including network errors).
 * Staleness is decided by the observation, never by an event: it is out of date when its response
 * is older than THREAD_ACTIVITY_FRESHNESS_MS by now, when the latest refresh failed, or when a newer
 * observation contradicts it. A wake only starts a read; re-read with a new now on expiry or wake.
 * No activity to report (no delegated work, a viewer without source access, or nothing ever read)
 * returns an empty label: there is nothing to show, so nothing can be out of date. A thread whose
 * activity was read before and is now missing (for example, gone from the list) keeps its last label
 * as out of date.
 */
/** Delegated work that ended and no longer moves: its timeline's last line already says how it ended, so no status shows. */
export const workEnded = (work, animate) => work?.attention?.state === 'Done' && !animate;

export function readThreadActivity({ activity, work, presentation, response, now }, previous) {
  let state = previous ?? { lastKnown: null, terminalByExecution: {} };
  if (activity?.kind === 'none' || activity?.kind === 'restricted' || (!activity && !state.lastKnown)) return { animate: false, label: '', state };
  const successful = !response.failed && !(response.status >= 400) && response.receivedAt != null;
  const freshResponse = successful && response.receivedAt <= now && now - response.receivedAt < THREAD_ACTIVITY_FRESHNESS_MS;

  const observedAt = Date.parse(activity?.observedAt);
  const key = executionKey(activity?.execution);
  const previousTerminal = key && state.terminalByExecution[key];
  if (successful && activity?.kind === 'terminal' && key && Number.isFinite(observedAt)
    && (!previousTerminal || observedAt >= previousTerminal.observedAt)) {
    state = {
      ...state,
      terminalByExecution: {
        ...state.terminalByExecution,
        [key]: { observedAt, label: activityLabel(activity, work, presentation) },
      },
    };
  }
  const terminal = key && state.terminalByExecution[key];
  const known = ['active', 'starting', 'waiting', 'asleep', 'queued', 'terminal'].includes(activity?.kind);
  const newer = !state.lastKnown || observedAt >= state.lastKnown.observedAt;
  if (successful && known && Number.isFinite(observedAt)
    && (newer || (terminal && state.lastKnown?.execution === key))) {
    const label = terminal?.label || activityLabel(activity, work, presentation);
    state = {
      lastKnown: { kind: terminal ? 'terminal' : activity.kind, execution: key, observedAt: Math.max(observedAt, state.lastKnown?.observedAt ?? observedAt), label },
      terminalByExecution: state.terminalByExecution,
    };
  }

  const current = state.lastKnown;
  // "Out of date" means the status could not be refreshed. A fresh read that cannot confirm the
  // execution is current, so it says what it read (without animation), not that it is stale.
  const refreshed = freshResponse && Number.isFinite(observedAt) && newer;
  if (refreshed && !known) return { animate: false, label: activityLabel(activity, work, presentation), state };
  const fresh = refreshed && known;
  const label = current?.label || activityLabel(activity, work, presentation);
  return {
    animate: Boolean(fresh && key && current?.execution === key && ['active', 'starting'].includes(current.kind)),
    label: fresh ? label : `${label} · ${labels.stale}`,
    state,
  };
}
