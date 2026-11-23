import test from 'node:test';
import assert from 'node:assert/strict';
import { openingMessage, shownMessages, timelineEvents, timelinePlacements } from './thread-timeline.mjs';
import { sandboxStatus, sandboxSummary, shortenIds, paragraphs } from './sandbox-summary.mjs';
import { branchTitle, subjectTitle } from './change-title.mjs';

const members = [{ id: 'jh', name: 'Jeremiah Harvey', role: 'owner' }, { id: 'max', name: 'Max', role: 'member' }];
// Foundry, 22 November 2026: the thread Max annotated. Chief opened it, a delivery sandbox bound a
// checkout and paused, and four branches Jeremiah raised were merged.
const progress = 'gethamster/oss-system (repository ID b7aee483-5fff-4c8d-a441-552a65b39a80) is checked out on Delivery thread 8969c4dc-6277-44c4-8856-cf45e1119ec2 on branch threads/8969c4dc-6277-44c4-8856-cf45e1119ec2. Base branch main resolves to 68d0e372313a2ae5f3021a73a6cb3b3e3d951ef2, which is the commit the prepared correction sits on. The worktree is clean against it. No code, commit, test, build, configuration change or Source submission was made, and no prepared commit was applied.';
const work = {
  state: 'completed', progress, updatedAt: '2026-11-21T13:40:00Z',
  attention: { stage: 'Execution complete', state: 'Done', waitingFor: null },
  workspace: { phase: 'suspended', generation: 1, observedAt: '2026-11-21T13:45:00Z' },
  startImages: [{ sandboxId: 'sb-1', source: 'thread-image', reason: 'standard-image', dependencyPreparation: { status: 'installing_normally' }, at: '2026-11-21T13:18:00Z' }],
  results: [{ fileId: 'r1', at: '2026-11-21T13:39:00Z', delivered: { title: 'Bind oss-system checkout at main for the feedback receiver correction', details: null, repositories: [] }, validationRuns: [{ command: ['cargo', 'test'], exitCode: 0 }, { command: ['system', 'terminology-check'], exitCode: 0 }] }],
  questions: [
    { id: 'q1', question: 'Push the thread branch?', respondentId: 'jh', answer: 'Yes, push it.', answeredBy: 'jh', answeredAt: '2026-11-21T13:30:00Z' },
    { id: 'q2', question: 'Close the thread?', respondentId: 'jh', answer: null, answeredBy: null, answeredAt: null },
  ],
  sourceChanges: [
    { id: 'submission:a', repository: 'gethamster/oss-system', state: 'merged', sourceBranch: 'feat/instance-sends-product-reports', raisedBy: 'Jeremiah Harvey', approvedBy: 'Max', raisedAt: '2026-11-21T14:00:00Z', approvedAt: '2026-11-21T15:00:00Z', subject: 'feat(studio): an instance sends its product reports' },
    { id: 'submission:b', repository: 'gethamster/oss-system', state: 'rejected', sourceBranch: 'fix/old', raisedBy: 'Jeremiah Harvey', raisedAt: '2026-11-21T14:05:00Z', rejectedAt: '2026-11-21T14:10:00Z' },
  ],
};
const thread = {
  id: 't', projectId: 'p', title: 'Bind checkout', members, teamWork: work,
  origin: { conversationId: 'c1', at: '2026-11-21T13:17:00Z', by: 'Jeremiah Harvey' },
  localSessions: [{ memberId: 'max', name: 'Max', repository: 'gethamster/oss-system', branch: 'maxtuzz/x', at: '2026-11-21T16:00:00Z' }],
  records: { artifacts: [{ id: 'a1', title: 'Feedback receiver note', path: 'notes/f.md', at: '2026-11-21T13:50:00Z' }] },
};

test('the timeline tells the thread from its start, in time order, with an open question last', () => {
  const events = timelineEvents(thread);
  assert.deepEqual(events.map(event => [event.kind, event.text ?? null, event.change ?? null]), [
    ['origin', "Started from Jeremiah Harvey's conversation with Chief", null],
    ['sandbox', 'Delivery sandbox started', null],
    ['question', undefined ?? null, null],
    ['result', 'Delivery finished: Bind oss-system checkout at main for the feedback receiver correction', null],
    ['sandbox', 'Delivery sandbox paused', null],
    ['knowledge', 'Published a document', 'Feedback receiver note'],
    ['change', 'Jeremiah Harvey raised a change', 'An instance sends its product reports'],
    ['change', 'Jeremiah Harvey raised a change', 'Old'],
    ['change', 'Change rejected', 'Old'],
    ['change', 'Max merged a change', 'An instance sends its product reports'],
    ['person', 'Max joined from a local session on gethamster/oss-system maxtuzz/x', null],
    ['question', undefined ?? null, null],
  ]);
  const [answered, open] = events.filter(event => event.kind === 'question');
  assert.equal(answered.answeredBy, 'Jeremiah Harvey');
  assert.equal(open.waitingFor, 'Jeremiah Harvey');
  assert.equal(events[0].conversationId, 'c1');
  assert.equal(events[1].detail, 'Started on the standard thread image · installing dependencies normally');
  // A delivery's own checks are kept; System's are not.
  assert.deepEqual(events[3].checks, [{ command: 'cargo test', passed: true }]);
  assert.equal(events.find(event => event.kind === 'change').href, '#releases?project=p&change=submission%3Aa');
});

