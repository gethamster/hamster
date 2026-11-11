import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 900, height: 1000 } });
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body, code = 200) => route.fulfill({ status: code, contentType: 'application/json', body: JSON.stringify(body) });
const forbidden = { error: 'You do not have access to this action.' };
const admin = {
  units: [], projects: [{ id: 'project-1', name: 'Foundry' }], groups: [], members: [], audit: [], actions: ['read', 'manage_org'],
  roles: [{ id: 'role-1', name: 'Organization administrator', actions: ['manage_org'], builtin: true }],
  resources: [{ id: 'org-1', name: 'Acme', kind: 'organization' }, { id: 'project-1', name: 'Foundry', kind: 'project', projectId: 'project-1' }],
};
let overview = route => reply(route, forbidden, 403);
let access = route => reply(route, forbidden, 403);
await page.route('**/auth/session', route => reply(route, {
  user: { id: 'user-1', name: 'Member', email: null }, csrfToken: 'csrf', organizations: [{ id: 'org-1', name: 'Acme' }], projects: [],
}));
await page.route('**/api/v1/admin/organizations/org-1', route => overview(route));
await page.route('**/api/v1/admin/organizations/org-1/resources/*/access', route => access(route));
const open = async name => page.goto(`${server.resolvedUrls.local[0]}tests/organization-admin.html?page=${name}`);
const tryAgain = () => page.getByRole('button', { name: 'Try again' });

try {
  await open('roles');
  await page.getByRole('alert').getByText(forbidden.error).waitFor();
  assert.equal(await tryAgain().count(), 0, 'A permission error cannot be retried');

  overview = route => reply(route, { error: "Studio can't reach the server right now." }, 503);
  await open('roles');
  await tryAgain().waitFor();
  overview = route => reply(route, admin);
  await tryAgain().click();
  await page.getByText('Organization administrator').waitFor();
  assert.equal(await page.getByRole('alert').count(), 0);

  await open('access');
  assert.equal(await page.getByRole('combobox', { name: 'Resource' }).count(), 0, 'Access is managed on the current project only');
  await page.getByRole('alert').getByText(forbidden.error).waitFor();
  assert.equal(await tryAgain().count(), 0, 'A permission error on the project cannot be retried');

  assert.deepEqual(errors, []);
  console.log('organization admin retry checks passed');
} finally {
  await browser.close();
  await server.close();
}
