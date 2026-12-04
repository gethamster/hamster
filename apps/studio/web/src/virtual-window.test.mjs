import test from 'node:test';
import assert from 'node:assert/strict';
import { computeVirtualWindow } from './virtual-window.mjs';

test('computeVirtualWindow disables virtualization at or below threshold', () => {
  const result = computeVirtualWindow({
    count: 50,
    threshold: 50,
    estimateRowHeight: 56,
    overscan: 12,
    scrollOffset: 400,
    viewportHeight: 800,
  });
  assert.deepEqual(result, {
    virtualized: false,
    start: 0,
    end: 50,
    topPad: 0,
    bottomPad: 0,
  });
});

test('computeVirtualWindow windows 300 threads at scroll top and mid-scroll', () => {
  const top = computeVirtualWindow({
    count: 300,
    threshold: 50,
    estimateRowHeight: 56,
    overscan: 12,
    scrollOffset: 0,
    viewportHeight: 900,
  });
  assert.equal(top.virtualized, true);
  assert.equal(top.start, 0);
  assert.equal(top.end, 29); // ceil(900/56)=17 + 12 overscan
  assert.equal(top.topPad, 0);
  assert.equal(top.bottomPad, (300 - 29) * 56);

  const mid = computeVirtualWindow({
    count: 300,
    threshold: 50,
    estimateRowHeight: 56,
    overscan: 12,
    scrollOffset: 5600, // row 100
    viewportHeight: 900,
  });
  assert.equal(mid.virtualized, true);
  assert.equal(mid.start, 88);
  assert.equal(mid.end, 129);
  assert.equal(mid.topPad, 88 * 56);
  assert.equal(mid.bottomPad, (300 - 129) * 56);
});

test('computeVirtualWindow windows 1000 diff lines and 300 spans within bounds', () => {
  const diff = computeVirtualWindow({
    count: 1000,
    threshold: 300,
    estimateRowHeight: 20,
    overscan: 30,
    scrollOffset: 0,
    viewportHeight: 544,
  });
  assert.equal(diff.virtualized, true);
  assert.equal(diff.start, 0);
  assert.equal(diff.end, 58); // ceil(544/20)=28 + 30 overscan

  const spans = computeVirtualWindow({
    count: 300,
    threshold: 100,
    estimateRowHeight: 44,
    overscan: 15,
    scrollOffset: 2200, // span 50
    viewportHeight: 700,
  });
  assert.equal(spans.virtualized, true);
  assert.equal(spans.start, 35);
  assert.equal(spans.end, 81);
});
