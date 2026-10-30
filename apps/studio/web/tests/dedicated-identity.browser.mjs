// Real Studio + dedicated Zitadel login smoke. The environment owner starts/stops the fixture.
// Supply an existing disposable administrator; this script creates no users, factors, or providers.
import assert from 'node:assert/strict';
import { readFile, mkdir, writeFile } from 'node:fs/promises';
import { chromium } from 'playwright';

const origin = process.env.STUDIO_IDENTITY_BROWSER_ORIGIN;
const userFile = process.env.STUDIO_IDENTITY_TEST_USER_FILE;
assert.ok(origin && userFile, 'Set STUDIO_IDENTITY_BROWSER_ORIGIN and STUDIO_IDENTITY_TEST_USER_FILE for the isolated installation.');
const user = JSON.parse(await readFile(userFile, 'utf8'));
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const context = await browser.newContext({ baseURL: origin, viewport: { width: 1280, height: 900 } });
const page = await context.newPage();
const failures = [];
const checks = [];
page.on('pageerror', error => failures.push(error.name));
try {
  await page.goto('/');
  await page.getByRole('form', { name: 'Sign in', exact: true }).waitFor();
  const configResponse = await context.request.get('/auth/config');
  assert.equal(configResponse.status(), 200);
  const config = await configResponse.json();
  assert.equal(config.configured, true, 'Dedicated identity must be configured.');
  assert.notEqual(config.local?.enabled, true, 'Competing native credential verifier must be disabled.');
  assert.ok(config.issuer, 'Dedicated issuer missing.');
  assert.equal(await page.getByRole('button', { name: 'Sign in locally', exact: true }).count(), 0);
  checks.push('dedicated identity configuration and Studio login');
  let passwordPosts = 0;
  page.on('request', request => { if (new URL(request.url()).pathname === '/auth/password' && request.method() === 'POST') passwordPosts++; });
  await page.getByLabel('Username', { exact: true }).fill(user.email || user.username);
  await page.getByLabel('Password', { exact: true }).fill(user.password);
  const loginResponse = page.waitForResponse(response => new URL(response.url()).pathname === '/auth/password');
  await page.getByRole('button', { name: 'Sign in', exact: true }).click();
  assert.equal((await loginResponse).status(), 200, 'Fixture must use a password account without an MFA requirement for this smoke.');
  await page.getByRole('button', { name: /^Account menu for / }).waitFor();
  assert.equal(passwordPosts, 1, 'One user action must submit credentials once.');
  checks.push('real password authentication without automatic retries');
  const sessionResponse = await context.request.get('/auth/session');
  assert.equal(sessionResponse.status(), 200);
  const session = await sessionResponse.json();
  assert.ok(session.organizations.length, 'Fixture must have an organization.');
  await page.getByRole('button', { name: /^Account menu for / }).click();
  await page.getByRole('menuitem', { name: 'Settings', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: 'Settings', exact: true });
  for (const label of ['Appearance', 'Security', 'Agents', 'Coding subscriptions', 'Routines', 'Identity', 'Models']) {
    assert.equal(await dialog.getByRole('button', { name: label, exact: true }).count(), 1, `${label} settings retained`);
  }
  await dialog.getByRole('button', { name: 'Security', exact: true }).click();
  await dialog.getByRole('form', { name: 'Change password', exact: true }).waitFor();
  assert.ok(await dialog.getByLabel('New password', { exact: true }).getAttribute('aria-describedby'));
  await dialog.getByText('Listing and removing existing passkeys or authenticators is not yet available in Studio.', { exact: false }).waitFor();
  checks.push('accessible security fields and explicit factor-management limit');
  await dialog.getByRole('button', { name: 'Identity', exact: true }).click();
  await dialog.getByRole('heading', { name: 'Organization members', exact: true }).waitFor();
  await dialog.getByText('Suspending a membership removes access to this organization.', { exact: false }).waitFor();
  checks.push('organization membership scope and retained settings modules');
  await page.setViewportSize({ width: 390, height: 844 });
  await dialog.getByRole('combobox', { name: 'Settings page', exact: true }).selectOption('security');
  await dialog.getByRole('form', { name: 'Change password', exact: true }).waitFor();
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth));
  checks.push('narrow security settings navigation');
  const output = process.env.STUDIO_IDENTITY_SCREENSHOT_DIR;
  if (output) {
    await mkdir(output, { recursive: true });
    await page.screenshot({ path: `${output}/security-narrow.png`, fullPage: true });
    await writeFile(`${output}/results.json`, JSON.stringify({ passed: checks, browserErrors: failures.length }, null, 2));
  }
  await dialog.getByRole('button', { name: 'Close settings', exact: true }).click();
  const logout = await context.request.post('/auth/session/end', { headers: { Origin: origin, 'X-Foundry-CSRF': session.csrfToken }, data: {} });
  assert.equal(logout.status(), 200);
  await page.goto('/');
  await page.getByRole('form', { name: 'Sign in', exact: true }).waitFor();
  assert.equal((await context.request.get('/auth/session')).status(), 401);
  checks.push('upstream and Studio session logout');
  assert.deepEqual(failures, [], 'Browser exceptions occurred.');
  console.log(JSON.stringify({ ok: true, checks }));
} finally { await context.close(); await browser.close(); }
