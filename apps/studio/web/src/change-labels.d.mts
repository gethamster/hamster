export type ChangeState = 'available' | 'pending' | 'approved' | 'merging' | 'merged' | 'held' | 'closed' | 'draft';
export const changeLabels: Record<ChangeState, string>;
