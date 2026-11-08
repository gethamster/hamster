import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
page.setDefaultTimeout(10000);
const errors = [], writes = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
let canManageOrganization = true, canManageIdentity = true, identityUnavailable = false;
const members = [{ id: 'owner', name: 'Owner', email: 'owner@example.test', active: true, kind: 'person' }, { id: 'member', name: 'Morgan Member', email: 'morgan@example.test', active: true, kind: 'person' }];
const invitations = [{ id: 'invite', subject: 'invited@example.test', expiresAt: '2026-12-01T00:00:00Z' }];
const providers = [{ id: 'sso', name: 'Company sign-in' }];
const session = () => ({ user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true, organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization }], projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project' }] });
await page.addInitScript(() => localStorage.setItem('studio.appearance', 'dark'));
await page.route('**/auth/session', route => reply(route, session()));
await page.route('**/api/**', route => {
  const path = new URL(route.request().url()).pathname;
  const method = route.request().method();
  if (method !== 'GET') writes.push({ path, method, body: route.request().postDataJSON() });
  if (path === '/api/v1/admin/organizations/org-1') return reply(route, { members, projects: [], units: [], groups: [], roles: [], resources: [], actions: [], audit: [] });
  if (path === '/api/v1/admin/organizations/org-1/members/member') {
    members[1].active = route.request().postDataJSON().active;
    return reply(route, {});
  }
  if (path === '/api/v1/identity/org-1') return identityUnavailable ? reply(route, { error: 'Identity service unavailable.' }, 503) : reply(route, { issuer: 'https://identity.example.test', mode: 'local', users: members.map(member => ({ ...member, subject: member.id, recovery: member.id === 'owner' })), invitations, providers, capabilities: { manageIdentity: canManageIdentity } });
  if (path.endsWith('/recovery')) return reply(route, { recoveryUrl: 'https://identity.example.test/recovery/fixture-only' });
  if (path === '/api/v1/identity/org-1/users') {
    const input = route.request().postDataJSON();
    members.push({ id: 'created', name: input.name, email: input.email, active: true, kind: 'person' });
    return reply(route, {});
  }
  if (path === '/api/v1/identity/org-1/invitations' && method === 'POST') return reply(route, { signInUrl: 'https://identity.example.test/invitation/fixture-only' });
  if (path === '/api/v1/identity/org-1/invitations/invite' && method === 'DELETE') { invitations.splice(0); return reply(route, {}); }
  if (path === '/api/v1/identity/org-1/providers' && method === 'POST') { providers.push({ id: 'new-sso', name: route.request().postDataJSON().name }); return reply(route, {}); }
  if (path === '/api/v1/admin/organizations/org-1/github') return reply(route, { configured: false });
  if (path === '/api/v1/github/account') return reply(route, { configured: false });
  return reply(route, []);
});
const open = async destination => {
  await page.goto(`${server.resolvedUrls.local[0]}#settings/${destination}`);
  await page.reload();
};
const screenshots = process.env.SETTINGS_ORGANIZATION_SCREENSHOTS;
async function capture(name) {
  if (!screenshots) return;
  await mkdir(screenshots, { recursive: true });
  for (const width of [1280, 390]) {
    await page.setViewportSize({ width, height: 1100 });
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
    await page.screenshot({ path: `${screenshots}/${name}-${width}.png`, animations: 'disabled' });
  }
  await page.setViewportSize({ width: 1280, height: 1000 });
}
try {
  await open('identity');
  await page.getByRole('heading', { name: 'People', exact: true }).waitFor();
  assert.match(page.url(), /#settings\/people$/);
  const navigation = page.getByRole('navigation', { name: 'Settings pages' });
  assert.equal(await navigation.getByRole('button', { name: 'Identity', exact: true }).count(), 0);
  await navigation.getByRole('button', { name: 'Sign-in', exact: true }).waitFor();
  await page.getByRole('region', { name: 'Instance settings' }).waitFor();
  assert.equal(await navigation.getByRole('button', { name: 'People', exact: true }).count(), 1);
  assert.equal(await page.getByRole('button', { name: 'Suspend Owner', exact: true }).count(), 0);
  await page.getByRole('button', { name: 'Suspend Morgan Member', exact: true }).click();
  await page.getByRole('button', { name: 'Suspend access', exact: true }).click();
  await page.getByRole('button', { name: 'Restore Morgan Member', exact: true }).waitFor();
  await page.getByRole('button', { name: 'Restore Morgan Member', exact: true }).click();
  await page.getByRole('button', { name: 'Suspend Morgan Member', exact: true }).waitFor();
  await capture('people-members');
  await page.getByRole('button', { name: 'Issue recovery link', exact: true }).last().click();
  await page.getByLabel('Recovery link for Morgan Member', { exact: true }).waitFor();
  await page.getByRole('tab', { name: 'Invitations', exact: true }).click();
  const invite = page.getByRole('form', { name: 'Invite a member', exact: true });
  await invite.getByLabel('Name', { exact: true }).fill('Invited person');
  await invite.getByLabel('Identity user ID', { exact: true }).fill('existing-subject');
  await invite.getByRole('button', { name: 'Create', exact: true }).click();
  await page.getByLabel('Invitation link', { exact: true }).waitFor();
  const revokeInvitation = page.getByRole('button', { name: 'Revoke invitation', exact: true });
  await revokeInvitation.click();
  const confirmRevoke = page.getByRole('region', { name: 'Revoke invitation for invited@example.test', exact: true });
  await confirmRevoke.waitFor();
  assert.equal(writes.filter(write => write.method === 'DELETE').length, 0, 'The first click on Revoke invitation only asks for confirmation');
  await page.keyboard.press('Escape');
  await confirmRevoke.waitFor({ state: 'detached' });
  await revokeInvitation.click();
  await confirmRevoke.getByRole('button', { name: 'Revoke', exact: true }).click();
  await page.getByText('No pending invitations', { exact: true }).waitFor();
  await capture('people-invitations');
  await page.getByRole('tab', { name: 'Accounts', exact: true }).click();
  const account = page.getByRole('form', { name: 'Create identity account', exact: true });
  await account.getByLabel('Name', { exact: true }).fill('Created account');
  await account.getByLabel('Email', { exact: true }).fill('created@example.test');
  await account.getByLabel('Initial password', { exact: true }).fill('Fixture-only-password1!');
  await capture('people-accounts');
  await account.getByRole('button', { name: 'Create', exact: true }).click();
  await page.getByText('Account created. The user can sign in with their initial password.', { exact: true }).waitFor();
  await page.getByRole('tab', { name: 'Members', exact: true }).click();
  await page.getByText('Created account', { exact: true }).waitFor();
  await navigation.getByRole('button', { name: 'Sign-in', exact: true }).click();
  const signIn = page.getByRole('form', { name: 'Add single sign-on provider', exact: true });
  await signIn.getByLabel('Name', { exact: true }).fill('New company SSO');
  await signIn.getByLabel('OIDC issuer', { exact: true }).fill('https://sso.example.test');
  await signIn.getByLabel('OIDC client ID', { exact: true }).fill('fixture-client');
  await signIn.getByLabel('OIDC client secret', { exact: true }).fill('fixture-only-secret');
  await capture('sign-in');
  await signIn.getByRole('button', { name: 'Add provider', exact: true }).click();
  await page.getByText('New company SSO', { exact: true }).waitFor();
  assert.equal(await page.getByRole('tab', { name: 'Members', exact: true }).count(), 0);
  await open('github-organization');
  await page.getByRole('heading', { name: 'Integrations', exact: true }).waitFor();
  assert.match(page.url(), /#settings\/integrations$/);
  await capture('integrations');
  await open('github');
  await page.getByRole('heading', { name: 'Source', exact: true }).waitFor();
  assert.match(page.url(), /#settings\/github$/);
  canManageIdentity = false;
  await open('people');
  await page.getByRole('button', { name: 'Suspend Morgan Member', exact: true }).waitFor();
  assert.equal(await page.getByRole('tab', { name: 'Accounts', exact: true }).count(), 0);
  assert.equal(await page.getByRole('button', { name: 'Issue recovery link', exact: true }).count(), 0);
  await open('sign-in');
  await page.getByText('Company sign-in', { exact: true }).waitFor();
  assert.equal(await page.getByRole('form', { name: 'Add single sign-on provider', exact: true }).count(), 0);
  identityUnavailable = true;
  await open('people');
  await page.getByRole('button', { name: 'Suspend Morgan Member', exact: true }).waitFor();
  await page.getByRole('tab', { name: 'Invitations', exact: true }).click();
  await page.getByRole('alert').getByText('Identity service unavailable.').waitFor();
  canManageOrganization = false;
  await open('identity');
  await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
  assert.equal(await navigation.getByRole('button', { name: 'People', exact: true }).count(), 0);
  assert.equal(await navigation.getByRole('button', { name: 'Sign-in', exact: true }).count(), 0);
  assert.equal(await navigation.getByRole('button', { name: 'Integrations', exact: true }).count(), 0);
  await page.getByRole('dialog').getByRole('region', { name: 'Project', exact: true }).getByRole('button', { name: 'Telemetry', exact: true }).waitFor();
  await page.getByRole('region', { name: 'Instance settings', exact: true }).getByRole('button', { name: 'Updates', exact: true }).waitFor();
  assert.equal(writes.filter(write => write.path.includes('/users/') && write.path.endsWith('/active')).length, 0, 'Only one membership mutation path is used');
  assert.deepEqual(writes.filter(write => write.path.endsWith('/members/member')).map(write => write.body), [{ active: false }, { active: true }]);
  assert.deepEqual(errors, []);
  console.log('People membership/account actions, Sign-in, Integrations, legacy links, capabilities and narrow layouts passed.');
} finally {
  await browser.close();
  await server.close();
}
