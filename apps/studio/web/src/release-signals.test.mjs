import test from 'node:test';
import assert from 'node:assert/strict';
import { createThread, transition, encode, decode, addMember } from './workflow.mjs';
import { jobsFor } from './jobs.mjs';
import { addReleaseSignal, releaseSignalsFor } from './release-signals.mjs';
const reviewed = () => transition(transition(transition(createThread('Calculator', 'signals'), 'build', 'owner'), 'complete', 'owner'), 'review', 'owner');
test('two distinct approvals release once and retain both identities', () => {
  let t = addMember(reviewed(), 'Sam', 'reviewer');
  t = { ...t, jobs: { ...jobsFor(t), secondApprover: 'member-2' } };
  t = transition(t, 'release', 'owner');
  assert.equal(t.phase, 'review');
  assert.throws(() => transition(t, 'release', 'owner'));
  t = transition(t, 'release', 'member-2');
  assert.equal(t.phase, 'released');
  assert.equal(t.records.releases.length, 1);
  assert.equal(t.records.approvals[0].signoffs.length, 2);
  assert.ok(decode(encode([t])));
});
test('release observations persist with their source version without modifying evidence', () => {
  const t = transition(reviewed(), 'release', 'owner');
  const next = addReleaseSignal(t, '  Keyboard entry is hard to discover.  ');
  assert.equal(releaseSignalsFor(t).length, 0);
  assert.equal(releaseSignalsFor(next)[0].text, 'Keyboard entry is hard to discover.');
  assert.equal(releaseSignalsFor(next)[0].releaseId, t.records.releases[0].id);
  assert.equal(releaseSignalsFor(next)[0].revision, 1);
  assert.deepEqual(next.records.releases, t.records.releases);
  assert.deepEqual(releaseSignalsFor(decode(encode([next]))[0]), releaseSignalsFor(next));
});
test('signals reject unreleased, blank, oversized, and tampered source data', () => {
  assert.throws(() => addReleaseSignal(reviewed(), 'Too early'));
  const t = transition(reviewed(), 'release', 'owner');
  for (const text of ['', ' ', 'a'.repeat(4001), null]) assert.throws(() => addReleaseSignal(t, text));
  const next = addReleaseSignal(t, 'Observation');
  const invalid = {...next, records: {...next.records, signals: [{...next.records.signals[0], releaseId: 'missing'}]}};
  assert.equal(decode(JSON.stringify({version:3, threads:[invalid]})), null);
});

test('invalid persisted signal collections are rejected, absent collections stay compatible', () => {
  const t = transition(reviewed(), 'release', 'owner');
  assert.ok(decode(encode([t])));
  for (const signals of [null, false, 0, '', {}, [null]]) {
    assert.equal(decode(JSON.stringify({version:3, threads:[{...t, records:{...t.records, signals}}]})), null);
  }
});
