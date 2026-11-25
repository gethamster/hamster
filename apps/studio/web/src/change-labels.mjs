// A Source change's state in Studio's words: Releases' change review and the MCP Apps thread card both show these.
export const changeLabels = {
  available: 'Changes available', pending: 'Awaiting approval', approved: 'Approved', merging: 'Merging',
  merged: 'Merged', held: 'Needs attention', closed: 'Closed', draft: 'Draft', rejected: 'Rejected',
};

// The dot beside a change's state (StatusPill): waiting on a person, stuck, landed or ended. The thread page and
// Releases share it, so a change reads the same in both.
export const changeTones = {
  available: 'waiting', pending: 'waiting', approved: 'waiting', merging: 'waiting', draft: 'waiting',
  held: 'attention', merged: 'done', rejected: 'ended', closed: 'ended',
};
