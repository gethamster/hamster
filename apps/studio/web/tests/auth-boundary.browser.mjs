// Isolated auth component checks. Identity-provider renewal is verified by the server tests.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const root = fileURLToPath(new URL('..', import.meta.url));
const server = await createServer({ root, server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const session = { user: { id: 'member', name: 'Member', email: 'member@example.test' }, csrfToken: 'csrf', organizations: [], projects: [], canManageInstance: false };
const config = { configured: true, identityMode: 'local', mode: 'off', loginToken: 'binding', setupAvailable: false, signupAvailable: false, providers: [] };
const failures = [];

async function fixture(reply, { authConfig = config, hash = '', signup, recovery } = {}) {
  const context = await browser.newContext();
  const page = await context.newPage();
  await page.clock.install();
  page.setDefaultTimeout(8000);
  page.on('pageerror', error => { failures.push(error.message); console.error(error.message); });
  await page.route('**/auth/**', async route => {
    const path = new URL(route.request().url()).pathname;
    if (!path.startsWith('/auth/')) return route.continue();
    if (path === '/auth/session') return reply(route);
    if (path === '/auth/config') return route.fulfill({ json: authConfig });
    if (path === '/auth/password/policy') return route.fulfill({ json: { minLength: 8, hasUppercase: true, hasLowercase: true, hasNumber: true, hasSymbol: true } });
    if (path === '/auth/recovery/finish' && recovery) return recovery(route);
    if (path === '/auth/signup' && signup) return signup(route);
    if (path === '/auth/session/end') return route.fulfill({ json: {} });
    return route.fulfill({ status: 404, json: {} });
  });
  await page.route('**/api/v1/**', route => route.fulfill({ status: 401, json: {} }));
  await page.goto(`${server.resolvedUrls.local[0]}tests/auth-boundary.html${hash}`, { waitUntil: 'domcontentloaded', timeout: 15000 });
  await page.locator('#root > *').first().waitFor({ state: 'attached' });
  await page.clock.runFor(100);
  return { context, page };
}

try {
  for (const status of ['network', 502, 503, 504]) {
    let recovering = false;
    const { context, page } = await fixture(route => recovering
      ? route.fulfill({ json: session })
      : status === 'network' ? route.abort('connectionrefused') : route.fulfill({ status, json: {} }));
    try {
      await page.getByText('Reconnecting to Studio…', { exact: true }).waitFor({ state: 'attached' });
      assert.equal(await page.getByRole('button', { name: 'Sign in', exact: true }).count(), 0);
      recovering = true;
      await page.clock.runFor(1100);
      await page.getByRole('heading', { name: 'Workspace for Member' }).waitFor();
    } finally { await context.close(); }
  }
  console.log('PASS startup retries network and gateway failures without showing sign-in');

  let mode = 'ok';
  let calls = 0;
  let release;
  let requestHeld;
  const { context, page } = await fixture(async route => {
    calls++;
    if (mode === 'hold') await new Promise(resolve => { release = resolve; requestHeld(); });
    if (mode === 'unavailable') return route.fulfill({ status: 503, json: {} });
    if (mode === 'expired') return route.fulfill({ status: 401, json: {} });
    return route.fulfill({ json: session });
  });
  try {
    await page.getByRole('heading', { name: 'Workspace for Member' }).waitFor();
    await page.getByRole('textbox', { name: 'Draft' }).fill('Keep my work');
    const before = calls;
    await page.clock.runFor(5 * 60_000);
    await page.waitForFunction(() => document.querySelector('h1')?.textContent === 'Workspace for Member');
    assert.ok(calls > before, 'An open tab refreshes the session automatically.');
    mode = 'unavailable';
    await page.getByRole('button', { name: 'Check session' }).click();
    await page.clock.runFor(1100);
    assert.equal(await page.getByRole('textbox', { name: 'Draft' }).inputValue(), 'Keep my work');
    mode = 'ok';
    await page.clock.runFor(2100);
    assert.equal(await page.getByRole('textbox', { name: 'Draft' }).inputValue(), 'Keep my work');
    console.log('PASS automatic refresh and restart recovery preserve the workspace draft');

    mode = 'hold';
    const held = new Promise(resolve => { requestHeld = resolve; });
    await page.getByRole('button', { name: 'Check session' }).click();
    await held;
    const heldCalls = calls;
    await page.evaluate(() => {
      for (let i = 0; i < 10; i++) document.dispatchEvent(new Event('visibilitychange'));
    });
    assert.equal(calls, heldCalls, 'Concurrent checks share the same request.');
    await page.getByRole('button', { name: 'Sign out' }).click();
    await page.getByRole('button', { name: 'Sign in', exact: true }).waitFor().catch(async error => { console.error(await page.locator('body').innerText()); throw error; });
    mode = 'ok';
    release();
    await page.clock.runFor(5 * 60_000);
    assert.equal(await page.getByRole('heading', { name: 'Workspace for Member' }).count(), 0);
    console.log('PASS sign-out cancels pending refresh and stops renewal');
  } finally { await context.close(); }

  mode = 'expired';
  const expired = await fixture(route => route.fulfill({ status: 401, json: {} }));
  try {
    await expired.page.getByRole('button', { name: 'Sign in', exact: true }).waitFor();
    console.log('PASS confirmed expiry still requires sign-in');
  } finally { await expired.context.close(); }
  const failed = await fixture(route => route.fulfill({ status: 500, json: {} }));
  try {
    await failed.page.getByRole('alert').filter({ hasText: 'Could not load your account.' }).waitFor();
    assert.equal(await failed.page.getByRole('button', { name: 'Sign in', exact: true }).count(), 0);
    await failed.page.getByRole('button', { name: 'Try again', exact: true }).waitFor();
    console.log('PASS account-check failures keep authentication unconfirmed');
  } finally { await failed.context.close(); }
  const refused = await fixture(route => route.fulfill({ json: session }), {
    hash: '?view=active&identityError=accessDenied',
    authConfig: { ...config, providers: [{ id: 'hamster', name: 'Hamster', kind: 'identity' }] },
  });
  try {
    const { page } = refused;
    const refusal = page.getByRole('alert').filter({ hasText: 'This account doesn’t have access to this instance.' });
    const workspace = page.getByRole('heading', { name: 'Workspace for Member' });
    await refusal.waitFor();
    await page.getByRole('button', { name: 'Use another Hamster account', exact: true }).waitFor();
    assert.equal(await workspace.count(), 0);
    // Once read, the failure leaves the address but stays on screen through later session checks.
    assert.equal(new URL(page.url()).search, '?view=active');
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await page.clock.runFor(5 * 60_000);
    assert.equal(await refusal.count(), 1);
    assert.equal(await workspace.count(), 0);
    await page.reload();
    await workspace.waitFor();
    console.log('PASS a refused provider sign-in remains visible with an existing session, until a reload');
  } finally { await refused.context.close(); }
  const cancelled = await fixture(route => route.fulfill({ status: 401, json: {} }), {
    hash: '?identityError=cancelled&next=%2Fthreads&authRequest=V2_request',
  });
  try {
    const { page } = cancelled;
    const cancelledSentence = page.getByText('Sign-in was cancelled. Choose a sign-in method to continue.', { exact: true });
    await cancelledSentence.waitFor();
    assert.equal(new URL(page.url()).search, '?next=%2Fthreads&authRequest=V2_request');
    await page.reload();
    await page.clock.runFor(100);
    await page.getByRole('button', { name: 'Sign in', exact: true }).waitFor();
    assert.equal(await cancelledSentence.count(), 0, 'a reload does not show the earlier attempt again');
    console.log('PASS a provider failure leaves the address once read and keeps the other parameters');
  } finally { await cancelled.context.close(); }
  // A session that ends with no message kept says nothing about a message, on any screen.
  const keptSentence = 'Your session expired. Sign in again; your message is kept.';
  let ended = false;
  const signupConfig = { ...config, signupAvailable: true };
  const endedSession = route => ended
    ? route.fulfill({ status: 401, json: {} })
    : route.fulfill({ json: session });
  const unkept = await fixture(endedSession, { authConfig: signupConfig });
  try {
    const { page } = unkept;
    await page.getByRole('heading', { name: 'Workspace for Member' }).waitFor();
    ended = true;
    await page.getByRole('button', { name: 'Open settings', exact: true }).click();
    await page.getByRole('button', { name: 'Sign in', exact: true }).waitFor();
    assert.equal(await page.getByText(keptSentence, { exact: true }).count(), 0, 'no message was kept');
    await page.getByRole('button', { name: 'Create an account', exact: true }).click();
    await page.getByRole('form', { name: 'Sign up', exact: true }).waitFor();
    assert.equal(await page.getByText(keptSentence, { exact: true }).count(), 0);
    console.log('PASS an ended session with no kept message says nothing about a message');
  } finally { await unkept.context.close(); }
  // A kept message is promised on sign-in only, not on account creation or recovery.
  ended = false;
  const kept = await fixture(endedSession, { authConfig: signupConfig });
  try {
    const { page } = kept;
    const promise = page.getByText(keptSentence, { exact: true });
    await page.getByRole('heading', { name: 'Workspace for Member' }).waitFor();
    await page.getByRole('textbox', { name: 'Draft' }).fill('Keep my message');
    ended = true;
    await page.getByRole('button', { name: 'Send draft', exact: true }).click();

    await page.getByRole('button', { name: 'Sign in', exact: true }).waitFor();
    await promise.waitFor();
    await page.getByRole('button', { name: 'Create an account', exact: true }).click();
    await page.getByRole('form', { name: 'Sign up', exact: true }).waitFor();
    assert.equal(await promise.count(), 0, 'account creation makes no promise about the message');
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
    await promise.waitFor();
    await page.getByRole('button', { name: 'Forgot password?', exact: true }).click();
    await page.getByRole('form', { name: 'Recover password', exact: true }).waitFor();
    assert.equal(await promise.count(), 0, 'recovery makes no promise about the message');
    console.log('PASS a kept message is promised on the sign-in screen only');
  } finally { await kept.context.close(); }
  // A finished link step ends: the workspace shows and later session checks leave it there.
  let reset = false;
  const invited = { id: 'invited', name: 'Invited', email: 'invited@example.test' };
  const resetSession = { ...session, user: invited };
  const finished = await fixture(route => route.fulfill({ json: reset ? resetSession : session }), {
    hash: '#reset=invited:fixture-link',
    recovery: route => { reset = true; return route.fulfill({ json: {} }); },
  });
  try {
    const { page } = finished;
    const resetTitle = page.getByRole('heading', { name: 'Reset password', exact: true });
    const workspace = page.getByRole('heading', { name: 'Workspace for Invited' });
    await resetTitle.waitFor();
    await page.getByLabel('New password', { exact: true }).fill('Invited-password1!');
    await page.getByRole('button', { name: 'Set password and sign in', exact: true }).click();
    await workspace.waitFor();

    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await page.clock.runFor(5 * 60_000);

    await workspace.waitFor();
    assert.equal(await resetTitle.count(), 0);
    console.log('PASS a finished link step leaves the workspace through later session checks');
  } finally { await finished.context.close(); }
  const hostedConfig = { ...config, identityMode: 'hosted', mode: 'dashboard', setupAvailable: true, signupAvailable: false, setupTokenRequired: true };
  const setupToken = 'first-owner-token';
  for (const hash of ['', `#setup=${setupToken}`]) {
    let signedIn = false;
    const owner = await fixture(route => signedIn
      ? route.fulfill({ json: session })
      : route.fulfill({ status: 401, json: {} }), {
      authConfig: hostedConfig,
      hash,
      signup: route => { signedIn = true; return route.fulfill({ json: {} }); },
    });
    try {
      if (!hash) {
        await owner.page.getByRole('button', { name: 'Create an account', exact: true }).waitFor();
        await owner.page.getByRole('button', { name: 'Create an account', exact: true }).click();
      }
      await owner.page.getByRole('form', { name: 'Sign up', exact: true }).waitFor();
      const tokenField = owner.page.getByLabel('Setup token', { exact: true });
      assert.equal(await tokenField.inputValue(), hash ? setupToken : '');
      if (!hash) await tokenField.fill(setupToken);
      else assert.equal(new URL(owner.page.url()).hash, '');
      await owner.page.getByLabel('Email', { exact: true }).fill('owner@example.test');
      await owner.page.getByLabel('Password', { exact: true }).fill('Owner-password1!');
      const submitted = owner.page.waitForRequest(request => new URL(request.url()).pathname === '/auth/signup' && request.method() === 'POST');
      await owner.page.getByRole('button', { name: 'Create account', exact: true }).click();
      assert.deepEqual((await submitted).postDataJSON(), { email: 'owner@example.test', password: 'Owner-password1!', setupToken, loginToken: hostedConfig.loginToken });
      await owner.page.getByRole('heading', { name: 'Workspace for Member' }).waitFor();
    } finally { await owner.context.close(); }
  }
  const initialized = await fixture(route => route.fulfill({ status: 401, json: {} }), {
    authConfig: { ...hostedConfig, setupAvailable: false },
    hash: `#setup=${setupToken}`,
  });
  try {
    await initialized.page.getByRole('form', { name: 'Sign in', exact: true }).waitFor();
    assert.equal(await initialized.page.getByRole('button', { name: 'Create an account', exact: true }).count(), 0);
    assert.equal(await initialized.page.getByRole('form', { name: 'Sign up', exact: true }).count(), 0);
  } finally { await initialized.context.close(); }
  assert.deepEqual(failures, []);
} finally {
  await browser.close();
  await server.close();
}
