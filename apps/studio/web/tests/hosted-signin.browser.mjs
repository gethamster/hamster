import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { mkdir } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { preview } from 'vite';

const webRoot = fileURLToPath(new URL('..', import.meta.url));
const distIndex = path.join(webRoot, 'dist', 'index.html');
assert.ok(
  existsSync(distIndex),
  `Missing built production bundle at ${distIndex}. Run "npm --prefix apps/studio/web run build" first.`,
);

const screenshotDir = process.env.HOSTED_SIGNIN_SCREENSHOT_DIR || '';
if (screenshotDir) await mkdir(screenshotDir, { recursive: true });

const server = await preview({
  root: webRoot,
  preview: { host: '127.0.0.1', port: 0 },
});
const origin = server.resolvedUrls.local[0].replace(/\/$/, '');
const browser = await chromium.launch({
  executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true,
});
const errors = [];

const sessionFixture = {
  user: { id: 'user-1', name: 'Edwin Chow', email: 'edwin@example.test' },
  csrfToken: 'csrf-fixture',
  organizations: [{ id: 'org-1', name: 'Example workspace', canManageOrganization: true }],
  projects: [{ id: 'proj-1', orgId: 'org-1', name: 'Studio' }],
  canManageInstance: true,
};

async function openScenario({
  path: initialPath = '/',
  config,
  signedInInitially = false,
  providerRedirect = '/provider-complete',
  initialLocalStorage = {},
  initialSessionStorage = {},
}) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  if (Object.keys(initialLocalStorage).length > 0 || Object.keys(initialSessionStorage).length > 0) {
    await context.addInitScript(({ ls, ss }) => {
      if (!window.__scenarioStorageSeeded) {
        for (const [k, v] of Object.entries(ls)) localStorage.setItem(k, v);
        for (const [k, v] of Object.entries(ss)) sessionStorage.setItem(k, v);
        window.__scenarioStorageSeeded = true;
      }
    }, { ls: initialLocalStorage, ss: initialSessionStorage });
  }
  const page = await context.newPage();
  page.setDefaultTimeout(10_000);
  page.on('pageerror', error => errors.push(error.message));
  page.on('console', msg => {
    if (msg.type() === 'error' && !msg.text().startsWith('Failed to load resource: the server responded with a status of 40')) {
      errors.push(`console.error: ${msg.text()}`);
    }
  });

  let authenticated = signedInInitially;
  const requests = [];

  await page.route('**/*', async route => {
    const request = route.request();
    const url = new URL(request.url());
    const pathname = url.pathname;

    if (pathname === providerRedirect) {
      return route.fulfill({ contentType: 'text/html', body: '<main>Provider Redirected</main>' });
    }
    if (pathname === '/auth/session') {
      requests.push({ method: request.method(), path: pathname });
      if (authenticated) return route.fulfill({ json: sessionFixture });
      return route.fulfill({ status: 401, json: {} });
    }
    if (pathname === '/auth/session/end') {
      requests.push({ method: request.method(), path: pathname });
      authenticated = false;
      return route.fulfill({ json: {} });
    }
    if (pathname === '/auth/config') {
      requests.push({ method: request.method(), path: pathname });
      return route.fulfill({ json: config });
    }
    if (pathname === '/auth/providers/upstream') {
      const body = request.postDataJSON();
      requests.push({ method: request.method(), path: pathname, body });
      return route.fulfill({ json: { redirectUrl: origin + providerRedirect } });
    }
    if (pathname === '/auth/password') {
      const body = request.postDataJSON();
      requests.push({ method: request.method(), path: pathname, body });
      return route.fulfill({ status: 400, json: { error: 'The email or password is incorrect.' } });
    }
    if (pathname === '/auth/password/policy') {
      return route.fulfill({
        json: { minLength: 12, hasUppercase: true, hasLowercase: true, hasNumber: true, hasSymbol: false },
      });
    }
    if (pathname === '/auth/join') {
      const body = request.postDataJSON();
      requests.push({ method: request.method(), path: pathname, body });
      return route.fulfill({ json: { held: true } });
    }
    if (pathname === '/auth/passkeys/begin') {
      return route.fulfill({
        json: { flowId: 'passkey-flow', expiresIn: 300, publicKey: { challenge: 'AQID', rpId: '127.0.0.1', userVerification: 'required', allowCredentials: [] } },
      });
    }
    if (pathname.startsWith('/api/')) {
      return route.fulfill({ json: [] });
    }
    return route.continue();
  });

  await page.goto(origin + initialPath);
  return { context, page, requests };
}