test('a fresh thread has no timeline, and a reader who cannot read the Chief conversation gets no link', () => {
  assert.deepEqual(timelineEvents({ id: 't', members, records: { artifacts: [] }, teamWork: null }), []);
  const [origin] = timelineEvents({ ...thread, teamWork: null, localSessions: [], records: { artifacts: [] }, origin: { conversationId: null, at: '2026-11-21T13:17:00Z', by: null } });
  assert.deepEqual([origin.text, origin.conversationId], ['Started from a conversation with Chief', null]);
});

test('lines sit before the first message newer than them; an open question goes last', () => {
  const messages = [{ at: '2026-11-21T13:17:30Z' }, { at: '2026-11-21T13:35:00Z' }];
  const placed = timelinePlacements(messages, timelineEvents(thread));
  assert.deepEqual(placed.map(entry => entry.index), [0, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2]);
  // Chief's opening message and the start share a time; the start still comes first.
  assert.equal(timelinePlacements([{ at: '2026-11-21T13:16:00Z' }], timelineEvents(thread))[0].index, 0);
});

test('the delivery sandbox reads as a short status and a plain summary; the report keeps its ids', () => {
  assert.equal(sandboxStatus(work), 'Finished · paused, draft saved');
  assert.equal(sandboxStatus({ state: 'stopped', workspace: { phase: 'suspended' } }), 'Stopped');
  const { summary, report } = sandboxSummary(work);
  assert.equal(summary, 'Bind oss-system checkout at main for the feedback receiver correction');
  assert.match(report, /68d0e372313a2ae5f3021a73a6cb3b3e3d951ef2/);
  assert.equal(report.split('\n\n').length, 2, 'Four sentences read as two paragraphs');
  // Without a delivered title the summary is the report's first sentence, ids made short.
  const working = sandboxSummary({ ...work, state: 'running' });
  assert.equal(working.summary, 'gethamster/oss-system is checked out on Delivery thread 8969c4dc on branch threads/8969c4dc.');
  assert.equal(shortenIds('at 68d0e372313a2ae5f3021a73a6cb3b3e3d951ef2.'), 'at 68d0e37.');
  assert.equal(paragraphs('One.\nTwo.'), 'One.\nTwo.');
  assert.deepEqual(sandboxSummary({ state: 'queued', progress: '' }), { summary: null, report: null });
});

test('a change title drops the commit type, and a branch reads as words', () => {
  assert.equal(subjectTitle('fix(web)!: keep the draft'), 'Keep the draft');
  assert.equal(subjectTitle('Merge branch main'), 'Merge branch main');
  assert.equal(branchTitle('feat/hosted-feedback-receiver-trusts-the-manager-identity'), 'Hosted feedback receiver trusts the manager identity');
});

test('a proposal brought to the thread shows when it was proposed and who accepted it', () => {
  const proposal = { fileId: 'f9', revision: 'r9', current: false, applicability: '', proposedAt: '2026-11-21T13:20:00Z', acceptedAt: '2026-11-21T13:25:00Z', acceptedBy: 'Max',
    file: { id: 'f9', path: 'decisions/declined-card.md', content: '---\ntitle: Declined card shows the reason\n---\n' } };
  const events = timelineEvents({ id: 't', projectId: 'p', members, records: { artifacts: [] }, teamWork: null, knowledgeProposals: [proposal] });
  assert.deepEqual(events.map(event => [event.text, event.change, event.href]), [
    ['Proposed a document', 'Declined card shows the reason', '#knowledge&project=p&doc=f9&revision=r9'],
    ['Max accepted the document', 'Declined card shows the reason', '#knowledge&project=p&doc=f9&revision=r9'],
  ]);
});

