import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { checkSettingsAlignment } from './settings-alignment.mjs';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(body) });
await page.addInitScript(() => localStorage.setItem('studio.appearance', 'dark'));
await page.route('**/api/**', route => reply(route, []));
await page.route('**/auth/session', route => reply(route, {
  user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true,
  organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }],
  projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project', canManageAccess: true }],
}));
await page.route('**/api/v1/identity/org-1', route => reply(route, { issuer: 'http://identity.example.test', mode: 'local', users: [], providers: [], invitations: [], capabilities: { manageIdentity: true, inviteNewIdentity: true } }));
await page.route('**/api/v1/identity/me/providers', route => reply(route, { providers: [] }));
await page.route('**/api/v1/identity/me/password', route => reply(route, { configured: true }));
await page.route('**/api/v1/identity/me/password-policy', route => reply(route, { minLength: 8, hasUppercase: true, hasLowercase: true, hasNumber: true, hasSymbol: true }));
await page.route('**/api/v1/identity/me/passkeys', route => reply(route, { passkeys: [] }));
await page.route('**/api/v1/identity/me/totp', route => reply(route, { configured: false }));
await page.route('**/api/v1/admin/secret-keys', route => reply(route, {
  configured: true, currentKeyId: 'primary', problem: null, keys: [{ keyId: 'primary', current: true, present: true, secrets: 0 }],
}));
await page.route('**/api/v1/provider-library', route => reply(route, { canManageInstance: true, providers: [{ id: 'example', name: 'Example API', category: 'API', slot: 'model', methods: [{ id: 'key', name: 'API key', instruction: '', fields: [{ id: 'key', label: 'API key', secret: true, multiline: false, required: true, defaultValue: '' }] }] }] }));
await page.route('**/api/v1/providers', route => reply(route, { canManageInstance: true, connections: [] }));
await page.route('**/api/v1/admin/organizations/org-1', route => reply(route, {
  units: [], projects: [{ id: 'project-1', name: 'Example project' }], groups: [], members: [], audit: [], actions: ['read', 'create'],
  roles: [{ id: 'reader', name: 'Reader', actions: ['read'], builtin: true }], resources: [{ id: 'project-1', name: 'Example project', kind: 'project', projectId: 'project-1' }],
}));
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/access-options', route => reply(route, {
  project: { id: 'project-1', name: 'Example project' }, members: [{ id: 'member-1', name: 'Example member', active: true, kind: 'human' }], groups: [],
  roles: [{ id: 'reader', name: 'Reader', actions: ['read'], builtin: true, canGrant: true }],
}));
await page.route('**/api/v1/admin/organizations/org-1/resources/project-1/access', route => reply(route, {
  resource: { id: 'project-1', name: 'Example project', kind: 'project', private: false }, grants: [], effectiveActions: ['manage_access'], canChangeInheritance: true,
}));
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/variables', route => reply(route, { variables: [], deliveryEnvironment: { name: '', revision: 1 } }));
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/source', route => reply(route, { provider: 'our_git', ourGitAvailable: true, ourGitCreationAvailable: true, ourGitRepositories: [], repositories: [] }));
const destination = process.env.SETTINGS_FORM_SCREENSHOTS;
if (destination) await mkdir(destination, { recursive: true });
const open = name => page.goto(`${server.resolvedUrls.local[0]}#settings/${name}`);
async function check(name, controlName, prepare = async () => {}) {
  await prepare();
  const control = page.getByLabel(controlName, { exact: true });
  await control.waitFor();
  const field = control.locator('xpath=ancestor::label[contains(@class,"settings-field")]');
  assert.equal(await field.count(), 1, `${name} uses the shared settings field`);
  for (const [width, mode] of [[1280, 'wide'], [390, 'narrow']]) {
    await page.setViewportSize({ width, height: 1000 });
    const labelBox = await field.locator('.settings-field-label').boundingBox();
    const controlBox = await control.boundingBox();
    assert.ok(labelBox && controlBox);
    if (mode === 'wide') assert.ok(controlBox.x >= labelBox.x + labelBox.width, `${name} puts the control right of its label`);
    else assert.ok(controlBox.y >= labelBox.y + labelBox.height, `${name} preserves readable narrow rows`);
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), `${name} does not overflow`);
    assert.equal(await page.locator('.settings-panel').count(), 1);
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    if (destination) await page.screenshot({ animations: 'disabled', path: `${destination}/${name}-${mode}.png` });
  }
  await page.setViewportSize({ width: 1280, height: 1000 });
}
try {
  await open('identity');
  await check('identity', 'Initial password', () => page.getByRole('tab', { name: 'Accounts', exact: true }).click());
  await open('security');
  await check('security', 'Current password');
  await open('providers');
  await check('providers', 'API key', async () => {
    await page.getByRole('button', { name: 'Add provider', exact: true }).click();
    await page.getByRole('button', { name: 'Example API API', exact: true }).click();
  });
  await open('projects/project-1/variables');
  await check('variables', 'Name', () => page.getByRole('button', { name: 'Add variable', exact: true }).click());
  await open('projects/project-1/source');
  await check('source', 'Repository name', async () => {
    await page.getByRole('tab', { name: /^Built-in Git/ }).click();
    await page.getByRole('button', { name: 'Create repository', exact: true }).click();
  });
  await open('secrets');
  await checkSettingsAlignment(page, 'Encryption keys');
  await open('roles');
  await checkSettingsAlignment(page, 'Custom roles');
  await check('roles', 'Name', () => page.getByRole('button', { name: 'Add custom role', exact: true }).click());
  await open('access');
  await check('access', 'Expires (optional)', () => page.getByRole('button', { name: 'Add access', exact: true }).click());
  await page.setViewportSize({ width: 390, height: 844 });
  await (await page.context().newCDPSession(page)).send('Emulation.setTouchEmulationEnabled', { enabled: true });
  await page.waitForFunction(() => matchMedia('(pointer: coarse)').matches);
  const [panel, close] = await Promise.all([page.getByRole('dialog', { name: 'Settings', exact: true }).boundingBox(), page.getByRole('button', { name: 'Close settings', exact: true }).boundingBox()]);
  assert.ok(close.y - panel.y < 24 && panel.x + panel.width - close.x - close.width < 24, 'On a touch screen Close settings keeps its place in the top right corner');
  assert.deepEqual(errors, []);
  console.log('Settings form rows, labels, and narrow layouts passed for identity, security, providers, variables, source, roles and access.');
} finally {
  await browser.close();
  await server.close();
}
