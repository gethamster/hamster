import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { toastWith } from './toasts.mjs';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
page.setDefaultTimeout(10000);
const errors = [], writes = [];
page.on('pageerror', error => errors.push(error.message));
// What People sends for a workspace invitation with the default access.
const workspaceAccess = { projects: [], role: 'Contributor', note: '' };
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
let canManageOrganization = true, canManageIdentity = true, canInviteNewIdentity = true, canInviteMembers = true, identityUnavailable = false, identityMode = 'local';
let invitationPolicyError = null, identityActionFailure = null, identityReloadFailsAfterWrite = false, invitationEmailed = false;
let invitationRefusal = null, invitationExistingAccount = false, invitationJoinLink = false;
// A private link as the server answers it: the invitation joins the pending list under its id.
let invitationPrivateLink = false, privateLinks = 0;
const joinUrl = 'http://studio.example.test/#join=400064141877876230:fixture-only-token';
let failOrganizationAfterIdentityWrite = 0, organizationFailure = 0, identityHold = null;

let passwordPolicyUnavailable = false;

const organizationRefusal = 'You no longer manage this organization.';
const members = [{ id: 'owner', name: 'Owner', email: 'owner@example.test', active: true, kind: 'person' }, { id: 'member', name: 'Morgan Member', email: 'morgan@example.test', active: true, kind: 'person' }];
const invitations = [{ id: 'invite', subject: '400064141877876228', name: 'Invited Teammate', email: 'invited@example.test', expiresAt: '2026-12-01T00:00:00Z' }];
const tiers = [{ id: 'admin', name: 'Admin', tier: 3, actions: [] }];
for (const person of members) person.access = { tier: { roleId: 'admin', name: 'Admin', tier: 3, source: 'role', grantId: `role-${person.id}` }, projects: [], customRoles: [] };
const providers = [{ id: 'sso', name: 'Company sign-in' }];
const session = () => ({ user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true, organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization }], projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project' }] });
await page.addInitScript(() => localStorage.setItem('studio.appearance', 'dark'));
await page.route('**/auth/session', route => reply(route, session()));
await page.route('**/api/**', route => {
  const path = new URL(route.request().url()).pathname;
  const method = route.request().method();
  if (path === '/api/v1/admin/organizations/org-1/chat/slack') return reply(route, { provider: 'slack', available: false, requestUrl: '', setup: { manifest: {} }, install: null, pending: null, cooldownMinutes: 0 });
  if (path === '/api/v1/identity/me/password-policy') {
    return passwordPolicyUnavailable
      ? reply(route, { error: 'Password requirements are currently unavailable.' }, 503)
      : reply(route, {
        minLength: 8, hasUppercase: true, hasLowercase: false, hasNumber: false, hasSymbol: false,
      });
  }
  if (method !== 'GET') writes.push({ path, method, body: route.request().postDataJSON() });

  if (identityActionFailure && method !== 'GET' && path.startsWith('/api/v1/identity/org-1/')) {
    const status = identityActionFailure.code ? 403 : 409;
    const passwordPolicy = identityActionFailure.code === 'password_policy';
    return reply(route, identityActionFailure, passwordPolicy ? 400 : status);
  }

  if (identityReloadFailsAfterWrite && method !== 'GET' && path.startsWith('/api/v1/identity/org-1/')) identityUnavailable = true;
  if (failOrganizationAfterIdentityWrite && method !== 'GET' && path.startsWith('/api/v1/identity/org-1/')) organizationFailure = failOrganizationAfterIdentityWrite;
  if (path === '/api/v1/admin/organizations/org-1') return organizationFailure ? reply(route, { error: organizationFailure === 403 ? organizationRefusal : 'Organization settings unavailable.' }, organizationFailure) : reply(route, { members, tiers, projects: [], units: [], groups: [], roles: [], resources: [], actions: [], audit: [] });
  if (path === '/api/v1/admin/organizations/org-1/members/member') {
    members[1].active = route.request().postDataJSON().active;
    return reply(route, {});
  }
  if (path === '/api/v1/identity/org-1') return Promise.resolve(identityHold).then(() => identityUnavailable ? reply(route, { error: 'Identity service unavailable.' }, 503) : reply(route, { issuer: 'https://identity.example.test', mode: identityMode, users: members.map(member => ({ ...member, subject: member.id, recovery: member.id === 'owner' })), invitations, providers, capabilities: { manageIdentity: canManageIdentity, inviteMembers: canInviteMembers, inviteNewIdentity: canInviteNewIdentity, emailInvitations: invitationEmailed }, invitationPolicyError }));
  if (path.endsWith('/recovery')) return reply(route, { recoveryUrl: 'https://identity.example.test/recovery/fixture-only' });
  if (path === '/api/v1/identity/org-1/users') {
    const input = route.request().postDataJSON();
    members.push({ id: `created-${members.length}`, name: input.name, email: input.email, active: true, kind: 'person' });
    return reply(route, {});
  }
  if (path === '/api/v1/identity/org-1/invitations' && method === 'POST' && invitationRefusal) return reply(route, invitationRefusal, 409);
  if (path === '/api/v1/identity/org-1/invitations' && method === 'POST' && invitationEmailed && invitationExistingAccount) {
    const { name, email } = route.request().postDataJSON();
    invitations.push({ id: 'existing-account', subject: '400064141877876229', name, email, expiresAt: '2026-12-01T01:00:00Z', existingAccount: true });
    return reply(route, { invitationId: 'existing-account', sent: true, email, existingAccount: true });
  }
  if (path === '/api/v1/identity/org-1/invitations' && method === 'POST' && invitationJoinLink) {
    const { name, email } = route.request().postDataJSON();
    invitations.push({ id: 'join-link', subject: '400064141877876230', name, email, expiresAt: '2026-12-01T02:00:00Z', existingAccount: true });
    return reply(route, { invitationId: 'join-link', sent: false, email, existingAccount: true, joinUrl });
  }
  if (path === '/api/v1/identity/org-1/invitations' && method === 'POST' && invitationPrivateLink) {
    const { name, email } = route.request().postDataJSON();
    const id = `private-${++privateLinks}`;
    invitations.push({ id, subject: `40006414187787630${privateLinks}`, name, email, expiresAt: '2026-12-01T03:00:00Z' });
    return reply(route, { invitationId: id, signInUrl: `https://identity.example.test/invitation/${id}` });
  }
  if (path === '/api/v1/identity/org-1/invitations' && method === 'POST') return reply(route, invitationEmailed ? { invitationId: 'emailed', sent: true, email: 'emailed@example.test' } : { signInUrl: 'https://identity.example.test/invitation/fixture-only' });
  if (path === '/api/v1/identity/org-1/invitations/invite' && method === 'DELETE') { invitations.splice(0); return reply(route, {}); }
  if (path.startsWith('/api/v1/identity/org-1/invitations/private-') && method === 'DELETE') {
    invitations.splice(invitations.findIndex(invitation => path.endsWith(`/${invitation.id}`)), 1);
    return reply(route, {});
  }
  if (path === '/api/v1/identity/org-1/providers' && method === 'POST') { providers.push({ id: `new-sso-${providers.length}`, name: route.request().postDataJSON().name }); return reply(route, {}); }
  // The shape `github::repositories::overview_with` sends when no GitHub App is configured.
  if (path === '/api/v1/admin/organizations/org-1/github') return reply(route, { configured: false, unusable: null, projects: [{ id: 'project-1', name: 'Example project' }], appSlug: null, installUrl: null, installations: [], repositories: [], repositoriesUnavailable: false, linkToListRepositories: false, githubWaitingAuthorizations: [], projectRepositories: [] });
  if (path === '/api/v1/git-connections') return reply(route, { connections: [], gitUrl: 'https://studio.example.test/git' });
  if (path === '/api/v1/github/account') return reply(route, { configured: false });
  return reply(route, []);
});
const open = async destination => {
  await page.goto(`${server.resolvedUrls.local[0]}#settings/${destination}`);
  await page.reload();
};
const settle = () => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const accountCreated = 'Account created. The user can sign in with their initial password.';
const screenshots = process.env.SETTINGS_ORGANIZATION_SCREENSHOTS;
async function dismissMemberMenu() {
  const expanded = page.getByRole('button', { name: /^Manage / });
  if (await expanded.evaluateAll(buttons => buttons.some(button => button.getAttribute('aria-expanded') === 'true'))) {
    await page.keyboard.press('Escape');
    await page.getByRole('menu').waitFor({ state: 'hidden' });
  }
}
async function capture(name) {
  await dismissMemberMenu();
  if (!screenshots) return;
  await mkdir(screenshots, { recursive: true });
  for (const [width, mode] of [[1280, 'dark'], [390, 'dark'], [1280, 'light'], [390, 'light']]) {
    await page.evaluate(mode => document.documentElement.classList.toggle('dark', mode === 'dark'), mode);
    await page.setViewportSize({ width, height: 1100 });
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
    await page.screenshot({ path: `${screenshots}/${name}-${width}-${mode}.png`, animations: 'disabled' });
  }
  await page.evaluate(() => document.documentElement.classList.add('dark'));
  await page.setViewportSize({ width: 1280, height: 1000 });
}
// Membership administration lives in each person's shared overflow menu.
async function memberAction(name) {
  const person = /^(?:Suspend|Restore) (.+)$/.exec(name)?.[1] ?? 'Morgan Member';
  const trigger = page.getByRole('button', { name: `Manage ${person}`, exact: true });
  const menu = page.getByRole('menu');
  await trigger.waitFor();
  await page.getByRole('dialog').evaluate(async dialog => {
    await Promise.all(dialog.getAnimations({ subtree: true }).map(animation => animation.finished.catch(() => undefined)));
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  });
  if (await trigger.getAttribute('aria-expanded') !== 'true') await trigger.click();
  await menu.waitFor();
  await menu.evaluate(el => Promise.all(el.getAnimations({ subtree: true }).map(animation => animation.finished.catch(() => undefined))));
  return page.getByRole('menuitem', { name, exact: true });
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
  const ownerManage = page.getByRole('button', { name: 'Manage Owner', exact: true });
  await ownerManage.click();
  assert.equal(await page.getByRole('menuitem', { name: 'Issue recovery link', exact: true }).count(), 0);
  assert.equal(await page.getByRole('menuitem', { name: 'Suspend Owner', exact: true }).count(), 0);
  await page.getByRole('menuitem', { name: 'Change role', exact: true }).click();
  await page.getByRole('combobox', { name: 'Workspace role', exact: true }).waitFor();
  const heights = await page.getByRole('button', { name: /^Manage / }).evaluateAll(buttons => buttons.map(button => button.getBoundingClientRect().height));
  assert.ok(heights.every(height => height === 32), `Member actions share control height: ${heights}`);
  await (await memberAction('Suspend Morgan Member')).click();
  await page.getByRole('button', { name: 'Suspend access', exact: true }).click();
  await (await memberAction('Restore Morgan Member')).waitFor();
  await (await memberAction('Restore Morgan Member')).click();
  await (await memberAction('Suspend Morgan Member')).waitFor();
  await capture('people-members');
  // The signed-in admin's own row offers no recovery link; Personal → Security holds their credentials.
  assert.equal(await (await memberAction('Issue recovery link')).count(), 1);
  await (await memberAction('Issue recovery link')).last().click();
  await page.getByLabel('Recovery link for Morgan Member', { exact: true }).waitFor();
  await dismissMemberMenu();
  await page.getByRole('tab', { name: 'Invitations', exact: true }).click();
  const invite = page.getByRole('form', { name: 'Invite a member', exact: true });

  // Invitations are by email only: no choice and no Account ID field.
  assert.equal(await invite.getByLabel('Account ID', { exact: true }).count(), 0);
  assert.equal(await invite.getByLabel('Invite by', { exact: true }).count(), 0);
  assert.equal(await page.getByText('Account ID', { exact: false }).count(), 0);

  await invite.getByLabel('Name (optional)', { exact: true }).fill('Invited person');
  await invite.getByLabel('Email', { exact: true }).fill('invited-person@example.test');
  await invite.getByRole('button', { name: 'Create', exact: true }).click();
  await page.getByLabel('Invitation link', { exact: true }).waitFor();
  identityActionFailure = { error: 'An invitation for this identity is already pending.' };
  await invite.getByLabel('Name (optional)', { exact: true }).fill('Invited again');
  await invite.getByLabel('Email', { exact: true }).fill('invited-person@example.test');
  await invite.getByRole('button', { name: 'Create', exact: true }).click();
  await page.getByRole('alert').getByText(identityActionFailure.error, { exact: true }).waitFor();
  assert.equal(await toastWith(page, identityActionFailure.error).count(), 0, 'A rejected invitation shows at the form, not in a toast');
  identityActionFailure = null;
  // A pending invitation names its person as a member row does: name, then email.
  const pendingRow = page.getByRole('listitem').filter({ hasText: 'Invited Teammate' });
  await pendingRow.getByText('invited@example.test ·', { exact: false }).waitFor();
  assert.equal(await page.getByText('400064141877876228', { exact: true }).count(), 0);
  const revokeInvitation = page.getByRole('button', { name: 'Revoke invitation for Invited Teammate', exact: true });
  await revokeInvitation.click();
  const confirmRevoke = page.getByRole('region', { name: 'Revoke invitation for Invited Teammate', exact: true });
  await confirmRevoke.waitFor();
  assert.equal(writes.filter(write => write.method === 'DELETE').length, 0, 'The first click on Revoke invitation only asks for confirmation');
  await page.keyboard.press('Escape');
  await confirmRevoke.waitFor({ state: 'detached' });
  await revokeInvitation.click();
  await confirmRevoke.getByRole('button', { name: 'Revoke', exact: true }).click();
  await page.getByText('No pending invitations', { exact: true }).waitFor();
  await capture('people-invitations');

  passwordPolicyUnavailable = true;
  await dismissMemberMenu();
  await page.getByRole('tab', { name: 'Accounts', exact: true }).click();
  const account = page.getByRole('form', { name: /^Create (a recovery account|an account)$/ });
  await account.getByRole('alert').filter({
    hasText: 'Password requirements are currently unavailable.',
  }).waitFor();
  assert.equal(await account.getByRole('button', { name: 'Create', exact: true }).isEnabled(), true);

  await account.getByLabel('Name', { exact: true }).fill('Created account');
  await account.getByLabel('Email', { exact: true }).fill('created@example.test');
  await account.getByLabel('Initial password', { exact: true }).fill('Fixture-only-password1!');
  await capture('people-accounts');
  await account.getByRole('button', { name: 'Create', exact: true }).click();
  await toastWith(page, accountCreated).waitFor();

  passwordPolicyUnavailable = false;

  assert.equal(await page.getByRole('status').filter({ hasText: accountCreated }).count(), 0, 'Account creation is confirmed in a toast only');
  await dismissMemberMenu();
  await page.getByRole('tab', { name: 'Members', exact: true }).click();
  await page.getByText('Created account', { exact: true }).waitFor();
  await navigation.getByRole('button', { name: 'Sign-in', exact: true }).click();
  const signIn = page.getByRole('form', { name: 'Add single sign-on provider', exact: true });
  await page.getByRole('button', { name: 'Add provider', exact: true }).click();
  await signIn.getByLabel('Name', { exact: true }).fill('New company SSO');
  await signIn.getByLabel('OIDC issuer', { exact: true }).fill('https://sso.example.test');
  await signIn.getByLabel('OIDC client ID', { exact: true }).fill('fixture-client');
  await signIn.getByLabel('OIDC client secret', { exact: true }).fill('fixture-only-secret');
  await capture('sign-in');
  await signIn.getByRole('button', { name: 'Add provider', exact: true }).click();
  await page.getByText('New company SSO', { exact: true }).waitFor();
  identityActionFailure = { error: 'A provider with this issuer already exists.' };
  await page.getByRole('button', { name: 'Add provider', exact: true }).click();
  await signIn.getByLabel('Name', { exact: true }).fill('Duplicate SSO');
  await signIn.getByLabel('OIDC issuer', { exact: true }).fill('https://sso.example.test');
  await signIn.getByLabel('OIDC client ID', { exact: true }).fill('fixture-client');
  await signIn.getByLabel('OIDC client secret', { exact: true }).fill('fixture-only-secret');
  await signIn.getByRole('button', { name: 'Add provider', exact: true }).click();
  await signIn.getByRole('alert').getByText(identityActionFailure.error, { exact: true }).waitFor();
  assert.equal(await signIn.getAttribute('aria-describedby'), await signIn.getByRole('alert').getAttribute('id'));
  assert.equal(await toastWith(page, identityActionFailure.error).count(), 0, 'A rejected provider shows at the form, not in a toast');
  assert.equal(await page.getByText('Duplicate SSO', { exact: true }).count(), 0);
  identityActionFailure = null;
  // A reload that fails after a provider was added warns with its own sentence; the form still resets.
  identityReloadFailsAfterWrite = true;
  await signIn.getByLabel('Name', { exact: true }).fill('Second company SSO');
  await signIn.getByLabel('OIDC issuer', { exact: true }).fill('https://sso2.example.test');
  await signIn.getByLabel('OIDC client ID', { exact: true }).fill('fixture-client');
  await signIn.getByLabel('OIDC client secret', { exact: true }).fill('fixture-only-secret');
  await signIn.getByRole('button', { name: 'Add provider', exact: true }).click();
  const identityReload = toastWith(page, 'Changes saved, but the latest identity settings could not be loaded. Refresh the page.');
  await identityReload.waitFor();
  assert.equal(await signIn.count(), 0, 'The added provider closes its form even when the reload fails');
  assert.deepEqual([await page.getByText('Identity service unavailable.').count(), await identityReload.locator('[data-description]').getByText('Identity service unavailable.').count()], [1, 1],
    'The reload failure is the saved-change warning only, with the server’s sentence as its description');
  await page.getByText('New company SSO', { exact: true }).waitFor();
  identityReloadFailsAfterWrite = false; identityUnavailable = false;
  // A write that needs a fresh sign-in shows the sign-in-again prompt only.
  identityActionFailure = { error: 'Sign in again to continue.', code: 'reauthentication_required' };
  await page.getByRole('button', { name: 'Add provider', exact: true }).click();
  await signIn.getByLabel('Name', { exact: true }).fill('Reauth SSO');
  await signIn.getByLabel('OIDC issuer', { exact: true }).fill('https://sso3.example.test');
  await signIn.getByLabel('OIDC client ID', { exact: true }).fill('fixture-client');
  await signIn.getByLabel('OIDC client secret', { exact: true }).fill('fixture-only-secret');
  const reauthResponse = page.waitForResponse(response => response.url().endsWith('/api/v1/identity/org-1/providers') && response.request().method() === 'POST');
  await signIn.getByRole('button', { name: 'Add provider', exact: true }).click();
  await reauthResponse;
  await page.getByText('Sign in again to manage your account security.', { exact: true }).waitFor();
  await settle();
  assert.equal(await toastWith(page, identityActionFailure.error).count(), 0, 'A sign-in-again rejection is not toasted');
  assert.equal(await page.getByRole('alert').filter({ hasText: identityActionFailure.error }).count(), 0, 'A sign-in-again rejection is not repeated inline');
  identityActionFailure = null;
  assert.equal(await page.getByRole('tab', { name: 'Members', exact: true }).count(), 0);
  await open('github-organization');
  await page.getByRole('heading', { name: 'Source', exact: true }).waitFor();
  assert.match(page.url(), /#settings\/organization-source$/);
  await capture('organization-source');
  await open('github');
  await page.getByRole('heading', { name: 'Source', exact: true }).waitFor();
  assert.match(page.url(), /#settings\/personal-source$/);
  for (const mode of ['local', 'hosted']) {
    identityMode = mode;
    await open('people');
    await dismissMemberMenu();
    await page.getByRole('tab', { name: 'Invitations', exact: true }).click();
    assert.equal(await invite.getByLabel('Account ID', { exact: true }).count(), 0);
    await invite.getByLabel('Name (optional)', { exact: true }).fill(`${mode} invitee`);
    await invite.getByLabel('Email', { exact: true }).fill(`${mode}@example.test`);
    await invite.getByRole('button', { name: 'Create', exact: true }).click();
    await page.getByLabel('Invitation link', { exact: true }).waitFor();
    assert.equal(await page.getByLabel('Invitation link', { exact: true }).inputValue(), 'https://identity.example.test/invitation/fixture-only');
    const shared = 'Invitation created.';
    await page.getByRole('status').getByText(shared, { exact: true }).waitFor();
    assert.deepEqual(writes.filter(write => write.path.endsWith('/invitations') && write.method === 'POST').at(-1).body, { name: `${mode} invitee`, email: `${mode}@example.test`, ...workspaceAccess });
    if (mode !== 'local') continue;
    // Without mail, an address that already has an account is refused on the Email field, in
    // the words the sign-in page already uses for it; the form-level line stays empty.
    invitationRefusal = { error: 'An account with this email already exists.', code: 'existingAccount' };
    await invite.getByLabel('Name (optional)', { exact: true }).fill('Registered person');
    await invite.getByLabel('Email', { exact: true }).fill('registered@example.test');
    await invite.getByRole('button', { name: 'Create', exact: true }).click();
    const email = invite.getByLabel('Email', { exact: true });
    await email.and(page.locator('[aria-invalid="true"]')).waitFor();
    const described = await email.getAttribute('aria-describedby');
    const fieldError = page.locator(`[id="${described}"]`);
    assert.equal(await fieldError.textContent(), 'An account with this email already exists.');
    assert.equal(await page.getByRole('alert').filter({ hasText: 'already exists' }).count(), 1);
    assert.equal(await email.inputValue(), 'registered@example.test', 'the typed address stays to correct');
    invitationRefusal = null;
    await email.fill('another@example.test');
    await invite.getByRole('button', { name: 'Create', exact: true }).click();
    await email.and(page.locator(':not([aria-invalid="true"])')).waitFor();

    // Without mail, an address that already has an account gets a one-time join link,
    // shown once in the link panel for the administrator to send privately.
    invitationJoinLink = true;
    await invite.getByLabel('Name (optional)', { exact: true }).fill('Ada Lovelace');
    await invite.getByLabel('Email', { exact: true }).fill('ada@example.test');
    await invite.getByRole('button', { name: 'Create', exact: true }).click();
    await page.getByLabel('Join link', { exact: true }).waitFor();
    assert.equal(await page.getByLabel('Join link', { exact: true }).inputValue(), joinUrl);
    await page.getByText('Send this link to Ada Lovelace privately. It works once, for their account only, for 7 days.', { exact: true }).waitFor();
    await page.getByRole('status').getByText('Invitation created. Ada Lovelace already has an account. This instance sends no email.', { exact: true }).waitFor();
    assert.equal(await page.getByText('Invitation sent.', { exact: false }).count(), 0);
    assert.deepEqual(writes.filter(write => write.path.endsWith('/invitations') && write.method === 'POST').at(-1).body, { name: 'Ada Lovelace', email: 'ada@example.test', ...workspaceAccess });
    await page.getByText('ada@example.test · Existing account · Expires', { exact: false }).waitFor();
    await capture('people-join-link');
    invitationJoinLink = false;
    invitations.splice(invitations.findIndex(invitation => invitation.id === 'join-link'), 1);
  }
  {
    // Where the identity service can send mail it emails the invitation: no link to share.
    invitationEmailed = true;
    await open('people');
    await dismissMemberMenu();
    await page.getByRole('tab', { name: 'Invitations', exact: true }).click();
    await invite.getByLabel('Email', { exact: true }).waitFor();
    assert.equal(await invite.getByLabel('Account ID', { exact: true }).count(), 0);
    assert.equal(await invite.getByLabel('Invite by', { exact: true }).count(), 0);
    await invite.getByLabel('Name (optional)', { exact: true }).fill('Emailed invitee');
    await invite.getByLabel('Email', { exact: true }).fill('emailed@example.test');

    const sent = writes.length;
    const create = invite.getByRole('button', { name: 'Create', exact: true });
    await create.click();
    while (writes.length === sent) await page.waitForTimeout(20);
    await create.and(page.locator(':enabled')).waitFor();
    await settle();

    const posted = writes.filter(write => write.path.endsWith('/invitations') && write.method === 'POST').at(-1);
    assert.deepEqual(posted.body, { name: 'Emailed invitee', email: 'emailed@example.test', ...workspaceAccess });
    assert.equal(await page.getByLabel('Invitation link', { exact: true }).count(), 0);
    const shareNotice = 'Invitation created.';
    assert.equal(await page.getByText(shareNotice, { exact: true }).count(), 0);
    assert.equal(await page.getByText('Invitation created.', { exact: true }).count(), 0);
    await page.getByRole('status').getByText('Invitation sent.', { exact: true }).waitFor();

    // The name is optional: an email alone creates the invitation.
    await invite.getByLabel('Email', { exact: true }).fill('unnamed@example.test');
    const isInvitation = request => request.method() === 'POST' && request.url().endsWith('/invitations');
    const unnamed = page.waitForRequest(isInvitation);
    await create.click();
    assert.deepEqual((await unnamed).postDataJSON(), { name: '', email: 'unnamed@example.test', ...workspaceAccess });
    await create.and(page.locator(':enabled')).waitFor();
    await settle();

    // An address that already has an account is invited by email too: the email carries a
    // join link, and the pending list marks the invitation.
    invitationExistingAccount = true;
    await invite.getByLabel('Name (optional)', { exact: true }).fill('Registered person');
    await invite.getByLabel('Email', { exact: true }).fill('registered@example.test');
    await create.click();
    const joinNotice = 'Invitation sent. Registered person already has an account; they join when they open the email and sign in.';
    await page.getByRole('status').getByText(joinNotice, { exact: true }).waitFor();
    assert.equal(await page.getByRole('alert').filter({ hasText: 'already exists' }).count(), 0);
    assert.equal(await page.getByLabel('Invitation link', { exact: true }).count(), 0);
    await page.getByText('registered@example.test · Existing account · Expires', { exact: false }).waitFor();
    invitationExistingAccount = false;
    invitations.splice(invitations.findIndex(invitation => invitation.id === 'existing-account'), 1);

    // An emailed invitation needs no link, so the Accounts line keeps only its recovery sentence.
    await dismissMemberMenu();
    await page.getByRole('tab', { name: 'Accounts', exact: true }).click();
    await account.getByLabel('Initial password', { exact: true }).waitFor();
    assert.equal(await account.getByText('Invite regular members', { exact: false }).count(), 0);
    assert.equal(await account.getByText('This account provides recovery access.', { exact: false }).count(), 0, 'The heading already says it is a recovery account');
    invitationEmailed = false;
    await open('people');
  }
  await dismissMemberMenu();
  await page.getByRole('tab', { name: 'Accounts', exact: true }).click();
  await page.getByText('Create a recovery account', { exact: true }).waitFor();
  await account.getByText('Invite regular members with a private invitation link from Invitations.', { exact: true }).waitFor();
  assert.equal(await page.getByText('Regular members sign in with single sign-on.', { exact: true }).count(), 0);
  assert.equal(await account.getByRole('checkbox', { name: 'Designated recovery account', exact: true }).count(), 0);
  await account.getByLabel('Name', { exact: true }).fill('Hosted recovery');
  await account.getByLabel('Email', { exact: true }).fill('recovery@example.test');

  const password = account.getByLabel('Initial password', { exact: true });
  await password.fill('short');

  const sentence = 'The new password is too short. Follow the password requirements below.';
  identityActionFailure = { error: sentence, code: 'password_policy' };
  await account.getByRole('button', { name: 'Create', exact: true }).click();

  const passwordRefusal = account.getByRole('alert').filter({ hasText: sentence });
  await passwordRefusal.waitFor();
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-invalid') === 'true');

  const describedBy = (await password.getAttribute('aria-describedby')).split(' ');
  assert.ok(describedBy.includes(await passwordRefusal.getAttribute('id')));
  const requirements = account.getByText('At least 8 characters, including an uppercase letter.', {
    exact: true,
  });
  assert.equal(await requirements.isVisible(), true);
  assert.ok(describedBy.includes(await requirements.getAttribute('id')));
  assert.equal(await page.getByRole('alert').filter({ hasText: sentence }).count(), 1);
  assert.equal(await toastWith(page, sentence).count(), 0);

  assert.equal(await password.evaluate(element => element === document.activeElement
    && element.selectionStart === 0 && element.selectionEnd === element.value.length
    && element.value.length === 5), true);
  assert.equal(await account.getByLabel('Name', { exact: true }).inputValue(), 'Hosted recovery');

  identityActionFailure = null;
  await password.fill('Fixture-only-password1!');

  assert.equal(await passwordRefusal.count(), 0);
  assert.notEqual(await password.getAttribute('aria-invalid'), 'true');

  await account.getByRole('button', { name: 'Create', exact: true }).click();
  await toastWith(page, accountCreated).waitFor();
  assert.equal(writes.filter(write => write.path.endsWith('/users')).at(-1).body.recovery, true);
  canInviteNewIdentity = false;
  await open('people');
  await dismissMemberMenu();
  await page.getByRole('tab', { name: 'Invitations', exact: true }).click();
  // Single sign-on only: an existing account is invited by email, with a join link.
  await invite.getByLabel('Email', { exact: true }).waitFor();
  assert.equal(await invite.getByLabel('Account ID', { exact: true }).count(), 0);
  invitationJoinLink = true;
  await invite.getByLabel('Name (optional)', { exact: true }).fill('Provisioned invitee');
  await invite.getByLabel('Email', { exact: true }).fill('provisioned@example.test');
  await invite.getByRole('button', { name: 'Create', exact: true }).click();
  await page.getByLabel('Join link', { exact: true }).waitFor();
  assert.deepEqual(writes.filter(write => write.path.endsWith('/invitations') && write.method === 'POST').at(-1).body, { name: 'Provisioned invitee', email: 'provisioned@example.test', ...workspaceAccess });
  invitationJoinLink = false;
  invitations.splice(invitations.findIndex(invitation => invitation.id === 'join-link'), 1);
  await dismissMemberMenu();
  await page.getByRole('tab', { name: 'Accounts', exact: true }).click();
  await account.getByText('Regular members sign in with single sign-on.', { exact: true }).waitFor();
  invitationPolicyError = "Studio could not check the identity provider's sign-in policy. Restore provider access and refresh this page.";
  invitations.push({ id: 'invite', subject: '400064141877876228', name: 'Invited Teammate', email: 'invited@example.test', expiresAt: '2026-12-01T00:00:00Z' });
  await open('people');
  await page.getByRole('alert').getByText(invitationPolicyError, { exact: true }).waitFor();
  await (await memberAction('Issue recovery link')).first().waitFor();
  await dismissMemberMenu();
  await page.getByRole('tab', { name: 'Invitations', exact: true }).click();
  await invite.getByLabel('Email', { exact: true }).waitFor();
  assert.equal(await invite.getByLabel('Email', { exact: true }).isEnabled(), true);
  assert.equal(await invite.getByRole('button', { name: 'Create', exact: true }).isEnabled(), true);
  assert.equal(await invite.getByLabel('Account ID', { exact: true }).count(), 0);
  await revokeInvitation.click();
  await confirmRevoke.getByRole('button', { name: 'Revoke', exact: true }).click();
  await page.getByText('No pending invitations', { exact: true }).waitFor();
  assert.equal(writes.filter(write => write.path.endsWith('/invitations/invite') && write.method === 'DELETE').length, 2);
  await page.getByRole('alert').getByText(invitationPolicyError, { exact: true }).waitFor();
  invitationPolicyError = null;
  canInviteNewIdentity = true;
  canManageIdentity = false;
  await open('people');
  await (await memberAction('Suspend Morgan Member')).waitFor();
  await dismissMemberMenu();
  await page.getByRole('tab', { name: 'Invitations', exact: true }).click();
  // A workspace administrator who is not the installation administrator invites people, but has
  // no Accounts tab or recovery links.
  await invite.getByLabel('Email', { exact: true }).waitFor();
  assert.equal(await page.getByText('Only a workspace administrator can invite people.', { exact: false }).count(), 0);
  assert.equal(await page.getByRole('tab', { name: 'Accounts', exact: true }).count(), 0);
  assert.equal(await page.getByRole('menuitem', { name: 'Issue recovery link', exact: true }).count(), 0);
  // Someone who cannot invite is told whom to ask.
  canInviteMembers = false;
  await open('people');
  await (await memberAction('Suspend Morgan Member')).waitFor();
  await dismissMemberMenu();
  await page.getByRole('tab', { name: 'Invitations', exact: true }).click();
  const askAdministrator = 'Only a workspace administrator can invite people.';
  await page.getByText(askAdministrator, { exact: true }).waitFor();
  assert.equal(await invite.count(), 0);
  assert.equal(await page.getByRole('tab', { name: 'Accounts', exact: true }).count(), 0);
  assert.equal(await page.getByRole('menuitem', { name: 'Issue recovery link', exact: true }).count(), 0);
  await open('sign-in');
  await page.getByText('Company sign-in', { exact: true }).waitFor();
  assert.equal(await page.getByRole('form', { name: 'Add single sign-on provider', exact: true }).count(), 0);
  identityUnavailable = true;
  await open('people');
  await (await memberAction('Suspend Morgan Member')).waitFor();
  await dismissMemberMenu();
  await page.getByRole('tab', { name: 'Invitations', exact: true }).click();
  await page.getByRole('alert').getByText('Identity service unavailable.').waitFor();
  assert.equal(await toastWith(page, 'Identity service unavailable.').count(), 0, 'A first-load failure stays in place, not in a toast');
  identityUnavailable = false;
  // While Try again runs, the failure and its button give way to the loading state.
  let release;
  identityHold = new Promise(resolve => { release = resolve; });
  await page.getByRole('button', { name: 'Try again', exact: true }).click();
  await page.getByRole('status').filter({ hasText: 'Loading account settings…' }).waitFor({ state: 'attached' });
  assert.equal(await page.getByRole('alert').filter({ hasText: 'Identity service unavailable.' }).count(), 0, 'A running retry hides the earlier failure');
  assert.equal(await page.getByRole('button', { name: 'Try again', exact: true }).count(), 0, 'A running retry cannot be started twice');
  release(); identityHold = null;
  await page.getByText(askAdministrator, { exact: true }).waitFor();
  assert.equal(await page.getByRole('alert').filter({ hasText: 'Identity service unavailable.' }).count(), 0, 'A good retry clears the load failure');
  // A once-shown link stays, beside the refusal, when the organization reload after issuing it is refused.
  canManageIdentity = true; canInviteMembers = true;
  for (const [issue, label, url] of [
    [async () => (await memberAction('Issue recovery link')).first().click(), 'Recovery link for Morgan Member', 'https://identity.example.test/recovery/fixture-only'],
    [async () => {
      await dismissMemberMenu();
      await page.getByRole('tab', { name: 'Invitations', exact: true }).click();
      await invite.getByLabel('Name (optional)', { exact: true }).fill('Invited before refusal');
      await invite.getByLabel('Email', { exact: true }).fill('refusal@example.test');
      await invite.getByRole('button', { name: 'Create', exact: true }).click();
    }, 'Invitation link', 'https://identity.example.test/invitation/fixture-only'],
  ]) {
    organizationFailure = 0;
    await open('people');
    await (await memberAction('Issue recovery link')).first().waitFor();
    failOrganizationAfterIdentityWrite = 403;
    await issue();
    await page.getByRole('alert').getByText(organizationRefusal, { exact: true }).waitFor();
    assert.equal(await page.getByLabel(label, { exact: true }).inputValue(), url, `${label} stays on screen beside the refusal`);
    assert.equal(await page.getByRole('menuitem', { name: 'Suspend Morgan Member', exact: true }).count(), 0, 'The refusal replaces the members');
    await page.getByRole('button', { name: 'Hide link', exact: true }).click();
    await page.getByLabel(label, { exact: true }).waitFor({ state: 'detached' });
    failOrganizationAfterIdentityWrite = 0;
  }
  // An account created while the organization reload fails shows the one warning, not the success beside it.
  organizationFailure = 0;
  await open('people');
  await dismissMemberMenu();
  await page.getByRole('tab', { name: 'Accounts', exact: true }).click();
  await account.getByLabel('Name', { exact: true }).fill('Created before outage');
  await account.getByLabel('Email', { exact: true }).fill('outage@example.test');
  await account.getByLabel('Initial password', { exact: true }).fill('Fixture-only-password1!');
  failOrganizationAfterIdentityWrite = 503;
  await account.getByRole('button', { name: 'Create', exact: true }).click();
  await toastWith(page, 'Changes saved, but the latest organization settings could not be loaded. Refresh the page.').waitFor();
  await settle();
  assert.equal(await toastWith(page, accountCreated).count(), 0, 'No success toast beside the reload warning');
  failOrganizationAfterIdentityWrite = 0; organizationFailure = 0;
  {
    // A one-time link and its sentences belong to the invitation just created, while it is pending.
    invitationPrivateLink = true;
    const shareNotice = 'Invitation created.';
    const linkWarning = 'This link grants account access. Share it only with its intended recipient.';
    const shownLink = page.getByLabel('Invitation link', { exact: true });
    const pendingRow = name => page.getByRole('listitem').filter({ hasText: name });
    const linkFor = id => `https://identity.example.test/invitation/${id}`;
    async function createPrivate(name, email) {
      await invite.getByLabel('Name (optional)', { exact: true }).fill(name);
      await invite.getByLabel('Email', { exact: true }).fill(email);
      await invite.getByRole('button', { name: 'Create', exact: true }).click();
      await pendingRow(name).waitFor();
      await shownLink.waitFor();
    }
    async function revoke(name) {
      await pendingRow(name).getByRole('button', { name: `Revoke invitation for ${name}`, exact: true }).click();
      const confirm = page.getByRole('region', { name: `Revoke invitation for ${name}`, exact: true });
      await confirm.getByRole('button', { name: 'Revoke', exact: true }).click();
      await pendingRow(name).waitFor({ state: 'detached' });
    }

    await open('people');
    await dismissMemberMenu();
    await page.getByRole('tab', { name: 'Invitations', exact: true }).click();
    await createPrivate('Pat Private', 'pat@example.test');
    assert.equal(await shownLink.inputValue(), linkFor('private-1'));
    await page.getByRole('status').getByText(shareNotice, { exact: true }).waitFor();
    await dismissMemberMenu();
    await page.getByRole('tab', { name: 'Members', exact: true }).click();
    await (await memberAction('Suspend Morgan Member')).waitFor();
    assert.equal(await shownLink.count(), 0, 'leaving the tab hides the link');
    assert.equal(await page.getByText(shareNotice, { exact: true }).count(), 0, 'no share sentence once its link is gone');

    await dismissMemberMenu();
    await page.getByRole('tab', { name: 'Invitations', exact: true }).click();
    await createPrivate('Quinn Private', 'quinn@example.test');
    assert.equal(await shownLink.inputValue(), linkFor('private-2'), 'a new invitation replaces the earlier link');
    await revoke('Pat Private');
    assert.equal(await shownLink.inputValue(), linkFor('private-2'), 'revoking another invitation keeps the link');
    await page.getByRole('status').getByText(shareNotice, { exact: true }).waitFor();
    await revoke('Quinn Private');
    assert.equal(await shownLink.count(), 0, 'a revoked invitation takes its link with it');
    assert.equal(await page.getByText(linkWarning, { exact: true }).count(), 0);
    assert.equal(await page.getByText(shareNotice, { exact: true }).count(), 0);

    // Returning to the tab or coming back online reads People again; the link stays while pending.
    await createPrivate('Rae Private', 'rae@example.test');
    const reread = page.waitForResponse(response => new URL(response.url()).pathname === '/api/v1/identity/org-1');
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await reread;
    await settle();
    assert.equal(await shownLink.inputValue(), linkFor('private-3'), 'a pending invitation keeps its link through a reload');
    invitations.splice(invitations.findIndex(invitation => invitation.id === 'private-3'), 1);
    members.push({ id: 'rae', name: 'Rae Private', email: 'rae@example.test', active: true, kind: 'person' });
    await page.evaluate(() => window.dispatchEvent(new Event('online')));
    await page.getByText('No pending invitations', { exact: true }).waitFor();
    assert.equal(await shownLink.count(), 0, 'an accepted invitation takes its link with it');
    assert.equal(await page.getByText(shareNotice, { exact: true }).count(), 0);

    // An identity reload that fails after the invitation was created keeps its once-shown link.
    identityReloadFailsAfterWrite = true;
    await invite.getByLabel('Name (optional)', { exact: true }).fill('Sam Private');
    await invite.getByLabel('Email', { exact: true }).fill('sam@example.test');
    await invite.getByRole('button', { name: 'Create', exact: true }).click();
    await toastWith(page, 'Changes saved, but the latest identity settings could not be loaded. Refresh the page.').waitFor();
    assert.equal(await pendingRow('Sam Private').count(), 0, 'the failed reload did not list the invitation');
    assert.equal(await shownLink.inputValue(), linkFor('private-4'), 'a failed reload keeps the once-shown link');
    await page.getByRole('status').getByText(shareNotice, { exact: true }).waitFor();
    identityReloadFailsAfterWrite = false; identityUnavailable = false;
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await pendingRow('Sam Private').waitFor();
    assert.equal(await shownLink.inputValue(), linkFor('private-4'), 'the link stays once its invitation is listed');
    invitations.splice(invitations.findIndex(invitation => invitation.id === 'private-4'), 1);
    await page.evaluate(() => window.dispatchEvent(new Event('online')));
    await page.getByText('No pending invitations', { exact: true }).waitFor();
    assert.equal(await shownLink.count(), 0, 'a listed invitation that is gone takes its link with it');
    await dismissMemberMenu();
    await page.getByRole('tab', { name: 'Members', exact: true }).click();
    await (await memberAction('Suspend Rae Private')).waitFor();
    members.pop();
    invitationPrivateLink = false;
  }
  // Usage keeps transient read failures actionable, without confusing them with no billing.
  let usageState = 'failure';
  await page.route('**/api/v1/admin/organizations/org-1/usage?*', route => {
    if (usageState === 'failure') return reply(route, { error: 'Usage is temporarily unavailable.' }, 503);
    if (usageState === 'unbilled') return reply(route, { billed: false });
    if (usageState === 'populated') {
      const amounts = { billedUsd: 12, modelUsd: 9, sandboxUsd: 3, tokens: 10000, sandboxSeconds: 3600 };
      return reply(route, { billed: true, month: '2026-11', total: amounts,
        projects: [{ id: 'p1', name: 'Website', ...amounts }], members: [{ id: 'm1', name: 'Morgan Member', ...amounts }],
        threads: [{ id: 't1', title: 'Update account settings', projectName: 'Website', memberName: 'Morgan Member', running: true, ...amounts }] });
    }
    return reply(route, { billed: true, month: '2026-11', total: { billedUsd: 0, modelUsd: 0, sandboxUsd: 0, tokens: 0, sandboxSeconds: 0 }, projects: [], members: [], threads: [] });
  });
  await open('usage');
  await page.getByRole('alert').getByText('Usage is temporarily unavailable.', { exact: true }).waitFor();
  usageState = 'unbilled';
  await page.getByRole('button', { name: 'Try again', exact: true }).click();
  await page.getByText('This instance is not billed by Hamster, so it shows no costs.', { exact: true }).waitFor();
  assert.equal(await page.getByRole('alert').count(), 0);
  usageState = 'zero';
  await open('usage');
  await page.getByText('No billed use in November 2026.', { exact: true }).waitFor();
  await capture('usage-zero');

  usageState = 'populated';
  await open('usage');
  await page.setViewportSize({ width: 390, height: 844 });
  const threadCosts = page.getByRole('table', { name: 'Cost by thread', exact: true });
  await threadCosts.waitFor();
  await page.getByRole('dialog', { name: 'Settings', exact: true }).evaluate(async element => { await Promise.all(element.getAnimations().map(animation => animation.finished)); });
  assert.ok(await threadCosts.evaluate(table => table.offsetWidth >= 768 && table.parentElement.scrollWidth > table.parentElement.clientWidth), 'Usage keeps readable columns inside its shared horizontal scroll region');
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'Usage stays within the phone viewport');
  for (const [name, label] of [['Projects', 'Cost by project'], ['Members', 'Cost by member']]) {
    await page.getByRole('combobox', { name: 'Group by', exact: true }).click();
    await page.getByRole('option', { name, exact: true }).click();
    const table = page.getByRole('table', { name: label, exact: true });
    await table.waitFor();
    assert.ok(await table.evaluate(element => element.offsetWidth >= 512), `${label} preserves readable columns`);
  }
  await page.setViewportSize({ width: 1280, height: 1000 });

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
  console.log('People membership/account actions, Sign-in, scoped Source, legacy links, capabilities and narrow layouts passed.');
} finally {
  await browser.close();
  await server.close();
}
