// Focused UI/ceremony regression. Identity responses are mocked; provider verification is tested separately.
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { chromium } from 'playwright';

const origin = process.env.STUDIO_SIGNIN_ORIGIN || 'http://127.0.0.1:18765';
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const errors = [];
async function fixture(conditional = false, hosted = false) {
  const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
  await context.addInitScript(({ conditional }) => {
    window.ceremonies = [];
    window.abortedCeremonies = 0;
    Object.defineProperty(window, 'PublicKeyCredential', { value: class { static async isConditionalMediationAvailable() { return conditional; } } });
    Object.defineProperty(navigator, 'credentials', { value: { get: options => {
      window.ceremonies.push({ mediation: options.mediation, challenge: [...new Uint8Array(options.publicKey.challenge)] });
      return new Promise((resolve, reject) => {
        window.selectPasskey = () => resolve({ id: 'credential', rawId: new Uint8Array([1]).buffer, type: 'public-key', response: { clientDataJSON: new Uint8Array([2]).buffer, authenticatorData: new Uint8Array([3]).buffer, signature: new Uint8Array([4]).buffer, userHandle: new TextEncoder().encode('subject').buffer }, getClientExtensionResults: () => ({}) });
        options.signal.addEventListener('abort', () => { window.abortedCeremonies++; reject(new DOMException('Cancelled', 'AbortError')); }, { once: true });
      });
    } } });
  }, { conditional });
  const page = await context.newPage();
  page.on('pageerror', error => errors.push(error.message));
  const requests = [];
  await page.route(url => url.pathname.startsWith('/auth/'), async route => {
    const request = route.request(), path = new URL(request.url()).pathname;
    const body = request.method() === 'POST' ? request.postDataJSON() : undefined;
    requests.push({ path, body });
    const response = path === '/auth/session' ? {} : path === '/auth/config'
      ? { configured: true, mode: 'off', identityMode: hosted ? 'hosted' : 'local', loginToken: 'binding', setupAvailable: !hosted, signupAvailable: !hosted, providers: hosted ? [{ id: 'upstream', name: 'Hamster', kind: 'identity' }] : [] }
      : path === '/auth/passkeys/begin' ? { flowId: 'passkey-flow', expiresIn: 300, publicKey: { challenge: 'AQID', rpId: '127.0.0.1', userVerification: 'required', allowCredentials: [] } }
      : path === '/auth/passkeys/finish' ? { redirectUrl: origin + '/passkey-complete' }
      : path === '/auth/password' && hosted ? { error: 'The email or password is incorrect.' }
      : path === '/auth/password' ? { mfaRequired: true, flowId: 'mfa-flow', expiresIn: 300 }
      : path === '/auth/mfa/finish' ? { redirectUrl: origin + '/password-complete' }
      : {};
    await route.fulfill({ status: path === '/auth/session' ? 401 : path === '/auth/password' && hosted ? 400 : 200, contentType: 'application/json', body: JSON.stringify(response) });
  });
  await page.route('**/*-complete', route => route.fulfill({ contentType: 'text/html', body: '<main>Complete</main>' }));
  await page.goto(origin);
  await page.getByRole('heading', { name: 'Sign in', exact: true }).waitFor();
  return { context, page, requests };
}
try {
  for (const conditional of [false, true]) {
    const { context, page, requests } = await fixture(conditional);
    if (process.env.STUDIO_SIGNIN_SCREENSHOT_DIR && !conditional) {
      await mkdir(process.env.STUDIO_SIGNIN_SCREENSHOT_DIR, { recursive: true });
      await page.screenshot({ path: `${process.env.STUDIO_SIGNIN_SCREENSHOT_DIR}/signin.png` });
    }
    if (!conditional) await page.getByRole('button', { name: 'Sign in with a passkey', exact: true }).click();
    await page.waitForFunction(() => window.ceremonies.length === 1);
    const begin = requests.find(request => request.path === '/auth/passkeys/begin');
    assert.deepEqual(begin.body, { loginToken: 'binding', authRequest: null });
    assert.deepEqual(await page.evaluate(() => window.ceremonies), [{ mediation: conditional ? 'conditional' : 'optional', challenge: [1, 2, 3] }]);
    await page.evaluate(() => window.selectPasskey());
    await page.getByText('Complete', { exact: true }).waitFor();
    assert.equal(requests.filter(request => request.path === '/auth/passkeys/begin').length, 1);
    assert.equal(requests.filter(request => request.path === '/auth/passkeys/finish').length, 1);
    assert.equal(requests.find(request => request.path === '/auth/passkeys/finish').body.credential.id, 'credential');
    await context.close();
  }
  {
    const { context, page, requests } = await fixture(true);
    await page.waitForFunction(() => window.ceremonies.length === 1);
    const email = page.getByLabel('Email', { exact: true });
    assert.equal(await email.getAttribute('autocomplete'), 'username webauthn');
    assert.equal(await page.getByText('Sign in to your workspace.', { exact: true }).count(), 0);
    assert.equal(await email.getAttribute('type'), 'email');
    assert.equal(await email.getAttribute('inputmode'), 'email');
    await email.fill('owner@example.test');
    const password = page.getByLabel('Password', { exact: true });
    assert.equal(await password.getAttribute('autocomplete'), 'current-password');
    assert.equal(await password.getAttribute('name'), 'password');
    // The toggle reveals and re-masks the password without leaving the form or ending the autofill ceremony.
    await page.getByRole('button', { name: 'Show password', exact: true }).click();
    assert.equal(await password.getAttribute('type'), 'text');
    await page.getByRole('button', { name: 'Hide password', exact: true }).click();
    assert.equal(await password.getAttribute('type'), 'password');
    assert.equal(await page.evaluate(() => window.abortedCeremonies), 0);
    // Tab moves from the email to the password; "Forgot password?" sits on the label row but follows the field.
    await email.focus();
    await page.keyboard.press('Tab');
    assert.equal(await password.evaluate(element => element === document.activeElement), true);
    await password.fill('fixture-password');
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
    await page.getByRole('heading', { name: 'Verify your sign-in', exact: true }).waitFor();
    assert.equal(await page.evaluate(() => window.abortedCeremonies), 1);
    assert.equal(requests.filter(request => request.path === '/auth/password').length, 1);
    assert.equal(requests.filter(request => request.path === '/auth/passkeys/finish').length, 0);
    assert.equal(await email.count(), 0);
    const code = page.getByLabel('Authenticator code', { exact: true });
    assert.equal(await code.getAttribute('maxlength'), '6');
    await code.fill('123456');
    await page.setViewportSize({ width: 390, height: 844 });
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    if (process.env.STUDIO_SIGNIN_SCREENSHOT_DIR) {
      await mkdir(process.env.STUDIO_SIGNIN_SCREENSHOT_DIR, { recursive: true });
      await page.screenshot({ path: `${process.env.STUDIO_SIGNIN_SCREENSHOT_DIR}/signin-mfa-narrow.png` });
    }
    await page.getByRole('button', { name: 'Verify', exact: true }).click();
    await page.getByText('Complete', { exact: true }).waitFor();
    await context.close();
  }
  {
    const { context, page, requests } = await fixture();
    await page.getByRole('button', { name: 'Sign in with a passkey', exact: true }).click();
    await page.waitForFunction(() => window.ceremonies.length === 1);
    await page.getByRole('button', { name: 'Cancel passkey sign-in', exact: true }).click();
    await page.waitForFunction(() => !document.querySelector('button[type=submit]')?.disabled);
    assert.equal(await page.evaluate(() => window.abortedCeremonies), 1);
    assert.equal(requests.filter(request => request.path === '/auth/passkeys/finish').length, 0);
    await context.close();
  }
  {
    const { context, page } = await fixture();
    // A password revealed on sign-in is masked again once the screen changes.
    await page.getByRole('button', { name: 'Show password', exact: true }).click();
    await page.getByRole('button', { name: 'Create an account', exact: true }).click();
    await page.getByRole('heading', { name: 'Create your account', exact: true }).waitFor();
    assert.equal(await page.getByLabel('Email', { exact: true }).getAttribute('autocomplete'), 'username');
    const password = page.getByLabel('Password', { exact: true });
    assert.equal(await password.getAttribute('type'), 'password');
    assert.equal(await password.getAttribute('autocomplete'), 'new-password');
    assert.equal(await password.getAttribute('name'), 'new-password');
    // The password requirements (or their load error) describe the field.
    const hint = await password.getAttribute('aria-describedby');
    assert.ok(hint && await page.locator(`[id="${hint}"]`).count() === 1);
    assert.equal(await page.getByRole('button', { name: 'Forgot password?', exact: true }).count(), 0);
    await context.close();
  }
  {
    const { context, page, requests } = await fixture(false, true);
    const hamster = page.getByRole('button', { name: 'Continue with Hamster', exact: true });
    const order = await page.evaluate(() => [...document.querySelectorAll('section button, section input')].map(element => element.textContent?.trim() || element.getAttribute('name')).filter(Boolean));
    assert.deepEqual(order.slice(0, 3), ['Continue with Hamster', 'email', 'password']);
    assert.equal(await hamster.count(), 1);
    // Hamster is the only filled button; the password submit uses the outline variant.
    const filled = element => element.className.split(' ').includes('bg-primary');
    assert.equal(await hamster.evaluate(filled), true);
    assert.equal(await page.getByRole('button', { name: 'Sign in', exact: true }).evaluate(filled), false);
    assert.equal(await hamster.evaluate(element => element === document.activeElement), true);
    await page.keyboard.press('Tab');
    assert.equal(await page.getByLabel('Email', { exact: true }).evaluate(element => element === document.activeElement), true);
    if (process.env.STUDIO_SIGNIN_SCREENSHOT_DIR) await page.screenshot({ path: `${process.env.STUDIO_SIGNIN_SCREENSHOT_DIR}/signin-hosted.png` });
    await page.getByLabel('Email', { exact: true }).fill('person@example.test');
    await page.getByLabel('Password', { exact: true }).fill('wrong-password');
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
    await page.getByRole('alert').filter({ hasText: 'The email or password is incorrect. If you signed up at Hamster, use Continue with Hamster.' }).waitFor();
    assert.equal(await page.getByRole('button', { name: 'Continue with Hamster', exact: true }).count(), 1);
    assert.equal(requests.some(request => request.path === '/auth/passkeys/begin'), false);
    await context.close();
  }
  {
    const { context, page } = await fixture();
    assert.equal(await page.getByRole('button', { name: /Continue with Hamster/ }).count(), 0);
    assert.equal(await page.getByRole('button', { name: 'Sign in', exact: true }).evaluate(element => element.className.split(' ').includes('bg-primary')), true);
    await page.screenshot({ path: `${process.env.STUDIO_SIGNIN_SCREENSHOT_DIR || '/dev/null/x'}/signin.png` }).catch(() => {});
    await context.close();
  }
  assert.deepEqual(errors, []);
  console.log('PASS: explicit and autofill each use one server challenge/assertion; password interrupts autofill; field attributes and the show/hide toggle hold; MFA, cancellation, and narrow layout remain usable. Provider responses mocked.');
} finally { await browser.close(); }
