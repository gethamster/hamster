import test from 'node:test';
import assert from 'node:assert/strict';
import { changeOrigin, involvedPeople, roleWords, threadArtifacts, threadChanges } from './thread-artifacts.mjs';

const threadId = '7c1e2f4a-0b9d-4c3e-8f21-5a6b7c8d9e0f';
const base = {
  id: threadId, projectId: 'project', members: [{ id: 'ada', name: 'Ada Lovelace', role: 'owner' }],
  records: { artifacts: [] }, knowledgeProposals: [],
  teamWork: { state: null, progress: null, attention: { stage: 'Idea', state: 'Working', waitingFor: null }, sourceChanges: [], workspace: null, previews: [] },
};
const doc = (status) => `---\ntype: decision\ntitle: Retry checkout\n${status ? `supabuild:\n  status: ${status}\n` : ''}---\n\n# Retry checkout\n`;

test('a thread with nothing produced has no artifacts', () => {
  assert.deepEqual(threadArtifacts(base), []);
});

test('knowledge shows its standing from its frontmatter and opens in the thread', () => {
  const artifacts = [
    { id: 'a1', fileId: 'f1', title: 'Retry checkout', path: 'decisions/retry.md', content: doc('accepted') },
    { id: 'a2', fileId: 'f2', title: null, path: 'notes/plan.md', content: '# Plan' },
  ];
  const list = threadArtifacts({ ...base, records: { artifacts } });
  assert.deepEqual(list.map(item => [item.kind, item.title, item.label, item.artifactId, item.href]), [
    ['knowledge', 'Retry checkout', 'Accepted', 'a1', null],
    ['knowledge', 'plan.md', 'Reference', 'a2', null],
  ]);
});

test('a proposal no artifact shows links to the Knowledge page at its revision; one an artifact shows is not repeated', () => {
  const proposal = { fileId: 'f9', revision: 'r9', current: true, headRevision: 'r9', applicability: '', file: { id: 'f9', path: 'decisions/new.md', content: doc('proposed') } };
  const shown = { ...proposal, fileId: 'f1', file: { ...proposal.file, id: 'f1' } };
  const list = threadArtifacts({
    ...base,
    records: { artifacts: [{ id: 'a1', fileId: 'f1', title: 'Retry checkout', path: 'decisions/retry.md', content: '# no frontmatter' }] },
    knowledgeProposals: [proposal, shown],
  });
  assert.equal(list.length, 2);
  // The artifact has no status of its own, but a current proposal of its file stands for it.
  assert.equal(list[0].label, 'Proposed');
  // Its entry offers that proposal's decision.
  assert.equal(list[0].proposal, shown);
  assert.equal(list[1].title, 'Retry checkout');
  assert.equal(list[1].label, 'Proposed');
  assert.equal(list[1].href, '#knowledge&project=project&doc=f9');
  assert.equal(list[1].proposal, proposal);
  // Accepted at its revision, it reads Accepted though its file still says proposed.
  const accepted = threadArtifacts({ ...base, knowledgeProposals: [{ ...proposal, current: false, acceptedAt: '2026-11-21T13:25:00Z' }] });
  assert.equal(accepted[0].label, 'Accepted');
  // A decided proposal offers no decision.
  assert.equal(accepted[0].proposal, null);
});

test('a change is named by its own words and says its state, repository and where it came from', () => {
  const sourceChanges = [
    { id: 'submission:1', repository: 'system-0123456789abcdef0123456789abcdef/shop', state: 'pending', branch: `threads/${threadId}`, requestedBy: 'Delivery' },
    { id: 'submission:2', repository: 'gethamster/shop', state: 'held', branch: 'feature/retry-failed-payments', requestedBy: 'Grace Hopper' },
    { id: 'submission:3', repository: 'gethamster/shop', state: 'merged', sourceBranch: 'fix/x', subject: 'Retry a failed payment once', raisedBy: 'Ada' },
  ];
  // Listed apart from the artifacts: what waits for a merge first, then what is settled.
  const reordered = threadChanges({ ...base, teamWork: { ...base.teamWork, sourceChanges: [sourceChanges[2], sourceChanges[0]] } });
  assert.deepEqual(reordered.map(change => change.state), ['pending', 'merged']);
  const list = threadChanges({ ...base, teamWork: { ...base.teamWork, sourceChanges } });
  assert.deepEqual(list.map(item => [item.title, item.label, item.meta]), [
    ['shop', 'Awaiting approval', 'shop · From the delivery sandbox'],
    ['Retry failed payments', 'Needs attention', 'gethamster/shop · Raised by Grace Hopper from feature/retry-failed-payments'],
    ['Retry a failed payment once', 'Merged', 'gethamster/shop · Raised by Ada from fix/x'],
  ]);
  // The sandbox's own change takes what the delivery said it delivered, then its scope.
  const delivered = { ...base.teamWork, sourceChanges: [sourceChanges[0]], results: [{ delivered: { title: 'Retry checkout payments', repositories: [] } }] };
  assert.equal(threadChanges({ ...base, teamWork: delivered })[0].title, 'Retry checkout payments');
  const scoped = { ...base.teamWork, sourceChanges: [sourceChanges[0]], scopeBinding: { revision: 'r', scope: { title: 'Checkout retries', path: 's.md' }, decisions: [], method: [] } };
  assert.equal(threadChanges({ ...base, teamWork: scoped })[0].title, 'Checkout retries');
  assert.equal(list[0].href, '#releases?project=project&change=submission%3A1');
  // Without a project the viewer reads no changes.
  assert.deepEqual(threadChanges({ ...base, projectId: null, teamWork: { ...base.teamWork, sourceChanges } }), []);
});

