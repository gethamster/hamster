import test from 'node:test';
import assert from 'node:assert/strict';
import { addReleaseSignal, releaseSignalsFor, validReleaseSignals } from './release-signals.mjs';
const release = { id: 'signals:release:1', revision: 1 };
const reviewed = () => ({ id: 'signals', phase: 'review', revision: 1, records: { releases: [] } });
const released = () => ({ id: 'signals', phase: 'released', revision: 1, records: { releases: [release] } });
test('release observations persist with their source version without modifying evidence', () => {
  const t = released();
  const next = addReleaseSignal(t, '  Keyboard entry is hard to discover.  ');
  assert.equal(releaseSignalsFor(t).length, 0);
  assert.equal(releaseSignalsFor(next)[0].text, 'Keyboard entry is hard to discover.');
  assert.equal(releaseSignalsFor(next)[0].releaseId, release.id);
  assert.equal(releaseSignalsFor(next)[0].revision, 1);
  assert.deepEqual(next.records.releases, t.records.releases);
  assert.equal(validReleaseSignals(JSON.parse(JSON.stringify(next))), true);
});
test('signals reject unreleased, blank, oversized, and tampered source data', () => {
  assert.throws(() => addReleaseSignal(reviewed(), 'Too early'));
  const t = released();
  for (const text of ['', ' ', 'a'.repeat(4001), null]) assert.throws(() => addReleaseSignal(t, text));
  const next = addReleaseSignal(t, 'Observation');
  const invalid = {...next, records: {...next.records, signals: [{...next.records.signals[0], releaseId: 'missing'}]}};
  assert.equal(validReleaseSignals(invalid), false);
});

test('invalid persisted signal collections are rejected, absent collections stay compatible', () => {
  const t = released();
  assert.equal(validReleaseSignals(t), true);
  for (const signals of [null, false, 0, '', {}, [null]]) {
    assert.equal(validReleaseSignals({...t, records:{...t.records, signals}}), false);
  }
});
