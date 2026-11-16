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
const connections = { networks: [], builds: [] };
const writes = [];
let selected = null;
await page.route('**/api/**', route => reply(route, []));
await page.route('**/auth/session', route => reply(route, {
  user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true,
  organizations: [{ id: 'org-1', name: 'Example', canManageOrganization: true }],
  projects: [{ id: 'project-1', orgId: 'org-1', name: 'Build project', canManageAccess: true }],
}));
await page.route('**/api/v1/infrastructure/*', route => {
  const kind = new URL(route.request().url()).pathname.split('/').at(-1);
  if (route.request().method() === 'POST') {
    const input = route.request().postDataJSON();
    writes.push({ kind, ...input });
    connections[kind].push({ id: input.operationId, name: input.name, configuration: input.configuration, state: 'active', revision: 1 });
    return reply(route, connections[kind].at(-1));
  }
  return reply(route, { connections: connections[kind] });
});
await page.route('**/api/v1/infrastructure/networks/*/revoke', route => {
  connections.networks.length = 0;
  return reply(route, {});
});
await page.route('**/api/v1/organizations/org/projects/project/build-connection', route => {
  if (route.request().method() === 'PUT') selected = route.request().postDataJSON().connectionId;
  return reply(route, { connectionId: selected, connections: [{ id: 'builder', name: 'Mac builder' }] });
});
try {
  await page.goto(`${server.resolvedUrls.local[0]}#settings/networks`);
  await page.getByRole('button', { name: 'Add network', exact: true }).click();
  await page.getByLabel('Name', { exact: true }).fill('Build network');
  await page.getByLabel('Address', { exact: true }).fill('tcFixture');
  await page.getByLabel('Client key', { exact: true }).fill('{"fixture":"client"}');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await page.getByText('Build network', { exact: true }).waitFor();
  assert.equal(await page.getByLabel('Address', { exact: true }).count(), 0);
  assert.deepEqual(writes[0].configuration, {});
  assert.deepEqual(writes[0].secrets, { address: 'tcFixture', client_key: { fixture: 'client' } });
  for (const name of ['Linux builder', 'Mac builder']) {
    await page.goto(`${server.resolvedUrls.local[0]}#settings/build-providers`);
    await page.getByRole('button', { name: 'Add provider', exact: true }).click();
    await page.getByLabel('Name', { exact: true }).fill(name);
    await page.getByRole('combobox', { name: 'Network', exact: true }).click();
    await page.getByRole('option', { name: 'Build network', exact: true }).click();
    assert.equal(await page.getByLabel('Dagger port', { exact: true }).inputValue(), '2345');
    await page.getByRole('checkbox', { name: 'Build project', exact: true }).check();
    await page.getByRole('button', { name: 'Save', exact: true }).click();
    await page.getByText(name, { exact: true }).waitFor();
    assert.deepEqual(writes.at(-1).configuration, { network: connections.networks[0].id, daggerPort: 2345 });
    assert.deepEqual(writes.at(-1).secrets, {});
    assert.deepEqual(writes.at(-1).projects, ['project-1']);
  }
  await page.getByRole('button', { name: 'Add provider', exact: true }).click();
  await page.getByRole('checkbox', { name: 'Also compile macOS ARM64 artifacts over SSH', exact: true }).check();
  assert.equal(await page.getByLabel('SSH port', { exact: true }).inputValue(), '22');
  for (const label of ['Build account', 'SSH host name', 'Build directory', 'Releases executable', 'Native adapter', 'Native cache directory']) {
    assert.equal(await page.getByLabel(label, { exact: true }).inputValue(), '');
  }
  await page.goto(`${server.resolvedUrls.local[0]}tests/infrastructure.html`);
  await page.getByRole('combobox', { name: 'Build provider', exact: true }).click();
  await page.getByRole('option', { name: 'Mac builder', exact: true }).click();
  await page.waitForFunction(() => document.querySelector('[aria-label="Build provider"]')?.textContent.includes('Mac builder'));
  assert.equal(selected, 'builder');
  await page.getByRole('combobox', { name: 'Build provider', exact: true }).click();
  await page.getByRole('option', { name: 'Installation default', exact: true }).click();
  await page.waitForFunction(() => document.querySelector('[aria-label="Build provider"]')?.textContent.includes('Installation default'));
  assert.equal(selected, null);
  await page.getByRole('button', { name: 'Disconnect', exact: true }).click();
  await page.getByRole('button', { name: 'Disconnect', exact: true }).last().click();
  await page.getByText('No networks connected.', { exact: true }).waitFor();
  assert.deepEqual(errors, []);
  console.log('Network and Linux/Mac Dagger provider settings use the same portable payload. Native paths require explicit input.');
} finally {
  await browser.close();
  await server.close();
}
