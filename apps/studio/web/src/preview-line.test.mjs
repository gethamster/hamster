import test from 'node:test';
import assert from 'node:assert/strict';
import { previewLine, previewPlacements } from './preview-line.mjs';

const thread = '3f2a1c9e-1b2c-4d5e-8f90-0123456789ab';

test('an active preview links to its Studio path only', () => {
  assert.deepEqual(previewLine(thread, { port: 3000, name: 'web', active: true }),
    { label: 'Preview: web on port 3000', href: `/api/v1/threads/${thread}/previews/3000/` });
  assert.deepEqual(previewLine(thread, { port: 3000, name: 'web', active: false }),
    { label: 'Preview stopped: web on port 3000', href: null });
  assert.equal(previewLine(thread, { port: 3000, name: 'Evil <b>', active: true }).label, 'Preview: app on port 3000');
  // A server path field is never used as the link.
  assert.equal(previewLine(thread, { port: 3000, active: true, path: 'https://evil.example/' }).href, `/api/v1/threads/${thread}/previews/3000/`);
});

test('malformed records show nothing rather than a guess', () => {
  for (const preview of [null, undefined, {}, { port: 80 }, { port: 70000 }, { port: '3000' }, { port: 3000.5 }]) {
    assert.equal(previewLine(thread, preview), null);
  }
  assert.equal(previewLine('not-a-thread', { port: 3000, active: true }), null);
});

test('previews sit before the first later message', () => {
  const at = s => `2026-01-01T00:00:${s}Z`;
  const messages = [{ at: at('05') }, { at: at('20') }];
  const placed = previewPlacements(thread, messages, [
    { port: 3000, name: 'web', active: true, at: at('10') },
    { port: 4000, name: 'api', active: false, at: at('30') },
    { port: 5000, active: true, at: 'unknown' },
    { port: 1 },
  ]);
  assert.deepEqual(placed.map(p => p.index), [1, 2, 0]);
  assert.equal(placed[0].line.href, `/api/v1/threads/${thread}/previews/3000/`);
  assert.deepEqual(previewPlacements(thread, messages, undefined), []);
});
