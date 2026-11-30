import assert from 'node:assert/strict';
import test from 'node:test';
import { MAX_PAGE_HEIGHT, leftItsPage, pageHeight } from './html-frame.mjs';

const frame = {};

test('a height is taken only from the frame, in the one shape, capped', () => {
  assert.equal(pageHeight({ source: frame, data: { hamsterMediaHeight: 321.2 } }, frame), 322);
  assert.equal(pageHeight({ source: frame, data: { hamsterMediaHeight: 99999 } }, frame), MAX_PAGE_HEIGHT);
  assert.equal(pageHeight({ source: frame, data: { hamsterMediaHeight: -5 } }, frame), 1);
  // Another window, even with the right shape.
  assert.equal(pageHeight({ source: {}, data: { hamsterMediaHeight: 300 } }, frame), null);
  assert.equal(pageHeight({ source: frame, data: { hamsterMediaHeight: 300 } }, null), null);
  // Any other shape.
  for (const data of [
    300, '300', null, [300], { hamsterMediaHeight: '300' }, { hamsterMediaHeight: Number.NaN },
    { hamsterMediaHeight: Infinity }, { hamsterMediaHeight: 300, navigate: 'https://example.com' },
    { height: 300 }, {},
  ]) {
    assert.equal(pageHeight({ source: frame, data }, frame), null, JSON.stringify(data));
  }
});

test('a second load unloads the frame', () => {
  assert.equal(leftItsPage(1), false);
  assert.equal(leftItsPage(2), true);
  assert.equal(leftItsPage(3), true);
});
