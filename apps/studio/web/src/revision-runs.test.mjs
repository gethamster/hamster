import test from 'node:test';
import assert from 'node:assert/strict';
import { changedLine, revisionRuns } from './revision-runs.mjs';
import { revisionEntryId, revisionVersions, timelineEvents } from './thread-timeline.mjs';

const revision = (id, at, from, added, sections = [], extra = {}) => ({
  entryId: id, kind: 'revision', at, summary: `Max revised the proposal “Plan”: v${from} → v${from + 1}`,
  by: { memberId: 'max', name: 'Max' }, to: [], about: { kind: 'document', id: 'doc', title: 'Plan' },
  data: { from, to: from + 1, linesAdded: added, linesRemoved: 1, sections, changed: `${added} lines added, 1 removed`,
    documentId: 'doc', revision: `r${from + 1}`, previousDocumentId: 'doc', previousRevision: `r${from}`, ...extra },
});
const comment = (id, at) => ({ entryId: id, kind: 'comment', at, summary: 'Ana commented', by: { memberId: 'ana', name: 'Ana' }, to: [], about: null, body: 'Why?', data: {} });

// A proposal revised three times in a row, then once more after a comment.
const conversation = [
  revision('a', '2026-11-26T01:00:00Z', 1, 3, ['Decision']),
  revision('b', '2026-11-26T01:05:00Z', 2, 4, ['Options', 'Decision']),
  revision('c', '2026-11-26T01:20:00Z', 3, 5),
  comment('x', '2026-11-26T01:21:00Z'),
  revision('d', '2026-11-26T01:22:00Z', 4, 2, ['Consequences']),
];

test('back-to-back revisions are one entry, and a comment breaks the run', () => {
  const runs = revisionRuns(conversation);
  assert.deepEqual(runs.map(entry => entry.entryId), ['c', 'x', 'd']);
  const [run] = runs;
  assert.equal(run.summary, 'Max revised the proposal “Plan” 3 times: v1 → v4');
  assert.deepEqual(run.entryIds, ['a', 'b', 'c']);
  assert.equal(run.since, '2026-11-26T01:00:00Z');
  assert.equal(run.data.changed, '12 lines added, 3 removed; changed: Decision, Options');
  assert.deepEqual(run.revisions.map(step => [step.entryId, step.previousRevision, step.revision]), [['a', 'r1', 'r2'], ['b', 'r2', 'r3'], ['c', 'r3', 'r4']]);
  // The combined view compares the first version with the last.
  assert.deepEqual(revisionVersions(run), { documentId: 'doc', revision: 'r4', previousDocumentId: 'doc', previousRevision: 'r1' });
  assert.equal(runs[2], conversation[4], 'a lone revision stays as it is');
});

test('a long wait, another person, an answer or a pending change starts a new run', () => {
  const first = revision('a', '2026-11-26T01:00:00Z', 1, 1);
  const length = second => revisionRuns([first, second]).length;
  assert.equal(length({ ...revision('b', '2026-11-26T01:05:00Z', 2, 1), by: { memberId: 'ana', name: 'Ana' } }), 2);
  assert.equal(length(revision('b', '2026-11-26T01:31:00Z', 2, 1)), 2);
  assert.equal(length(revision('b', '2026-11-26T01:30:00Z', 2, 1)), 1);
  assert.equal(length(revision('b', '2026-11-26T01:05:00Z', 2, 1, [], { respondsTo: { by: 'Ana' } })), 2);
  assert.equal(length(revision('b', '2026-11-26T01:05:00Z', 2, 1, [], { pending: true })), 2);
  assert.equal(length({ ...revision('b', '2026-11-26T01:05:00Z', 2, 1), about: { kind: 'document', id: 'other' } }), 2);
});

test('the timeline shows the run as one line that opens on its combined changes', () => {
  const lines = timelineEvents({ projectId: 'p', title: 'T', conversation, records: { artifacts: [] } })
    .filter(event => event.kind === 'conversation');
  assert.deepEqual(lines.map(line => line.text), [
    'Max revised the proposal “Plan” 3 times: v1 → v4',
    'Max revised the proposal “Plan”: v4 → v5',
  ]);
  assert.equal(lines[0].detail, '12 lines added, 3 removed; changed: Decision, Options');
  assert.equal(revisionEntryId(lines[0].artifactId), 'c');
});

test('a run of wording fixes keeps every change note and says the title changed', () => {
  const fix = (id, at, note, titleBefore) => ({ entryId: id, kind: 'revision', at, by: { memberId: 'max', name: 'Max' }, about: { id: 'doc', title: 'Batch (8 s)' }, body: note,
    data: { amended: true, from: 1, to: 2, linesAdded: 0, linesRemoved: 0, sections: ['title'], changed: 'title changed', ...(titleBefore ? { titleBefore } : {}) } });
  const [run] = revisionRuns([fix('a', '2026-11-26T01:00:00Z', 'Title says 8 s.', 'Batch (5 s)'), fix('b', '2026-11-26T01:01:00Z', 'Reads better.')]);
  assert.equal(run.summary, 'Max fixed the wording of “Batch (8 s)” 2 times');
  assert.equal(run.data.changed, 'title changed');
  assert.equal(run.data.titleBefore, 'Batch (5 s)');
  assert.equal(run.body, 'Title says 8 s.\n\nReads better.');
  assert.equal(run.revisions[0].body, 'Title says 8 s.');
});

test('a single added line reads as singular', () => {
  assert.equal(changedLine(1, 0, []), '1 line added, 0 removed');
});
