// @ts-check

const CLOSURE_REASON_LABELS = {
  finished: "Finished",
  replaced: "Replaced",
  dropped: "Dropped",
};

/**
 * Applies an optimistic `close` or `reopen` mutation to a ThreadSummary or ThreadDetail
 * without clearing list ETags or mutating the original object.
 *
 * @template {{ teamWork?: { attention?: any } }} T
 * @param {T} thread
 * @param {"close" | "reopen"} action
 * @param {{ reason?: string; note?: string | null }} [payload]
 * @param {{ id?: string; name?: string }} [actor]
 * @returns {T}
 */
export function applyOptimisticThreadClosure(thread, action, payload = {}, actor = {}) {
  const existingTeamWork = thread.teamWork ?? {};
  const existingAttention = existingTeamWork.attention ?? { stage: "", state: "Open", waitingFor: null };
  if (action === "close") {
    const reason = /** @type {"finished" | "replaced" | "dropped"} */ (
      payload.reason === "replaced" || payload.reason === "dropped" ? payload.reason : "finished"
    );
    const detail = payload.note?.trim() || CLOSURE_REASON_LABELS[reason];
    return {
      ...thread,
      state: "Done",
      teamWork: {
        ...existingTeamWork,
        attention: {
          ...existingAttention,
          key: "closed",
          state: "Done",
          status: {
            key: "closed",
            label: reason === "finished" ? "Closed" : CLOSURE_REASON_LABELS[reason],
            detail,
            waitingOn: null,
            action: null,
            closed: {
              reason,
              note: payload.note?.trim() || null,
              by: actor.id ?? null,
              byName: actor.name ?? null,
              at: new Date().toISOString(),
            },
          },
        },
      },
    };
  }
  return {
    ...thread,
    state: "Open",
    teamWork: {
      ...existingTeamWork,
      attention: {
        ...existingAttention,
        key: "in_progress",
        state: "Open",
        status: {
          key: "in_progress",
          label: "In progress",
          detail: null,
          waitingOn: null,
          action: null,
          closed: null,
        },
      },
    },
  };
}

/**
 * Applies an optimistic review/approve/reject transition to a ReleaseChange.
 *
 * @template {{ state: string; canApprove?: boolean; canReview?: boolean; canReject?: boolean }} T
 * @param {T} change
 * @param {"review" | "approve" | "reject"} action
 * @returns {T}
 */
export function applyOptimisticChangeAction(change, action) {
  if (action === "approve") {
    return {
      ...change,
      state: "merged",
      canApprove: false,
      canReview: false,
      canReject: false,
    };
  }
  if (action === "review") {
    return {
      ...change,
      state: "pending",
      canReview: false,
    };
  }
  return {
    ...change,
    state: "rejected",
    canApprove: false,
    canReview: false,
    canReject: false,
  };
}

/**
 * Applies an optimistic approve/decline transition to a DecisionView.
 *
 * @template {{ state: string }} T
 * @param {T} view
 * @param {"approve" | "decline"} decision
 * @returns {T}
 */
export function applyOptimisticDecision(view, decision) {
  return {
    ...view,
    state: decision === "approve" ? "approved" : "declined",
  };
}