const ssoOnlyConfig = {
  instance: { name: 'Example workspace', origin },
  methods: { password: false, passkey: false },
  configured: true,
  mode: 'off',
  identityMode: 'hosted',
  loginToken: 'binding-sso',
  setupAvailable: false,
  signupAvailable: false,
  providers: [{ id: 'upstream', name: 'Hamster', kind: 'identity' }],
  useAnotherAccount: false,
};

// The Last used tag sits on the button's top edge: the button keeps the height of a plain
// sign-in button, the label stays centred, and the tag text is in the accessible name.
async function assertCornerTag(page, tagged, plain) {
  const tag = tagged.getByText('Last used', { exact: true });
  assert.equal(await tag.count(), 1);
  assert.match(await tagged.evaluate(el => el.textContent), /Last used$/);
  const [button, other, tagBox] = await Promise.all([tagged.boundingBox(), plain.boundingBox(), tag.boundingBox()]);
  assert.equal(Math.round(button.height), Math.round(other.height), 'tagged button keeps the plain button height');
  assert.ok(tagBox.y < button.y && tagBox.y + tagBox.height > button.y, 'tag overlaps the top edge');
  assert.ok(tagBox.x + tagBox.width <= button.x + button.width, 'tag stays inside the right edge');
  const label = await tagged.evaluate(el => {
    const range = document.createRange();
    range.setStartBefore(el.firstChild);
    range.setEndBefore([...el.children].find(child => child.textContent === 'Last used'));
    const box = range.getBoundingClientRect();
    return box.x + box.width / 2;
  });
  assert.ok(Math.abs(label - (button.x + button.width / 2)) <= 12, 'label stays centred');
}

const hybridHostedConfig = {
  instance: { name: 'Example workspace', origin },
  methods: { password: true, passkey: true },
  configured: true,
  mode: 'off',
  identityMode: 'hosted',
  loginToken: 'binding-hybrid',
  setupAvailable: false,
  signupAvailable: false,
  providers: [{ id: 'upstream', name: 'Hamster', kind: 'identity' }],
  useAnotherAccount: false,
};

const selfHostedConfig = {
  instance: { name: 'Example workspace', origin },
  methods: { password: true, passkey: true },
  configured: true,
  mode: 'off',
  identityMode: 'local',
  loginToken: 'binding-local',
  setupAvailable: false,
  signupAvailable: true,
  providers: [],
  useAnotherAccount: false,
};

