import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ cacheDir: process.env.VITE_CACHE_DIR, root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 1000 }, permissions: ['clipboard-read', 'clipboard-write'] });
page.setDefaultTimeout(10000);
const errors = [], writes = [];
page.on('pageerror', error => errors.push(error.message));
const issuer = 'https://identity.example.test';
let providers = [{ id: 'company', name: 'Company sign-in' }], manageIdentity = true, failure = 0, addFailure = false, hold = null;
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
await page.route('**/auth/session', route => reply(route, { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects: [] }));
await page.route('**/api/**', async route => {
  const path = new URL(route.request().url()).pathname;
  if (path === '/api/v1/identity/org-1') {
    await hold;
    return failure ? reply(route, { error: failure === 403 ? 'You no longer manage this organization.' : 'Identity service unavailable.' }, failure)
      : reply(route, { issuer, mode: 'local', users: [], invitations: [], providers, capabilities: { manageIdentity, inviteNewIdentity: false }, invitationPolicyError: null });
  }
  if (path === '/api/v1/identity/org-1/providers') {
    assert.equal(route.request().method(), 'POST');
    const input = route.request().postDataJSON();
    writes.push(input);
    if (addFailure) return reply(route, { error: 'Check the OIDC issuer and client credentials.' }, 422);
    providers = [...providers, { id: 'added', name: input.name }];
    return reply(route, {});
  }
  return reply(route, []);
});
const dialog = page.getByRole('dialog', { name: 'Settings', exact: true });
const open = async () => {
  await page.goto(`${server.resolvedUrls.local[0]}#settings/sign-in`);
  await page.reload();
  await dialog.getByRole('heading', { name: 'Sign-in', exact: true }).waitFor();
};
async function capture(name) {
  const directory = process.env.SIGN_IN_SETTINGS_SCREENSHOTS;
  if (!directory) return;
  await mkdir(directory, { recursive: true });
  for (const theme of ['light', 'dark']) for (const width of [1280, 390]) {
    await page.setViewportSize({ width, height: 1000 });
    await page.evaluate(theme => document.documentElement.classList.toggle('dark', theme === 'dark'), theme);
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    await page.screenshot({ path: `${directory}/${name}-${theme}-${width}.png`, animations: 'disabled' });
    assert.ok(await dialog.evaluate(element => element.scrollWidth <= element.clientWidth), `${name} fits ${width}px`);
  }
  await page.setViewportSize({ width: 1280, height: 1000 });
  await page.evaluate(() => document.documentElement.classList.remove('dark'));
}
try {
  await open();
  const configured = dialog.getByRole('region', { name: 'Configured single sign-on', exact: true });
  await configured.getByText('Company sign-in', { exact: true }).waitFor();
  assert.equal(await configured.getByText('Shown as options on the sign-in screen.', { exact: true }).count(), 0);
  assert.equal(await configured.getByRole('button').count(), 0, 'the contract has no edit/remove actions');
  assert.equal(await dialog.getByRole('button', { name: 'Identity provider', exact: true }).count(), 0);
  await dialog.getByText('Issuer', { exact: true }).waitFor();
  await capture('sign-in-configured');
  await dialog.getByRole('button', { name: 'Copy issuer', exact: true }).click();
  await dialog.getByRole('button', { name: 'Issuer copied', exact: true }).waitFor();
  assert.equal(await page.evaluate(() => navigator.clipboard.readText()), issuer);
  await page.evaluate(() => document.getSelection()?.removeAllRanges());
  manageIdentity = false;
  await open();
  await configured.getByText('Company sign-in', { exact: true }).waitFor();
  assert.equal(await dialog.getByRole('button', { name: 'Add provider', exact: true }).count(), 0);
  await capture('sign-in-read-only');
  manageIdentity = true; providers = [];
  await open();
  await dialog.getByText('No single sign-on providers configured', { exact: true }).waitFor();
  await capture('sign-in-empty');
  await dialog.getByRole('button', { name: 'Add provider', exact: true }).click();
  const form = dialog.getByRole('form', { name: 'Add single sign-on provider', exact: true });
  await form.getByLabel('Name', { exact: true }).fill('Example SSO');
  await form.getByLabel('OIDC issuer', { exact: true }).fill('https://sso.example.test');
  await form.getByLabel('OIDC client ID', { exact: true }).fill('fixture-client');
  await form.getByLabel('OIDC client secret', { exact: true }).fill('fixture-secret-only');
  addFailure = true;
  await form.getByRole('button', { name: 'Add provider', exact: true }).click();
  const alert = form.getByRole('alert');
  await alert.getByText('Check the OIDC issuer and client credentials.', { exact: true }).waitFor();
  assert.equal(await form.getAttribute('aria-describedby'), await alert.getAttribute('id'));
  await capture('sign-in-rejected-form');
  addFailure = false;
  await form.getByRole('button', { name: 'Add provider', exact: true }).click();
  await configured.getByText('Example SSO', { exact: true }).waitFor();
  await form.waitFor({ state: 'detached' });
  assert.deepEqual(writes.at(-1), { name: 'Example SSO', issuer: 'https://sso.example.test', clientId: 'fixture-client', clientSecret: 'fixture-secret-only' });
  failure = 503;
  await open();
  await dialog.getByRole('alert').getByText('Identity service unavailable.', { exact: true }).waitFor();
  failure = 0;
  await dialog.getByRole('button', { name: 'Try again', exact: true }).click();
  await configured.getByText('Example SSO', { exact: true }).waitFor();
  failure = 403;
  await open();
  await dialog.getByRole('alert').getByText('You no longer manage this organization.', { exact: true }).waitFor();
  assert.equal(await dialog.getByRole('button', { name: 'Try again', exact: true }).count(), 0);
  assert.equal(await dialog.getByRole('button', { name: 'Copy issuer', exact: true }).count(), 0);
  failure = 0;
  let release;
  hold = new Promise(resolve => { release = resolve; });
  await open();
  await dialog.getByText('Loading sign-in settings…', { exact: true }).waitFor();
  release(); hold = null;
  await configured.getByText('Example SSO', { exact: true }).waitFor();
  assert.deepEqual(errors, []);
  console.log('Sign-in configured choices, issuer copy, capabilities, add-provider validation, loading and recovery passed.');
} finally { await browser.close(); await server.close(); }