test('the origin degrades to the delivery sandbox without a branch name and prefers the raised branch', () => {
  assert.equal(changeOrigin({}).from, 'sandbox');
  assert.equal(changeOrigin({ branch: 'threads/x' }).from, 'sandbox');
  assert.deepEqual(changeOrigin({ sourceBranch: 'fix/a', branch: 'threads/x', raisedBy: 'Ada' }),
    { from: 'branch', branch: 'fix/a', raisedBy: 'Ada', words: 'Raised by Ada from fix/a' });
  assert.equal(changeOrigin({ branch: 'fix/b' }).words, 'Raised from fix/b');
});

test('delegated work is one delivery sandbox with its status and summary, and an open preview is its link', () => {
  const work = {
    ...base.teamWork, state: 'running', progress: 'Editing files',
    attention: { stage: 'Execution in progress', state: 'Working', waitingFor: null },
    workspace: { phase: 'running', generation: 2 },
    sandbox: { size: 'large', docker: true, words: 'Large, with Docker' },
    previews: [{ port: 5173, active: true, canOpen: true }],
  };
  const [sandbox] = threadArtifacts({ ...base, teamWork: work });
  assert.deepEqual(sandbox, {
    kind: 'sandbox', key: 'sandbox:2', title: 'Delivery sandbox', status: 'Working', shape: 'Large, with Docker', summary: 'Editing files', report: null,
    href: `/sandbox-previews/open/${threadId}/5173`, linkLabel: 'Open preview',
  });
  const [closed] = threadArtifacts({ ...base, teamWork: { ...work, previews: [{ port: 5173, active: false }] } });
  assert.equal(closed.href, null);
  // Before an owner reported a size, the sandbox shows none; it never names the runtime.
  const [unsized] = threadArtifacts({ ...base, teamWork: { ...work, sandbox: null } });
  assert.equal(unsized.shape, null);
  assert.doesNotMatch(JSON.stringify(sandbox), /kata/i);
});

test('the artifacts are knowledge, then the delivery sandbox; changes are listed apart', () => {
  const list = threadArtifacts({
    ...base,
    records: { artifacts: [{ id: 'a1', fileId: 'f1', title: 'Doc', path: 'notes/doc.md', content: '' }] },
    teamWork: { ...base.teamWork, state: 'completed', progress: 'Done', sourceChanges: [{ id: 'c', repository: 'r', state: 'merged' }] },
  });
  // Changes are listed apart, in their own section (`threadChanges`).
  assert.deepEqual(list.map(item => item.kind), ['knowledge', 'sandbox']);
});

test('who is involved lists the members, then local sessions on their rows or on their own', () => {
  assert.equal(roleWords('owner'), 'Thread owner');
  assert.equal(roleWords('member'), 'Participant');
  assert.deepEqual(involvedPeople(base), [{ id: 'ada', name: 'Ada Lovelace', detail: 'Thread owner' }]);
  const localSessions = [
    { memberId: 'ada', repository: 'system-0123456789abcdef0123456789abcdef/shop', branch: 'feature/retry' },
    { memberId: 'grace', name: 'Grace Hopper', repository: 'gethamster/shop', branch: 'fix/totals' },
  ];
  assert.deepEqual(involvedPeople({ ...base, localSessions }), [
    { id: 'ada', name: 'Ada Lovelace', detail: 'Thread owner · Working from a local session on shop feature/retry' },
    { id: 'session:grace:fix/totals', name: 'Grace Hopper', detail: 'Working from a local session on gethamster/shop fix/totals' },
  ]);
  // A record this version cannot read is left out.
  assert.equal(involvedPeople({ ...base, localSessions: 'unknown' }).length, 1);
});

