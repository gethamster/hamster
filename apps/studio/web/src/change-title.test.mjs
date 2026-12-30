import test from 'node:test';
import assert from 'node:assert/strict';
import { changeDescription, changeTitle, plainLines, plainText, releaseTitle } from './change-title.mjs';
import { threadChanges } from './thread-artifacts.mjs';
import { timelineEvents } from './thread-timeline.mjs';

// Max, 25 November 2026: two changes on one thread both read as the thread's name in Releases.
test('Releases names each change by its own title, with its thread as context', () => {
  assert.deepEqual(releaseTitle({ title: 'Ask before raising', threadTitle: 'Studio UI on shadcn components' }),
    { title: 'Ask before raising', thread: 'Studio UI on shadcn components' });
  // A change named only by its thread does not repeat it.
  assert.deepEqual(releaseTitle({ title: 'Studio UI on shadcn components', threadTitle: 'Studio UI on shadcn components' }),
    { title: 'Studio UI on shadcn components', thread: null });
  assert.deepEqual(releaseTitle({ title: 'Imported source' }), { title: 'Imported source', thread: null });
});

test('a change shows its own description on the thread and its timeline, or none', () => {
  assert.equal(changeDescription({ description: '  What changed.\n\nWhy. ' }), 'What changed.\n\nWhy.');
  assert.equal(changeDescription({ description: ' ' }), null);
  assert.equal(changeDescription({}), null);
  const sourceChanges = [
    { id: 'submission:a', state: 'pending', subject: 'Show the change title', description: 'Titles in Releases.', branch: 'max/titles', sourceBranch: 'max/titles', raisedAt: '2026-11-25T01:00:00Z', updatedAt: '2026-11-25T01:00:00Z' },
    { id: 'submission:b', state: 'pending', subject: 'Describe each change', branch: 'max/descriptions', sourceBranch: 'max/descriptions', raisedAt: '2026-11-25T02:00:00Z', updatedAt: '2026-11-25T02:00:00Z' },
  ];
  const thread = { id: 't', projectId: 'p', title: 'One thread', members: [], records: { artifacts: [] }, teamWork: { sourceChanges } };
  assert.deepEqual(threadChanges(thread).map(change => [change.title, change.description]),
    [['Show the change title', 'Titles in Releases.'], ['Describe each change', null]]);
  const lines = timelineEvents(thread).filter(event => event.kind === 'change');
  assert.deepEqual(lines.map(line => [line.change, line.description]),
    [['Show the change title', 'Titles in Releases.'], ['Describe each change', null]]);
});

test('a list row reads a description as one line of plain text', () => {
  assert.equal(plainText('Adds **Save for later** and `count()`.\n\n- See [the cart](https://x.test/cart)'),
    'Adds Save for later and count(). See the cart');
  assert.equal(plainText('Set `NODE_ENV`, keep ~40 connections and drop ~~the _old_ file~~.'), 'Set NODE_ENV, keep ~40 connections and drop the old file.');
  assert.equal(plainText('Set APP__PORT, __never__ APP_PORT.'), 'Set APP__PORT, never APP_PORT.');
  assert.equal(plainText('Sort by `_id` in `__init__`, _never_ by `**kwargs`.'), 'Sort by _id in __init__, never by **kwargs.');
  assert.equal(plainText('\\` then **bold** and `_id` \uE00012\uE000'), '\\ then bold and _id \uE00012\uE000');
  assert.equal(plainText('- `- a` stays\n- See [`_id`](https://x.test)'), '- a stays See _id');
});

test('a description under a row keeps its lines as plain text', () => {
  assert.equal(plainLines('Adds **Save for later**.\n\nChecked with `npm test`.'), 'Adds Save for later.\nChecked with npm test.');
});

test('GitHub PRs use change.title when subject is absent, while Our Git still prefers branchTitle over change.title', () => {
  // GitHub PR identified by provider or id prefix uses change.title when subject is absent.
  assert.equal(
    changeTitle({ id: 'github:acme/app#170', provider: 'github', title: 'Add OAuth device sign-in', branch: 'alex/oauth-device' }, null, 'Thread title'),
    'Add OAuth device sign-in',
  );
  assert.equal(
    changeTitle({ id: 'github:acme/app#171', title: 'Rotate refresh tokens', branch: 'sam/rotate-tokens' }, null, 'Thread title'),
    'Rotate refresh tokens',
  );
  // Explicit subject still wins over title.
  assert.equal(
    changeTitle({ id: 'github:acme/app#172', provider: 'github', subject: 'Explicit subject', title: 'PR title', branch: 'sam/x' }, null, 'Thread title'),
    'Explicit subject',
  );
  // Our Git non-regression: without subject, branchTitle wins over change.title (which carries the thread title).
  assert.equal(
    changeTitle({ id: 'submission:abc', title: 'Thread title', branch: 'feat/retry-payments', sourceBranch: 'feat/retry-payments' }, null, 'Thread title'),
    'Retry payments',
  );
});
