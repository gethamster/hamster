import test from 'node:test';
import assert from 'node:assert/strict';
import { walkthroughs } from './walkthrough-line.mjs';

const thread = '3f2a1c9e-1b2c-4d5e-8f90-0123456789ab';
const at = s => `2026-01-01T00:00:${s}Z`;
const url = id => `/api/v1/threads/${thread}/screenshots/${id}`;
const item = (id, index, caption, extra = {}) => ({ id, index, caption, generation: 1, at: at('10'), ...extra });

test('a generation\'s items form one walkthrough in index order, placed at its newest item', () => {
  const messages = [{ at: at('05') }, { at: at('20') }];
  const placed = walkthroughs(thread, messages, [
    item('m', 2, 'On a phone', { at: at('30') }),
    item('r', 0, 'The new settings page'),
  ]);
  assert.deepEqual(placed, [{ index: 2, at: at('30'), walkthrough: { key: '1', rows: [
    [{ index: 0, name: 'The new settings page', src: url('r') }],
    [{ index: 2, name: 'On a phone', src: url('m') }],
  ] } }]);
});

test('a before followed by an after is one pair; any other side stands alone and says so', () => {
  const [{ walkthrough }] = walkthroughs(thread, [], [
    item('b', 0, 'Gray button', { side: 'before' }),
    item('a', 1, 'Green button', { side: 'after' }),
    item('x', 2, 'Only the after', { side: 'after' }),
    item('y', 3, 'A lone before', { side: 'before' }),
    item('z', 4, 'Mobile'),
  ]);
  assert.deepEqual(walkthrough.rows.map(row => row.map(image => image.name)), [
    ['Before · Gray button', 'After · Green button'],
    ['After · Only the after'],
    ['Before · A lone before'],
    ['Mobile'],
  ]);
});

test('each sandbox generation keeps its own walkthrough, and a later item at an index replaces it', () => {
  const placed = walkthroughs(thread, [], [
    item('a1', 0, 'First take'),
    item('a2', 0, 'Retake'),
    item('g2', 0, 'Next sandbox', { generation: 2, at: at('40') }),
  ]);
  assert.deepEqual(placed.map(({ walkthrough }) => walkthrough.rows.map(row => row[0].name)), [['Retake'], ['Next sandbox']]);
});

test('records never point elsewhere, captions stay text, and malformed ones show nothing', () => {
  const [{ walkthrough }] = walkthroughs(thread, [], [
    item('../../x', 0, '<img src=x onerror=alert(1)>', { path: 'https://evil.example/' }),
  ]);
  assert.deepEqual(walkthrough.rows[0][0], { index: 0, name: '<img src=x onerror=alert(1)>', src: `/api/v1/threads/${thread}/screenshots/..%2F..%2Fx` });
  assert.deepEqual(walkthroughs(thread, [], [null, {}, { id: 'x', index: 0 }, { id: 'x', caption: 'c' }, { id: 'x', index: 1.5, caption: 'c' }, { index: 0, caption: 'c' }, { id: 'x', index: 0, caption: ' ' }]), []);
  assert.deepEqual(walkthroughs(thread, [], undefined), []);
  assert.deepEqual(walkthroughs('', [], [item('x', 0, 'c')]), []);
});

test('an untimed walkthrough goes first', () => {
  assert.equal(walkthroughs(thread, [{ at: at('05') }], [item('a', 0, 'c', { at: 'unknown' })])[0].index, 0);
});

test('a caption shows trimmed, as on the pull request', () => {
  const [{ walkthrough }] = walkthroughs(thread, [], [item('a', 0, '   Green button  ', { side: 'after' })]);
  assert.equal(walkthrough.rows[0][0].name, 'After · Green button');
});
