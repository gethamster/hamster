import assert from 'node:assert/strict';
import test from 'node:test';
import { previousMonth, projected, usd } from './admin/usage-format.mjs';

test('dollar cells show a dash for nothing and a floor for fractions of a cent', () => {
  assert.equal(usd(0), '—');
  assert.equal(usd(0.004), '<$0.01');
  assert.equal(usd(0.186), '$0.19');
  assert.equal(usd(12), '$12.00');
});

test('previous month crosses the year', () => {
  assert.equal(previousMonth('2026-11'), '2026-10');
  assert.equal(previousMonth('2027-01'), '2026-12');
});

test('projection scales the current month only, after its first day', () => {
  // 15 of 30 days of November have passed: half the month.
  assert.equal(projected(1, '2026-11', new Date(Date.UTC(2026, 10, 16))), 2);
  assert.equal(projected(1, '2026-11', new Date(Date.UTC(2026, 10, 1, 12))), null);
  assert.equal(projected(1, '2026-10', new Date(Date.UTC(2026, 10, 16))), null);
});
