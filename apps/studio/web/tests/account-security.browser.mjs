// Settings → Security and Appearance: action results toast, lasting states stay in place.
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { toastWith } from './toasts.mjs';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const origin = server.resolvedUrls.local[0];
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const screenshotRoot = process.env.SETTINGS_PERSONAL_SCREENSHOT_DIR;
async function capture(page, name) {
  if (!screenshotRoot) return;
  await mkdir(screenshotRoot, { recursive: true });
  const originalClass = await page.locator('html').getAttribute('class');
  const viewport = page.viewportSize();
  for (const theme of ['light', 'dark']) {
    await page.evaluate(theme => document.documentElement.classList.toggle('dark', theme === 'dark'), theme);
    for (const width of [1280, 390]) {
      await page.setViewportSize({ width, height: 1000 });
      await page.screenshot({ path: join(screenshotRoot, `${name}-${theme}-${width}.png`), fullPage: true, animations: 'disabled' });
    }
  }
  await page.evaluate(value => document.documentElement.className = value ?? '', originalClass);
  await page.setViewportSize(viewport);
}
const errors = [];
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
const inlineAlert = (page, text) => page.locator('[role="alert"]').filter({ hasText: text });
/** Two frames: anything the last response rendered is on screen. */
const settle = page => page.evaluate(() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))));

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
  await page.route('**/api/v1/identity/me/account', route => reply(route, { accountId: 'fixture-account-id' }));
  await page.route('**/api/v1/identity/me/password-policy', route => reply(route, { minLength: 12, hasUppercase: false, hasLowercase: false, hasNumber: false, hasSymbol: false }));
  await page.route('**/api/v1/identity/me/password', route => {
    if (route.request().method() === 'POST' && routes.password) return routes.password(route);
    return reply(route, { configured: routes.passwordConfigured ?? true });
  });
  await page.route('**/api/v1/identity/me/passkeys', route => routes.passkeys ? routes.passkeys(route) : reply(route, { passkeys: [] }));
  await page.route('**/api/v1/identity/me/totp', route => route.request().method() === 'POST' && routes.totp ? routes.totp(route) : reply(route, { configured: false }));
  await page.route('**/api/v1/identity/me/totp/verify', route => routes.verify ? routes.verify(route) : reply(route, {}));
  await page.goto(`${origin}${path}`);
  return page;
}

