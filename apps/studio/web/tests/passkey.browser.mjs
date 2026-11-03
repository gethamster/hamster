// Real Studio + dedicated identity WebAuthn smoke using an isolated fixture user.
// The virtual authenticator stays in memory and no private credential material is saved.
import assert from 'node:assert/strict';
import { readFile, writeFile } from 'node:fs/promises';
import { chromium } from 'playwright';

const origin = process.env.STUDIO_IDENTITY_BROWSER_ORIGIN;
const userFile = process.env.STUDIO_IDENTITY_TEST_USER_FILE;
const evidenceFile = process.env.STUDIO_PASSKEY_EVIDENCE_FILE;
assert.ok(origin && userFile && evidenceFile, 'Set isolated Studio origin, test-user file, and private evidence file.');
const user = JSON.parse(await readFile(userFile, 'utf8'));
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const context = await browser.newContext();
const page = await context.newPage();
const checks = [], errors = [];
page.on('pageerror', error => errors.push(error.message));
const cdp = await context.newCDPSession(page);
await cdp.send('WebAuthn.enable');
const { authenticatorId } = await cdp.send('WebAuthn.addVirtualAuthenticator', { options: { protocol: 'ctap2', transport: 'internal', hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true } });
async function credentials() { return (await cdp.send('WebAuthn.getCredentials', { authenticatorId })).credentials; }
async function session() {
  const response = await context.request.get(`${origin}/auth/session`);
  assert.equal(response.status(), 200);
  return response.json();
}
async function logout() {
  await cdp.send('WebAuthn.setAutomaticPresenceSimulation', { authenticatorId, enabled: false });
  const current = await session();
  const response = await context.request.post(`${origin}/auth/session/end`, { headers: { Origin: origin, 'X-Studio-CSRF': current.csrfToken }, data: {} });
  assert.equal(response.status(), 200);
  await page.goto(origin);
  await page.getByRole('heading', { name: 'Sign in', exact: true }).waitFor();
  assert.equal((await context.request.get(`${origin}/auth/session`)).status(), 401);
}
try {
  await page.goto(origin);
  await page.getByRole('form', { name: 'Sign in', exact: true }).waitFor();
  const config = await (await context.request.get(`${origin}/auth/config`)).json();
  if (config.setupAvailable && user.setupTokenFile) {
    await page.getByRole('button', { name: 'Create an account', exact: true }).click();
    const token = await readFile(user.setupTokenFile, 'utf8');
    if (config.setupTokenRequired) await page.getByLabel('Setup token', { exact: true }).fill(token.trim());
    await page.getByLabel('Email', { exact: true }).fill(user.email);
    await page.getByLabel('Password', { exact: true }).fill(user.password);
    await page.getByRole('button', { name: 'Create account', exact: true }).click();
  } else {
    await page.getByLabel('Email', { exact: true }).fill(user.email);
    await page.getByLabel('Password', { exact: true }).fill(user.password);
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
  }
  await page.getByRole('button', { name: /^Account menu for / }).waitFor();
  const firstSession = await session();
  checks.push('real fixture account authentication');
  await page.getByRole('button', { name: /^Account menu for / }).click();
  await page.getByRole('menuitem', { name: 'Settings', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: 'Settings', exact: true });
  await dialog.getByRole('button', { name: 'Security', exact: true }).click();
  await dialog.getByRole('tab', { name: 'Passkeys', exact: true }).click();
  await dialog.getByRole('button', { name: 'Add a passkey', exact: true }).click();
  await dialog.getByText('Passkey registered.', { exact: true }).waitFor();
  await dialog.getByRole('list', { name: 'Passkeys', exact: true }).getByText('Studio passkey', { exact: true }).waitFor();
  const registered = await credentials();
  assert.equal(registered.length, 1);
  assert.equal(registered[0].isResidentCredential, true);
  assert.equal(registered[0].rpId, new URL(origin).hostname);
  checks.push('live discoverable passkey registration');
  await logout();
  assert.equal(await page.getByLabel('Email', { exact: true }).inputValue(), '');
  await page.getByRole('button', { name: 'Sign in with a passkey', exact: true }).click();
  await cdp.send('WebAuthn.setAutomaticPresenceSimulation', { authenticatorId, enabled: true });
  await page.getByRole('button', { name: /^Account menu for / }).waitFor();
  assert.equal((await session()).user.id, firstSession.user.id);
  const explicit = await credentials();
  assert.equal(explicit[0].signCount, registered[0].signCount + 1, 'Explicit sign-in must require exactly one signed assertion.');
  checks.push('empty-email passkey sign-in uses one verified assertion');
  await logout();
  await cdp.send('WebAuthn.setAutomaticPresenceSimulation', { authenticatorId, enabled: true });
  await page.reload();
  await page.getByLabel('Email', { exact: true }).focus();
  await page.getByRole('button', { name: /^Account menu for / }).waitFor();
  assert.equal((await session()).user.id, firstSession.user.id);
  const autofill = await credentials();
  assert.equal(autofill[0].signCount, explicit[0].signCount + 1, 'Autofill sign-in must require exactly one signed assertion.');
  checks.push('conditional autofill uses one verified assertion');
  assert.deepEqual(errors, []);
  await logout();
  checks.push('passkey-created application session revoked');
  const evidence = { passed: checks, origin, qualification: 'live Studio and dedicated identity with virtual authenticator', passkeyPrivateMaterialPersisted: false };
  await writeFile(evidenceFile, JSON.stringify(evidence, null, 2), { mode: 0o600 });
  console.log(JSON.stringify(evidence));
} catch (error) {
  await writeFile(evidenceFile, JSON.stringify({ passed: checks, error: error.message, browserErrors: errors, alerts: await page.getByRole('alert').allTextContents(), passkeyPrivateMaterialPersisted: false }, null, 2), { mode: 0o600 });
  throw error;
} finally {
  try { const response = await context.request.get(`${origin}/auth/session`); if (response.status() === 200) await logout(); }
  finally { await cdp.send('WebAuthn.removeVirtualAuthenticator', { authenticatorId }); await browser.close(); }
}
