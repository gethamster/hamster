// Workspace organization is independent of artifact conversation ownership.
export const threadKind = thread => thread.threadKind === undefined ? 'work' : thread.threadKind;
export const parentThreadIds = thread => thread.parentThreadIds !== undefined
  ? thread.parentThreadIds : thread.parentThreadId == null ? [] : [thread.parentThreadId];
// A generic back action must not arbitrarily choose among multiple memberships.
export const parentThreadId = thread => parentThreadIds(thread).length === 1 ? parentThreadIds(thread)[0] : null;
