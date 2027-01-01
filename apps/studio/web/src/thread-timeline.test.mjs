import test from 'node:test';
import assert from 'node:assert/strict';
import { activeHolds, entryVisibility, exchangeMessages, helpWaiting, openingMessage, remainingWork, revisionEntryId, revisionVersions, shownMessages, timelineEvents, timelinePlacements, trailingSandboxStart } from './thread-timeline.mjs';
import { isKeyTimelineEvent } from './thread-milestones.mjs';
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
    { id: 'submission:a', repository: 'gethamster/oss-system', state: 'merged', sourceBranch: 'feat/instance-sends-product-reports', raisedBy: 'Jeremiah Harvey', approvedBy: 'Max', raisedAt: '2026-11-21T14:00:00Z', approvedAt: '2026-11-21T15:00:00Z', subject: 'An instance sends its product reports' },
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
    ['change', 'Dropped', 'Old'],
    ['change', 'Max merged', 'An instance sends its product reports'],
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
  assert.equal(events.find(event => event.key === 'change:submission:a').href, '#releases?project=p&change=submission%3Aa');
});

test('a stopped run no longer says it is installing dependencies, and keeps what else its start recorded', () => {
  const detail = start => timelineEvents({ ...thread, teamWork: { ...work, state: 'stopped', startImages: [{ ...work.startImages[0], ...start }] } }).find(event => event.kind === 'sandbox').detail;
  assert.equal(detail({}), 'Started on the standard thread image');
  assert.equal(detail({ dependencyPreparation: { status: 'reused' } }), 'Started on the standard thread image · prepared dependencies reused');
  assert.equal(detail({ dependencyPreparation: { status: 'failed' } }), 'Started on the standard thread image · dependency preparation failed; installing normally');
  assert.equal(detail({ source: 'snapshot', projectName: 'Atlas' }), 'Started from the Atlas snapshot');
});

test('a fresh thread has no timeline, and a reader who cannot read the Chief conversation gets no link', () => {
  assert.deepEqual(timelineEvents({ id: 't', members, records: { artifacts: [] }, teamWork: null }), []);
  const [origin] = timelineEvents({ ...thread, teamWork: null, localSessions: [], records: { artifacts: [] }, origin: { conversationId: null, at: '2026-11-21T13:17:00Z', by: null } });
  assert.deepEqual([origin.text, origin.conversationId], ['Started from a conversation with Chief', null]);
});

