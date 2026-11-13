// Settings → Security and Appearance: action results toast, lasting states stay in place.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const origin = server.resolvedUrls.local[0];
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const errors = [];
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
const toastWith = (page, text) => page.locator('[data-sonner-toaster] [data-sonner-toast]').filter({ hasText: text });
const inlineAlert = (page, text) => page.locator('[role="alert"]').filter({ hasText: text });

/** Opens Studio at `path` with Security's reads mocked; `routes` overrides a write per test. */
async function open(path, routes = {}) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
  page.setDefaultTimeout(10000);
  page.on('pageerror', error => errors.push(error.message));
  if (routes.init) await page.addInitScript(routes.init);
  await page.route('**/api/**', route => reply(route, []));
  await page.route('**/auth/session', route => reply(route, {
    user: { id: 'owner', name: 'Owner', email: 'owner@example.test' }, csrfToken: 'fixture', canManageInstance: true,
    organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }],
    projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project', canManageAccess: true }],
  }));
  await page.route('**/auth/session/end', route => routes.signOut ? routes.signOut(route) : reply(route, {}));
  await page.route('**/api/v1/identity/me/providers', route => reply(route, { providers: [{ id: 'github', name: 'GitHub', connected: true }] }));
  await page.route('**/api/v1/identity/me/password-policy', route => reply(route, { minLength: 8, hasUppercase: false, hasLowercase: false, hasNumber: false, hasSymbol: false }));
  await page.route('**/api/v1/identity/me/password', route => route.request().method() === 'POST' && routes.password ? routes.password(route) : reply(route, { configured: true }));
  await page.route('**/api/v1/identity/me/passkeys', route => reply(route, { passkeys: [] }));
  await page.route('**/api/v1/identity/me/totp', route => route.request().method() === 'POST' && routes.totp ? routes.totp(route) : reply(route, { configured: false }));
  await page.goto(`${origin}${path}`);
  return page;
}

