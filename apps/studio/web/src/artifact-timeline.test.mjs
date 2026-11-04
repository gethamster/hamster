import test from 'node:test';
import assert from 'node:assert/strict';
import { artifactTimeline } from './artifact-timeline.mjs';

const messages = [
  { author: 'You', text: 'Build a calculator' },
  { author: 'System · demo', text: 'Brief agreed. Open Prototype to try the sample.' },
  { author: 'System · demo', text: 'Prototype ready. Try it, leave feedback, or review the release.' },
  { author: 'System · demo', text: 'Feedback saved for the next version. The sample records your request; its behavior is unchanged.', sourceId: 'other' },
  { author: 'You', text: 'Feedback saved for the next version.' },
  { author: 'System · demo', text: 'Feedback saved for the next version. The sample records your request; its behavior is unchanged.' },
];
const artifacts = [
  { id: 'brief', kind: 'brief', title: 'Agreed brief', revision: 0 },
  { id: 'criteria', kind: 'criteria', title: 'Acceptance criteria', revision: 0 },
  { id: 'plan', kind: 'plan', title: 'Delivery plan', revision: 0 },
  { id: 'implementation-1', kind: 'implementation', title: 'Implementation · v1', revision: 1 },
  { id: 'evidence-1', kind: 'evidence', title: 'Test evidence · v1', revision: 1 },
  { id: 'implementation-2', kind: 'implementation', title: 'Implementation · v2', revision: 2 },
  { id: 'custom', kind: 'custom', title: 'My notes', revision: 2 },
];
test('links existing artifacts to their creation messages in revision order', () => {
  const result = artifactTimeline(messages, artifacts);
  // Brief, criteria and plan are retired types: saved ones no longer attach to a milestone.
  assert.deepEqual(result[1], []);
  assert.deepEqual(result[2].map(a => a.id), ['implementation-1', 'evidence-1']);
  assert.deepEqual(result[5].map(a => a.id), ['implementation-2']);
  assert.deepEqual(result[0], []);
  assert.deepEqual(result[3], []);
  assert.deepEqual(result[4], []);
});
test('never invents artifacts when the historical records are missing', () => {
  assert.deepEqual(artifactTimeline(messages, []), messages.map(() => []));
  assert.deepEqual(artifactTimeline([], artifacts), []);
});
test('shows an artifact once even if a milestone is duplicated', () => {
  const result = artifactTimeline([messages[1], messages[1], messages[2], messages[2]], artifacts);
  assert.deepEqual(result[1], []);
  assert.deepEqual(result[3], []);
});
