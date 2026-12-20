import assert from 'node:assert/strict';
import test from 'node:test';
import {
  DEFAULT_PROJECT_CHOICE,
  MISSING_CHANNEL_LABEL,
  applyProjectOverrideChange,
  buildChannelRoutingOverrides,
  decodeEffectiveProjectChoice,
  decodeProjectSelectValue,
  encodeEffectiveProjectChoice,
  encodeProjectSelectValue,
  formatChannelLabel,
  COPY_COMMAND_FEEDBACK_MS,
  inviteCommand,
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

test('project select shows Default until a channel override is chosen, and Default clears it', () => {
  assert.equal(encodeProjectSelectValue(undefined, 'C1'), DEFAULT_PROJECT_CHOICE);
  assert.equal(encodeProjectSelectValue({ mode: 'channel', channel: 'C1' }, 'C1'), DEFAULT_PROJECT_CHOICE);
  assert.equal(encodeProjectSelectValue({ mode: 'channel', channel: 'C2' }, 'C1'), 'channel:C2');
  assert.equal(encodeProjectSelectValue({ mode: 'off', channel: '' }, 'C1'), 'off');
  assert.deepEqual(decodeProjectSelectValue(DEFAULT_PROJECT_CHOICE), { mode: 'default', channel: '' });
  assert.deepEqual(decodeProjectSelectValue('channel:C2'), { mode: 'channel', channel: 'C2' });
  assert.deepEqual(decodeProjectSelectValue('off'), { mode: 'off', channel: '' });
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

  const afterClear = applyProjectOverrideChange(initial, 'p2', DEFAULT_PROJECT_CHOICE, 'C1');
  assert.deepEqual(buildChannelRoutingOverrides(projects, afterClear, 'C1'), [
    { projectId: 'p3', mode: 'off', channel: null },
  ]);

  const afterPick = applyProjectOverrideChange(afterClear, 'p1', 'channel:C2', 'C1');
  assert.deepEqual(buildChannelRoutingOverrides(projects, afterPick, 'C1'), [
    { projectId: 'p1', mode: 'channel', channel: 'C2' },
    { projectId: 'p3', mode: 'off', channel: null },
  ]);

  assert.deepEqual(buildChannelRoutingOverrides(projects, afterClear, ''), []);
});

test('inviteCommand uses the installed app name when it is known', () => {
  assert.equal(inviteCommand('Hamster Fixture'), '/invite @Hamster Fixture');
  assert.equal(inviteCommand('the app'), '/invite');
  assert.equal(inviteCommand(''), '/invite');
});

test('copy chip feedback lasts about a second and a half', () => {
  assert.equal(COPY_COMMAND_FEEDBACK_MS, 1500);
});
