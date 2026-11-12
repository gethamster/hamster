import type { ConversationNode, ConversationRow, ThreadSummary, TeamWorkStatus } from './thread-shapes';

export type ThreadActivityKind = 'active' | 'starting' | 'waiting' | 'asleep' | 'queued' | 'terminal' | 'unknown';
export type ThreadActivityExecution = {
  conversationId: string | null;
  sessionId: string | null;
  retryId: string | null;
  generation: number | null;
};
export type ThreadActivity = {
  kind: ThreadActivityKind;
  reason: string;
  execution: ThreadActivityExecution | null;
  observedAt: string;
};
export type ThreadActivityReaderState = {
  lastKnown: { kind: ThreadActivityKind; execution: string | null; observedAt: number; label: string } | null;
  terminalByExecution: Record<string, { observedAt: number; label: string }>;
};
export type ThreadActivityReaderInput = {
  activity: ThreadActivity | null | undefined;
  work?: Partial<TeamWorkStatus> | null;
  presentation?: { row: ConversationRow; node: ConversationNode; owner: ThreadSummary };
  /** Latest refresh attempt. A pending attempt retains the preceding response. */
  response: { receivedAt: number | null; failed?: boolean; status?: number };
  /** Browser milliseconds: reset on mount/wake, retaining this thread's reader state. */
  freshSince: number;
  /** Browser milliseconds: rerender on freshness expiry, not only on network responses. */
  now: number;
};
export const THREAD_ACTIVITY_FRESHNESS_MS: number;
/** Pure reader: pass state back per thread; only a fresh post-mount/wake success can animate. */
export function readThreadActivity(input: ThreadActivityReaderInput, previous?: ThreadActivityReaderState): {
  animate: boolean;
  label: string;
  state: ThreadActivityReaderState;
};
