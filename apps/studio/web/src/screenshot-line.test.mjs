import test from 'node:test';
import assert from 'node:assert/strict';
import { screenshotPairs } from './screenshot-line.mjs';

const thread = '3f2a1c9e-1b2c-4d5e-8f90-0123456789ab';
const at = s => `2026-01-01T00:00:${s}Z`;
const url = id => `/api/v1/threads/${thread}/screenshots/${id}`;

test('a generation\'s before and after form one pair at its newest shot', () => {
  const messages = [{ at: at('05') }, { at: at('20') }];
  const placed = screenshotPairs(thread, messages, [
    { id: 'b1', label: 'before', generation: 1, at: at('10') },
    { id: 'a1', label: 'after', generation: 1, at: at('30') },
  ]);
  assert.deepEqual(placed, [{ index: 2, pair: {
    key: '1',
    before: { name: 'Before', src: url('b1') }, after: { name: 'After', src: url('a1') },
  } }]);
});

test('an after-only generation keeps its own card', () => {
  const placed = screenshotPairs(thread, [], [
    { id: 'b1', label: 'before', generation: 1, at: at('10') },
    { id: 'a2', label: 'after', generation: 2, at: at('40') },
  ]);
  assert.equal(placed.length, 2);
  assert.deepEqual(placed[1].pair, { key: '2', before: null, after: { name: 'After', src: url('a2') } });
});

test('records never point elsewhere and malformed ones show nothing', () => {
  const [{ pair }] = screenshotPairs(thread, [], [
    { id: '../../x', label: 'after', path: 'https://evil.example/' },
  ]);
  assert.equal(pair.after.src, `/api/v1/threads/${thread}/screenshots/..%2F..%2Fx`);
  assert.deepEqual(screenshotPairs(thread, [], [null, {}, { id: 'x', label: 'during' }, { label: 'before' }]), []);
  assert.deepEqual(screenshotPairs(thread, [], undefined), []);
  assert.deepEqual(screenshotPairs('', [], [{ id: 'x', label: 'after' }]), []);
});

test('an untimed pair goes first', () => {
  assert.equal(screenshotPairs(thread, [{ at: at('05') }], [{ id: 'a', label: 'after', at: 'unknown' }])[0].index, 0);
});
