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

test('computeVirtualWindow uses measured heights and average fallback for wrapped rows', () => {
  const measuredHeights = new Map();
  // Simulate 240 wrapped span rows that actually measure 100px each despite a 44px initial estimate.
  for (let i = 0; i < 20; i++) measuredHeights.set(i, 100);
  const result = computeVirtualWindow({
    count: 240,
    threshold: 100,
    estimateRowHeight: 44,
    overscan: 15,
    scrollOffset: 4800, // row 48 at 100px/row (not row 109 at 44px/row)
    viewportHeight: 800,
    measuredHeights,
    averageRowHeight: 100,
  });
  assert.equal(result.virtualized, true);
  assert.equal(result.start, 33); // 48 - 15
  assert.equal(result.end, 71);   // 56 + 15
  assert.equal(result.topPad, 3300);
  assert.equal(result.bottomPad, (240 - 71) * 100);
});

test('computeVirtualWindow handles non-uniform measured heights accurately', () => {
  const measuredHeights = new Map([
    [0, 120],
    [1, 80],
    [2, 100],
  ]);
  const result = computeVirtualWindow({
    count: 100,
    threshold: 50,
    estimateRowHeight: 50,
    overscan: 1,
    scrollOffset: 250, // falls inside row 2 (offsets 0..120, 120..200, 200..300)
    viewportHeight: 200,
    measuredHeights,
    averageRowHeight: 100,
  });
  assert.equal(result.virtualized, true);
  assert.equal(result.start, 1); // firstVisible=2, minus overscan 1
  assert.equal(result.topPad, 120); // exact height of row 0
  assert.equal(result.end, 6); // visible covers rows 2, 3, 4 (300..500), plus overscan 1
});
