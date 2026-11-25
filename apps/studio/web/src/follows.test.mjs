import assert from 'node:assert/strict';
import test from 'node:test';
import { FOLLOWS_SHOWN, followGroups, followKind, followSummary, relevance } from './follows.mjs';

const doc = (path, type, title, appliesTo = []) => ({ path, type, title, appliesTo, fileId: path });

test('kind comes from the type, then the folder', () => {
  assert.equal(followKind(doc('decisions/x.md', 'decision', 'X')), 'decision');
  assert.equal(followKind(doc('vocabulary/plan.md', null, 'Plan')), 'term');
  assert.equal(followKind(doc('notes/lessons/y.md', 'note', 'Y')), 'lesson');
  assert.equal(followKind(doc('features/z.md', 'feature', 'Z')), 'other');
});

test('the summary counts every document and names the kinds it holds', () => {
  const records = [doc('decisions/a.md', 'decision', 'A'), doc('decisions/b.md', 'decision', 'B'), doc('scopes/c.md', 'scope', 'C')];
  assert.equal(followSummary(records), '3 decisions and scopes');
  assert.equal(followSummary([...records, doc('vocabulary/t.md', null, 'T')]), '4 decisions, scopes and terms');
  assert.equal(followSummary([doc('vocabulary/t.md', null, 'T')]), '1 term');
  assert.equal(followSummary([]), '');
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
  assert.equal(FOLLOWS_SHOWN, 3);
});

test('the thread\'s areas come from its documents\' front matter', async () => {
  const { threadAreas } = await import('./follows.mjs');
  assert.deepEqual(threadAreas(['---\nsupabuild:\n  applies_to: [slack-bots, "media"]\n---\n', 'no front matter', null]), ['slack-bots', 'media']);
});