try {
  {
    // B6a: the provider return code toasts once, and the cleaned URL keeps it from showing again.
    const page = await open('?identityConnectionError=conflict#settings/security');
    const sentence = 'This provider is already connected to another account.';
    await toastWith(page, sentence).waitFor();
    assert.equal(await inlineAlert(page, sentence).count(), 0, 'The return failure is not also shown inline.');
    assert.equal(await page.getByRole('tab', { name: 'Connected accounts', exact: true }).getAttribute('aria-selected'), 'true', 'The return opens Connected accounts.');
    assert.ok(!page.url().includes('identityConnectionError'), 'The return code is removed from the address.');
    await page.reload();
    await page.getByRole('heading', { name: 'Security', exact: true }).waitFor();
    await page.getByRole('tab', { name: 'Password', exact: true }).waitFor();
    assert.equal(await toastWith(page, sentence).count(), 0, 'A reload does not show the return failure again.');
    await page.close();
  }
  {
    // B7a: a successful return says nothing; the provider row already reads connected.
    const page = await open('?identityConnected=1#settings/security');
    await page.getByRole('button', { name: 'GitHub connected', exact: true }).waitFor();
    assert.equal(await page.getByText('Account connected.', { exact: true }).count(), 0, 'No connected notice duplicates the row.');
    assert.equal(await toastWith(page, 'Account connected.').count(), 0, 'No connected toast duplicates the row.');
    await page.close();
  }
  {
    // B9 stays under the fields; B10 toasts.
    let accept = false;
    const page = await open('#settings/security', {
      password: route => accept ? reply(route, {}) : reply(route, { error: 'Your current password is incorrect.' }, 400),
    });
    await page.getByLabel('Current password', { exact: true }).fill('old-password');
    await page.getByLabel('New password', { exact: true }).fill('new-password');
    await page.getByRole('button', { name: 'Update', exact: true }).click();
    const rejected = inlineAlert(page, 'Your current password is incorrect.');
    await rejected.waitFor();
    assert.ok((await page.getByLabel('New password', { exact: true }).getAttribute('aria-describedby')).includes(await rejected.getAttribute('id')), 'The rejection is tied to the password field.');
    assert.equal(await toastWith(page, 'Your current password is incorrect.').count(), 0, 'A field rejection does not toast.');
    accept = true;
    await page.getByLabel('Current password', { exact: true }).fill('old-password');
    await page.getByLabel('New password', { exact: true }).fill('new-password');
    await page.getByRole('button', { name: 'Update', exact: true }).click();
    await toastWith(page, 'Password saved.').waitFor();
    assert.equal(await page.locator('[role="status"]').filter({ hasText: 'Password saved.' }).count(), 0, 'The saved notice is not also inline.');
    assert.equal(await rejected.count(), 0, 'A successful save clears the field rejection.');
    await page.close();
  }
  {
    // (a) B6b: a failed security action toasts the server sentence and leaves no inline alert.
    const sentence = 'Authenticator setup is turned off for this installation.';
    const page = await open('#settings/security', { totp: route => reply(route, { error: sentence }, 409) });
    await page.getByRole('tab', { name: 'Authenticator', exact: true }).click();
    await page.getByRole('button', { name: 'Set up', exact: true }).click();
    await toastWith(page, sentence).waitFor();
    assert.equal(await inlineAlert(page, sentence).count(), 0, 'The action failure is not also an inline alert.');
    await page.close();
  }
  {
    // B6c: setup that runs out toasts once and closes the form.
    const page = await open('#settings/security', { totp: route => reply(route, { flowId: 'flow-1', secret: 'SECRET', expiresIn: 1 }) });
    await page.getByRole('tab', { name: 'Authenticator', exact: true }).click();
    await page.getByRole('button', { name: 'Set up', exact: true }).click();
    await page.getByRole('form', { name: 'Set up authenticator', exact: true }).waitFor();
    await toastWith(page, 'Authenticator setup expired. Start setup again.').waitFor();
    await page.getByRole('form', { name: 'Set up authenticator', exact: true }).waitFor({ state: 'detached' });
    assert.equal(await inlineAlert(page, 'Authenticator setup expired.').count(), 0, 'The expiry is not also an inline alert.');
    await page.close();
  }
  {
    // B8 stays in place without a toast; B90: a failed sign-out from it toasts.
    const page = await open('#settings/security', {
      totp: route => reply(route, { error: 'Sign in again to continue.', code: 'reauthentication_required' }, 403),
      signOut: route => reply(route, {}, 500),
    });
    await page.getByRole('tab', { name: 'Authenticator', exact: true }).click();
    await page.getByRole('button', { name: 'Set up', exact: true }).click();
    await page.getByText('Sign in again to continue managing identity security.', { exact: true }).waitFor();
    assert.equal(await toastWith(page, 'Sign in again to continue.').count(), 0, 'The reauthentication refusal does not toast as well.');
    await page.getByRole('button', { name: 'Sign in again', exact: true }).click();
    await toastWith(page, 'Could not sign out. Try again.').waitFor();
    assert.equal(await inlineAlert(page, 'Could not sign out. Try again.').count(), 0, 'The sign-out failure is not also an inline alert.');
    await page.getByRole('button', { name: 'Sign in again', exact: true }).waitFor();
    await page.close();
  }
  {
    // B62: an appearance that applies but cannot be stored toasts.
    const page = await open('#settings/appearance', {
      init: () => {
        const setItem = Storage.prototype.setItem;
        Storage.prototype.setItem = function (key, value) {
          if (key === 'studio.appearance') throw new DOMException('Storage is full.', 'QuotaExceededError');
          return setItem.call(this, key, value);
        };
      },
    });
    const sentence = 'Appearance changed, but could not be saved.';
    await page.getByRole('group', { name: 'Appearance mode', exact: true }).getByRole('button', { name: 'Dark', exact: true }).click();
    await toastWith(page, sentence).waitFor();
    assert.equal(await inlineAlert(page, sentence).count(), 0, 'The save failure is not also an inline alert.');
    assert.ok(await page.evaluate(() => document.documentElement.classList.contains('dark')), 'The appearance still changes.');
    await page.close();
  }
  assert.deepEqual(errors, []);
  console.log('Security and Appearance toasts passed: return code, connected return, password, action failure, setup expiry, reauthentication sign-out and appearance save.');
} finally {
  await browser.close();
  await server.close();
}
