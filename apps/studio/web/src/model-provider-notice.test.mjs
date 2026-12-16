import assert from 'node:assert/strict';
import test from 'node:test';
import { hasActiveOrgDefault, modelProviderNotice } from './model-provider-notice.mjs';

const installationDefault = { provider: 'vertex', modelId: 'gemini-4-argon', source: 'installation' };
const instanceConnection = (overrides = {}) => ({
  id: 'shared',
  scope: 'instance',
  state: 'active',
  selected: true,
  usable: true,
  ...overrides,
});
const personalConnection = (overrides = {}) => ({
  id: 'mine',
  scope: 'personal',
  state: 'active',
  selected: true,
  usable: true,
  ...overrides,
});
const baseSettings = (overrides = {}) => ({
  installationDefault: null,
  connections: [],
  defaults: [],
  unusable: [],
  ...overrides,
});

test('hasActiveOrgDefault detects installation defaults and usable instance defaults', () => {
  assert.equal(hasActiveOrgDefault(baseSettings()), false);
  assert.equal(hasActiveOrgDefault(baseSettings({ installationDefault })), true);

  const instanceDefault = { scope: 'instance', role: 'system', connectionId: 'shared', modelId: 'particle-ai/particle-1' };
  assert.equal(hasActiveOrgDefault(baseSettings({
    connections: [instanceConnection()],
    defaults: [instanceDefault],
  })), true);

  assert.equal(hasActiveOrgDefault(baseSettings({
    connections: [instanceConnection({ usable: false })],
    defaults: [instanceDefault],
  })), false);

  assert.equal(hasActiveOrgDefault(baseSettings({
    connections: [instanceConnection({ state: 'disconnected' })],
    defaults: [instanceDefault],
  })), false);

  // Decisions default alone does not supply thread/Chief models.
  assert.equal(hasActiveOrgDefault(baseSettings({
    connections: [instanceConnection()],
    defaults: [{ scope: 'instance', role: 'decisions', connectionId: 'shared', modelId: 'jev-1.14.0' }],
  })), false);
});

test('subscription-only copy with an active org/instance default handles singular and plural names', () => {
  const single = modelProviderNotice(baseSettings({
    installationDefault,
    unusable: [{ name: 'Claude', scope: 'personal', category: 'Subscription' }],
  }), 'personal', 'Open connections');

  assert.deepEqual(single, {
    label: 'Using organization default models',
    description: 'Your Claude subscription runs as a coding tool in threads. Add an API key in Connections to choose your own models here.',
    actionLabel: 'Add API key',
  });

  const plural = modelProviderNotice(baseSettings({
    connections: [instanceConnection()],
    defaults: [{ scope: 'instance', role: 'system', connectionId: 'shared', modelId: 'particle-ai/particle-1' }],
    unusable: [
      { name: 'Claude', scope: 'personal', category: 'Subscription' },
      { name: 'Cursor', scope: 'personal', category: 'Subscription' },
      { name: 'Claude', scope: 'personal', category: 'Subscription' },
    ],
  }), 'personal', 'Open connections');

  assert.deepEqual(plural, {
    label: 'Using organization default models',
    description: 'Your Claude and Cursor subscriptions run as coding tools in threads. Add an API key in Connections to choose your own models here.',
    actionLabel: 'Add API key',
  });
});

test('subscription-only copy with no org/instance default handles singular and plural names', () => {
  const single = modelProviderNotice(baseSettings({
    unusable: [{ name: 'Claude', scope: 'personal', category: 'Subscription' }],
  }), 'personal', 'Open connections');

  assert.deepEqual(single, {
    label: 'No API-key providers connected',
    description: 'Your Claude subscription runs only as a coding tool in threads. Add an API key in Connections to choose models here.',
    actionLabel: 'Add API key',
  });

  const plural = modelProviderNotice(baseSettings({
    unusable: [
      { name: 'Claude', scope: 'personal', category: 'Subscription' },
      { name: 'Cursor', scope: 'personal', category: 'Subscription' },
    ],
  }), 'personal', 'Open connections');

  assert.deepEqual(plural, {
    label: 'No API-key providers connected',
    description: 'Claude and Cursor subscriptions run only as coding tools in threads. Add an API key in Connections to choose models here.',
    actionLabel: 'Add API key',
  });
});

test('no subscription banner is shown when a usable personal API-key provider is already connected', () => {
  const notice = modelProviderNotice(baseSettings({
    installationDefault,
    connections: [personalConnection()],
    unusable: [{ name: 'Claude', scope: 'personal', category: 'Subscription' }],
  }), 'personal', 'Open connections');

  assert.equal(notice, null);
});

test('non-subscription unavailable providers preserve the original error banner', () => {
  const notice = modelProviderNotice(baseSettings({
    installationDefault,
    unusable: [{ name: 'Custom Gateway', scope: 'personal', category: 'Cloud' }],
  }), 'personal', 'Open Connections');

  assert.deepEqual(notice, {
    label: 'Model providers unavailable',
    description: 'Custom Gateway can’t serve models here yet. Connect an API key provider to choose models here.',
    actionLabel: 'Open Connections',
  });
});

test('personal subscriptions do not trigger a notice on the Instance tab', () => {
  const notice = modelProviderNotice(baseSettings({
    installationDefault,
    unusable: [{ name: 'Claude', scope: 'personal', category: 'Subscription' }],
  }), 'instance', 'Open connections');

  assert.equal(notice, null);
});