// Foundry, 22 November 2026: a local session on thread 50c9f105 published a lesson, a result and a
// decision proposal, and the thread showed none of them.
test('knowledge a member put on the thread reads as who published or proposed it, and its acceptance', () => {
  const note = (type, title, status) => `---\ntype: ${type}\ntitle: ${title}\n${status ? `supabuild:\n  status: ${status}\n` : ''}---\n`;
  const artifacts = [
    { id: 'l', fileId: 'l', title: 'Proposals stay off their thread', path: 'notes/lessons/proposals.md', content: note('note', 'Proposals stay off their thread'), at: '2026-11-22T20:40:00Z', attachedBy: 'Max' },
    { id: 'd', fileId: 'd', title: 'Knowledge goes on its thread', path: 'decisions/knowledge-on-thread.md', content: note('decision', 'Knowledge goes on its thread', 'accepted'), at: '2026-11-22T20:50:00Z', attachedBy: 'Max', acceptedAt: '2026-11-22T21:00:00Z', acceptedBy: 'Ada' },
    { id: 'r', fileId: 'r', title: 'Result: thread timeline', path: 'notes/results/oss-system--x.md', content: note('note', 'Result: thread timeline'), at: '2026-11-22T21:40:00Z', attachedBy: null },
  ];
  // The decision's own proposal is not told again.
  const proposal = { fileId: 'd', revision: 'r1', current: false, applicability: '', proposedAt: '2026-11-22T20:50:00Z', acceptedAt: '2026-11-22T21:00:00Z', acceptedBy: 'Ada', file: { id: 'd', path: 'decisions/knowledge-on-thread.md', content: note('decision', 'Knowledge goes on its thread', 'proposed') } };
  const events = timelineEvents({ id: 't', projectId: 'p', members, records: { artifacts }, teamWork: null, knowledgeProposals: [proposal] });
  assert.deepEqual(events.map(event => [event.text, event.change]), [
    ['Max published a lesson', 'Proposals stay off their thread'],
    ['Max proposed a decision', 'Knowledge goes on its thread'],
    ['Ada accepted the decision', 'Knowledge goes on its thread'],
    ['Published a result', 'Result: thread timeline'],
  ]);
});

// Foundry, 23 November 2026 (thread 2796b5ad): the media decision was proposed at 22:59 UTC and
// accepted at 00:00 UTC, then put on the thread at 00:22 UTC. The page said "proposed" at the
// time it was put on the thread, after its acceptance.
test('knowledge put on the thread later is dated by its own history, and says when it was added', () => {
  const content = '---\ntype: decision\ntitle: Media is one stored item\nsupabuild:\n  status: accepted\n---\n';
  const decision = { id: 'm', fileId: 'm', title: 'Media is one stored item', path: 'decisions/media.md', content,
    at: '2026-11-23T00:22:31Z', attachedAt: '2026-11-23T00:22:31Z', attachedBy: 'Max', publishedAt: '2026-11-22T22:59:00Z', publishedBy: 'Max',
    acceptedAt: '2026-11-23T00:00:12Z', acceptedBy: 'Max' };
  const events = timelineEvents({ id: 't', projectId: 'p', members, records: { artifacts: [decision] }, teamWork: null });
  assert.deepEqual(events.map(event => [event.at, event.text, Boolean(event.quiet)]), [
    ['2026-11-22T22:59:00Z', 'Max proposed a decision', false],
    ['2026-11-23T00:00:12Z', 'Max accepted the decision', false],
    ['2026-11-23T00:22:31Z', 'Max added the decision to this thread', true],
  ]);
  // Put on the thread as it was published: no separate line.
  const together = { ...decision, attachedAt: '2026-11-22T22:59:20Z', at: '2026-11-22T22:59:20Z' };
  assert.equal(timelineEvents({ id: 't', projectId: 'p', members, records: { artifacts: [together] }, teamWork: null }).filter(event => event.quiet).length, 0);
});

test("Chief's opening line goes when it restates the title, and joins the start line when it says more", () => {
  const origin = { conversationId: null, at: '2026-11-22T22:48:00Z', by: 'Max' };
  const line = text => ({ id: 'o', authorId: 'max', author: 'Max', text, at: '2026-11-22T22:48:01Z', operationId: 'delegate-thread:media' });
  const written = { id: 'w', authorId: 'max', author: 'Max', text: 'Media on threads, changes and releases', at: '2026-11-22T22:50:00Z', operationId: 'web:1' };
  const thread = messages => ({ id: 't', title: 'Media on threads, changes and releases', members, records: { artifacts: [] }, teamWork: null, origin, messages });
  // The same words as the title, whatever the case or a closing stop: gone, and nothing joins the start line.
  const same = thread([line('media on threads, changes and releases.'), written]);
  assert.deepEqual(shownMessages(same, same.messages).map(message => message.id), ['w']);
  assert.equal(timelineEvents(same)[0].opening, null);
  // More than the title: it moves onto the start line.
  const more = thread([line('Media on threads, changes and releases: images and short videos, one stored item.')]);
  assert.deepEqual(shownMessages(more, more.messages), []);
  assert.equal(timelineEvents(more)[0].opening, 'Media on threads, changes and releases: images and short videos, one stored item.');
  // Without a start line to carry it, a line that says more stays a message.
  const unplaced = { ...more, origin: null };
  assert.deepEqual(shownMessages(unplaced, unplaced.messages).map(message => message.id), ['o']);
  // A message a person wrote first is never dropped, even with the title's words.
  const person = thread([written]);
  assert.deepEqual(shownMessages(person, person.messages).map(message => message.id), ['w']);
  assert.equal(openingMessage(person), null);
});
