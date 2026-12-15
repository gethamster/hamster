import assert from 'node:assert/strict';
import test from 'node:test';
import {
  MISSING_CHANNEL_LABEL,
  applyProjectOverrideChange,
  buildChannelRoutingOverrides,
  decodeEffectiveProjectChoice,
  encodeEffectiveProjectChoice,
  formatChannelLabel,
  normalizeProjectDraft,
  projectOverridesFromResponse,
} from './slack-channel-routing.mjs';

test('formatChannelLabel adds a single # prefix and preserves the missing-channel fallback', () => {
  assert.equal(formatChannelLabel({ id: 'C1', name: 'foundry-sync' }), '#foundry-sync');
  assert.equal(formatChannelLabel({ id: 'C2', name: '#already-prefixed' }), '#already-prefixed');
  assert.equal(formatChannelLabel({ id: 'C3', name: MISSING_CHANNEL_LABEL }), MISSING_CHANNEL_LABEL);
});

test('normalizeProjectDraft collapses overrides that match the org default back to inherit', () => {
  assert.deepEqual(normalizeProjectDraft({ mode: 'channel', channel: 'C1' }, 'C1'), { mode: 'default', channel: '' });
  assert.deepEqual(normalizeProjectDraft({ mode: 'channel', channel: 'C2' }, 'C1'), { mode: 'channel', channel: 'C2' });
  assert.deepEqual(normalizeProjectDraft({ mode: 'off', channel: '' }, ''), { mode: 'default', channel: '' });
  assert.deepEqual(normalizeProjectDraft({ mode: 'off', channel: '' }, 'C1'), { mode: 'off', channel: '' });
});

test('encode and decode effective project choice round-trip cleanly', () => {
  assert.equal(encodeEffectiveProjectChoice(undefined, 'C1'), 'channel:C1');
  assert.equal(encodeEffectiveProjectChoice(undefined, ''), 'off');
  assert.equal(encodeEffectiveProjectChoice({ mode: 'channel', channel: 'C2' }, 'C1'), 'channel:C2');
  assert.equal(encodeEffectiveProjectChoice({ mode: 'off', channel: '' }, 'C1'), 'off');

  assert.deepEqual(decodeEffectiveProjectChoice('channel:C1', 'C1'), { mode: 'default', channel: '' });
  assert.deepEqual(decodeEffectiveProjectChoice('channel:C2', 'C1'), { mode: 'channel', channel: 'C2' });
  assert.deepEqual(decodeEffectiveProjectChoice('off', 'C1'), { mode: 'off', channel: '' });
  assert.deepEqual(decodeEffectiveProjectChoice('off', ''), { mode: 'default', channel: '' });
});

test('applyProjectOverrideChange and buildChannelRoutingOverrides omit inherited entries', () => {
  const projects = [{ id: 'p1' }, { id: 'p2' }, { id: 'p3' }];
  const initial = projectOverridesFromResponse([
    { projectId: 'p2', mode: 'channel', channel: 'C2' },
    { projectId: 'p3', mode: 'off', channel: null },
  ]);

  // Changing p2 to match org default C1 clears its override.
  const afterClear = applyProjectOverrideChange(initial, 'p2', 'channel:C1', 'C1');
  assert.deepEqual(buildChannelRoutingOverrides(projects, afterClear, 'C1'), [
    { projectId: 'p3', mode: 'off', channel: null },
  ]);

  // Setting org default to Off ('') also collapses p3's Off override to inherit.
  assert.deepEqual(buildChannelRoutingOverrides(projects, afterClear, ''), []);
});