test('knowledge says what kind it is beside where it lives', () => {
  const note = (type, status) => `---\ntype: ${type}\ntitle: T\n${status ? `supabuild:\n  status: ${status}\n` : ''}---\n`;
  const artifacts = [
    { id: 'l', fileId: 'l', title: 'L', path: 'notes/lessons/l.md', content: note('note') },
    { id: 'r', fileId: 'r', title: 'R', path: 'notes/results/oss-system--x.md', content: note('note') },
    { id: 'd', fileId: 'd', title: 'D', path: 'decisions/d.md', content: note('decision', 'proposed') },
    { id: 'a', fileId: 'a', title: 'A', path: 'decisions/a.md', content: note('decision', 'accepted') },
  ];
  assert.deepEqual(threadArtifacts({ ...base, records: { artifacts } }).map(item => [item.type, item.meta, item.label]), [
    ['lesson', 'Lesson · notes/lessons/l.md', 'Reference'],
    ['result', 'Result · notes/results/oss-system--x.md', 'Reference'],
    ['decision', 'Decision · decisions/d.md', 'Proposed'],
    ['decision', 'Decision · decisions/a.md', 'Accepted'],
  ]);
});

test('a change says who merged it and whether it still waits, and each state and standing has its dot', () => {
  const thread = { id: 't', projectId: 'p', records: { artifacts: [] }, knowledgeProposals: [], teamWork: { sourceChanges: [
    { id: 'submission:1', repository: 'acme/shop', state: 'merged', sourceBranch: 'grace/retry', raisedBy: 'Grace', approvedBy: 'Ada' },
    { id: 'submission:2', repository: 'acme/shop', state: 'held', sourceBranch: 'grace/badge', raisedBy: 'Grace' },
    { id: 'submission:3', repository: 'acme/shop', state: 'pending', sourceBranch: 'grace/count', raisedBy: 'Grace' },
  ] } };
  const [held, pending, merged] = threadChanges(thread);
  assert.equal(merged.meta, 'acme/shop · Raised by Grace from grace/retry · Merged by Ada');
  assert.deepEqual([held.tone, held.open, pending.tone, pending.open, merged.tone, merged.open], ['attention', true, 'waiting', true, 'done', false]);
  const decision = status => `---\ntype: decision\ntitle: D\nsupabuild:\n  status: ${status}\n---\n`;
  const tones = threadArtifacts({ ...thread, teamWork: {}, records: { artifacts: [
    { id: 'a', fileId: 'a', path: 'decisions/a.md', content: decision('accepted') },
    { id: 'b', fileId: 'b', path: 'decisions/b.md', content: decision('retired') },
    { id: 'c', fileId: 'c', path: 'notes/c.md', content: '---\ntype: note\n---\n' },
  ] } }).map(artifact => artifact.tone);
  assert.deepEqual(tones, ['done', 'ended', null]);
});

test('a lesson brought to the thread as a proposal reads as reference, by its kind, with no decision', () => {
  const lesson = '---\ntype: note\ntitle: Cookies clear at sign-out\n---\nKeep carts on the account.\n';
  const decision = '---\ntype: decision\ntitle: Refresh prices\nsupabuild:\n  status: proposed\n---\n';
  const proposal = (fileId, path, content) => ({ fileId, revision: 'r', current: true, headRevision: 'r', applicability: '', file: { id: fileId, path, content } });
  const [onThread, alone, real] = threadArtifacts({ id: 't', projectId: 'p', teamWork: {},
    records: { artifacts: [{ id: 'a', fileId: 'l', path: 'notes/lessons/cookies.md', content: lesson }] },
    knowledgeProposals: [proposal('l', 'notes/lessons/cookies.md', lesson), proposal('r1', 'notes/results/x.md', '---\ntype: note\ntitle: Result\n---\n'), proposal('d', 'decisions/prices.md', decision)] });
  assert.deepEqual([onThread.label, onThread.meta.split(' · ')[0], onThread.proposal], ['Reference', 'Lesson', null]);
  assert.deepEqual([alone.label, alone.meta.split(' · ')[0], alone.proposal], ['Reference', 'Result', null]);
  assert.equal(real.label, 'Proposed');
  assert.ok(real.proposal, 'a real proposal keeps its decision');
});
