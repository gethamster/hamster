export function applyOptimisticThreadClosure<T extends { teamWork?: { attention?: any } }>(
  thread: T,
  action: "close" | "reopen",
  payload?: { reason?: string; note?: string | null },
  actor?: { id?: string; name?: string },
): T;

export function applyOptimisticChangeAction<T extends { state: string; canApprove?: boolean; canReview?: boolean; canReject?: boolean }>(
  change: T,
  action: "review" | "approve" | "reject",
): T;

export function applyOptimisticDecision<T extends { state: string }>(
  view: T,
  decision: "approve" | "decline",
): T;
