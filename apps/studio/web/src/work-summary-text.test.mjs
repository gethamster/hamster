import test from 'node:test';
import assert from 'node:assert/strict';
import { workSummaryText } from './work-summary-text.mjs';
const hint = 'Build broke. An authorized teammate can retry it.';
const failed = { state: 'failed', progress: 'Build broke.', attention: { stage: 'Execution failed', state: 'x', waitingFor: { kind: 'failed', message: hint, actionRequired: false } } };
test('failed work shows the server recovery hint once', () => {
  assert.deepEqual(workSummaryText(failed), { headline: 'Execution failed', detail: hint });
});
test('other work keeps stage and progress', () => {
  const working = { state: 'running', progress: 'Editing', attention: { stage: 'Working', state: 'x', waitingFor: null } };
  assert.deepEqual(workSummaryText(working), { headline: 'Working · Editing', detail: null });
});
