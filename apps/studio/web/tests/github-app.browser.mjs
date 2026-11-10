import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const base = server.resolvedUrls.local[0];
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
const session = { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true, organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project' }] };
const callbackUrl = 'https://studio.example.test/api/v1/github/callback';
const hamster = { available: true, app: { slug: 'hamster-system', own: false }, callbackUrl };
const own = { available: true, app: { slug: 'acme-studio', own: true }, callbackUrl };
const key = '-----BEGIN RSA PRIVATE KEY-----\nfixture\n-----END RSA PRIVATE KEY-----';

async function run(theme) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
  page.setDefaultTimeout(10000);
  const errors = [], writes = [];
  page.on('pageerror', error => errors.push(error.message));
  // The server reports what is connected on every load, and refuses a change of App while anything is.
  const thread = 'A running thread still uses GitHub. Wait a minute, then select Disconnect GitHub for everyone again.';
  let app = hamster, connected = { installations: 1, members: 2 }, threads = 1, administrator = true, recent = true, appLoads = 0, organizationLoads = 0;
  await page.addInitScript(value => localStorage.setItem('studio.appearance', value), theme);
  await page.route('**/auth/session', route => reply(route, { ...session, canManageInstance: administrator }));
  await page.route('**/api/**', route => {
    const path = new URL(route.request().url()).pathname, method = route.request().method();
    if (method !== 'GET') writes.push({ path, method, body: route.request().postDataJSON() });
    if (path === '/api/v1/admin/github/app' && method === 'GET') appLoads++;
    // The server's own words for a sign-in older than five minutes, which name another page.
    if (path.startsWith('/api/v1/admin/github/app') && method !== 'GET' && !recent) return reply(route, { error: 'Sign in again to manage identity security.', code: 'reauthentication_required' }, 403);
    if (path === '/api/v1/admin/github/app/disconnect') {
      // The installation goes at once. A member whose thread still runs stays until it is asked again.
      const remains = threads-- > 0 ? thread : null;
      connected = { installations: 0, members: remains ? 1 : 0 };
      return reply(route, { ...app, connected, remains });
    }
    if (path === '/api/v1/admin/github/app' && method === 'PUT') app = { ...own, app: { slug: route.request().postDataJSON().slug, own: true } };
    if (path === '/api/v1/admin/github/app' && method === 'DELETE') app = hamster;
    if (path.startsWith('/api/v1/admin/github/app')) return reply(route, { ...app, connected });
    if (path === '/api/v1/admin/organizations/org-1/github') {
      organizationLoads++;
      return reply(route, { configured: true, appSlug: app.app?.slug ?? null, installUrl: null, installations: [{ id: 1, account: 'acme', accountType: 'Organization' }], repositories: [], repositoriesUnavailable: false, linkToListRepositories: false, projectRepositories: [], projects: [] });
    }
    return reply(route, []);
  });
  const section = page.getByRole('region', { name: 'GitHub App', exact: true });
  const button = name => section.getByRole('button', { name, exact: true });
  const open = async () => { await page.goto(`${base}#settings/integrations`); await page.reload(); };
  const idle = () => page.waitForFunction(() => document.querySelector('section[aria-label="GitHub App"]')?.getAttribute('aria-busy') === 'false');
  const form = page.getByRole('form', { name: 'Use an existing App' });
  const fill = async slug => {
    await form.getByLabel('App ID').fill('42');
    await form.getByLabel('Client ID').fill('Iv1.fixture');
    if (slug) await form.getByLabel('App slug').fill(slug);
    await form.getByLabel('Private key').fill(key);
    await form.getByLabel('Client secret').fill('fixture-secret');
  };
  try {
    // The Hamster App is in use and GitHub is connected: the App cannot change yet, and the page says why.
    await open();
    await section.getByText('Hamster App', { exact: true }).waitFor();
    await section.getByText('hamster-system', { exact: true }).waitFor();
    await section.getByText('2 members and 1 installation are still connected. To change the App, disconnect GitHub for everyone first.', { exact: true }).waitFor();
    assert.ok(await button('Create your own App').isDisabled());
    assert.ok(await button('Use an existing App').isDisabled());
    assert.equal(await button('Return to the Hamster App').count(), 0);

    // Disconnect GitHub for everyone, with its warning. A running thread leaves a member: the page says so, and it is asked again.
    const loadsBefore = organizationLoads;
    await button('Disconnect GitHub for everyone').click();
    const confirm = section.getByRole('region', { name: 'Disconnect GitHub for everyone', exact: true });
    await confirm.getByText('Every installation is disconnected, and every member must connect GitHub again.', { exact: false }).waitFor();
    await confirm.getByRole('button', { name: 'Disconnect GitHub for everyone', exact: true }).click();
    await section.getByText(thread, { exact: true }).waitFor();
    await section.getByText('1 member is still connected. To change the App, disconnect GitHub for everyone first.', { exact: true }).waitFor();
    assert.deepEqual(writes.at(-1), { path: '/api/v1/admin/github/app/disconnect', method: 'POST', body: null });
    assert.ok(organizationLoads > loadsBefore, 'Disconnecting reloads the organization’s installations');
    assert.ok(await button('Create your own App').isDisabled());
    await idle();
    await button('Disconnect GitHub for everyone').click();
    await confirm.getByRole('button', { name: 'Disconnect GitHub for everyone', exact: true }).click();
    await section.getByText('GitHub is disconnected for everyone.', { exact: true }).waitFor();
    assert.equal(await button('Disconnect GitHub for everyone').count(), 0);

    // Nothing is connected: create an App, or use one the team has.
    await button('Create your own App').click();
    await page.getByRole('form', { name: 'Create your own App' }).getByText('The App is public so that every member can connect', { exact: false }).waitFor();
    await button('Use an existing App').click();
    await form.getByText(callbackUrl, { exact: true }).waitFor();
    await fill('acme-studio');
    await form.getByRole('button', { name: 'Use this App', exact: true }).click();
    await section.getByText('Your own App is in use. Install it on GitHub, then connect its installations. Every member must connect GitHub again.', { exact: true }).waitFor();
    assert.deepEqual(writes.at(-1), { path: '/api/v1/admin/github/app', method: 'PUT', body: { appId: 42, clientId: 'Iv1.fixture', slug: 'acme-studio', privateKey: key, clientSecret: 'fixture-secret' } });
    await section.getByText('Your own App', { exact: true }).waitFor();
    assert.equal(await button('Create your own App').count(), 0);

    // GitHub is connected through the tenant's own App: no return, but the same App can be saved with a new key.
    connected = { installations: 1, members: 0 };
    await open();
    await section.getByText('1 installation is still connected. To change the App, disconnect GitHub for everyone first.', { exact: true }).waitFor();
    assert.ok(await button('Return to the Hamster App').isDisabled());
    await button('Use an existing App').click();
    await form.getByText('To save a different App, disconnect GitHub for everyone first.', { exact: false }).waitFor();
    await fill();
    await form.getByRole('button', { name: 'Save App', exact: true }).click();
    await section.getByText('Your own App is saved. Installations and member connections stay. If you changed the client secret, every member must reconnect GitHub once.', { exact: true }).waitFor();

    // A sign-in older than five minutes: the page asks to sign in again, in its own words only.
    recent = false;
    await button('Use an existing App').click();
    await fill();
    await form.getByRole('button', { name: 'Save App', exact: true }).click();
    await section.getByText('Sign in again to change the GitHub App.', { exact: true }).waitFor();
    assert.equal(await section.getByText('identity security', { exact: false }).count(), 0);
    recent = true;

    // Nothing is connected: return to the Hamster App.
    connected = { installations: 0, members: 0 };
    await open();
    await button('Return to the Hamster App').click();
    await section.getByRole('region', { name: 'Return to the Hamster App', exact: true }).getByRole('button', { name: 'Return to the Hamster App', exact: true }).click();
    await button('Create your own App').waitFor();
    assert.deepEqual(writes.at(-1), { path: '/api/v1/admin/github/app', method: 'DELETE', body: null });

    // This Studio cannot take its own App (an older sandbox access, or the App in its own settings): show the App by its slug, offer nothing.
    app = { available: false, app: { slug: 'hamster-system', own: null }, callbackUrl };
    connected = { installations: 1, members: 1 };
    await open();
    await section.getByText('hamster-system', { exact: true }).waitFor();
    assert.equal(await section.getByText('Hamster App', { exact: true }).count(), 0);
    assert.equal(await section.getByRole('button').count(), 0);

    // Only installation administrators see the section, and no one else asks for it.
    app = hamster; administrator = false;
    const loads = appLoads;
    await open();
    await page.getByRole('heading', { name: 'Installations', exact: true }).waitFor();
    assert.equal(await section.count(), 0);
    assert.equal(appLoads, loads);
    administrator = true;

    // GitHub returns with an error: Integrations opens with the message, and the address bar drops the code.
    // GitHub creates the App only when its code is exchanged, so an expired setup left none to delete.
    await page.goto(`${base}?githubAppError=expired`);
    await section.getByText('That App setup expired. To start again, select Create your own App.', { exact: true }).waitFor();
    await page.goto(`${base}?githubAppError=refused`);
    await section.getByText('GitHub did not accept the new App. If your GitHub App settings list a new App, delete it. Then select Create your own App.', { exact: true }).waitFor();
    assert.match(page.url(), /#settings\/integrations$/);
    assert.equal(new URL(page.url()).search, '');

    // GitHub returns with the new App: it is in use.
    app = own; connected = { installations: 0, members: 0 };
    await page.goto(`${base}?githubApp=created`);
    await section.getByText('Your own App is in use.', { exact: false }).waitFor();
    await section.getByText('Your own App', { exact: true }).waitFor();
    assert.deepEqual(errors, []);
  } finally {
    await page.close();
  }
}

try {
  for (const theme of ['light', 'dark']) await run(theme);
  console.log('GitHub App section: the App changes only while nothing is connected, disconnecting for everyone, own App actions, signing in again, older sandbox access, administrators only and GitHub’s return passed in light and dark.');
} finally {
  await browser.close();
  await server.close();
}
