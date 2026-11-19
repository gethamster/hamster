import test from 'node:test';
import assert from 'node:assert/strict';
import { previewLine, previewPlacements } from './preview-line.mjs';

const thread = '3f2a1c9e-1b2c-4d5e-8f90-0123456789ab';

test('a member who can run the thread gets the stable link and the early wake', () => {
  assert.deepEqual(previewLine(thread, { port: 3000, name: 'web', active: true, canOpen: true }), {
    label: 'Live app preview',
    active: true,
    href: `/sandbox-previews/open/${thread}/3000`,
    wake: `/api/v1/threads/${thread}/previews/3000/wake`,
  });
  assert.equal(previewLine(thread.toUpperCase(), { port: 3000, active: true, canOpen: true }).href,
    `/sandbox-previews/open/${thread}/3000`);
});

test('a reader sees the preview without a link, and a stopped preview has none', () => {
  assert.deepEqual(previewLine(thread, { port: 3000, name: 'web', active: true, canOpen: false }),
    { label: 'Live app preview · only people who can run this thread can open it', active: true, href: null, wake: null });
  assert.deepEqual(previewLine(thread, { port: 3000, name: 'web', active: false, canOpen: true }),
    { label: 'App preview ended', active: false, href: null, wake: null });
  assert.equal(previewLine(thread, { port: 3000, name: 'Evil <b>', active: true, canOpen: true }, true).label, 'Live app preview · app');
});

test('malformed records show nothing rather than a guess', () => {
  for (const preview of [null, undefined, {}, { port: 80 }, { port: 70000 }, { port: '3000' }, { port: 3000.5 }]) {
    assert.equal(previewLine(thread, preview), null);
  }
  assert.equal(previewLine('not-a-thread', { port: 3000, active: true, canOpen: true }), null);
});

test('previews sit before the first later message', () => {
  const at = s => `2026-01-01T00:00:${s}Z`;
  const messages = [{ at: at('05') }, { at: at('20') }];
  const placed = previewPlacements(thread, messages, [
    { port: 3000, name: 'web', active: true, canOpen: true, at: at('10') },
    { port: 4000, name: 'api', active: false, at: at('30') },
    { port: 5000, active: true, at: 'unknown' },
    { port: 1 },
  ]);
  assert.deepEqual(placed.map(p => p.index), [1, 2, 0]);
  assert.equal(placed[0].line.href, `/sandbox-previews/open/${thread}/3000`);
  assert.deepEqual(previewPlacements(thread, messages, undefined), []);
});

test('a stopped preview of an app that runs again is left out, and one app shows no name', () => {
  // Staging, 19 November 2026, thread 1dd38f9f: "Preview stopped: web on port 8000" sat above
  // "Preview: web on port 8000" for the same app, started again by a later generation.
  const placed = previewPlacements(thread, [], [
    { port: 8000, name: 'web', active: false, generation: 1 },
    { port: 8000, name: 'web', active: true, canOpen: true, generation: 2 },
  ]);
  assert.deepEqual(placed.map(p => p.line.label), ['Live app preview']);
  const two = previewPlacements(thread, [], [
    { port: 3000, name: 'web', active: true, canOpen: true },
    { port: 4000, name: 'api', active: false },
  ]);
  assert.deepEqual(two.map(p => p.line.label), ['Live app preview · web', 'App preview ended · api']);
});
