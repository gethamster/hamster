import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { transformWithOxc } from 'vite';
import { buildSettingsSearchIndex, searchSettings } from './settings-search.mjs';

async function loadSettingsRoute() {
  const sourceUrl = new URL('./settings-route.ts', import.meta.url);
  const source = readFileSync(sourceUrl, 'utf8');
  const { code } = await transformWithOxc(source, 'settings-route.ts', { lang: 'ts' });
  const navUrl = new URL('./navigation.mjs', import.meta.url).href;
  const rewritten = code.replace(/"\.\/navigation\.mjs"/g, JSON.stringify(navUrl));
  return import(`data:text/javascript;base64,${Buffer.from(rewritten).toString('base64')}`);
}

const adminSession = {
  canManageInstance: true,
  organizations: [{ id: 'org-1', name: 'Acme', canManageOrganization: true }],
  projects: [
    { id: 'proj-1', orgId: 'org-1', name: 'Core Platform', archived: false, canManageAccess: true, canManageSource: true },
    { id: 'proj-archived', orgId: 'org-1', name: 'Legacy', archived: true, canManageAccess: true, canManageSource: true },
  ],
};

const memberSession = {
  canManageInstance: false,
  organizations: [{ id: 'org-1', name: 'Acme', canManageOrganization: false }],
  projects: [
    { id: 'proj-1', orgId: 'org-1', name: 'Core Platform', archived: false, canManageAccess: false, canManageSource: false },
  ],
};

test('matches Settings by title, scope, and high-signal keywords', () => {
  const ctx = { session: adminSession, orgId: 'org-1', projectId: 'proj-1' };

  const models = searchSettings('models', ctx);
  assert.equal(models[0]?.entry.id, 'personal:inference-models');
  assert.equal(models[0]?.entry.hash, '#settings/personal-inference?tab=models');

  const slack = searchSettings('slack', ctx);
  assert.equal(slack[0]?.entry.id, 'org:slack');
  assert.equal(slack[0]?.entry.hash, '#settings/organization-agents');

  const notifications = searchSettings('notifications', ctx);
  assert.equal(notifications[0]?.entry.id, 'personal:notifications');
  assert.equal(notifications[0]?.entry.hash, '#settings/agents');

  const passkey = searchSettings('passkey', ctx);
  assert.equal(passkey[0]?.entry.id, 'personal:security');
  assert.equal(passkey[0]?.entry.hash, '#settings/security');

  const billing = searchSettings('billing', ctx);
  assert.equal(billing[0]?.entry.id, 'org:usage');
  assert.equal(billing[0]?.entry.hash, '#settings/usage');

  const mcp = searchSettings('mcp', ctx);
  assert.equal(mcp[0]?.entry.id, 'personal:agents');
  assert.equal(mcp[0]?.entry.hash, '#settings/agents');

  const delivery = searchSettings('delivery', ctx);
  assert.equal(delivery[0]?.entry.id, 'project:proj-1:delivery');
  assert.equal(delivery[0]?.entry.hash, '#settings/projects/proj-1/delivery');
});

test('supports partial-token, out-of-order, and fuzzy queries against Settings', () => {
  const ctx = { session: adminSession, orgId: 'org-1', projectId: 'proj-1' };

  const setMod = searchSettings('set mod', ctx);
  assert.equal(setMod[0]?.entry.id, 'personal:inference-models');

  const modSet = searchSettings('mod set', ctx);
  assert.equal(modSet[0]?.entry.id, 'personal:inference-models');

  const extProt = searchSettings('ext prot', ctx);
  assert.equal(extProt[0]?.entry.id, 'org:external-prototype-sharing');
  assert.equal(extProt[0]?.entry.hash, '#settings/organization-agents');

  const notf = searchSettings('notf', ctx);
  assert.equal(notf[0]?.entry.id, 'personal:notifications');

  const typoSlack = searchSettings('slcak', ctx);
  assert.equal(typoSlack[0]?.entry.id, 'org:slack');
});

test('non-admin never sees org-admin-only or instance-admin-only Settings', () => {
  const entries = buildSettingsSearchIndex({ session: memberSession, orgId: 'org-1', projectId: 'proj-1' });
  const ids = new Set(entries.map(e => e.id));

  // No organization-scoped entries at all
  assert.equal(entries.some(e => e.scope === 'organization'), false);
  assert.equal(ids.has('org:slack'), false);
  assert.equal(ids.has('org:external-prototype-sharing'), false);
  assert.equal(ids.has('org:usage'), false);
  assert.equal(ids.has('org:people'), false);

  // No instance-admin-only entries
  assert.equal(ids.has('instance:networks'), false);
  assert.equal(ids.has('instance:web-search'), false);
  assert.equal(ids.has('instance:updates'), false);
  assert.equal(ids.has('instance:secrets'), false);

  // No org-admin-gated project entries, but readable project entries stay visible
  assert.equal(ids.has('project:proj-1:variables'), false);
  assert.equal(ids.has('project:proj-1:delivery'), false);
  assert.equal(ids.has('project:proj-1:source'), false);
  assert.equal(ids.has('project:proj-1:access'), false);
  assert.equal(ids.has('project:proj-1:dependencies'), true);
  assert.equal(ids.has('project:proj-1:telemetry'), true);

  // Personal + non-admin instance entries stay visible
  assert.equal(ids.has('personal:profile'), true);
  assert.equal(ids.has('personal:inference-models'), true);
  assert.equal(ids.has('instance:alerts'), true);
});

test('project-scoped Settings are gated when no project is active or project is archived', () => {
  const noProject = buildSettingsSearchIndex({ session: adminSession, orgId: 'org-1', projectId: '' });
  assert.equal(noProject.some(e => e.scope === 'project'), false);
  assert.equal(noProject.some(e => e.scope === 'organization'), true);

  const archivedProject = buildSettingsSearchIndex({ session: adminSession, orgId: 'org-1', projectId: 'proj-archived' });
  assert.equal(archivedProject.some(e => e.scope === 'project'), false);

  const unknownProject = buildSettingsSearchIndex({ session: adminSession, orgId: 'org-1', projectId: 'does-not-exist' });
  assert.equal(unknownProject.some(e => e.scope === 'project'), false);
});

test('every Settings entry hash resolves cleanly through settings-route parsers', async () => {
  const { settingsPageFromHash, settingsProjectFromHash, settingsTabFromHash } = await loadSettingsRoute();
  const entries = buildSettingsSearchIndex({ session: adminSession, orgId: 'org-1', projectId: 'proj-1' });
  assert.ok(entries.length > 20);

  for (const entry of entries) {
    const page = settingsPageFromHash(entry.hash);
    assert.ok(page && page.length > 0, `Expected valid settings page for ${entry.id}: ${entry.hash}`);
    if (entry.scope === 'project') {
      assert.equal(settingsProjectFromHash(entry.hash), 'proj-1', `Expected project id in ${entry.hash}`);
    }
    if (entry.hash.includes('?tab=')) {
      const tab = settingsTabFromHash(entry.hash);
      assert.ok(tab === 'connections' || tab === 'models', `Expected valid tab in ${entry.hash}`);
    }
  }
});