try {
  for (const configured of [true, false]) {
    let attempts = 0;
    const sentence = 'The new password is too short. Follow the password requirements below.';
    const page = await open('#settings/security', {
      passwordConfigured: configured,
      password: route => ++attempts === 1
        ? reply(route, { error: sentence, code: 'password_policy' }, 400) : reply(route, {}),
    });

    if (configured) {
      assert.equal(await page.getByLabel('Account ID', { exact: true }).count(), 0, 'Account details do not crowd the password form.');
      await page.getByRole('tab', { name: 'Connected accounts', exact: true }).click();
      const account = page.getByLabel('Account ID', { exact: true });
      await account.getByText('fixture-account-id', { exact: true }).waitFor();
      await capture(page, 'security-accounts');
      await page.context().grantPermissions(['clipboard-read', 'clipboard-write'], { origin });
      await account.getByRole('button', { name: 'Copy account id', exact: true }).click();
      assert.equal(await page.evaluate(() => navigator.clipboard.readText()), 'fixture-account-id');
      await page.getByRole('tab', { name: 'Password', exact: true }).click();
    }
    const current = page.getByLabel('Current password', { exact: true });
    const form = page.getByRole('form', { name: configured ? 'Change password' : 'Add password' });
    const password = form.getByLabel(configured ? 'New password' : 'Password', { exact: true });
    const submit = page.getByRole('button', { name: configured ? 'Update' : 'Add', exact: true });
    if (configured) await capture(page, 'security-password');
    if (configured) await current.fill('old-password');
    await password.fill('short');
    await submit.click();

    const refusal = inlineAlert(page, sentence);
    await refusal.waitFor();
    await page.waitForFunction(() => document.activeElement?.getAttribute('aria-invalid') === 'true');

    assert.equal(await password.getAttribute('aria-invalid'), 'true');
    if (configured) assert.notEqual(await current.getAttribute('aria-invalid'), 'true');
    assert.equal(await password.getAttribute('aria-describedby'), await refusal.getAttribute('id'));
    assert.equal(await page.getByRole('alert').count(), 1);
    assert.equal(await toastWith(page, sentence).count(), 0);
    const requirements = refusal.getByText('At least 12 characters.', { exact: true });
    assert.equal(await requirements.isVisible(), true);
    assert.equal(await requirements.evaluate(element =>
      element.classList.contains('text-muted-foreground')), true);

    assert.equal(await password.evaluate(element => element === document.activeElement
      && element.selectionStart === 0 && element.selectionEnd === element.value.length
      && element.value.length === 5), true);

    await password.fill('Valid-retry-password');
    assert.equal(await refusal.count(), 0);
    if (configured) assert.equal(await current.evaluate(element => element.value.length > 0), true);

    await submit.click();
    await toastWith(page, 'Password saved.').waitFor();
    assert.equal(attempts, 2);
    await page.close();
  }
  {
    // A failed provider return stays as an alert on Security without a toast, and the cleaned address keeps it from showing again.
    const page = await open('?identityConnectionError=conflict#settings/security');
    const sentence = 'This provider is already connected to another account.';
    await inlineAlert(page, sentence).waitFor();
    await settle(page);
    assert.equal(await toastWith(page, sentence).count(), 0, 'The return failure does not toast as well.');
    assert.equal(await page.getByRole('tab', { name: 'Connected accounts', exact: true }).getAttribute('aria-selected'), 'true', 'The return opens Connected accounts.');
    assert.ok(!page.url().includes('identityConnectionError'), 'The return code is removed from the address.');
    await page.reload();
    await page.getByRole('heading', { name: 'Security', exact: true }).waitFor();
    await page.getByRole('tab', { name: 'Password', exact: true }).waitFor();
    await settle(page);
    assert.equal(await inlineAlert(page, sentence).count(), 0, 'A reload does not show the return failure again.');
    await page.close();
  }
  {
    // A successful provider return says nothing more: the provider row already reads connected.
    const page = await open('?identityConnected=1#settings/security');
    await page.getByLabel('Connected accounts', { exact: true }).getByText('Connected', { exact: true }).waitFor();
    await settle(page);
    assert.equal(await page.getByText('Account connected.', { exact: true }).count(), 0, 'No connected notice duplicates the row.');
    assert.equal(await toastWith(page, 'Account connected.').count(), 0, 'No connected toast duplicates the row.');
    await page.close();
  }
  {
    // A return whose provider list cannot load still says the account connected; the read's reason stays in place.
    const page = await open('#settings/security');
    await page.route('**/api/v1/identity/me/providers', route => reply(route, { error: 'Providers are unavailable.' }, 500));
    await page.goto(`${origin}?identityConnected=1#settings/security`);
    await toastWith(page, 'Account connected.').waitFor();
    assert.equal(await toastWith(page, 'Account connected.').getAttribute('data-type'), 'success', 'The return reads as a success.');
    await inlineAlert(page, 'Connected accounts are unavailable. Try reopening Security.').waitFor();
    await page.close();
  }
  {
    // A rejected passkey registration shows inline without a toast; one added before the list reload fails reads saved in one warning, and the list stays.
    let added = false;
    const warning = 'Changes saved, but the latest passkeys could not be loaded. Refresh the page.';
    const page = await open('#settings/security', {
      init: () => {
        const bytes = () => new Uint8Array([1, 2, 3]).buffer;
        window.PublicKeyCredential ??= function PublicKeyCredential() {};
        navigator.credentials.create = async () => ({ id: 'new', rawId: bytes(), type: 'public-key', response: { clientDataJSON: bytes(), attestationObject: bytes(), getTransports: () => [] }, getClientExtensionResults: () => ({}) });
      },
      passkeys: route => {
        if (route.request().method() === 'POST') { added = true; return reply(route, { flowId: 'flow-1', passkeyId: 'passkey-2', publicKeyCredentialCreationOptions: { challenge: 'AQID', user: { id: 'AQID', name: 'owner' } } }); }
        return added ? reply(route, { error: 'The passkey list is temporarily unavailable.' }, 500) : reply(route, { passkeys: [{ id: 'passkey-1', name: 'Laptop' }] });
      },
    });
    let rejected = true;
    await page.route('**/api/v1/identity/me/passkeys/passkey-2', route => rejected ? reply(route, { error: 'This passkey is already registered.' }, 400) : reply(route, {}));
    await page.getByRole('tab', { name: 'Passkeys', exact: true }).click();
    await page.getByText('Laptop', { exact: true }).waitFor();
    await capture(page, 'security-passkeys');
    await page.getByRole('button', { name: 'Add a passkey', exact: true }).click();
    await inlineAlert(page, 'This passkey is already registered.').waitFor();
    await settle(page);
    assert.equal(await toastWith(page, 'This passkey is already registered.').count(), 0, 'The rejection does not toast as well.');
    assert.equal(await page.getByRole('form', { name: 'Add a passkey' }).getByRole('alert').count(), 1, 'The registration failure stays with its form.');
    await page.getByRole('tab', { name: 'Password', exact: true }).click();
    assert.equal(await inlineAlert(page, 'This passkey is already registered.').count(), 0, 'An operation error does not follow the user to another section.');
    await page.getByRole('tab', { name: 'Passkeys', exact: true }).click();
    rejected = false;
    await page.getByRole('button', { name: 'Add a passkey', exact: true }).click();
    await toastWith(page, warning).waitFor();
    assert.equal(await toastWith(page, warning).getAttribute('data-type'), 'warning', 'The reload failure is a warning, not an error.');
    await settle(page);
    assert.equal(await toastWith(page, 'Passkey registered.').count(), 0, 'No separate success toast sits beside the warning.');
    assert.ok(await page.getByText('Laptop', { exact: true }).isVisible(), 'The list on screen stays after the reload fails.');
    assert.equal(await inlineAlert(page, 'Passkeys are unavailable. Try reopening Security.').count(), 0, 'The reload failure does not replace the list.');
    assert.equal(await toastWith(page, 'Your security settings couldn’t be updated. Try again.').count(), 0, 'The reload failure is not reported as the add failing.');
    await page.close();
  }
  {
    // A rejected password stays under its fields; a saved one toasts.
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
    await settle(page);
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
    // A failed button action toasts the server sentence and leaves no inline alert.
    const sentence = 'Authenticator setup is turned off for this installation.';
    const page = await open('#settings/security', { totp: route => reply(route, { error: sentence }, 409) });
    await page.getByRole('tab', { name: 'Authenticator', exact: true }).click();
    await page.getByRole('button', { name: 'Set up', exact: true }).click();
    await toastWith(page, sentence).waitFor();
    assert.equal(await inlineAlert(page, sentence).count(), 0, 'The action failure is not also an inline alert.');
    await page.close();
  }
  {
    // Setup that runs out closes the form and stays as an alert on Security without a toast.
    const page = await open('#settings/security', { totp: route => reply(route, { flowId: 'flow-1', secret: 'SECRET', expiresIn: 1 }) });
    await page.getByRole('tab', { name: 'Authenticator', exact: true }).click();
    await page.getByRole('button', { name: 'Set up', exact: true }).click();
    await page.getByRole('form', { name: 'Set up authenticator', exact: true }).waitFor();
    await inlineAlert(page, 'Authenticator setup expired. Start setup again.').waitFor();
    await page.getByRole('form', { name: 'Set up authenticator', exact: true }).waitFor({ state: 'detached' });
    await settle(page);
    assert.equal(await toastWith(page, 'Authenticator setup expired.').count(), 0, 'The expiry does not toast.');
    await page.close();
  }
  {
    // A rejected verification code is the form's own submission, so it shows as an alert on Security, not as a toast.
    const sentence = 'The verification code is incorrect.';
    const page = await open('#settings/security', {
      totp: route => reply(route, { flowId: 'flow-1', secret: 'SECRET' }),
      verify: route => reply(route, { error: sentence }, 400),
    });
    await page.getByRole('tab', { name: 'Authenticator', exact: true }).click();
    await page.getByRole('button', { name: 'Set up', exact: true }).click();
    await page.getByLabel('Verification code', { exact: true }).fill('123456');
    await page.getByRole('button', { name: 'Verify', exact: true }).click();
    await inlineAlert(page, sentence).waitFor();
    await settle(page);
    assert.equal(await toastWith(page, sentence).count(), 0, 'The rejection does not toast as well.');
    await page.close();
  }
  {
    // A reauthentication refusal stays in place without a toast; a failed sign-out from it toasts.
    const page = await open('#settings/security', {
      totp: route => reply(route, { error: 'Sign in again to continue.', code: 'reauthentication_required' }, 403),
      signOut: route => reply(route, {}, 500),
    });
    await page.getByRole('tab', { name: 'Authenticator', exact: true }).click();
    await page.getByRole('button', { name: 'Set up', exact: true }).click();
    await page.getByText('Sign in again to manage your account security.', { exact: true }).waitFor();
    await settle(page);
    assert.equal(await toastWith(page, 'Sign in again to continue.').count(), 0, 'The reauthentication refusal does not toast as well.');
    await page.getByRole('button', { name: 'Sign in again', exact: true }).click();
    await toastWith(page, 'Could not sign out. Try again.').waitFor();
    assert.equal(await inlineAlert(page, 'Could not sign out. Try again.').count(), 0, 'The sign-out failure is not also an inline alert.');
    await page.getByRole('button', { name: 'Sign in again', exact: true }).waitFor();
    await page.close();
  }
  {
    // An appearance that applies but cannot be stored toasts, and a later save that is stored dismisses that toast.
    const page = await open('#settings/appearance', {
      init: () => {
        const setItem = Storage.prototype.setItem;
        window.failAppearanceSave = true;
        Storage.prototype.setItem = function (key, value) {
          if (key === 'studio.appearance' && window.failAppearanceSave) throw new DOMException('Storage is full.', 'QuotaExceededError');
          return setItem.call(this, key, value);
        };
      },
    });
    const sentence = 'Appearance changed, but could not be saved.';
    // With the clock held, the toast's own 4 s cannot run out, so only a dismissal marks it removed.
    await page.clock.install();
    await page.getByRole('group', { name: 'Appearance mode', exact: true }).getByRole('button', { name: 'Dark', exact: true }).click();
    await toastWith(page, sentence).waitFor();
    assert.equal(await inlineAlert(page, sentence).count(), 0, 'The save failure is not also an inline alert.');
    assert.ok(await page.evaluate(() => document.documentElement.classList.contains('dark')), 'The appearance still changes.');
    await page.evaluate(() => { window.failAppearanceSave = false; });
    await page.getByRole('group', { name: 'Appearance mode', exact: true }).getByRole('button', { name: 'Light', exact: true }).click();
    await toastWith(page, sentence).and(page.locator('[data-removed="true"]')).waitFor({ state: 'attached' });
    await page.close();
  }
  assert.deepEqual(errors, []);
  console.log('Security and Appearance toasts passed: return code, connected return, passkey reload, password, action failure, setup expiry, verification rejection, reauthentication sign-out, appearance save and its dismissal.');
} finally {
  await browser.close();
  await server.close();
}
