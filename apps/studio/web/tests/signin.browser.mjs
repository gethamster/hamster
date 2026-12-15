// Focused UI/ceremony regression. Identity responses are mocked; provider verification is tested separately.
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { chromium } from 'playwright';

const origin = process.env.STUDIO_SIGNIN_ORIGIN || 'http://127.0.0.1:18765';
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const errors = [];
const deadJoin = 'This invitation link no longer works. Sign in if you already joined, or ask an administrator for a new invitation.';
const otherAccount = 'This invitation is for another account. '
  + 'Sign in with the account that uses the invited email address.';
async function fixture(conditional = false, hosted = false, options = {}) {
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
  let configFailures = options.configFailures || 0;

  const rejected = 'Identity request was rejected. Check the supplied information.';
  await page.route(url => url.pathname.startsWith('/auth/'), async route => {
    const request = route.request(), path = new URL(request.url()).pathname;
    const body = request.method() === 'POST' ? request.postDataJSON() : undefined;
    requests.push({ path, body });
    if (path === '/auth/config' && configFailures-- > 0) return route.fulfill({ status: 503, json: {} });
    if (path === '/auth/session' && options.session) return route.fulfill({ json: options.session });
    if (path === '/auth/password/policy') return route.fulfill({ json: {
      minLength: 8, hasUppercase: true, hasLowercase: false, hasNumber: false, hasSymbol: false,
    } });
    if (options.authenticatorRefusal && path === '/auth/mfa/finish') {
      if (requests.filter(request => request.path === path).length === 3) {
        return route.fulfill({ status: 503, json: {
          error: 'Sign-in is unavailable. Try again in a few minutes.',
        } });
      }
      return route.fulfill({ status: 400, json: {
        error: 'The sign-in credentials or authenticator code are incorrect.',
        code: 'authenticator_code',
      } });
    }
    if (path === '/auth/join') {
      return route.fulfill(options.joinRefusal
        ? { status: 400, json: { error: deadJoin, code: 'invitation_link_dead' } }
        : { json: { held: true } });
    }
    const firstPassword = path === '/auth/password'
      && requests.filter(request => request.path === path).length === 1;
    if (options.otherAccountFirst && firstPassword) {
      const refusal = { error: otherAccount, code: 'invitation_other_account' };
      return route.fulfill({ status: 403, json: refusal });
    }
    if (options.enrollment && path === '/auth/mfa/enroll') {
      return route.fulfill({ json: { secret: 'FIXTURESECRET' } });
    }
    if (options.passwordPolicyRefusal && ['/auth/signup', '/auth/recovery/finish'].includes(path)) {
      const attempt = requests.filter(request => request.path === path).length;
      if (attempt > 1 && options.passwordRetryFailure) {
        return route.fulfill({ status: 503, json: {
          error: 'Sign-in is unavailable. Try again in a few minutes.',
        } });
      }
      return route.fulfill({ status: attempt === 1 ? 400 : 200, json: attempt === 1
        ? { error: 'The new password is too short. Follow the password requirements below.',
          code: 'password_policy' }
        : { redirectUrl: origin + '/password-complete' } });
    }
    const response = path === '/auth/session' ? {} : path === '/auth/config'
      ? { instance: { name: options.unnamed ? 'Hamster' : 'Example workspace', origin }, methods: options.methods || { password: true, passkey: true }, configured: true, mode: 'off', identityMode: hosted ? 'hosted' : 'local', loginToken: 'binding', setupAvailable: !hosted, signupAvailable: !hosted, providers: hosted ? [{ id: 'upstream', name: 'Hamster', kind: 'identity' }] : [], autoProvider: options.autoProvider ?? null, useAnotherAccount: options.useAnotherAccount === true }
      : path === '/auth/passkeys/begin' ? { flowId: 'passkey-flow', expiresIn: 300, publicKey: { challenge: 'AQID', rpId: '127.0.0.1', userVerification: 'required', allowCredentials: [] } }
      : path === '/auth/passkeys/finish' ? { redirectUrl: origin + '/passkey-complete' }
      : path === '/auth/password' && options.passwordReturn
        ? { redirectUrl: origin + options.passwordReturn }
      : path === '/auth/password' && hosted ? { error: 'The email or password is incorrect.' }
      : path === '/auth/password' ? {
        mfaRequired: true, mfaEnrollmentRequired: options.enrollment,
        flowId: 'mfa-flow', expiresIn: 300,
      }
      : path === '/auth/mfa/finish' ? { redirectUrl: origin + '/password-complete' }
      : path === '/auth/providers/upstream' ? { redirectUrl: origin + '/provider-complete' }
      : path === '/auth/password/policy' ? { minLength: 12, hasUppercase: false, hasLowercase: false, hasNumber: false, hasSymbol: false }
      : path === '/auth/recovery/finish' && options.refuseRecovery ? options.refusalBody || { error: rejected }
      : path === '/auth/recovery/finish' ? { redirectUrl: origin + '/recovery-complete' }
      : path === '/auth/recovery/start' ? options.recoveryResponse
      : {};
    const passwordRejected = path === '/auth/password' && hosted && !options.passwordReturn;
    const recoveryRefused = path === '/auth/recovery/finish' && options.refuseRecovery;
    let status = 200;
    if (path === '/auth/session') status = 401;
    else if (passwordRejected || recoveryRefused) status = 400;
    await route.fulfill({
      status,
      contentType: 'application/json', body: JSON.stringify(response),
    });
  });
  await page.route('**/*-complete', route => route.fulfill({ contentType: 'text/html', body: '<main>Complete</main>' }));
  if (options.passwordReturn) {
    await page.route('**/oauth/authorize?**', route => route.fulfill({
      contentType: 'text/html', body: '<main>Complete</main>',
    }));
  }
  await page.goto(origin + (options.path || '/'));
  if (options.ready !== false) await page.getByRole('heading', { name: /^Sign in to / }).waitFor();
  return { context, page, requests };
}
try {
  for (const enrollment of [false, true]) {
    const { context, page } = await fixture(false, false, {
      authenticatorRefusal: true, enrollment,
    });
    await page.getByLabel('Email', { exact: true }).fill('person@example.test');
    await page.getByLabel('Password', { exact: true }).fill('Fixture-password-1!');
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
    const code = page.getByLabel('Authenticator code', { exact: true });
    await code.fill('000000');
    await page.getByRole('button', { name: 'Verify', exact: true }).click();

    const refusal = page.getByRole('alert').filter({
      hasText: 'The sign-in credentials or authenticator code are incorrect.',
    });
    await refusal.waitFor();

    assert.equal(await page.locator('#signin-error').count(), 0);
    assert.equal(await code.getAttribute('aria-invalid'), 'true');
    assert.equal(await code.getAttribute('aria-describedby'), await refusal.getAttribute('id'));
    await page.waitForFunction(() => document.activeElement?.getAttribute('aria-invalid') === 'true');
    assert.equal(await code.evaluate(element => element === document.activeElement
      && element.selectionStart === 0 && element.selectionEnd === 6), true);

    await code.fill('123456');
    assert.equal(await refusal.count(), 0);
    assert.notEqual(await code.getAttribute('aria-invalid'), 'true');

    await page.getByRole('button', { name: 'Verify', exact: true }).click();
    await refusal.waitFor();

    await page.getByRole('button', { name: 'Verify', exact: true }).click();
    await page.locator('#signin-error').waitFor();

    assert.equal(await refusal.count(), 0);
    assert.notEqual(await code.getAttribute('aria-invalid'), 'true');

    await context.close();
    console.log(`PASS authenticator field refusal enrollment=${enrollment}`);
  }
  const invitation = emailCode => Buffer.from(JSON.stringify({
    subject: 'invited-person', code: 'fixture-link', ...(emailCode ? { emailCode: 'fixture-email' } : {}),
  })).toString('base64url');
  for (const path of ['/', '/#reset=person:fixture-link',
    `/#invite=${invitation(false)}`, `/#invite=${invitation(true)}`]) {
    const signup = path === '/';
    const { context, page, requests } = await fixture(false, false, {
      path, ready: signup, passwordPolicyRefusal: true,
    });
    if (signup) {
      await page.getByRole('button', { name: 'Create an account', exact: true }).click();
      await page.getByLabel('Email', { exact: true }).fill('person@example.test');
    }
    const password = page.getByLabel(signup ? 'Password' : 'New password', { exact: true });
    await password.fill('short');
    const submit = page.getByRole('button', {
      name: signup ? 'Create account' : 'Set password and sign in', exact: true,
    });
    await submit.click();

    const sentence = 'The new password is too short. Follow the password requirements below.';
    const refusal = page.getByRole('alert').filter({ hasText: sentence });
    await refusal.waitFor();
    await page.waitForFunction(() => document.activeElement?.getAttribute('aria-invalid') === 'true');

    assert.equal(await password.getAttribute('aria-invalid'), 'true');
    assert.equal(await password.getAttribute('aria-describedby'), await refusal.getAttribute('id'));
    assert.equal(await page.locator('#signin-error').count(), 0);
    const requirements = refusal.getByText('At least 8 characters, including an uppercase letter.', {
      exact: true,
    });
    assert.equal(await requirements.isVisible(), true);
    assert.equal(await requirements.evaluate(element =>
      element.classList.contains('text-muted-foreground')), true);

    assert.equal(await password.evaluate(element => element === document.activeElement
      && element.selectionStart === 0 && element.selectionEnd === element.value.length
      && element.value.length === 5), true);
    assert.equal(await refusal.evaluate(element => element.classList.contains('text-destructive')), true);

    await password.fill('Valid-retry');
    assert.equal(await refusal.count(), 0);
    assert.notEqual(await password.getAttribute('aria-invalid'), 'true');

    await submit.click();
    await page.getByText('Complete', { exact: true }).waitFor();
    const endpoint = signup ? '/auth/signup' : '/auth/recovery/finish';
    assert.equal(requests.filter(request => request.path === endpoint).length, 2);
    await context.close();
  }
  for (const path of ['/', '/#reset=person:fixture-link',
    `/#invite=${invitation(false)}`, `/#invite=${invitation(true)}`]) {
    const signup = path === '/';
    const { context, page, requests } = await fixture(false, false, {
      path, ready: signup, passwordPolicyRefusal: true, passwordRetryFailure: true,
    });
    if (signup) {
      await page.getByRole('button', { name: 'Create an account', exact: true }).click();
      await page.getByLabel('Email', { exact: true }).fill('person@example.test');
    }
    const password = page.getByLabel(signup ? 'Password' : 'New password', { exact: true });
    await password.fill('short');
    const submit = page.getByRole('button', {
      name: signup ? 'Create account' : 'Set password and sign in', exact: true,
    });
    await submit.click();
    const sentence = 'The new password is too short. Follow the password requirements below.';
    await page.getByRole('alert').filter({ hasText: sentence }).waitFor();
    await submit.click();
    await page.locator('#signin-error').getByText(
      'Sign-in is unavailable. Try again in a few minutes.', { exact: true },
    ).waitFor();
    assert.equal(await page.getByRole('alert').filter({ hasText: sentence }).count(), 0);
    assert.notEqual(await password.getAttribute('aria-invalid'), 'true');
    assert.equal(await password.evaluate(element => element.value.length), 5);
    const endpoint = signup ? '/auth/signup' : '/auth/recovery/finish';
    const attempts = requests.filter(request => request.path === endpoint);
    assert.equal(attempts.length, 2);
    assert.ok(attempts[0].body.password === attempts[1].body.password);
    if (!signup) {
      assert.ok(attempts[0].body.code === attempts[1].body.code);
      assert.ok(attempts[0].body.subject === attempts[1].body.subject);
    }
    await context.close();
  }
  // A browser already signed in to this instance keeps an opened link's step through a
  // session check, after the link has left the address bar.
  const signedIn = {
    user: { id: 'member', name: 'Member', email: 'member@example.test' },
    csrfToken: 'csrf', organizations: [], projects: [], canManageInstance: false,
  };
  for (const [path, heading, field] of [
    [`/#invite=${invitation(false)}`, 'You’re invited to Example workspace', 'New password'],
    ['/#reset=person:fixture-link', 'Reset password', 'New password'],
    ['/#join=user-12:MAILED7', 'Join Example workspace', 'Password'],
  ]) {
    const { context, page, requests } = await fixture(false, false, {
      path, ready: false, session: signedIn, passwordReturn: '/join-complete',
    });
    const title = page.getByRole('heading', { name: heading, exact: true });
    const input = page.getByLabel(field, { exact: true });
    await title.waitFor();
    await input.waitFor();
    assert.equal(new URL(page.url()).hash, '', path);

    const checked = page.waitForResponse(response =>
      new URL(response.url()).pathname === '/auth/session');
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await checked;
    await page.evaluate(() => new Promise(resolve =>
      requestAnimationFrame(() => requestAnimationFrame(resolve))));

    assert.equal(await title.isVisible(), true, `${path}: the step stays`);
    assert.equal(await input.isVisible(), true, `${path}: its password field stays`);

    if (path.startsWith('/#join=')) {
      await page.getByLabel('Email', { exact: true }).fill('person@example.test');
      await input.fill('fixture-password');

      const signIn = requests.length;
      await page.getByRole('button', { name: 'Sign in', exact: true }).click();
      await page.getByText('Complete', { exact: true }).waitFor();

      const held = requests.slice(signIn).filter(request => request.path === '/auth/join');
      assert.ok(held.length >= 1, 'the sign-in carries the held code');
      const carried = { subject: 'user-12', code: 'MAILED7', loginToken: 'binding' };
      assert.deepEqual(held.at(-1).body, carried);
    }
    await context.close();
    const kind = path.slice(2, path.indexOf('='));
    console.log(`PASS a signed-in browser keeps the ${kind} step through a session check`);
  }
  for (const conditional of [false, true]) {
    const { context, page, requests } = await fixture(conditional);
    if (process.env.STUDIO_SIGNIN_SCREENSHOT_DIR && !conditional) {
      await mkdir(process.env.STUDIO_SIGNIN_SCREENSHOT_DIR, { recursive: true });
      await page.screenshot({ path: `${process.env.STUDIO_SIGNIN_SCREENSHOT_DIR}/signin.png` });
    }
    if (!conditional) await page.getByRole('button', { name: 'Sign in with a passkey', exact: true }).click();
    await page.waitForFunction(() => window.ceremonies.length === 1);
    const begin = requests.find(request => request.path === '/auth/passkeys/begin');
    assert.deepEqual(begin.body, { loginToken: 'binding', authRequest: null, returnPath: '/' });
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
    assert.deepEqual(order.slice(0, 2), ['email', 'password']);
    assert.ok(order.indexOf('Sign in') < order.indexOf('Continue with Hamster'));
    await page.getByRole('heading', { name: 'Sign in to Example workspace', exact: true }).waitFor();
    assert.equal(await hamster.count(), 1);
    // Direct instance sign-in is primary; Hamster stays secondary below the divider.
    const filled = element => element.className.split(' ').includes('bg-primary');
    assert.equal(await hamster.evaluate(filled), false);
    assert.equal(await page.getByRole('button', { name: 'Sign in', exact: true }).evaluate(filled), true);
    assert.equal(await page.getByLabel('Email', { exact: true }).evaluate(element => element === document.activeElement), true);
    if (process.env.STUDIO_SIGNIN_SCREENSHOT_DIR) {
      await page.screenshot({ path: `${process.env.STUDIO_SIGNIN_SCREENSHOT_DIR}/signin-hosted.png` });
      await page.setViewportSize({ width: 390, height: 844 });
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      await page.screenshot({ path: `${process.env.STUDIO_SIGNIN_SCREENSHOT_DIR}/signin-hosted-narrow.png` });
    }
    await page.getByLabel('Email', { exact: true }).fill('person@example.test');
    await page.getByLabel('Password', { exact: true }).fill('wrong-password');
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
    const alert = page.getByRole('alert');
    await alert.filter({ hasText: 'The email or password is incorrect.' }).waitFor();
    await alert.filter({ hasText: 'Have a Hamster platform account? Use Continue with Hamster below.' }).waitFor();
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
  {
    const { context, page, requests } = await fixture(true, true, { methods: { password: false, passkey: false }, ready: false });
    await page.getByText('Complete', { exact: true }).waitFor();
    assert.equal(requests.filter(request => request.path === '/auth/providers/upstream').length, 1);
    assert.equal(requests.some(request => request.path === '/auth/passkeys/begin'), false);
    await context.close();
  }
  {
    const { context, page, requests } = await fixture(false, true, { path: '/projects/example?tab=threads&identityError=accessDenied' });
    await page.getByRole('alert').filter({ hasText: 'This account doesn’t have access to this instance.' }).waitFor();
    assert.equal(await page.getByLabel('Email', { exact: true }).count(), 0);
    if (process.env.STUDIO_SIGNIN_SCREENSHOT_DIR) {
      await page.screenshot({ path: `${process.env.STUDIO_SIGNIN_SCREENSHOT_DIR}/signin-refused.png` });
      await page.setViewportSize({ width: 390, height: 844 });
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      await page.screenshot({ path: `${process.env.STUDIO_SIGNIN_SCREENSHOT_DIR}/signin-refused-narrow.png` });
    }
    await page.getByRole('button', { name: 'Use another Hamster account', exact: true }).click();
    await page.getByText('Complete', { exact: true }).waitFor();
    assert.deepEqual(requests.find(request => request.path === '/auth/providers/upstream').body,
      { loginToken: 'binding', authRequest: null, returnPath: '/projects/example?tab=threads', useAnotherAccount: true });
    await context.close();
  }
  {
    const { context, page, requests } = await fixture(false, true, { path: '/projects/example?tab=threads&identityError=accessDenied' });
    await page.getByRole('button', { name: 'Back to sign in', exact: true }).click();
    await page.getByLabel('Email', { exact: true }).fill('person@example.test');
    assert.equal(new URL(page.url()).pathname + new URL(page.url()).search, '/projects/example?tab=threads');
    assert.equal(await page.getByRole('alert').count(), 0);
    await page.getByRole('button', { name: 'Continue with Hamster', exact: true }).click();
    await page.getByText('Complete', { exact: true }).waitFor();
    assert.deepEqual(requests.find(request => request.path === '/auth/providers/upstream').body,
      { loginToken: 'binding', authRequest: null, returnPath: '/projects/example?tab=threads' });
    await context.close();
  }
  {
    const returnPath = '/?view=active#settings/projects/example/source';
    const { context, page, requests } = await fixture(false, false, { path: returnPath });
    await page.getByLabel('Email', { exact: true }).fill('person@example.test');
    await page.getByLabel('Password', { exact: true }).fill('fixture-password');
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
    await page.getByRole('heading', { name: 'Verify your sign-in', exact: true }).waitFor();
    assert.equal(requests.find(request => request.path === '/auth/password').body.returnPath, returnPath);
    await page.getByRole('button', { name: 'Restart sign-in', exact: true }).click();
    const current = new URL(page.url());
    assert.equal(current.pathname + current.search + current.hash, returnPath);
    await context.close();
  }
  {
    const returnPath = '/?view=active#settings/projects/example/source';
    const { context, page, requests } = await fixture(false, true, {
      path: '/?view=active&identityError=accessDenied#settings/projects/example/source',
    });
    await page.getByRole('button', { name: 'Back to sign in', exact: true }).click();
    const current = new URL(page.url());
    assert.equal(current.pathname + current.search + current.hash, returnPath);
    await page.getByRole('button', { name: 'Continue with Hamster', exact: true }).click();
    await page.getByText('Complete', { exact: true }).waitFor();
    assert.equal(requests.find(request => request.path === '/auth/providers/upstream').body.returnPath, returnPath);
    await context.close();
  }
  {
    const { context, page, requests } = await fixture(false, true, {
      path: '/?authRequest=V2_consent', autoProvider: 'upstream',
    });
    await page.getByLabel('Email', { exact: true }).waitFor();
    await page.getByLabel('Password', { exact: true }).waitFor();
    assert.equal(requests.filter(request => request.path === '/auth/providers/upstream').length, 0);
    await page.getByRole('button', { name: 'Continue with Hamster', exact: true }).click();
    await page.getByText('Complete', { exact: true }).waitFor();
    assert.deepEqual(requests.find(request => request.path === '/auth/providers/upstream').body,
      { loginToken: 'binding', authRequest: 'V2_consent', returnPath: '/?authRequest=V2_consent' });
    await context.close();
  }
  for (const path of ['/?authRequest=V2_consent&identityError=accessDenied', '/?authRequest=V2_consent&identityError=cancelled', '/']) {
    // A refusal or a cancel comes back to the sign-in methods, and a sign-in without a request opens nothing.
    const { context, page, requests } = await fixture(false, true, { path, autoProvider: 'upstream' });
    await page.getByRole('button', { name: path.includes('accessDenied') ? 'Use another Hamster account' : 'Continue with Hamster', exact: true }).waitFor();
    await page.waitForTimeout(200);
    assert.equal(requests.filter(request => request.path === '/auth/providers/upstream').length, 0, path);
    await context.close();
  }
  {
    // Another account from an agent's consent: the sign-in methods show, nothing starts by itself,
    // and Hamster is asked for its account chooser.
    const { context, page, requests } = await fixture(false, true, { path: '/?authRequest=V2_consent', useAnotherAccount: true });
    await page.waitForTimeout(200);
    assert.equal(requests.filter(request => request.path === '/auth/providers/upstream').length, 0);
    await page.getByRole('button', { name: 'Continue with Hamster', exact: true }).click();
    await page.getByText('Complete', { exact: true }).waitFor();
    assert.equal(requests.find(request => request.path === '/auth/providers/upstream').body.useAnotherAccount, true);
    await context.close();
  }
  const consentReturn = '/oauth/authorize?client_id=example&state=a%20b&resource=%2Fmcp';
  for (const reason of ['accessDenied', 'cancelled']) {
    const path = `/?${new URLSearchParams({ identityError: reason, next: consentReturn })}`;
    const message = reason === 'accessDenied'
      ? 'This account doesn’t have access to this instance.'
      : 'Sign-in was cancelled. Choose a sign-in method to continue.';
    {
      const { context, page, requests } = await fixture(false, true, { path });
      await page.getByRole('alert').filter({ hasText: message }).waitFor();
      const name = reason === 'accessDenied' ? 'Use another Hamster account' : 'Continue with Hamster';
      await page.getByRole('button', { name, exact: true }).click();
      await page.getByText('Complete', { exact: true }).waitFor();
      assert.equal(requests.find(request => request.path === '/auth/providers/upstream').body.returnPath,
        consentReturn);
      await context.close();
    }
    {
      const { context, page, requests } = await fixture(false, true, {
        path, passwordReturn: consentReturn,
      });
      await page.getByRole('alert').filter({ hasText: message }).waitFor();
      if (reason === 'accessDenied') {
        await page.getByRole('button', { name: 'Back to sign in', exact: true }).click();
      }
      await page.getByLabel('Email', { exact: true }).fill('person@example.test');
      await page.getByLabel('Password', { exact: true }).fill('fixture-password');
      await page.getByRole('button', { name: 'Sign in', exact: true }).click();
      await page.getByText('Complete', { exact: true }).waitFor();
      assert.equal(page.url(), origin + consentReturn);
      assert.equal(requests.find(request => request.path === '/auth/password').body.returnPath,
        consentReturn);
      await context.close();
    }
    {
      const { context, page, requests } = await fixture(false, true, { path });
      if (reason === 'accessDenied') {
        await page.getByRole('button', { name: 'Back to sign in', exact: true }).click();
      }
      await page.getByRole('button', { name: 'Sign in with a passkey', exact: true }).click();
      await page.waitForFunction(() => typeof window.selectPasskey === 'function');
      assert.equal(requests.find(request => request.path === '/auth/passkeys/begin').body.returnPath,
        consentReturn);
      await page.evaluate(() => window.selectPasskey());
      await page.getByText('Complete', { exact: true }).waitFor();
      await context.close();
    }
  }
  for (const next of ['https://evil.example/', '//evil.example', '/\\evil', 'javascript:alert(1)',
    '/%2Fevil.example', '/path\u0000']) {
    const path = `/?${new URLSearchParams({ identityError: 'cancelled', next })}#settings/security`;
    const { context, page, requests } = await fixture(false, true, { path });
    const fallback = new URL(page.url());
    fallback.searchParams.delete('identityError');
    await page.getByRole('button', { name: 'Continue with Hamster', exact: true }).click();
    await page.getByText('Complete', { exact: true }).waitFor();
    assert.equal(requests.find(request => request.path === '/auth/providers/upstream').body.returnPath,
      fallback.pathname + fallback.search + fallback.hash);
    await context.close();
  }
  for (const credential of ['invite', 'reset', 'setup']) {
    const { context, page, requests } = await fixture();
    await page.evaluate(key => window.history.replaceState(null, '', `/?view=active#${key}=private-link-code`), credential);
    await page.getByLabel('Email', { exact: true }).fill('person@example.test');
    await page.getByLabel('Password', { exact: true }).fill('fixture-password');
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
    await page.getByRole('heading', { name: 'Verify your sign-in', exact: true }).waitFor();
    assert.equal(requests.find(request => request.path === '/auth/password').body.returnPath, '/?view=active');
    await context.close();
  }
  // An invitation link opens the set-password screen under the invitation's own title, naming
  // the instance, and finishes with the body it carries.
  async function finishInvitation(hosted, hash, options = {}) {
    const { context, page, requests } = await fixture(false, hosted, { path: `/#invite=${hash}`, ready: false, ...options });
    const instance = options.unnamed ? 'Hamster' : 'Example workspace';
    await page.getByRole('heading', { name: `You’re invited to ${instance}`, exact: true }).waitFor();
    await page.getByText('Choose a password to finish signing in.', { exact: true }).waitFor();
    assert.equal(await page.getByRole('heading', { name: 'Reset password', exact: true }).count(), 0);
    assert.equal(new URL(page.url()).hash, '', 'the code leaves the address bar');
    await page.getByLabel('New password', { exact: true }).fill('fixture-password');
    await page.getByRole('button', { name: 'Set password and sign in', exact: true }).click();
    await page.getByText('Complete', { exact: true }).waitFor();
    const finished = requests.find(request => request.path === '/auth/recovery/finish').body;
    await context.close();
    return finished;
  }
  // A hosted instance's emailed invitation carries the identity service's own <user>:<code>.
  assert.deepEqual(await finishInvitation(true, 'user-1:emailed-code'), {
    subject: 'user-1', code: 'emailed-code', invite: true, password: 'fixture-password', loginToken: 'binding',
  });
  // An instance with no display name is reported as "Studio" (`instance_name`), so it invites to Studio.
  assert.deepEqual(await finishInvitation(true, 'user-1:emailed-code', { unnamed: true }), {
    subject: 'user-1', code: 'emailed-code', invite: true, password: 'fixture-password', loginToken: 'binding',
  });
  // A Standalone private link keeps its own payload and never claims an emailed code.
  const standalone = { subject: 'user-2', code: 'reset-code', emailCode: 'email-code' };
  const payload = Buffer.from(JSON.stringify(standalone)).toString('base64url');
  assert.deepEqual(await finishInvitation(false, payload), {
    ...standalone, password: 'fixture-password', loginToken: 'binding',
  });
  // A password reset link keeps the recovery title and sentence.
  {
    const { context, page } = await fixture(false, true, { path: '/#reset=user-5:reset-code', ready: false });
    await page.getByRole('heading', { name: 'Reset password', exact: true }).waitFor();
    await page.getByText('Choose a new password to finish signing in.', { exact: true }).waitFor();
    await context.close();
  }
  // A link pasted into an instance tab already on sign-in changes only the fragment; the page
  // still opens the set-password step, without a reload.
  for (const [key, value, expected, heading] of [
    ['invite', 'user-3:pasted-code', { subject: 'user-3', code: 'pasted-code', invite: true }, 'You’re invited to Example workspace'],
    ['reset', 'user-4:reset-code', { subject: 'user-4', code: 'reset-code' }, 'Reset password'],
  ]) {
    const { context, page, requests } = await fixture(false, true);
    await page.evaluate(() => { window.sameDocument = true; });
    await page.goto(`${origin}/#${key}=${value}`);
    await page.getByRole('heading', { name: heading, exact: true }).waitFor();
    assert.equal(await page.evaluate(() => window.sameDocument), true, `${key}: no reload`);
    assert.equal(new URL(page.url()).hash, '', `${key}: the code leaves the address bar`);
    await page.getByLabel('New password', { exact: true }).fill('fixture-password');
    await page.getByRole('button', { name: 'Set password and sign in', exact: true }).click();
    await page.getByText('Complete', { exact: true }).waitFor();
    const finished = requests.find(request => request.path === '/auth/recovery/finish').body;
    assert.deepEqual(finished, { ...expected, password: 'fixture-password', loginToken: 'binding' }, key);
    await context.close();
  }
  {
    const { context, page } = await fixture(false, true);
    await page.goto(`${origin}/#invite=not-a-link`);
    await page.getByText('This recovery link no longer works. Request a new link to reset your password.', { exact: true }).waitFor();
    await context.close();
  }
  // A link pasted while another step is open replaces that step with the password entry.
  async function pasteInvitation(page, requests) {
    await page.evaluate(() => { window.location.hash = '#invite=user-9:pasted-code'; });
    const invited = page.getByRole('heading', { name: 'You’re invited to Example workspace', exact: true });
    await invited.waitFor();
    await page.getByLabel('New password', { exact: true }).fill('typed-password');
    await page.getByRole('button', { name: 'Set password and sign in', exact: true }).click();
    await page.getByText('Complete', { exact: true }).waitFor();
    const finished = requests.find(request => request.path === '/auth/recovery/finish').body;
    const expected = { subject: 'user-9', code: 'pasted-code', invite: true, password: 'typed-password' };
    assert.deepEqual(finished, { ...expected, loginToken: 'binding' });
  }
  {
    const { context, page, requests } = await fixture();
    await page.getByRole('button', { name: 'Forgot password?', exact: true }).click();
    await page.getByRole('heading', { name: 'Recover your account', exact: true }).waitFor();
    await pasteInvitation(page, requests);
    await context.close();
  }
  {
    const { context, page, requests } = await fixture();
    await page.getByLabel('Email', { exact: true }).fill('person@example.test');
    await page.getByLabel('Password', { exact: true }).fill('fixture-password');
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
    await page.getByRole('heading', { name: 'Verify your sign-in', exact: true }).waitFor();
    await pasteInvitation(page, requests);
    await context.close();
  }
  {
    const refusedProvider = { path: '/?identityError=accessDenied' };
    const { context, page, requests } = await fixture(false, true, refusedProvider);
    await page.getByRole('button', { name: 'Use another Hamster account', exact: true }).waitFor();
    await pasteInvitation(page, requests);
    await context.close();
  }
  // A refused invitation code is not a dead end: the way back to sign-in is offered.
  {
    const spentLink = { path: '/#invite=user-10:spent-code', ready: false, refuseRecovery: true };
    const { context, page } = await fixture(false, true, spentLink);
    await page.getByLabel('New password', { exact: true }).fill('fixture-password');
    await page.getByRole('button', { name: 'Set password and sign in', exact: true }).click();
    const refusal = 'Identity request was rejected. Check the supplied information.';
    await page.getByText(refusal, { exact: true }).waitFor();
    await page.getByRole('button', { name: 'Back to sign in', exact: true }).click();
    await page.getByRole('heading', { name: 'Sign in to Example workspace', exact: true }).waitFor();
    await page.getByRole('button', { name: 'Forgot password?', exact: true }).waitFor();
    await context.close();
  }
  // A dead link, invitation or reset, lands on the instance's sign-in page with its sentence
  // in the sign-in error slot; the link is gone from the address, so a reload replays nothing.
  for (const [link, error, code, subtitle] of [
    ['#invite=user-11:spent-code',
      'This invitation link no longer works. Sign in if you already joined, '
        + 'or ask an administrator for a new invitation.',
      'invitation_link_dead', 'Choose a password to finish signing in.'],
    ['#reset=user-11:spent-code',
      'The verification code is invalid or expired. Request a new code.',
      'code_invalid_or_expired', 'Choose a new password to finish signing in.'],
  ]) {
    const deadLink = { path: `/${link}`, ready: false, refuseRecovery: true, refusalBody: { error, code } };
    const { context, page } = await fixture(false, true, deadLink);
    await page.getByText(subtitle, { exact: true }).waitFor();
    await page.getByLabel('New password', { exact: true }).fill('fixture-password');
    await page.getByRole('button', { name: 'Set password and sign in', exact: true }).click();
    await page.getByRole('heading', { name: 'Sign in to Example workspace', exact: true }).waitFor();
    assert.equal(await page.locator('#signin-error').innerText(), error, link);
    assert.equal(await page.getByLabel('Email', { exact: true }).count(), 1, link);
    assert.equal(await page.getByRole('button', { name: 'Forgot password?', exact: true }).count(), 1, link);
    assert.equal(await page.getByLabel('New password', { exact: true }).count(), 0, link);
    assert.equal(await page.getByRole('button', { name: 'Back to sign in', exact: true }).count(), 0, link);
    assert.equal(new URL(page.url()).hash, '', link);
    await page.reload();
    await page.getByRole('heading', { name: 'Sign in to Example workspace', exact: true }).waitFor();
    assert.equal(await page.getByLabel('New password', { exact: true }).count(), 0, link);
    await context.close();
  }
  // A reset whose person has no access here gets sign-in's access-denied answer, with its
  // controls, and no password entry inviting a retry.
  {
    const denied = 'This account does not have access to this instance. '
      + 'Use another account or ask an administrator for access.';
    const refusalBody = { error: denied, code: 'access_denied' };
    const resetLink = {
      path: '/#reset=user-12:fixture-code', ready: false, refuseRecovery: true, refusalBody,
    };
    const { context, page } = await fixture(false, true, resetLink);
    await page.getByLabel('New password', { exact: true }).fill('fixture-password');
    await page.getByRole('button', { name: 'Set password and sign in', exact: true }).click();
    await page.getByRole('heading', { name: 'Sign in to Example workspace', exact: true }).waitFor();
    assert.equal(await page.locator('#signin-error').innerText(), denied);
    assert.equal(await page.getByLabel('New password', { exact: true }).count(), 0);
    const button = (name) => page.getByRole('button', { name, exact: true });
    assert.equal(await button('Set password and sign in').count(), 0);
    assert.equal(await button('Use another Hamster account').count(), 1);
    assert.equal(await page.getByRole('button', { name: 'Back to sign in', exact: true }).count(), 1);
    await context.close();
  }
  {
    const { context, page } = await fixture(false, true, { methods: { password: false, passkey: true } });
    assert.equal(await page.getByLabel('Email', { exact: true }).count(), 0);
    assert.equal(await page.getByRole('button', { name: 'Sign in with a passkey', exact: true }).count(), 1);
    assert.equal(await page.getByRole('button', { name: 'Continue with Hamster', exact: true }).count(), 1);
    await context.close();
  }
  {
    const { context, page } = await fixture(false, false, { methods: { password: false, passkey: false } });
    await page.getByRole('status').filter({ hasText: 'No sign-in methods are enabled.' }).waitFor();
    assert.equal(await page.getByLabel('Email', { exact: true }).count(), 0);
    await context.close();
  }
  {
    const { context, page } = await fixture(false, true, { configFailures: 1 });
    await page.getByRole('alert').filter({ hasText: 'Could not load sign-in settings.' }).waitFor();
    assert.equal(await page.getByRole('button', { name: 'Continue with Hamster', exact: true }).count(), 0);
    await page.getByRole('button', { name: 'Try again', exact: true }).click();
    await page.getByLabel('Email', { exact: true }).waitFor();
    assert.equal(await page.getByRole('alert').count(), 0);
    await context.close();
  }
  // A join link invites an account that already exists: the page holds its code for this
  // browser and asks for an ordinary sign-in, which carries the held code under its binding.
  {
    const { context, page, requests } = await fixture(false, false, {
      path: '/#join=user-12:MAILED7', ready: false, passwordReturn: '/join-complete',
    });
    await page.getByRole('heading', { name: 'Join Example workspace', exact: true }).waitFor();
    await page.getByText('Sign in with your existing account to accept the invitation.', { exact: true }).waitFor();
    assert.equal(new URL(page.url()).hash, '', 'the code leaves the address bar');
    assert.equal(await page.getByRole('button', { name: 'Create an account', exact: true }).count(), 0);
    await page.getByLabel('Email', { exact: true }).fill('person@example.test');
    await page.getByLabel('Password', { exact: true }).fill('fixture-password');
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
    await page.getByText('Complete', { exact: true }).waitFor();
    const held = requests.filter(request => request.path === '/auth/join');
    assert.ok(held.length >= 1, 'the code is held before sign-in');
    for (const request of held) {
      assert.deepEqual(request.body, { subject: 'user-12', code: 'MAILED7', loginToken: 'binding' });
    }
    const order = requests.map(request => request.path);
    assert.ok(order.lastIndexOf('/auth/join') < order.indexOf('/auth/password'), 'held, then signed in');
    assert.equal(requests.find(request => request.path === '/auth/password').body.returnPath, '/');
    await context.close();
  }
  // The first sign-in on a join link is another account's: the page says so and keeps the
  // code, so the invited account's sign-in carries it again.
  {
    const { context, page, requests } = await fixture(false, false, {
      path: '/#join=user-12:MAILED7', ready: false, passwordReturn: '/join-complete',
      otherAccountFirst: true,
    });
    await page.getByRole('heading', { name: 'Join Example workspace', exact: true }).waitFor();
    await page.getByLabel('Email', { exact: true }).fill('other@example.test');
    await page.getByLabel('Password', { exact: true }).fill('fixture-password');
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
    await page.getByRole('alert').filter({ hasText: otherAccount }).waitFor();
    await page.getByLabel('Email', { exact: true }).fill('person@example.test');
    await page.getByLabel('Password', { exact: true }).fill('fixture-password');
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
    await page.getByText('Complete', { exact: true }).waitFor();
    const order = requests.map(request => request.path);
    const first = order.indexOf('/auth/password'), second = order.lastIndexOf('/auth/password');
    assert.ok(first < second, 'two sign-ins');
    const carried = requests.slice(first + 1, second).filter(request => request.path === '/auth/join');
    assert.ok(carried.length >= 1, 'the code is held again before the second sign-in');
    for (const request of carried) {
      assert.deepEqual(request.body, { subject: 'user-12', code: 'MAILED7', loginToken: 'binding' });
    }
    await context.close();
  }
  // A join link that no longer works says so on an ordinary sign-in page.
  for (const path of ['/#join=user-13:SPENT1', '/#join=not-a-link']) {
    const { context, page } = await fixture(false, false, { path, ready: false, joinRefusal: true });
    await page.getByRole('heading', { name: 'Sign in to Example workspace', exact: true }).waitFor();
    await page.getByText(deadJoin, { exact: true }).waitFor();
    assert.equal(new URL(page.url()).hash, '', path);
    await context.close();
  }
  for (const [code, message] of [
    ['invitationLinkDead', deadJoin],
    ['invitationOtherAccount', otherAccount],
  ]) {
    const { context, page } = await fixture(false, true, { path: `/?identityError=${code}` });
    await page.getByRole('alert').filter({ hasText: message }).waitFor();
    await context.close();
  }
  for (const [code, message] of [
    ['cancelled', 'Sign-in was cancelled.'], ['expired', 'Your sign-in expired.'], ['unavailable', 'The sign-in service is unavailable.'],
  ]) {
    const { context, page } = await fixture(false, true, { path: `/?identityError=${code}` });
    await page.getByRole('alert').filter({ hasText: message }).waitFor();
    assert.equal(await page.getByLabel('Email', { exact: true }).count(), 1);
    await context.close();
  }
  for (const recoveryResponse of [{}, { message: 'Check your email.' }]) {
    const { context, page, requests } = await fixture(false, false, { recoveryResponse });
    await page.getByRole('button', { name: 'Forgot password?', exact: true }).click();
    await page.getByRole('heading', { name: 'Recover your account', exact: true }).waitFor();
    await page.getByLabel('Email', { exact: true }).fill('owner@example.test');
    await page.getByRole('button', { name: 'Send recovery link', exact: true }).click();
    await page.getByText('Check your email.', { exact: true }).waitFor();
    assert.deepEqual(requests.find(request => request.path === '/auth/recovery/start').body,
      { loginName: 'owner@example.test', loginToken: 'binding' });
    const email = page.getByLabel('Email', { exact: true });
    assert.equal(await email.inputValue(), 'owner@example.test');
    if (process.env.STUDIO_SIGNIN_SCREENSHOT_DIR) {
      await page.screenshot({ path: `${process.env.STUDIO_SIGNIN_SCREENSHOT_DIR}/tenant-recovery.png` });
    }
    await context.close();
  }
  assert.deepEqual(errors, []);
  console.log('PASS: explicit and autofill each use one server challenge/assertion; password interrupts autofill; field attributes and the show/hide toggle hold; MFA, provider recovery, policy-limited methods, deep-link return paths, and narrow layout remain usable. Provider responses mocked.');
} finally { await browser.close(); }
