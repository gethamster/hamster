import test from 'node:test';
import assert from 'node:assert/strict';
import { mergeJoins, timelineEvents } from './thread-timeline.mjs';
import { foldRuns, foldSummary } from './timeline-fold.mjs';

// Foundry, 24 November 2026: Edwin's "Slack ambient engagement" thread (cfe07b07). Every change
// had a raised line and a merged or rejected line, each result its own line, and the join its
// own line, so the proposal, its acceptance and the shared image were lost among them.
const change = (id, branch, subject, raisedAt, state, at, extra = {}) => ({
  id: `submission:${id}`, repository: 'gethamster/oss-system', branch, subject, raisedAt, state, requestedBy: 'Edwin Chow', headSha: `${id}0000`, ...extra,
  ...(state === 'merged' ? { approvedBy: 'Edwin Chow', approvedAt: at } : state === 'rejected' ? { rejectedBy: 'Edwin Chow', rejectedAt: at } : { updatedAt: at }),
});
const note = (type, title) => `---\ntype: ${type}\ntitle: ${title}\n---\n`;
const edwin = {
  id: 'cfe07b07', projectId: 'p', title: 'Slack ambient engagement', members: [],
  localSessions: [{ memberId: 'ed', name: 'Edwin Chow', repository: 'gethamster/oss-system', branch: 'chowed/rabbitfish', at: '2026-11-23T21:40:14Z' }],
  teamWork: { sourceChanges: [
    change('7d1a1116', 'feat/studio-slack-ambient-shadow', 'feat(studio): log Slack ambient decisions in trial mode', '2026-11-23T05:58:45Z', 'rejected', '2026-11-23T18:37:04Z'),
    change('23c857c8', 'feat/model-broker-typesafe', 'feat(model-broker): decision calls go through the broker', '2026-11-23T06:56:41Z', 'merged', '2026-11-23T06:56:50Z'),
    change('8f33a543', 'feat/studio-slack-ambient-post', 'feat(studio): every channel takes part', '2026-11-23T18:09:16Z', 'merged', '2026-11-23T18:12:26Z'),
    change('ea6eb895', 'feat/studio-slack-bot-engagement', 'feat(studio): Jev decisions through the broker', '2026-11-23T18:09:22Z', 'merged', '2026-11-23T18:13:19Z'),
    change('9c0ecab2', 'feat/slack-ambient-modes', 'feat(chat): per-channel ambient modes', '2026-11-23T20:27:22Z', 'merged', '2026-11-23T20:31:52Z'),
    change('48fd2750', 'chowed/rabbitfish', 'feat(model-broker): Jev decision calls go through OpenRouter', '2026-11-23T21:43:08Z', 'held', '2026-11-24T00:05:10Z'),
    change('7ee7aeeb', 'chowed/cooldown-ambient', 'feat(studio): per-channel cooldown', '2026-11-24T00:01:46Z', 'merged', '2026-11-24T01:12:56Z'),
  ] },
  records: { artifacts: [
    { id: 'f', fileId: 'f', title: 'Slack and Teams bots', path: 'features/slack.md', content: note('feature', 'Slack and Teams bots'), publishedAt: '2026-11-23T20:21:44Z', publishedBy: 'Edwin Chow' },
    { id: 'r1', fileId: 'r1', title: 'Jev decision calls through OpenRouter', path: 'results/jev-openrouter.md', content: note('result', 'Jev decision calls through OpenRouter'), publishedAt: '2026-11-23T21:43:23Z', publishedBy: 'Edwin Chow' },
    { id: 'r2', fileId: 'r2', title: 'Credit-gated (chowed/rabbitfish)', path: 'results/jev-gate.md', content: note('result', 'Credit-gated'), publishedAt: '2026-11-23T23:06:56Z', publishedBy: 'Edwin Chow' },
    { id: 'd', fileId: 'd', title: 'Jev through own broker', path: 'decisions/own-broker.md', content: note('decision', 'Jev through own broker'), publishedAt: '2026-11-24T01:06:08Z', publishedBy: 'Edwin Chow', acceptedAt: '2026-11-24T01:12:56Z', acceptedBy: 'Edwin Chow' },
  ] },
};

test('each change is one line at its latest event, saying how it ended', () => {
  const lines = timelineEvents(edwin).filter(event => event.kind === 'change');
  assert.deepEqual(lines.map(line => [line.text, line.status, line.at, line.since !== null]), [
    ['Edwin Chow merged', null, '2026-11-23T06:56:50Z', true],
    ['Edwin Chow merged', null, '2026-11-23T18:12:26Z', true],
    ['Edwin Chow merged', null, '2026-11-23T18:13:19Z', true],
    ['Edwin Chow dropped', null, '2026-11-23T18:37:04Z', true],
    ['Edwin Chow merged', null, '2026-11-23T20:31:52Z', true],
    ['Edwin Chow', 'Awaiting review · conflicts with its base', '2026-11-24T00:05:10Z', true],
    ['Edwin Chow merged', null, '2026-11-24T01:12:56Z', true],
  ]);
  assert.ok(lines.every(line => line.system));
});

test('result notes ride on the change they name or their author raised last', () => {
  const events = timelineEvents(edwin);
  assert.ok(!events.some(event => event.result), 'no result has its own line');
  const held = events.find(event => event.key === 'change:submission:48fd2750');
  assert.deepEqual(held.results.map(result => result.title), ['Jev decision calls through OpenRouter', 'Credit-gated (chowed/rabbitfish)']);
  // A result about no change stays a line.
  const alone = timelineEvents({ ...edwin, teamWork: null }).filter(event => event.result);
  assert.equal(alone.length, 2);
});

