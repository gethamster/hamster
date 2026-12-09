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
  /** Wall-clock milliseconds (Date.now()): rerender on freshness expiry and wake, not only on responses. */
  now: number;
};
export const THREAD_ACTIVITY_FRESHNESS_MS: number;
/** Delegated work that ended and no longer moves: its timeline's last line already says how it ended. */
export function workEnded(work: { attention?: { state?: string } | null } | null | undefined, animate: boolean): boolean;
/** Pure reader: pass state back per thread; only a successful response younger than the limit can animate. */
export function readThreadActivity(input: ThreadActivityReaderInput, previous?: ThreadActivityReaderState): {
  animate: boolean;
  label: string;
  state: ThreadActivityReaderState;
};
