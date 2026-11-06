import test from 'node:test';
import assert from 'node:assert/strict';
import { startImageLine, startImagePlacements } from './start-image.mjs';

const thread = `registry.example/thread-minion@sha256:${'c'.repeat(64)}`;
const snapshot = { sandboxId: 's1', source: 'snapshot', image: `registry.example/snapshots/t/p@sha256:${'1'.repeat(64)}`,
  projectName: 'Atlas', sourceCommit: '995be55'.padEnd(40, '0'), repository: 'acme/atlas' };
const plain = reason => ({ sandboxId: 's1', source: 'thread-image', image: thread, reason, projectName: 'Atlas' });

test('each access decision reads as one plain sentence', () => {
  assert.equal(startImageLine(snapshot), 'Started from the Atlas snapshot (built from acme/atlas @ 995be55)');
  assert.equal(startImageLine({ ...snapshot, sourceCommit: null }), 'Started from the Atlas snapshot');
  assert.equal(startImageLine({ sandboxId: 's1', source: 'operator', image: thread }), 'Started from the operator-configured snapshot');
  assert.equal(startImageLine(plain('stale-base')), 'Started on the plain thread image: the snapshot is being rebuilt for the new thread image');
  assert.equal(startImageLine(plain('no-snapshot')), 'Started on the plain thread image: Atlas has no sandbox snapshot yet');
  assert.equal(startImageLine(plain('not-digest-pinned')), 'Started on the plain thread image: the recorded snapshot was refused (its image is not pinned by digest)');
  assert.equal(startImageLine(plain('outside-repository')), "Started on the plain thread image: the recorded snapshot was refused (its image is outside this project's snapshot repository)");
  for (const reason of ['other-project', 'no-snapshot-repository', 'base-not-pinned', 'thread-image-not-pinned', 'unverified']) {
    assert.match(startImageLine(plain(reason)), /^Started on the plain thread image: the recorded snapshot was refused \(.+\)$/, reason);
  }
});

test('a Docker promotion is a new placement and says so', () => {
  assert.equal(startImageLine({ ...snapshot, promoted: true }), 'Moved to the Docker runtime: started from the Atlas snapshot (built from acme/atlas @ 995be55)');
  assert.equal(startImageLine({ ...plain('stale-base'), promoted: true }), 'Moved to the Docker runtime: started on the plain thread image: the snapshot is being rebuilt for the new thread image');
});

test('unknown or malformed records show nothing rather than a guess', () => {
  for (const start of [null, undefined, 'snapshot', {}, { source: 'elsewhere' }, plain('a-new-reason'), plain(undefined)]) {
    assert.equal(startImageLine(start), null);
  }
});

test('lines sit before the first later message, in time order', () => {
  const at = s => `2026-01-01T00:00:${s}Z`;
  const messages = [{ at: at('05') }, { at: at('20') }, { at: at('40') }];
  const placed = startImagePlacements(messages, [{ ...snapshot, at: at('10') }, { ...plain('stale-base'), promoted: true, at: at('50') }]);
  assert.deepEqual(placed.map(p => p.index), [1, 3]);
  assert.match(placed[1].line, /^Moved to the Docker runtime/);
  assert.deepEqual(startImagePlacements(messages, [{ ...snapshot, at: 'unknown' }]).map(p => p.index), [0]);
  assert.deepEqual(startImagePlacements(messages, [{ source: 'elsewhere', at: at('10') }]), []);
  assert.deepEqual(startImagePlacements(messages, undefined), []);
});

test('standard image provenance reports the observed dependency result', () => {
  assert.equal(startImageLine({ ...plain('standard-image'), dependencyPreparation: { status: 'reused' } }), 'Started on the standard thread image · prepared dependencies reused');
  assert.equal(startImageLine({ ...plain('standard-image'), dependencyPreparation: { status: 'installing_normally', reason: 'No matching artifact.' } }), 'Started on the standard thread image · installing dependencies normally (No matching artifact.)');
});