try {
  // (a) SSO-only auto-redirect calls POST /auth/providers/{id} preserving authRequest, returnPath, and loginToken
  {
    const { context, page, requests } = await openScenario({
      path: '/?authRequest=V2_mcp_consent',
      config: ssoOnlyConfig,
    });
    await page.getByText('Provider Redirected', { exact: true }).waitFor();
    const providerPosts = requests.filter(r => r.path === '/auth/providers/upstream');
    assert.equal(providerPosts.length, 1);
    assert.deepEqual(providerPosts[0].body, {
      loginToken: 'binding-sso',
      authRequest: 'V2_mcp_consent',
      returnPath: '/?authRequest=V2_mcp_consent',
    });
    await context.close();
    console.log('PASS (a) SSO-only auto-redirect preserves authRequest, returnPath, and loginToken');
  }

  // (b) Sign out shows calm signed-out screen without redirect loop (including across reload)
  {
    const { context, page, requests } = await openScenario({
      path: '/',
      config: ssoOnlyConfig,
      signedInInitially: true,
    });
    const accountTrigger = page.getByRole('button', { name: 'Account menu for Edwin Chow' });
    await accountTrigger.waitFor();
    await page.waitForTimeout(300);
    await accountTrigger.click();
    const signOutItem = page.getByRole('menuitem', { name: 'Sign out' });
    await signOutItem.waitFor({ state: 'visible' });
    await signOutItem.click();

    await page.getByRole('heading', { name: 'Signed out of Example workspace', exact: true }).waitFor();
    await page.getByRole('button', { name: 'Sign in', exact: true }).waitFor();
    await page.getByRole('button', { name: 'Switch account', exact: true }).waitFor();
    assert.equal(await page.getByText('No sign-in methods are enabled').count(), 0);
    await page.waitForTimeout(250);
    assert.equal(requests.filter(r => r.path === '/auth/providers/upstream').length, 0);

    if (screenshotDir) {
      await page.screenshot({ path: path.join(screenshotDir, 'signed-out-sso.png') });
    }

    // Reloading while signed out must stay on the signed-out screen, not auto-redirect.
    await page.reload();
    await page.getByRole('heading', { name: 'Signed out of Example workspace', exact: true }).waitFor();
    await page.waitForTimeout(250);
    assert.equal(requests.filter(r => r.path === '/auth/providers/upstream').length, 0);

    // Clicking Switch account initiates provider sign-in with useAnotherAccount: true.
    await page.getByRole('button', { name: 'Switch account', exact: true }).click();
    await page.getByText('Provider Redirected', { exact: true }).waitFor();
    const providerPosts = requests.filter(r => r.path === '/auth/providers/upstream');
    assert.equal(providerPosts.length, 1);
    assert.equal(providerPosts[0].body.useAnotherAccount, true);
    await context.close();
    console.log('PASS (b) Sign out renders calm signed-out screen without redirect loop');
  }

  // (c) accessDenied shows error + Switch account without redirect loop (including across reload)
  {
    const { context, page, requests } = await openScenario({
      path: '/projects/example?tab=threads&identityError=accessDenied',
      config: ssoOnlyConfig,
    });
    await page.getByRole('alert').filter({ hasText: 'This account doesn’t have access to this instance.' }).waitFor();
    await page.getByRole('button', { name: 'Switch account', exact: true }).waitFor();
    assert.equal(await page.getByRole('button', { name: 'Back to sign in', exact: true }).count(), 0);
    await page.waitForTimeout(250);
    assert.equal(requests.filter(r => r.path === '/auth/providers/upstream').length, 0);

    if (screenshotDir) {
      await page.screenshot({ path: path.join(screenshotDir, 'access-denied-sso.png') });
    }

    // Reloading after accessDenied on SSO-only must not bounce into auto-redirect.
    await page.reload();
    await page.getByRole('alert').filter({ hasText: 'This account doesn’t have access to this instance.' }).waitFor();
    await page.getByRole('button', { name: 'Switch account', exact: true }).waitFor();
    await page.waitForTimeout(250);
    assert.equal(requests.filter(r => r.path === '/auth/providers/upstream').length, 0);

    await page.getByRole('button', { name: 'Switch account', exact: true }).click();
    await page.getByText('Provider Redirected', { exact: true }).waitFor();
    const providerPosts = requests.filter(r => r.path === '/auth/providers/upstream');
    assert.equal(providerPosts.length, 1);
    assert.deepEqual(providerPosts[0].body, {
      loginToken: 'binding-sso',
      authRequest: null,
      returnPath: '/projects/example?tab=threads',
      useAnotherAccount: true,
    });
    await context.close();
    console.log('PASS (c) accessDenied shows error + Switch account without redirect loop');
  }

  // (d) #invite=, #join=, #reset= are not hijacked on SSO-only tenants
  {
    for (const [linkPath, expectedHeading] of [
      ['/#invite=person:fixture-code', 'You’re invited to Example workspace'],
      ['/#join=person:fixture-token', 'Join Example workspace'],
      ['/#reset=person:fixture-code', 'Reset password'],
    ]) {
      const { context, page, requests } = await openScenario({
        path: linkPath,
        config: ssoOnlyConfig,
      });
      await page.getByRole('heading', { name: expectedHeading, exact: true }).waitFor();
      await page.waitForTimeout(250);
      assert.equal(requests.filter(r => r.path === '/auth/providers/upstream').length, 0, linkPath);
      await context.close();
    }
    console.log('PASS (d) #invite=, #join=, and #reset= links are not hijacked by auto-redirect');
  }

  // (e) Hybrid hosted tenant leads with local Email/Password/Passkey above divider, Continue with Hamster below,
  //     and shows a non-enumerating Hamster SSO hint on any failed password login
  {
    const { context, page, requests } = await openScenario({
      path: '/',
      config: hybridHostedConfig,
    });
    await page.getByRole('heading', { name: 'Sign in to Example workspace', exact: true }).waitFor();
    await page.waitForTimeout(200);
    assert.equal(requests.filter(r => r.path === '/auth/providers/upstream').length, 0);

    const order = await page.evaluate(() =>
      [...document.querySelectorAll('section button, section input')]
        .map(element => element.textContent?.trim() || element.getAttribute('name'))
        .filter(Boolean),
    );
    const emailIndex = order.indexOf('email');
    const passwordIndex = order.indexOf('password');
    const signInIndex = order.indexOf('Sign in');
    const passkeyIndex = order.indexOf('Sign in with a passkey');
    const hamsterIndex = order.indexOf('Continue with Hamster');

    assert.ok(hamsterIndex !== -1 && emailIndex !== -1 && passwordIndex !== -1 && signInIndex !== -1 && passkeyIndex !== -1, `unexpected controls: ${order.join(', ')}`);
    assert.ok(emailIndex < passwordIndex && passwordIndex < signInIndex && signInIndex < passkeyIndex && passkeyIndex < hamsterIndex, `expected local-first order: ${order.join(', ')}`);

    const passkeyBox = await page.getByRole('button', { name: 'Sign in with a passkey', exact: true }).boundingBox();
    const dividerBox = await page.locator('section').getByText('Workspace owner?', { exact: true }).boundingBox();
    const hamsterBox = await page.getByRole('button', { name: 'Continue with Hamster', exact: true }).boundingBox();
    assert.ok(passkeyBox && dividerBox && hamsterBox, 'expected passkey, divider, and Hamster boxes');
    assert.ok(passkeyBox.y + passkeyBox.height <= dividerBox.y + 1, 'expected passkey button above the "Workspace owner?" divider');
    assert.ok(dividerBox.y + dividerBox.height <= hamsterBox.y + 1, 'expected "Continue with Hamster" below the "Workspace owner?" divider');

    const filled = element => element.className.split(' ').includes('bg-primary');
    assert.equal(await page.getByRole('button', { name: 'Sign in', exact: true }).evaluate(filled), true);
    assert.equal(await page.getByRole('button', { name: 'Sign in with a passkey', exact: true }).evaluate(filled), false);
    assert.equal(await page.getByRole('button', { name: 'Continue with Hamster', exact: true }).evaluate(filled), false);
    assert.equal(await page.getByLabel('Email', { exact: true }).evaluate(element => element === document.activeElement), true);

    if (screenshotDir) {
      await page.screenshot({ path: path.join(screenshotDir, 'hybrid-hosted-local-first.png') });
    }

    // Failed password login shows generic invalid credentials message plus non-enumerating Hamster SSO hint.
    await page.getByLabel('Email', { exact: true }).fill('person@example.test');
    await page.getByLabel('Password', { exact: true }).fill('wrong-password');
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
    const alert = page.getByRole('alert');
    await alert.filter({ hasText: 'The email or password is incorrect.' }).waitFor();
    await alert.filter({ hasText: 'Have a Hamster platform account? Use Continue with Hamster below.' }).waitFor();
    assert.equal(await page.getByRole('button', { name: 'Continue with Hamster', exact: true }).count(), 1);
    assert.equal(await page.evaluate(() => localStorage.getItem('studio:last-sign-in-method')), null);

    if (screenshotDir) {
      await page.screenshot({ path: path.join(screenshotDir, 'hybrid-hosted-failed-password-hint.png') });
    }
    await context.close();
    console.log('PASS (e) Hybrid hosted tenant leads with local sign-in above "Workspace owner?" divider, Continue with Hamster below, and shows non-enumerating SSO hint on failed password login');
  }

  // (f) Self-hosted tenant stays unchanged (and shows no hosted SSO hint on failed password login)
  {
    const { context, page, requests } = await openScenario({
      path: '/',
      config: selfHostedConfig,
    });
    await page.getByRole('heading', { name: 'Sign in to Example workspace', exact: true }).waitFor();
    await page.waitForTimeout(200);
    assert.equal(requests.filter(r => r.path === '/auth/providers/upstream').length, 0);
    assert.equal(await page.getByRole('button', { name: /Continue with Hamster/ }).count(), 0);

    const order = await page.evaluate(() =>
      [...document.querySelectorAll('section button, section input')]
        .map(element => element.textContent?.trim() || element.getAttribute('name'))
        .filter(Boolean),
    );
    assert.deepEqual(order.slice(0, 2), ['email', 'password']);
    assert.ok(order.indexOf('Sign in') < order.indexOf('Sign in with a passkey'));

    const filled = element => element.className.split(' ').includes('bg-primary');
    assert.equal(await page.getByRole('button', { name: 'Sign in', exact: true }).evaluate(filled), true);
    assert.equal(await page.getByRole('button', { name: 'Sign in with a passkey', exact: true }).evaluate(filled), false);

    await page.getByLabel('Email', { exact: true }).fill('person@example.test');
    await page.getByLabel('Password', { exact: true }).fill('wrong-password');
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
    const alert = page.getByRole('alert');
    await alert.filter({ hasText: 'The email or password is incorrect.' }).waitFor();
    assert.equal(await alert.filter({ hasText: 'Have a Hamster platform account?' }).count(), 0);
    await context.close();
    console.log('PASS (f) Self-hosted tenant remains unchanged');
  }

  // (g) Returning visit with lastMethod='sso' promotes Continue with Hamster (Last used) to primary on top
  {
    const { context, page, requests } = await openScenario({
      path: '/',
      config: hybridHostedConfig,
      initialLocalStorage: { 'studio:last-sign-in-method': 'sso' },
    });
    await page.getByRole('heading', { name: 'Sign in to Example workspace', exact: true }).waitFor();
    await page.waitForTimeout(200);
    assert.equal(requests.filter(r => r.path === '/auth/providers/upstream').length, 0);

    const hamsterBtn = page.getByRole('button', { name: /Continue with Hamster/ });
    await hamsterBtn.waitFor();
    assert.equal(await hamsterBtn.getByText('Last used', { exact: true }).count(), 1);

    const divider = page.locator('section').getByText('or sign in with email', { exact: true });
    await divider.waitFor();

    const hamsterBox = await hamsterBtn.boundingBox();
    const dividerBox = await divider.boundingBox();
    const emailBox = await page.getByLabel('Email', { exact: true }).boundingBox();
    assert.ok(hamsterBox && dividerBox && emailBox, 'expected Hamster, divider, and Email boxes');
    assert.ok(hamsterBox.y + hamsterBox.height <= dividerBox.y + 1, 'expected Continue with Hamster above divider');
    assert.ok(dividerBox.y + dividerBox.height <= emailBox.y + 1, 'expected Email input below divider');

    const filled = element => element.className.split(' ').includes('bg-primary');
    assert.equal(await hamsterBtn.evaluate(filled), true);
    assert.equal(await page.getByRole('button', { name: 'Sign in', exact: true }).evaluate(filled), false);
    assert.equal(await page.getByRole('button', { name: 'Sign in with a passkey', exact: true }).evaluate(filled), false);
    await assertCornerTag(page, hamsterBtn, page.getByRole('button', { name: 'Sign in with a passkey', exact: true }));

    if (screenshotDir) {
      await page.screenshot({ path: path.join(screenshotDir, 'hybrid-hosted-returning-sso.png') });
    }
    await context.close();
    console.log('PASS (g) Returning visit with lastMethod=sso promotes Continue with Hamster (Last used) to top primary button');
  }

  // (h) Returning visit with lastMethod='passkey' promotes Sign in with a passkey (Last used) to primary on top
  {
    const { context, page } = await openScenario({
      path: '/',
      config: hybridHostedConfig,
      initialLocalStorage: { 'studio:last-sign-in-method': 'passkey' },
    });
    await page.getByRole('heading', { name: 'Sign in to Example workspace', exact: true }).waitFor();
    const passkeyBtn = page.getByRole('button', { name: /Sign in with a passkey/ });
    await passkeyBtn.waitFor();
    assert.equal(await passkeyBtn.getByText('Last used', { exact: true }).count(), 1);
    await page.locator('section').getByText('or sign in with password', { exact: true }).waitFor();
    await page.locator('section').getByText('Workspace owner?', { exact: true }).waitFor();

    const filled = element => element.className.split(' ').includes('bg-primary');
    assert.equal(await passkeyBtn.evaluate(filled), true);
    assert.equal(await page.getByRole('button', { name: 'Sign in', exact: true }).evaluate(filled), false);
    assert.equal(await page.getByRole('button', { name: 'Continue with Hamster', exact: true }).evaluate(filled), false);
    await context.close();
    console.log('PASS (h) Returning visit with lastMethod=passkey promotes passkey button to top primary');
  }

  // (h2) Returning visit with lastMethod='password' tags the Sign in button without promoting another method
  {
    const { context, page } = await openScenario({
      path: '/',
      config: hybridHostedConfig,
      initialLocalStorage: { 'studio:last-sign-in-method': 'password' },
    });
    await page.getByRole('heading', { name: 'Sign in to Example workspace', exact: true }).waitFor();
    const signIn = page.getByRole('button', { name: /^Sign in\b(?! with)/ });
    await signIn.waitFor();
    assert.equal(await page.getByText('Last used', { exact: true }).count(), 1);
    await assertCornerTag(page, signIn, page.getByRole('button', { name: 'Sign in with a passkey', exact: true }));
    await context.close();
    console.log('PASS (h2) Returning visit with lastMethod=password tags the Sign in button');
  }

  // (i) Returning visit with lastMethod='sso' falls back gracefully when providers=[] or when ?identityError=... is present
  {
    const { context, page } = await openScenario({
      path: '/',
      config: selfHostedConfig,
      initialLocalStorage: { 'studio:last-sign-in-method': 'sso' },
    });
    await page.getByRole('heading', { name: 'Sign in to Example workspace', exact: true }).waitFor();
    const filled = element => element.className.split(' ').includes('bg-primary');
    assert.equal(await page.getByRole('button', { name: 'Sign in', exact: true }).evaluate(filled), true);
    assert.equal(await page.getByText('Last used', { exact: true }).count(), 0);
    await context.close();

    const { context: errCtx, page: errPage } = await openScenario({
      path: '/?identityError=cancelled',
      config: hybridHostedConfig,
      initialLocalStorage: { 'studio:last-sign-in-method': 'sso' },
    });
    await errPage.getByRole('alert').filter({ hasText: 'Sign-in was cancelled.' }).waitFor();
    assert.equal(await errPage.getByRole('button', { name: 'Sign in', exact: true }).evaluate(filled), true);
    assert.equal(await errPage.getByRole('button', { name: 'Continue with Hamster', exact: true }).evaluate(filled), false);
    assert.equal(await errPage.getByText('Last used', { exact: true }).count(), 0);
    assert.equal(await errPage.evaluate(() => localStorage.getItem('studio:last-sign-in-method')), null);
    await errCtx.close();
    console.log('PASS (i) Returning visit with lastMethod=sso falls back cleanly when SSO is disabled or ?identityError is present');
  }

  // (j) ?sso=1 triggers one-shot POST /auth/providers/{id}, strips sso from returnPath and address bar,
  //     records 'sso', and does not loop on identityError or second mount
  {
    const { context, page, requests } = await openScenario({
      path: '/?sso=1&view=active',
      config: hybridHostedConfig,
    });
    await page.getByText('Provider Redirected', { exact: true }).waitFor();
    const providerPosts = requests.filter(r => r.path === '/auth/providers/upstream');
    assert.equal(providerPosts.length, 1);
    assert.deepEqual(providerPosts[0].body, {
      loginToken: 'binding-hybrid',
      authRequest: null,
      returnPath: '/?view=active',
    });
    assert.equal(await page.evaluate(() => localStorage.getItem('studio:last-sign-in-method')), 'sso');
    assert.equal(await page.evaluate(() => sessionStorage.getItem('studio:auto-sso-attempted')), '1');

    // Simulating IdP bouncing back to /?sso=1 without identityError in the same session must NOT loop!
    await page.goto(origin + '/?sso=1&view=active');
    await page.getByRole('heading', { name: 'Sign in to Example workspace', exact: true }).waitFor();
    await page.waitForTimeout(250);
    assert.equal(requests.filter(r => r.path === '/auth/providers/upstream').length, 1);
    assert.equal(new URL(page.url()).search, '?view=active');

    // Visiting / without ?sso=1 clears the one-shot session guard.
    await page.goto(origin + '/');
    await page.getByRole('heading', { name: 'Sign in to Example workspace', exact: true }).waitFor();
    assert.equal(await page.evaluate(() => sessionStorage.getItem('studio:auto-sso-attempted')), null);
    await context.close();

    // ?sso=1 with identityError must NOT auto-redirect and must clean both params from address bar.
    const { context: errCtx, page: errPage, requests: errRequests } = await openScenario({
      path: '/?sso=1&identityError=cancelled',
      config: hybridHostedConfig,
    });
    await errPage.getByRole('alert').filter({ hasText: 'Sign-in was cancelled.' }).waitFor();
    await errPage.waitForTimeout(250);
    assert.equal(errRequests.filter(r => r.path === '/auth/providers/upstream').length, 0);
    assert.equal(new URL(errPage.url()).search, '');
    await errCtx.close();
    console.log('PASS (j) ?sso=1 triggers one-shot auto-SSO, strips sso from returnPath/URL, saves sso, and never loops');
  }

  assert.deepEqual(errors, []);
  console.log('ALL HOSTED SIGN-IN BROWSER CHECKS PASSED');
} finally {
  await browser.close();
  await server.close();
}