test('a join is its own line at once, not merged into the person\'s first action', () => {
  const { events } = mergeJoins(timelineEvents(edwin), []);
  const joins = events.filter(event => event.join);
  assert.equal(joins.length, 1);
  assert.equal(joins[0].text, 'Edwin Chow joined from a local session on gethamster/oss-system chowed/rabbitfish');
  assert.ok(!events.some(event => !event.join && event.joined));
  const said = mergeJoins(timelineEvents(edwin), [{ id: 'm', author: 'Edwin Chow', at: '2026-11-23T21:41:00Z', metadata: null }]);
  assert.equal(said.messages[0].metadata, null);
});

test('four or more system lines between full-size items fold into one summary', () => {
  const now = new Date('2026-11-24T02:00:00Z');
  const events = mergeJoins(timelineEvents(edwin), []).events;
  const items = foldRuns(events.map(event => ({ event, at: event.at })));
  const folds = items.filter(item => item.fold);
  // Changes through the feature note fold; the proposal, its acceptance and what follows do not.
  assert.equal(folds.length, 1);
  assert.equal(folds[0].fold.entries.length, 8); // the join is one of them
  assert.match(foldSummary(folds[0].fold.entries.map(entry => entry.event), now), /^Edwin Chow: 4 changes merged, 1 dropped, 1 awaiting review, 2 results, 1 note, 1 join · /);
  // Three in a row stay as they are.
  assert.equal(foldRuns(events.slice(0, 3).map(event => ({ event }))).filter(item => item.fold).length, 0);
});

test('a fold counts the nudges it holds', () => {
  const at = '2026-11-24T10:00:00Z';
  const events = [{ entry: 'participant_added', actor: 'Ana Ruiz', at }, { entry: 'nudge', actor: 'Ana Ruiz', at }, { entry: 'nudge', actor: 'Ana Ruiz', at }];
  assert.match(foldSummary(events, new Date('2026-11-24T12:00:00Z')), /^Ana Ruiz: 1 person added, 2 nudges · /);
});

test('an overlap entry is a full line that names the other thread', () => {
  const thread = { id: 't', conversation: [{ entryId: 'o1', kind: 'overlap', at: '2026-11-30T01:24:46Z', by: null,
    summary: 'This thread overlaps “Every knowledge document links to the thread it came from”: the people on both threads were told, so they can work together or drop one',
    data: { threadId: '87f57d51', title: 'Every knowledge document links to the thread it came from' } }] };
  const line = timelineEvents(thread).find(event => event.entry === 'overlap');
  assert.ok(line, 'shown');
  assert.ok(!line.system);
  assert.match(line.text, /overlaps “Every knowledge document links/);
  assert.equal(line.href, null, 'a malformed id gets no link');
  const linked = timelineEvents({ ...thread, conversation: [{ ...thread.conversation[0], data: { threadId: '87f57d51-3097-40ec-b2ed-4a32aaa4006a' } }] });
  assert.equal(linked.find(event => event.entry === 'overlap').href, '#thread=87f57d51-3097-40ec-b2ed-4a32aaa4006a');
});

test('a fold counts closed changes separately from awaiting review', () => {
  const at = '2026-12-10T10:00:00Z';
  const now = new Date('2026-12-10T12:00:00Z');
  const closedOnly = [{ kind: 'change', state: 'closed', actor: 'Sam Chen', at }];
  assert.match(foldSummary(closedOnly, now), /^Sam Chen: 1 change closed · /);
  const mixed = [
    { kind: 'change', state: 'merged', actor: 'Alex Rivera', at },
    { kind: 'change', state: 'closed', actor: 'Sam Chen', at },
    { kind: 'change', state: 'pending', actor: 'Sam Chen', at },
  ];
  assert.match(foldSummary(mixed, now), /^Alex Rivera and Sam Chen: 1 change merged, 1 closed, 1 awaiting review · /);
});

test('consecutive overlaps share one line with the same links on the page and the MCP card', () => {
  const threadId = '87f57d51-3097-40ec-b2ed-4a32aaa4006a';
  const first = { kind: 'overlap', entryId: 'a', at: '2026-11-30T01:00:00Z', data: { threadId, title: 'Preview changes', matchedBy: 'scope' } };
  const last = { kind: 'overlap', entryId: 'b', at: '2026-11-30T04:00:00Z', data: { private: true, matchedBy: 'scope' } };
  const comment = { kind: 'comment', entryId: 'c', at: '2026-11-30T04:01:00Z' };
  const lone = { ...first, entryId: 'd', at: '2026-11-30T04:02:00Z', summary: 'One more notice' };
  const lines = timelineEvents({ conversation: [first, last, comment, lone] });
  assert.deepEqual(lines.map(line => line.text), ['Overlaps with 2 threads in the same code', lone.summary]);
  assert.equal(lines[0].key, 'entry:b');
  assert.deepEqual(lines[0].overlaps, [{ title: first.data.title, href: `#thread=${threadId}` }, { title: 'Private thread', href: null }]);
  const grouped = { ...last, summary: lines[0].text, data: {}, overlaps: [first.data, last.data] };
  assert.deepEqual(timelineEvents({ conversation: [grouped, lone] }), lines);
  assert.equal(timelineEvents({ conversation: [first, { ...last, data: { matchedBy: 'meaning' } }] })[0].text, 'Overlaps with 2 threads');
});

test('a fold counts a change that checks stop apart from one awaiting review', () => {
  const change = extra => ({ kind: 'change', actor: 'Sam Chen', at: '2026-12-25T10:00:00Z', state: 'pending', ...extra });
  assert.match(foldSummary([change(), change({ waitsForChecks: true })], new Date('2026-12-25T11:00:00Z')), /1 change awaiting review, 1 waiting for checks to pass/);
});
