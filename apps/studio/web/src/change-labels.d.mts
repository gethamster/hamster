export type ChangeState = 'available' | 'pending' | 'approved' | 'merging' | 'merged' | 'held' | 'closed' | 'draft' | 'rejected';
export const changeLabels: Record<ChangeState, string>;
export const changeTones: Record<ChangeState, 'waiting' | 'done' | 'attention' | 'ended'>;
/** What an open GitHub change waits for when only its checks stop the merge. */
export type ChecksWait = {
  state: 'failed' | 'pending'; label: string;
  /** The failed checks with their reasons; empty while checks run. */
  detail: string;
  /** The change's blocker. */
  message: string;
  /** The reader can approve and merge once the checks pass. */
  canApprove: boolean;
};
type Labeled = { state: string; checksWait?: ChecksWait | null };
export function changeLabel(change: Labeled): string;
export function changeTone(change: Labeled): 'waiting' | 'done' | 'attention' | 'ended' | null;
