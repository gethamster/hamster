import test from 'node:test';
import assert from 'node:assert/strict';
import { workSummaryText, workspaceLine } from './work-summary-text.mjs';
const hint = 'Build broke. An authorized teammate can retry it.';
const failed = { state: 'failed', progress: 'Build broke.', attention: { stage: 'Execution failed', state: 'x', waitingFor: { kind: 'failed', message: hint, actionRequired: false } } };
test('failed work shows the server recovery hint once', () => {
  assert.deepEqual(workSummaryText(failed), { headline: 'Execution failed', detail: hint });
});
test('other work keeps stage and progress', () => {
  const working = { state: 'running', progress: 'Editing', attention: { stage: 'Working', state: 'x', waitingFor: null } };
  assert.deepEqual(workSummaryText(working), { headline: 'Working · Editing', detail: null });
});
test('the workspace line follows its phase, and a preview hold is not shown as pausing', () => {
  assert.equal(workspaceLine({ phase: 'active' }), 'Workspace available');
  assert.equal(workspaceLine({ phase: 'suspending' }), 'Saving draft and pausing workspace…');
  assert.equal(workspaceLine({ phase: 'suspended' }), 'Workspace paused · private draft saved');
  // The runtime reports suspending before Studio holds it for an open preview.
  assert.equal(workspaceLine({ phase: 'suspending', previewHeld: true }), 'Preview open · pausing once it is idle');
  assert.equal(workspaceLine({ phase: 'active', previewHeld: true }), 'Preview open · pausing once it is idle');
  assert.equal(workspaceLine(null), null);
});
