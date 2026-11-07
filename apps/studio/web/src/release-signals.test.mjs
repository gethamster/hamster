import test from 'node:test';
import assert from 'node:assert/strict';
import { addReleaseSignal, releaseSignalsFor } from './release-signals.mjs';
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
});
test('signals reject unreleased, blank and oversized observations', () => {
  assert.throws(() => addReleaseSignal(reviewed(), 'Too early'));
  const t = released();
  for (const text of ['', ' ', 'a'.repeat(4001), null]) assert.throws(() => addReleaseSignal(t, text));
});
