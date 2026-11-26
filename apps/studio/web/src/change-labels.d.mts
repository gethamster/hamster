export type ChangeState = 'available' | 'pending' | 'approved' | 'merging' | 'merged' | 'held' | 'closed' | 'draft' | 'rejected';
export const changeLabels: Record<ChangeState, string>;
export const changeTones: Record<ChangeState, 'waiting' | 'done' | 'attention' | 'ended'>;
