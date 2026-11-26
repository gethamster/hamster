import assert from 'node:assert/strict';
import test from 'node:test';
import { followGroups, followKind, relevance, relevantFollows } from './follows.mjs';

const doc = (path, type, title, appliesTo = []) => ({ path, type, title, appliesTo, fileId: path });

test('kind comes from the type, then the folder', () => {
  assert.equal(followKind(doc('decisions/x.md', 'decision', 'X')), 'decision');
  assert.equal(followKind(doc('vocabulary/plan.md', null, 'Plan')), 'term');
  assert.equal(followKind(doc('notes/lessons/y.md', 'note', 'Y')), 'lesson');
  assert.equal(followKind(doc('features/z.md', 'feature', 'Z')), 'other');
});

test('groups follow kind order and put the most relevant first', () => {
  const context = { title: 'Slack ambient engagement in shadow mode', areas: ['slack-bots'] };
  const groups = followGroups([
    doc('decisions/a-media.md', 'decision', 'Media lives on threads', ['media']),
    doc('decisions/b-shadow.md', 'decision', 'Ambient engagement starts in shadow mode', []),
    doc('decisions/c-slack.md', 'decision', 'Bots answer in the thread', ['slack-bots']),
    doc('vocabulary/plan.md', null, 'Plan'),
    doc('scopes/s.md', 'scope', 'Cooldown'),
  ], context);
  assert.deepEqual(groups.map(group => group.label), ['Decisions', 'Scopes', 'Terms']);
  assert.deepEqual(groups[0].items.map(item => item.path), ['decisions/c-slack.md', 'decisions/b-shadow.md', 'decisions/a-media.md']);
  assert.ok(relevance(groups[0].items[0], context) > relevance(groups[0].items[1], context));
});

test('the thread\'s areas come from its documents\' front matter', async () => {
  const { threadAreas } = await import('./follows.mjs');
  assert.deepEqual(threadAreas(['---\nsupabuild:\n  applies_to: [slack-bots, "media"]\n---\n', 'no front matter', null]), ['slack-bots', 'media']);
});

test('the panel lists only the few followed documents that relate to the thread', () => {
  const context = { title: 'Chief failures say what went wrong', areas: ['chief'] };
  const records = [
    doc('decisions/a-git.md', 'decision', 'Members get Git access to Our Git', ['our-git']),
    doc('decisions/b-composer.md', 'decision', 'The composer is a comment box', ['thread-page']),
    doc('decisions/c-retry.md', 'decision', 'A failed turn can be retried', ['chief']),
    doc('scopes/d-chief.md', 'scope', 'Chief failures', ['chief']),
    doc('decisions/e-stream.md', 'decision', 'Turns stream progress', ['chief']),
    doc('notes/lessons/f.md', 'note', 'Chief went silent', []),
    doc('decisions/g-title.md', 'decision', 'Errors say what went wrong', []),
  ];
  assert.deepEqual(relevantFollows(records, context).map(record => record.path), ['scopes/d-chief.md', 'decisions/c-retry.md', 'decisions/e-stream.md']);
  assert.deepEqual(relevantFollows(records, context, 10).map(record => record.path),
    ['scopes/d-chief.md', 'decisions/c-retry.md', 'decisions/e-stream.md', 'decisions/g-title.md', 'notes/lessons/f.md']);
  assert.deepEqual(relevantFollows(records.slice(0, 2), context), [], 'Guidance that relates to nothing the thread did is left out');
});
