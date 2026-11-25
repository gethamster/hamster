import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { toastWith } from './toasts.mjs';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
let connections = { networks: [], builds: [] };
const writes = [];
let selected = [];
let readFailure;
let writeFailure;
let holdRead;
let savedReadFailure = false;
await page.route('**/api/**', route => reply(route, []));
await page.route('**/auth/session', route => reply(route, {
  user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true,
  organizations: [{ id: 'org-1', name: 'Example', canManageOrganization: true }],
  projects: [{ id: 'project-1', orgId: 'org-1', name: 'Build project', canManageAccess: true }],
}));
await page.route('**/api/v1/infrastructure/*', async route => {
  const kind = new URL(route.request().url()).pathname.split('/').at(-1);
  if (route.request().method() === 'POST') {
    const input = route.request().postDataJSON();
    writes.push({ kind, ...input });
    if (writeFailure) return reply(route, { error: writeFailure.error }, writeFailure.code);
    const connection = { id: input.operationId, name: input.name, configuration: input.configuration, state: 'active', revision: 1 };
    connections = { ...connections, [kind]: [...connections[kind].filter(item => item.id !== connection.id), connection] };
    if (savedReadFailure) readFailure = { code: 503, error: 'Connections could not be loaded.' };
    return reply(route, connection);
  }
  if (holdRead) await holdRead;
  return readFailure ? reply(route, { error: readFailure.error }, readFailure.code) : reply(route, { connections: connections[kind] });
});
await page.route('**/api/v1/infrastructure/builds/*', route => {
  const input = route.request().postDataJSON();
  const id = new URL(route.request().url()).pathname.split('/').at(-1);
  connections = { ...connections, builds: connections.builds.map(row => row.id === id ? { ...row, configuration: { ...row.configuration, concurrency: input.concurrency, platforms: input.platforms }, revision: row.revision + 1 } : row) };
  return reply(route, {});
});
await page.route('**/api/v1/infrastructure/networks/*/revoke', route => {
  connections = { ...connections, networks: [] };
  return reply(route, {});
});
await page.route('**/api/v1/organizations/org/projects/project/build-connection', route => {
  if (route.request().method() === 'PUT') selected = route.request().postDataJSON().connectionIds;
  return reply(route, { connectionId: selected[0] ?? null, connectionIds: selected, connections: [{ id: 'builder', name: 'Mac builder', state: 'active' }] });
});
const open = name => page.goto(`${server.resolvedUrls.local[0]}#settings/${name}`);
async function capture(name) {
  const destination = process.env.SETTINGS_INFRA_SCREENSHOTS;
  if (!destination) return;
  await mkdir(destination, { recursive: true });
  for (const [width, theme] of [[1280, 'light'], [1280, 'dark'], [390, 'dark']]) {
    await page.setViewportSize({ width, height: 1000 });
    await page.evaluate(async theme => {
      const { setAppearance } = await import('/src/appearance.mjs');
      setAppearance(theme, window, document);
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    }, theme);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, `${name} fits ${width}px`);
    await page.screenshot({ animations: 'disabled', path: `${destination}/${name}-${width}-${theme}.png` });
  }
  await page.setViewportSize({ width: 1280, height: 1000 });
}
try {
  let release;
  holdRead = new Promise(resolve => { release = resolve; });
  await open('networks');
  await page.getByRole('status').getByText('Loading networks…', { exact: true }).waitFor();
  assert.equal(await page.getByRole('button', { name: 'Add network', exact: true }).isDisabled(), true);
  readFailure = { code: 503, error: 'Networks are temporarily unavailable.' };
  release(); holdRead = undefined;
  await page.getByRole('alert').filter({ hasText: readFailure.error }).waitFor();
  readFailure = undefined;
  await page.getByRole('button', { name: 'Try again', exact: true }).click();
  await page.getByText('No networks connected', { exact: true }).waitFor();
  await capture('networks-empty');
  await page.getByRole('button', { name: 'Add network', exact: true }).click();
  const form = page.getByRole('form', { name: 'Add network', exact: true });
  await form.getByLabel('Name', { exact: true }).fill('Build network');
  await form.getByLabel('Address', { exact: true }).fill('tcFixture');
  await form.getByLabel('Client key', { exact: true }).fill('{bad');
  await form.getByRole('button', { name: 'Save', exact: true }).click();
  await form.getByRole('alert').filter({ hasText: 'Enter the saved client key as JSON.' }).waitFor();
  assert.equal(writes.length, 0, 'Malformed credentials do not leave the form');
  await form.getByLabel('Client key', { exact: true }).fill('{"fixture":"client"}');
  await capture('network-form');
  writeFailure = { code: 503, error: 'The connection outcome is not known. Try again.' };
  await form.getByRole('button', { name: 'Save', exact: true }).click();
  await form.getByRole('alert').filter({ hasText: writeFailure.error }).waitFor();
  assert.equal(await toastWith(page, writeFailure.error).count(), 0, 'An uncertain mutation stays inline');
  writeFailure = undefined; savedReadFailure = true;
  await form.getByRole('button', { name: 'Save', exact: true }).click();
  await form.waitFor({ state: 'detached' });
  await toastWith(page, 'Changes saved, but the latest networks could not be loaded. Refresh the page.').waitFor();
  assert.equal(writes[0].operationId, writes[1].operationId, 'Retry preserves the uncertain operation identity');
  assert.deepEqual(writes[1].configuration, {});
  assert.deepEqual(writes[1].secrets, { address: 'tcFixture', client_key: { fixture: 'client' } });
  readFailure = undefined; savedReadFailure = false;
  await open('build-providers');
  await page.getByText('No build providers connected', { exact: true }).waitFor();
  await page.getByRole('button', { name: 'Add provider', exact: true }).click();
  const buildForm = page.getByRole('form', { name: 'Add build provider', exact: true });
  await buildForm.getByLabel('Name', { exact: true }).fill('Linux builder');
  await buildForm.getByRole('combobox', { name: 'Network', exact: true }).click();
  await page.getByRole('option', { name: 'Build network', exact: true }).click();
  await buildForm.getByRole('checkbox', { name: 'Build project', exact: true }).check();
  await buildForm.getByRole('button', { name: 'Save', exact: true }).click();
  await page.getByText('Linux builder', { exact: true }).waitFor();
  assert.deepEqual(writes.at(-1).configuration, { network: connections.networks[0].id, concurrency: 1, platforms: ['linux/amd64'], daggerPort: 2345 });
  assert.deepEqual(writes.at(-1).projects, ['project-1']);
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  const capacity = page.getByRole('form', { name: 'Settings for Linux builder', exact: true });
  await capacity.getByLabel('Concurrent jobs', { exact: true }).fill('3');
  await capacity.getByRole('checkbox', { name: 'linux/arm64', exact: true }).check();
  await capacity.getByRole('button', { name: 'Save', exact: true }).click();
  await capacity.waitFor({ state: 'detached' });
  assert.equal(connections.builds[0].configuration.concurrency, 3);
  await page.getByRole('button', { name: 'Add provider', exact: true }).click();
  await buildForm.getByRole('checkbox', { name: 'Compile macOS ARM64 artifacts over SSH', exact: true }).check();
  assert.equal(await buildForm.getByLabel('SSH port', { exact: true }).inputValue(), '22');
  await capture('build-native-form');
  await buildForm.getByRole('button', { name: 'Cancel', exact: true }).click();
  connections = { ...connections, builds: [...connections.builds, ...['pending', 'error', 'revoking'].map(state => ({ id: state, name: `${state} builder`, configuration: {}, state, revision: 1 }))] };
  await page.reload();
  for (const label of ['Connected', 'Connecting…', 'Connection failed', 'Disconnecting…']) await page.getByText(label, { exact: true }).waitFor();
  await capture('build-connection-states');
  await open('networks');
  await page.getByText('Build network', { exact: true }).waitFor();
  await page.getByRole('button', { name: 'Disconnect', exact: true }).click();
  const confirmation = page.getByRole('region', { name: 'Disconnect Build network', exact: true });
  await confirmation.getByRole('button', { name: 'Cancel', exact: true }).waitFor();
  await capture('network-disconnect');
  await confirmation.getByRole('button', { name: 'Disconnect', exact: true }).click();
  await page.getByText('No networks connected', { exact: true }).waitFor();
  readFailure = { code: 403, error: 'You no longer have access to infrastructure.' };
  await page.reload();
  await page.getByRole('alert').filter({ hasText: readFailure.error }).waitFor();
  assert.equal(await page.getByRole('button', { name: 'Add network', exact: true }).count(), 0, 'Refusal replaces controls');
  assert.equal(await page.getByRole('button', { name: 'Try again', exact: true }).count(), 0);
  readFailure = undefined;
  connections = { ...connections, networks: [] };
  await open('build-providers');
  await page.getByText('Connect a network before adding a build provider', { exact: true }).waitFor();
  assert.equal(await page.getByRole('button', { name: 'Add provider', exact: true }).isDisabled(), true);
  await capture('build-missing-network');
  await page.goto(`${server.resolvedUrls.local[0]}tests/infrastructure.html`);
  await page.getByRole('combobox', { name: 'Add build provider', exact: true }).click();
  await page.getByRole('option', { name: 'Mac builder', exact: true }).click();
  await page.getByRole('button', { name: 'Remove Mac builder', exact: true }).waitFor();
  assert.deepEqual(selected, ['builder']);
  await page.getByRole('button', { name: 'Remove Mac builder', exact: true }).click();
  await page.getByRole('button', { name: 'Remove Mac builder', exact: true }).waitFor({ state: 'detached' });
  assert.deepEqual(selected, []);
  assert.deepEqual(errors, []);
  console.log('PASS infrastructure loading/retry/refusal, empty/form states, uncertain identity, saved-but-stale feedback, creation payloads, capacity edit, native fields, connection health, missing network, and ordered provider selection.');
} finally {
  await browser.close();
  await server.close();
}