test('lines sit before the first message newer than them; an open question goes last', () => {
  const messages = [{ at: '2026-11-21T13:17:30Z' }, { at: '2026-11-21T13:35:00Z' }];
  const placed = timelinePlacements(messages, timelineEvents(thread));
  assert.deepEqual(placed.map(entry => entry.index), [0, 1, 1, 2, 2, 2, 2, 2, 2, 2]);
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
    ['Proposed a document', 'Declined card shows the reason', '#knowledge&project=p&doc=f9'],
    ['Max accepted the document', 'Declined card shows the reason', '#knowledge&project=p&doc=f9'],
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

// "A thread carries its conversation": the exchange Edwin and Max had from their own agents,
// the revision it led to, a review request and a removal, as the thread page shows them.
const talked = {
  id: 't2', projectId: 'p', title: 'Retry policy', members, viewerId: 'max', teamWork: null, records: { artifacts: [] },
  knowledgeProposals: [{ fileId: 'd1', revision: 'r1', proposedAt: '2026-11-24T09:00:00Z', file: { path: 'decisions/retry.md', content: '---\ntype: decision\ntitle: Retry twice\n---\n' } }],
  conversation: [
    { entryId: 'e1', kind: 'proposal', at: '2026-11-24T09:00:00Z', summary: 'Max brought the proposal “Retry twice” to the thread, waiting on Edwin', by: { memberId: 'max', name: 'Max' }, to: [{ memberId: 'ed', name: 'Edwin' }], about: { kind: 'document', id: 'd1', title: 'Retry twice' }, data: {} },
    { entryId: 'e2', kind: 'message', at: '2026-11-24T09:05:00Z', summary: 'Edwin messaged Max', body: 'Why twice? See [media:11111111-2222-3333-4444-555555555555]', by: { memberId: 'ed', name: 'Edwin' }, to: [{ memberId: 'max', name: 'Max' }], data: {} },
    { entryId: 'e3', kind: 'message', at: '2026-11-24T09:06:00Z', summary: 'Max replied to Edwin', body: 'Three is fine.', by: { memberId: 'max', name: 'Max' }, to: [{ memberId: 'ed', name: 'Edwin' }], data: { replyTo: 'm1' } },
    { entryId: 'e4', kind: 'revision', at: '2026-11-24T09:07:00Z', summary: 'Max revised the proposal “Retry twice”: v1 → v2, answering Edwin', by: { memberId: 'max', name: 'Max' }, to: [], about: { kind: 'document', id: 'd1', title: 'Retry twice' }, data: { from: 1, to: 2, changed: '1 line added, 1 removed; changed: Decision', respondsTo: { by: 'Edwin' } } },
    { entryId: 'e5', kind: 'review_requested', at: '2026-11-24T09:08:00Z', summary: 'Max asked Edwin to review the change “Retries”', body: 'Quick look?', by: { memberId: 'max', name: 'Max' }, to: [{ memberId: 'ed', name: 'Edwin' }], about: { kind: 'change', id: 'submission:x', title: 'Retries' }, data: {} },
    { entryId: 'e5b', kind: 'shared', at: '2026-11-24T09:08:30Z', summary: 'Max shared “Retry notes” with Edwin', body: 'FYI', by: { memberId: 'max', name: 'Max' }, to: [{ memberId: 'ed', name: 'Edwin' }], about: { kind: 'document', id: 'd2', title: 'Retry notes' }, data: {} },
    { entryId: 'e6', kind: 'participant_removed', at: '2026-11-24T09:09:00Z', summary: 'Max removed Edwin from the thread', by: { memberId: 'max', name: 'Max' }, to: [], about: { kind: 'member', id: 'ed', name: 'Edwin' }, data: {} },
    { entryId: 'e7', kind: 'decision', at: '2026-11-24T09:10:00Z', summary: 'Max rejected the proposal “Retry twice”', by: { memberId: 'max', name: 'Max' }, to: [], about: { kind: 'document', id: 'd1' }, body: 'Superseded by v3.', data: { action: 'reject' } },
  ],
};

test('Close and Reopen show on the thread with who and why; other outcomes stay off it', () => {
  const closed = { ...talked, conversation: [
    { entryId: 'o1', kind: 'outcome', at: '2026-11-24T10:00:00Z', summary: 'Edwin closed the thread as finished: Shipped', by: { memberId: 'ed', name: 'Edwin' }, to: [], data: { state: 'closed', closedAs: 'finished', reason: 'Shipped' } },
    { entryId: 'o2', kind: 'outcome', at: '2026-11-24T11:00:00Z', summary: 'Edwin reopened the thread: Bug came back', by: { memberId: 'ed', name: 'Edwin' }, to: [], data: { state: 'reopened', reason: 'Bug came back' } },
    { entryId: 'o3', kind: 'outcome', at: '2026-11-24T12:00:00Z', summary: 'Edwin marked the thread finished', by: { memberId: 'ed', name: 'Edwin' }, to: [], data: { state: 'finished' } },
  ] };
  const lines = timelineEvents(closed).filter(event => event.key.startsWith('entry:'));
  assert.deepEqual(lines.map(event => [event.actor, event.text]), [
    ['Edwin', 'Edwin closed the thread as finished: Shipped'],
    ['Edwin', 'Edwin reopened the thread: Bug came back'],
  ]);
});

test('a nudge shows on the thread as a quiet line; an idle notice does not, its status line says it', () => {
  const quiet = { ...talked, conversation: [
    { entryId: 'n1', kind: 'nudge', at: '2026-11-24T10:00:00Z', summary: 'Max nudged Edwin', body: 'Any update?', by: { memberId: 'max', name: 'Max' }, to: [{ memberId: 'ed', name: 'Edwin' }], data: {} },
    { entryId: 'i1', kind: 'idle', at: '2026-11-25T10:00:00Z', summary: 'The thread went idle: it has had no activity for 24 hours', by: null, to: [{ memberId: 'max', name: 'Max' }], data: {} },
  ] };
  const lines = timelineEvents(quiet).filter(event => event.key.startsWith('entry:'));
  assert.deepEqual(lines.map(event => [event.entry, event.text, event.system]), [
    ['nudge', 'Max nudged Edwin', true],
  ]);
  assert.equal(lines[0].quote, 'Any update?');
});

test('a proposal brought to the thread names who brought it and who it waits on', () => {
  const proposed = timelineEvents(talked).find(event => event.key.startsWith('proposal:d1'));
  assert.equal(proposed.text, 'Max proposed a decision');
  assert.equal(proposed.detail, 'Waiting on Edwin');
});

test('a proposal waiting on the viewer says you, first', () => {
  const conversation = talked.conversation.map(entry => entry.kind === 'proposal'
    ? { ...entry, to: [{ memberId: 'ed', name: 'Edwin' }, { memberId: 'max', name: 'Max' }] } : entry);
  const proposed = timelineEvents({ ...talked, conversation }).find(event => event.key.startsWith('proposal:d1'));
  assert.equal(proposed.detail, 'Waiting on you and Edwin');
});

test('conversation lines are attributed and say what changed', () => {
  const lines = timelineEvents(talked).filter(event => event.key.startsWith('entry:'));
  assert.deepEqual(lines.map(event => [event.kind, event.text]), [
    ['conversation', 'Max revised the proposal “Retry twice”: v1 → v2, answering Edwin'],
    ['conversation', 'Max asked Edwin to review the change “Retries”'],
    ['conversation', 'Max shared “Retry notes” with Edwin'],
    ['person', 'Max removed Edwin from the thread'],
    ['conversation', 'Max rejected the proposal “Retry twice”'],
  ]);
  assert.equal(lines[0].detail, '1 line added, 1 removed; changed: Decision · In answer to Edwin');
  assert.equal(lines[1].quote, 'Quick look?');
  assert.equal(lines[2].quote, 'FYI');
  assert.equal(lines[4].quote, 'Superseded by v3.');
});

test('a revision line that carries its two versions opens on its changes', () => {
  const versions = { revision: 'r2', documentId: 'p1', previousRevision: 'r1', previousDocumentId: 'p1' };
  const opened = { ...talked, conversation: talked.conversation.map(entry => entry.entryId === 'e4' ? { ...entry, data: { ...entry.data, ...versions } } : entry) };
  const line = timelineEvents(opened).find(event => event.key === 'entry:e4');
  assert.equal(revisionEntryId(line.artifactId), 'e4');
  assert.deepEqual(revisionVersions(opened.conversation.find(entry => entry.entryId === 'e4')),
    { documentId: 'p1', revision: 'r2', previousDocumentId: 'p1', previousRevision: 'r1' });
  // A line recorded before lines carried their versions has nothing to open.
  assert.equal(timelineEvents(talked).find(event => event.key === 'entry:e4').artifactId, null);
  assert.equal(revisionEntryId('d1'), null);
});

test('a teammate exchange on the thread reads as bubbles: the viewer\'s own on the right', () => {
  const [asked, answered] = exchangeMessages(talked);
  assert.deepEqual([asked.author, asked.outgoing, asked.metadata], ['Edwin', false, 'To Max']);
  assert.equal(asked.text, 'Why twice? See');
  assert.deepEqual(asked.mediaIds, ['11111111-2222-3333-4444-555555555555']);
  assert.deepEqual([answered.author, answered.outgoing, answered.metadata], ['Max', true, 'Reply to Edwin']);
});

test('a rejected change names who dropped it', () => {
  const rejected = timelineEvents(thread).find(event => event.key === 'change:submission:b');
  assert.equal(rejected.text, 'Dropped');
  const named = timelineEvents({ ...thread, teamWork: { ...work, sourceChanges: [{ ...work.sourceChanges[1], rejectedBy: 'Max' }] } })
    .find(event => event.key === 'change:submission:b');
  assert.equal(named.text, 'Max dropped');
});

test('a comment on the thread is a bubble with its images', () => {
  const commented = { ...talked, conversation: [
    ...talked.conversation,
    { entryId: 'c1', kind: 'comment', at: '2026-11-24T09:20:00Z', summary: 'Max commented on the thread with an image', body: 'Shipped behind a flag.', by: { memberId: 'max', name: 'Max' }, to: [], about: null, data: { mediaIds: ['m-1'] } },
    { entryId: 'c2', kind: 'comment', at: '2026-11-24T09:21:00Z', summary: 'Edwin added an image to the thread', body: null, by: { memberId: 'ed', name: 'Edwin' }, to: [], about: null, data: { mediaIds: ['m-2'] } },
  ] };
  const bubbles = exchangeMessages(commented).filter(message => message.id.startsWith('entry:c'));
  assert.deepEqual(bubbles.map(b => [b.author, b.outgoing, b.text, b.metadata, b.mediaIds]), [
    ['Max', true, 'Shipped behind a flag.', null, ['m-1']],
    ['Edwin', false, '', null, ['m-2']],
  ]);
  const lines = timelineEvents(commented).map(event => event.key);
  assert.ok(!lines.includes('entry:c1') && !lines.includes('entry:c2'), 'thread comments are not lines');
});

// Andrew comments on a proposal and Max's local session folds it into a revision: "Picked up by"
// sits under Andrew's bubble, never as a line of its own.
test('which agents acted on a comment shows under its bubble', () => {
  const thread = { viewerId: 'max', conversation: [
    { entryId: 'c', kind: 'comment', at: '2026-11-26T09:00:00Z', body: 'Retry three times, not two.', by: { memberId: 'andrew', name: 'Andrew' }, to: [], about: null, data: {},
      pickedUp: [
        { entryId: 'p1', agent: 'local-session', as: "Max's local session", at: '2026-11-26T09:05:00Z' },
        { entryId: 'p2', agent: 'chief', as: 'Chief, for Max', at: 'not a time' },
      ] },
    { entryId: 'd', kind: 'comment', at: '2026-11-26T09:10:00Z', body: 'Thanks.', by: { memberId: 'max', name: 'Max' }, to: [], about: null, data: {}, pickedUp: [] },
  ] };
  const [andrew, max] = exchangeMessages(thread);
  assert.deepEqual(andrew.pickedUp.map(p => p.as), ["Max's local session"]);
  assert.equal(max.pickedUp, undefined);
});

// Foundry, 24 November 2026: a comment on one of Edwin's changes showed as a line with a long
// indented quote, not as the bubble people's words use.
test('a comment on a change or a proposal, and a reply, are bubbles with what they are about above them', () => {
  const thread = { projectId: 'p', viewerId: 'max', conversation: [
    { entryId: 'q', kind: 'message', at: '2026-11-24T09:00:00Z', body: 'Why twice?\nThe Frankfurt ones flake.', by: { memberId: 'ed', name: 'Edwin' }, to: [{ memberId: 'max', name: 'Max' }], about: { kind: 'message', id: 'msg-1' }, data: {} },
    { entryId: 'a', kind: 'message', at: '2026-11-24T09:05:00Z', body: 'Three, then.', by: { memberId: 'max', name: 'Max' }, to: [{ memberId: 'ed', name: 'Edwin' }], about: { kind: 'message', id: 'msg-2' }, data: { replyTo: 'msg-1' } },
    { entryId: 'c', kind: 'comment', at: '2026-11-24T09:10:00Z', body: 'What: amend.\nBehaviour: same.', by: { memberId: 'ed', name: 'Edwin' }, to: [], about: { kind: 'change', id: 'submission:x', title: 'Amend a knowledge document' }, data: {} },
    { entryId: 'd', kind: 'comment', at: '2026-11-24T09:11:00Z', body: 'Looks right.', by: { memberId: 'max', name: 'Max' }, to: [], about: { kind: 'document', id: 'doc-1', title: 'Retry three times' }, data: {} },
  ] };
  const bubbles = exchangeMessages(thread);
  assert.deepEqual(bubbles.map(bubble => [bubble.author, bubble.outgoing, bubble.about ?? null]), [
    ['Edwin', false, null],
    ['Max', true, { kind: 'message', text: 'Edwin: Why twice?', href: null, targetId: 'entry:q', artifactId: null }],
    ['Edwin', false, { kind: 'change', text: 'Amend a knowledge document', href: '#releases?project=p&change=submission%3Ax', targetId: null, artifactId: null }],
    ['Max', true, { kind: 'document', text: 'Retry three times', href: '#knowledge&project=p&doc=doc-1', targetId: null, artifactId: null }],
  ]);
  assert.equal(timelineEvents({ ...thread, members, records: { artifacts: [] }, teamWork: null }).length, 0, 'no comment is a line');
});

// Max, 25 November 2026: a proposal on the thread opens in the thread's side panel, not on another page.
test('a comment about a document on the thread carries its artifact, so its pill opens it in the side panel', () => {
  const comment = { entryId: 'd', kind: 'comment', at: '2026-11-24T09:11:00Z', body: 'Looks right.', by: { memberId: 'max', name: 'Max' }, to: [], about: { kind: 'document', id: 'doc-1', title: 'Retry three times' }, data: {} };
  const on = { projectId: 'p', viewerId: 'max', records: { artifacts: [{ id: 'artifact-1', documentId: 'doc-1', fileId: 'file-1' }] }, conversation: [comment] };
  assert.equal(exchangeMessages(on)[0].about.artifactId, 'artifact-1');
  const elsewhere = { ...on, records: { artifacts: [] } };
  assert.equal(exchangeMessages(elsewhere)[0].about.artifactId, null);
  assert.equal(exchangeMessages(elsewhere)[0].about.href, '#knowledge&project=p&doc=doc-1');
});

test('a stopped or failed delivery says who stopped it and why, from its conversation entry', () => {
  const ended = (state, conversation) => timelineEvents({ id: 't', projectId: 'p', teamWork: { state, updatedAt: '2026-11-25T10:00:00Z' }, conversation })
    .find(event => event.key === `end:${state}`);
  const stopped = ended('stopped', [{ entryId: 'e1', kind: 'outcome', at: '2026-11-25T09:59:00Z', by: { memberId: 'max', name: 'Max' }, data: { state: 'stopped', reason: 'Superseded by the retry thread.' }, summary: 'Max stopped the delivery: Superseded by the retry thread' }]);
  assert.equal(stopped.text, 'Max stopped the delivery: Superseded by the retry thread');
  assert.equal(stopped.actor, 'Max');
  assert.equal(stopped.at, '2026-11-25T09:59:00Z');
  const failed = ended('failed', [{ entryId: 'e2', kind: 'outcome', at: '2026-11-25T10:00:00Z', by: null, data: { state: 'failed', reason: 'The model budget is used up.' }, summary: 'Delivery failed: The model budget is used up' }]);
  assert.equal(failed.text, 'Delivery failed: The model budget is used up');
  assert.equal(ended('failed', []).text, 'Delivery failed');
});

test('a merged change says where Releases took it: live in an environment, or published', () => {
  const change = { id: 'submission:f', state: 'merged', approvedBy: 'Max', approvedAt: '2026-11-26T01:36:10Z', raisedAt: '2026-11-26T01:35:00Z', headSha: 'a', branch: 'frankfurt' };
  const thread = (conversation) => ({ id: 't', projectId: 'p', title: 'T', teamWork: { sourceChanges: [change] }, conversation });
  const line = (conversation) => timelineEvents(thread(conversation)).find(event => event.kind === 'change');
  assert.equal(line([]).status, null);
  const merged = { kind: 'change', at: '2026-11-26T01:36:10Z', about: { kind: 'change', id: 'submission:f' }, data: { state: 'merged' } };
  assert.equal(line([merged, { ...merged, data: { state: 'published' } }]).status, 'Published');
  assert.equal(line([{ ...merged, data: { state: 'merged', release: { state: 'deployed', environment: 'production' } } }]).status, 'Live in production');
  // A release check's result rides beside where the change shipped; a rerun replaces the result
  // it reran, and a change no check reported on reads as before.
  const failed = { state: 'checked', check: 'failed', step: 'native install: first start', deploymentTarget: 'standalone-linux-x86_64', runs: 1, rerun: false };
  const published = { ...merged, data: { state: 'published' } };
  assert.equal(line([merged, published, { ...merged, data: failed }]).status, 'Published · Checked: failed at “native install: first start”');
  const rerun = { ...failed, check: 'passed', step: null, runs: 2, rerun: true };
  assert.equal(line([merged, published, { ...merged, data: failed }, { ...merged, data: rerun }]).status, 'Published · Checked: passed, rerun');
  assert.equal(line([{ ...merged, data: { state: 'merged', release: { state: 'published' }, checks: [rerun, { ...failed, check: 'held', deploymentTarget: 'kubernetes-hosted' }] } }]).status,
    'Published · Checked: passed on standalone-linux-x86_64, rerun; held at “native install: first start” on kubernetes-hosted');
  assert.equal(line([merged, { ...merged, data: failed }]).status, 'Checked: failed at “native install: first start”');
  assert.equal(line([{ kind: 'folded', entries: [merged, { ...merged, data: { state: 'deployed', environment: '' } }] }]).status, 'Live');
});

test("a delivery sandbox's comment says whose sandbox wrote it and is never the viewer's own", () => {
  const thread = {
    viewerId: 'max',
    conversation: [
      { entryId: 's1', kind: 'comment', at: '2026-11-27T10:00:00Z', by: { memberId: 'max', name: 'Max' },
        body: 'Tabs now keep their place. Next I am checking the release page.', data: { agent: 'delivery-sandbox', mediaIds: [] } },
      { entryId: 'c1', kind: 'comment', at: '2026-11-27T10:05:00Z', by: { memberId: 'max', name: 'Max' }, body: 'Nice.', data: { mediaIds: [] } },
    ],
  };
  const [sandbox, own] = exchangeMessages(thread);
  assert.equal(sandbox.author, 'Delivery sandbox · for Max');
  assert.equal(sandbox.outgoing, false);
  assert.equal(sandbox.authorId, undefined);
  assert.equal(own.author, 'Max');
  assert.equal(own.outgoing, true);
});

test('entry visibility matches the server classification and drives timeline rendering', () => {
  for (const kind of ['comment', 'media', 'change', 'revision', 'review_requested', 'shared', 'proposal', 'decision']) {
    assert.equal(entryVisibility({ kind, data: {} }), 'primary', `${kind} should be primary`);
  }
  for (const state of ['closed', 'reopened', 'finished', 'more_coming', 'completed', 'failed', 'stopped']) {
    assert.equal(entryVisibility({ kind: 'outcome', data: { state } }), 'primary', `outcome:${state} should be primary`);
  }
  assert.equal(entryVisibility({ kind: 'outcome', data: {} }), 'hidden');
  assert.equal(entryVisibility({ kind: 'outcome', data: { state: 'unknown_state' } }), 'hidden');
  for (const kind of ['joined', 'participant_added', 'participant_removed', 'nudge']) {
    assert.equal(entryVisibility({ kind, data: {} }), 'quiet', `${kind} should be quiet`);
  }
  for (const kind of ['idle', 'review_withdrawn', 'picked_up', 'message', 'unknown_kind']) {
    assert.equal(entryVisibility({ kind, data: {} }), 'hidden', `${kind} should be hidden`);
  }

  // Server-supplied visibility tier takes precedence for new/future entries.
  const entries = [
    { entryId: 'v1', kind: 'future_primary', visibility: 'primary', at: '2026-11-28T10:00:00Z', summary: 'Primary server event', body: 'Details', by: { memberId: 'ed', name: 'Edwin' }, data: {} },
    { entryId: 'v2', kind: 'future_quiet', visibility: 'quiet', at: '2026-11-28T10:01:00Z', summary: 'Quiet server event', by: { memberId: 'ed', name: 'Edwin' }, data: {} },
    { entryId: 'v3', kind: 'review_withdrawn', visibility: 'hidden', at: '2026-11-28T10:02:00Z', summary: 'Max took Edwin off the review', by: { memberId: 'max', name: 'Max' }, data: {} },
    { entryId: 'v4', kind: 'idle', visibility: 'hidden', at: '2026-11-28T10:03:00Z', summary: 'The thread went idle', by: null, data: {} },
  ];
  const lines = timelineEvents({ id: 't', projectId: 'p', members, records: { artifacts: [] }, teamWork: null, conversation: entries });
  assert.deepEqual(lines.map(line => [line.entry, line.text, Boolean(line.system), line.quote ?? null]), [
    ['future_primary', 'Primary server event', false, 'Details'],
    ['future_quiet', 'Quiet server event', true, null],
  ]);
});

test('primary proposal and decision entries keep dedicated web rendering with no duplicate rows', () => {
  const proposal = {
    fileId: 'd1', revision: 'r1', proposedAt: '2026-11-30T09:00:00Z',
    acceptedAt: '2026-11-30T09:10:00Z', acceptedBy: 'Max',
    file: { path: 'decisions/retry.md', content: '---\ntype: decision\ntitle: Retry twice\n---\n' },
  };
  const thread = {
    id: 't', projectId: 'p', members, viewerId: 'ed',
    records: { artifacts: [] }, teamWork: null,
    knowledgeProposals: [proposal],
    conversation: [
      { entryId: 'p1', kind: 'proposal', visibility: 'primary', at: '2026-11-30T09:00:00Z', summary: 'Edwin brought the proposal “Retry twice” to the thread, waiting on Max', by: { memberId: 'ed', name: 'Edwin' }, to: [{ memberId: 'max', name: 'Max' }], about: { kind: 'document', id: 'd1', title: 'Retry twice' }, data: {} },
      { entryId: 'd-acc', kind: 'decision', visibility: 'primary', at: '2026-11-30T09:10:00Z', summary: 'Max accepted the proposal “Retry twice”', by: { memberId: 'max', name: 'Max' }, to: [], about: { kind: 'document', id: 'd1', title: 'Retry twice' }, data: { action: 'accept' } },
      { entryId: 'd-rej', kind: 'decision', visibility: 'primary', at: '2026-11-30T09:15:00Z', summary: 'Max rejected the proposal “Retry thrice”', body: 'Too noisy.', by: { memberId: 'max', name: 'Max' }, to: [], about: { kind: 'document', id: 'd2', title: 'Retry thrice' }, data: { action: 'reject' } },
      { entryId: 'd-ret', kind: 'decision', visibility: 'primary', at: '2026-11-30T09:20:00Z', summary: 'Max retired the proposal “Old policy”', body: 'Superseded.', by: { memberId: 'max', name: 'Max' }, to: [], about: { kind: 'document', id: 'd3', title: 'Old policy' }, data: { action: 'retire' } },
    ],
  };
  const events = timelineEvents(thread);
  assert.deepEqual(events.map(event => [event.kind, event.text, event.change ?? null, event.quote ?? null]), [
    ['knowledge', 'Edwin proposed a decision', 'Retry twice', null],
    ['knowledge', 'Max accepted the decision', 'Retry twice', null],
    ['conversation', 'Max rejected the proposal “Retry thrice”', null, 'Too noisy.'],
    ['conversation', 'Max retired the proposal “Old policy”', null, 'Superseded.'],
  ]);
});

// Andrew adds help to Max's thread; Max's local session declines one entry with a line and the
// other still waits. A thread nobody helped shows no help at all.
test('help entries carry their state and the thread counts what still waits', () => {
  const thread = { viewerId: 'max', conversation: [
    { entryId: 'h1', kind: 'comment', at: '2026-12-07T08:01:00Z', body: 'Native installs fail with the new key type.', by: { memberId: 'andrew', name: 'Andrew' }, to: [], about: null, data: { kind: 'help' },
      help: { state: 'declined', note: 'Fixed on main already', by: "Max's local session", at: '2026-12-07T08:05:00Z' },
      pickedUp: [{ entryId: 'p1', agent: 'local-session', as: "Max's local session", at: '2026-12-07T08:05:00Z', outcome: 'declined', note: 'Fixed on main already' }] },
    { entryId: 'h2', kind: 'comment', at: '2026-12-07T08:10:00Z', body: 'Linux builds need the tunnel setting.', by: { memberId: 'andrew', name: 'Andrew' }, to: [], about: null, data: { kind: 'help' }, help: { state: 'waiting' }, pickedUp: [] },
    { entryId: 'c', kind: 'comment', at: '2026-12-07T08:11:00Z', body: 'Thanks.', by: { memberId: 'max', name: 'Max' }, to: [], about: null, data: {}, pickedUp: [] },
  ] };
  const [declined, waiting, plain] = exchangeMessages(thread);
  assert.equal(declined.help.state, 'declined');
  assert.equal(declined.pickedUp[0].note, 'Fixed on main already');
  assert.deepEqual(waiting.help, { state: 'waiting' });
  assert.equal('help' in plain, false);
  assert.equal(helpWaiting(thread), 1);
  assert.equal(helpWaiting({ conversation: [thread.conversation[2]] }), 0);
  assert.equal(helpWaiting(null), 0);
});

// Bob holds general release and a standalone rollout from Max's thread; the thread read lists
// the holds in force, and their lines sit on the timeline. A thread holding nothing shows none.
test('a thread shows the holds in force that its read lists', () => {
  const at = '2026-12-07T08:00:00Z';
  const thread = {
    holds: [
      { hold_id: 'h1', holds: 'general-release', state: 'in_force', expires_at: '2026-12-07T18:00:00Z', holder: { member_id: 'bob', name: 'Bob' } },
      { hold_id: 'h2', holds: 'build 1a2b3c4d', state: 'lifted', expires_at: '2026-12-07T12:00:00Z', holder: { member_id: 'bob', name: 'Bob' } },
    ],
    conversation: ['placed', 'renewed', 'lifted'].map((action, n) => ({ entryId: `e${n}`, kind: 'hold', visibility: 'primary', at, by: { memberId: 'bob', name: 'Bob' }, summary: 's', data: { holdId: 'h1', action } })),
  };
  assert.deepEqual(activeHolds(thread), [{ holdId: 'h1', holds: 'general-release', expiresAt: '2026-12-07T18:00:00Z', by: 'Bob' }]);
  assert.deepEqual(activeHolds({ conversation: thread.conversation }), []);
  assert.deepEqual(activeHolds(null), []);
  assert.equal(timelineEvents(thread).filter(e => e.entry === 'hold').length, 3);
});

test("a thread's list of remaining work shows who claimed what, and a claim names its item", () => {
  const thread = {
    viewerId: 'ana',
    moreComing: { line: '- Rotate the old keys\n- Remove the fallback', items: [
      { item: 1, text: 'Rotate the old keys', claimedBy: { memberId: 'bob', name: 'Bob' }, change: { id: 'submission:1', title: 'Rotate keys', state: 'pending' } },
      { item: 2, text: 'Remove the fallback', claimedBy: null, change: null },
    ] },
    conversation: [
      { entryId: 'c1', kind: 'comment', at: '2026-12-07T09:00:00Z', by: { memberId: 'bob', name: 'Bob' }, body: "I'll rotate the old keys this week.", data: { kind: 'claim', item: { n: 1, text: 'Rotate the old keys' }, mediaIds: [] } },
      { entryId: 'c2', kind: 'comment', at: '2026-12-07T09:05:00Z', by: { memberId: 'ana', name: 'Ana' }, body: 'Thanks.', data: { mediaIds: [] } },
    ],
  };
  assert.deepEqual(remainingWork(thread), [
    { item: 1, text: 'Rotate the old keys', claimedBy: 'Bob', change: { id: 'submission:1', title: 'Rotate keys', state: 'pending' } },
    { item: 2, text: 'Remove the fallback', claimedBy: null, change: null },
  ]);
  const [claim, plain] = exchangeMessages(thread);
  assert.equal(claim.claim, 'Rotate the old keys');
  assert.equal(claim.text, "I'll rotate the old keys this week.");
  assert.equal(plain.claim, undefined);
  // A claim whose member has no name is still a claim, not an open item.
  assert.equal(remainingWork({ moreComing: { items: [{ item: 1, text: 'Remove the fallback', claimedBy: { memberId: 'cho', name: null } }] } })[0].claimedBy, 'Someone');
  // A thread without a list, or with a plain line, shows nothing.
  assert.deepEqual(remainingWork({ conversation: [] }), []);
  assert.deepEqual(remainingWork({ moreComing: undefined }), []);
  assert.deepEqual(remainingWork(null), []);
});

test('a change raised for an item of the remaining work names it beside its status', () => {
  const change = { id: 'submission:f', state: 'pending', requestedBy: 'Bob', raisedAt: '2026-12-08T01:35:00Z', updatedAt: '2026-12-08T01:35:00Z', headSha: 'a', branch: 'rotate' };
  const thread = (conversation, state = {}) => ({ id: 't', projectId: 'p', title: 'T', teamWork: { sourceChanges: [{ ...change, ...state }] }, conversation });
  const line = (...args) => timelineEvents(thread(...args)).find(event => event.kind === 'change');
  const raised = { kind: 'change', at: '2026-12-08T01:35:00Z', about: { kind: 'change', id: 'submission:f' }, data: { state: 'raised', item: { n: 2, text: 'Rotate the old keys' } } };
  assert.equal(line([raised]).status, 'Awaiting review · For “Rotate the old keys”');
  // Folded into the change's merged line, the item still shows.
  const merged = { approvedBy: 'Max', approvedAt: '2026-12-08T02:00:00Z', state: 'merged' };
  assert.equal(line([{ ...raised, data: { state: 'merged', item: raised.data.item, release: { state: 'published' } } }], merged).status, 'Published · For “Rotate the old keys”');
  // A change raised for no item reads exactly as before.
  assert.equal(line([{ ...raised, data: { state: 'raised' } }]).status, 'Awaiting review');
  assert.equal(line([{ ...raised, data: { state: 'merged' } }], merged).status, null);
});

test('GitHub PR change entries render when sourceChanges is empty, and enrich timestamp-less sourceChanges without duplicates', () => {
  const prId = 'github:acme/app#170';
  const raisedAt = '2026-12-10T09:10:00Z';
  const mergedAt = '2026-12-10T09:42:00Z';

  // 1. Merged GitHub PR with sourceChanges: [], by: null, data.raisedAt, data.description, data.headSha
  const mergedOnly = {
    id: 't-gh-1', projectId: 'proj-acme', title: 'OAuth rollout', members, records: { artifacts: [] },
    teamWork: { sourceChanges: [] },
    conversation: [{
      entryId: 'e1', kind: 'change', at: mergedAt, by: null,
      about: { kind: 'change', id: prId, title: 'Add OAuth device sign-in' },
      data: { state: 'merged', title: 'Add OAuth device sign-in', raisedAt, description: 'Supports OAuth device flow.', headSha: 'a1b2c3d4e5f67890' },
    }],
  };
  const [mergedLine] = timelineEvents(mergedOnly).filter(e => e.kind === 'change');
  assert.equal(mergedLine.text, 'Merged');
  assert.equal(mergedLine.state, 'merged');
  assert.equal(mergedLine.at, mergedAt);
  assert.equal(mergedLine.since, raisedAt);
  assert.equal(mergedLine.change, 'Add OAuth device sign-in');
  assert.equal(mergedLine.description, 'Supports OAuth device flow.');
  assert.deepEqual(mergedLine.heads, ['a1b2c3d4e5f67890']);
  assert.equal(mergedLine.href, '#releases?project=proj-acme&change=github%3Aacme%2Fapp%23170');

  // 2. Open/raised GitHub PR with sourceChanges: [], by: { name }, data.state: 'raised'
  const openOnly = {
    id: 't-gh-2', projectId: 'proj-acme', title: 'OAuth rollout', members, records: { artifacts: [] },
    teamWork: { sourceChanges: [] },
    conversation: [{
      entryId: 'e2', kind: 'change', at: '2026-12-10T10:35:00Z', by: { memberId: 'sam', name: 'Sam Chen' },
      about: { kind: 'change', id: 'github:acme/app#177', title: 'Refresh session cookies' },
      data: { state: 'raised', title: 'Refresh session cookies' },
    }],
  };
  const [openLine] = timelineEvents(openOnly).filter(e => e.kind === 'change');
  assert.equal(openLine.text, 'Sam Chen');
  assert.equal(openLine.state, 'pending');
  assert.equal(openLine.status, 'Awaiting review');
  assert.equal(openLine.change, 'Refresh session cookies');

  // 3. GitHub PR present in BOTH timestamp-less sourceChanges AND conversation -> single enriched line using change.title
  const both = {
    ...mergedOnly,
    teamWork: {
      sourceChanges: [{
        id: prId, provider: 'github', repository: 'acme/app', state: 'merged',
        title: 'Add OAuth device sign-in (PR title)', branch: 'alex/oauth-device',
      }],
    },
  };
  const bothLines = timelineEvents(both).filter(e => e.kind === 'change');
  assert.equal(bothLines.length, 1);
  assert.equal(bothLines[0].text, 'Merged');
  assert.equal(bothLines[0].at, mergedAt);
  assert.equal(bothLines[0].since, raisedAt);
  assert.equal(bothLines[0].change, 'Add OAuth device sign-in (PR title)');
  assert.equal(bothLines[0].description, 'Supports OAuth device flow.');

  // Unavailable sourceChange enriches state and title from conversation.
  const unavailable = {
    ...mergedOnly,
    teamWork: {
      sourceChanges: [{ id: prId, provider: 'github', repository: 'acme/app', state: 'unavailable' }],
    },
  };
  const [unavailLine] = timelineEvents(unavailable).filter(e => e.kind === 'change');
  assert.equal(unavailLine.state, 'merged');
  assert.equal(unavailLine.change, 'Add OAuth device sign-in');
});

test('GitHub PR lifecycle entries collapse to one line with raisedBy, since, release, checks, folded entries, results, items, closed and draft states', () => {
  const prId = 'github:acme/app#170';
  const note = (title, body) => `---\ntype: result\ntitle: ${title}\n---\n${body}\n`;

  // 4. Multiple entries (raised + updated + merged + deployed + checked) + 6. attachResults + 7. raisedFor
  const lifecycle = {
    id: 't-gh-life', projectId: 'proj-acme', title: 'OAuth rollout', members,
    teamWork: { sourceChanges: [] },
    records: {
      artifacts: [
        { id: 'r-sha', fileId: 'r-sha', title: 'Smoke test', path: 'notes/results/smoke.md', content: note('Smoke test', 'Verified on a1b2c3d.'), publishedAt: '2026-12-10T09:30:00Z', publishedBy: 'Alex Rivera' },
        { id: 'r-id', fileId: 'r-id', title: 'ID check', path: 'notes/results/id.md', content: note('ID check', `Checked ${prId}.`), publishedAt: '2026-12-10T09:35:00Z', publishedBy: 'Sam Chen' },
      ],
    },
    conversation: [
      { entryId: 'c1', kind: 'change', at: '2026-12-10T09:10:00Z', by: { memberId: 'alex', name: 'Alex Rivera' }, about: { kind: 'change', id: prId, title: 'Add OAuth device sign-in' }, data: { state: 'raised', headSha: 'a1b2c3d4e5f67890', item: { n: 1, text: 'Device flow sign-in' } } },
      { entryId: 'c2', kind: 'change', at: '2026-12-10T09:20:00Z', by: { memberId: 'alex', name: 'Alex Rivera' }, about: { kind: 'change', id: prId }, data: { state: 'updated', headSha: 'def5678901234567' } },
      { entryId: 'c3', kind: 'change', at: '2026-12-10T09:42:00Z', by: { memberId: 'sam', name: 'Sam Chen' }, about: { kind: 'change', id: prId }, data: { state: 'merged', mergeSha: '9998887776665554' } },
      { entryId: 'c4', kind: 'change', at: '2026-12-10T09:50:00Z', by: null, about: { kind: 'change', id: prId }, data: { state: 'deployed', environment: 'production' } },
      { entryId: 'c5', kind: 'change', at: '2026-12-10T09:55:00Z', by: null, about: { kind: 'change', id: prId }, data: { state: 'checked', check: 'passed', deploymentTarget: 'kubernetes-hosted' } },
    ],
  };
  const events = timelineEvents(lifecycle);
  const lines = events.filter(e => e.kind === 'change');
  assert.equal(lines.length, 1);
  assert.equal(lines[0].text, 'Sam Chen merged');
  assert.equal(lines[0].at, '2026-12-10T09:42:00Z');
  assert.equal(lines[0].since, '2026-12-10T09:10:00Z');
  assert.equal(lines[0].raisedBy, 'Alex Rivera');
  assert.equal(lines[0].status, 'Live in production · Checked: passed · For “Device flow sign-in”');
  assert.deepEqual(lines[0].results.map(r => r.title), ['Smoke test', 'ID check']);
  assert.equal(events.some(e => e.result), false, 'attached result notes do not render standalone');

  // 5. kind: 'change' nested inside entry.kind === 'folded' -> still synthesized
  const foldedThread = {
    id: 't-gh-fold', projectId: 'proj-acme', title: 'Folded PR', members, records: { artifacts: [] },
    teamWork: { sourceChanges: [] },
    conversation: [{
      kind: 'folded',
      entries: [
        { entryId: 'f1', kind: 'change', at: '2026-12-10T11:00:00Z', by: { memberId: 'alex', name: 'Alex Rivera' }, about: { kind: 'change', id: 'github:acme/app#180', title: 'Folded PR title' }, data: { state: 'raised' } },
      ],
    }],
  };
  const [foldedLine] = timelineEvents(foldedThread).filter(e => e.kind === 'change');
  assert.equal(foldedLine.text, 'Alex Rivera');
  assert.equal(foldedLine.change, 'Folded PR title');
  assert.equal(foldedLine.status, 'Awaiting review');

  // 8. Closed unmerged GitHub PR (with and without actor) and draft PR
  const closedAndDraft = {
    id: 't-gh-closed', projectId: 'proj-acme', title: 'Closed & Draft', members, records: { artifacts: [] },
    teamWork: { sourceChanges: [] },
    conversation: [
      { entryId: 'cl1', kind: 'change', at: '2026-12-10T12:00:00Z', by: null, about: { kind: 'change', id: 'github:acme/app#174', title: 'Retry on 429' }, data: { state: 'closed' } },
      { entryId: 'cl2', kind: 'change', at: '2026-12-10T12:05:00Z', by: { memberId: 'sam', name: 'Sam Chen' }, about: { kind: 'change', id: 'github:acme/app#175', title: 'Drop old cache' }, data: { state: 'closed' } },
      { entryId: 'dr1', kind: 'change', at: '2026-12-10T12:10:00Z', by: { memberId: 'alex', name: 'Alex Rivera' }, about: { kind: 'change', id: 'github:acme/app#179', title: 'WIP token rotation' }, data: { state: 'draft' } },
    ],
  };
  const cdLines = timelineEvents(closedAndDraft).filter(e => e.kind === 'change');
  assert.deepEqual(cdLines.map(l => [l.state, l.text, l.status, l.change]), [
    ['closed', 'Closed', null, 'Retry on 429'],
    ['closed', 'Sam Chen closed', null, 'Drop old cache'],
    ['draft', 'Alex Rivera', 'Draft', 'WIP token rotation'],
  ]);
});

test('a sandbox start shimmers only while it is the last line on the timeline', () => {
  const starts = [
    { sandboxId: 'sb-1', source: 'thread-image', reason: 'standard-image', at: '2026-11-21T13:18:00Z' },
    { sandboxId: 'sb-2', source: 'thread-image', reason: 'standard-image', at: '2026-11-21T14:02:00Z' },
  ];
  const events = timelineEvents({ id: 't', projectId: 'p', title: 'Bind checkout', members, teamWork: { state: 'running', startImages: starts } });
  const earlier = [{ id: 'm1', at: '2026-11-21T13:00:00Z' }];
  assert.equal(trailingSandboxStart(timelinePlacements(earlier, events), earlier.length), 'start:sb-2');
  const later = [...earlier, { id: 'm2', at: '2026-11-21T14:05:00Z' }];
  assert.equal(trailingSandboxStart(timelinePlacements(later, events), later.length), null);
  assert.equal(trailingSandboxStart([], 0), null);
});

test('an approval that no longer counts has its own line, a key event, beside the one line of its change', () => {
  const about = { kind: 'change', id: 'submission:a', title: 'Add a greeting' };
  const summary = 'The change “Add a greeting” was updated after Ana approved it, so that approval no longer counts and the new version needs a review';
  const events = timelineEvents({
    ...talked, knowledgeProposals: [],
    conversation: [
      { entryId: 'a1', kind: 'change', at: '2026-11-24T10:00:00Z', summary: 'raised', by: { memberId: 'max', name: 'Max' }, about, data: { state: 'raised' } },
      { entryId: 'a2', kind: 'change', at: '2026-11-24T11:00:00Z', summary, by: null, about, data: { state: 'updated', approvalDropped: true } },
      { entryId: 'a3', kind: 'change', at: '2026-11-24T12:00:00Z', summary: 'merged', by: { memberId: 'ed', name: 'Edwin' }, about, data: { state: 'merged' } },
    ],
  });
  const told = events.filter(event => event.key.startsWith('entry:'));
  assert.deepEqual(told.map(event => event.text), [summary]);
  assert.equal(isKeyTimelineEvent(told[0]), true);
  assert.equal(events.filter(event => event.kind === 'change').length, 1);
});
