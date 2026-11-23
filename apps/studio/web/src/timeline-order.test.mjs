import test from 'node:test';
import assert from 'node:assert/strict';
import { inTimeOrder } from './timeline-order.mjs';

test('lines, previews and media between two messages read by their own time, not lines first and media last', () => {
  const entries = [
    { key: 'raised', at: '2026-11-23T22:22:10Z' },
    { key: 'joined', at: '2026-11-23T22:24:00Z' },
    { key: 'preview', at: '2026-11-23T22:22:30Z' },
    { key: 'media', at: '2026-11-23T22:22:40Z' },
  ];
  assert.deepEqual(inTimeOrder(entries).map(entry => entry.key), ['raised', 'preview', 'media', 'joined']);
});

test('entries at the same time keep their kind order, and one without a time keeps its place after the one before it', () => {
  const entries = [
    { key: 'line', at: '2026-11-23T22:22:00Z' },
    { key: 'untimed', at: null },
    { key: 'media', at: '2026-11-23T22:22:00Z' },
    { key: 'earlier', at: '2026-11-23T22:21:00Z' },
  ];
  assert.deepEqual(inTimeOrder(entries).map(entry => entry.key), ['earlier', 'line', 'untimed', 'media']);
});
