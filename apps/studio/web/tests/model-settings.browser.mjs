import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage();
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(body) });
const complete = { defaults: [], connections: [], unusable: [], canManageInstance: false };
let settings = complete;
await page.route('**/api/**', route => reply(route, []));
await page.route('**/api/v1/models/settings', route => reply(route, settings));
await page.route('**/auth/session', route => reply(route, {
  user: { id: 'user-1', name: 'Local test' }, csrfToken: 'fixture',
  organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: false }],
  projects: [], canManageInstance: false,
}));

try {
  const open = () => page.goto(`${server.resolvedUrls.local[0]}#settings/models`);
  for (const field of ['defaults', 'connections', 'unusable', 'canManageInstance']) {
    settings = Object.fromEntries(Object.entries(complete).filter(([key]) => key !== field));
    await open();
    const dialog = page.getByRole('dialog', { name: 'Settings', exact: true });
    await dialog.getByRole('alert').getByText('Model settings are unavailable. Update the Studio server and reload.').waitFor();
    await dialog.getByRole('button', { name: 'Appearance', exact: true }).click();
    await dialog.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
    await dialog.getByRole('button', { name: 'Close settings', exact: true }).click();
    await page.getByRole('heading', { name: 'Threads', exact: true }).waitFor();
  }
  settings = complete;
  await open();
  const dialog = page.getByRole('dialog', { name: 'Settings', exact: true });
  await dialog.getByRole('combobox', { name: 'Default provider', exact: true }).waitFor();
  assert.equal(await dialog.getByRole('alert').count(), 0);
  assert.deepEqual(errors, []);
  console.log('model settings response and dialog recovery checks passed');
} finally {
  await browser.close();
  await server.close();
}
