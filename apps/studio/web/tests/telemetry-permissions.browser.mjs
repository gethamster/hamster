import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const reply = (route, json, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(json) });
const credential = { id: 'credential-1', name: 'web', scope: 'product', environment: 'development' };
const endpoints = { endpoint: 'https://otel.example.test', grpc_endpoint: 'https://otel-grpc.example.test' };

// What the server lets each person do: any project member reads the credentials; only manage_access adds or revokes one.
async function open(canManageAccess, items, binding = { backendProjectId: 'backend-1', telemetryConfigured: true }) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
  page.setDefaultTimeout(10000);
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.route('**/auth/session', route => reply(route, {
    user: { id: 'user-1', name: 'Member' }, csrfToken: 'fixture', organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: false }],
    projects: [{ id: 'project-1', orgId: 'org-1', name: 'First project', ...binding, canManageAccess }],
  }));
  await page.route('**/api/**', route => reply(route, []));
  await page.route('**/api/v1/organizations/org-1/projects/project-1/telemetry**', route => reply(route, { items, ...endpoints }));
  await page.route('**/telemetry/handoff', route => reply(route, { on: false, canManage: canManageAccess }));
  await page.goto(`${server.resolvedUrls.local[0]}tests/project-variables.html`);
  await page.getByRole('button', { name: 'Telemetry', exact: true }).click();
  return { page, errors, telemetry: page.getByRole('region', { name: 'Telemetry', exact: true }) };
}
try {
  for (const [who, canManageAccess] of [['A member who manages access', true], ['A member who does not', false]]) {
    const listed = await open(canManageAccess, [credential]);
    await listed.telemetry.getByText('web', { exact: true }).waitFor();
    assert.equal(await listed.telemetry.getByRole('button', { name: 'Add application', exact: true }).count(), canManageAccess ? 1 : 0, `${who}: Add application`);
    assert.equal(await listed.telemetry.getByRole('button', { name: 'Revoke', exact: true }).count(), canManageAccess ? 1 : 0, `${who}: Revoke`);
    const filter = listed.telemetry.locator('header').getByRole('combobox', { name: 'Environment', exact: true });
    await filter.waitFor();
    const protocol = listed.telemetry.getByRole('combobox', { name: 'Protocol', exact: true });
    const inset = await protocol.evaluate(element => element.closest('[data-slot=settings-row], .settings-field').getBoundingClientRect().right - element.getBoundingClientRect().right);
    assert.ok(Math.abs(inset - 16) < 1, `Protocol ends at the card inset: ${inset}`);
    await listed.page.setViewportSize({ width: 390, height: 1000 });
    assert.equal(await listed.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    await filter.waitFor();
    assert.deepEqual(listed.errors, []);
    await listed.page.close();
    const empty = await open(canManageAccess, []);
    await empty.telemetry.getByText('No application credentials', { exact: true }).waitFor();
    assert.equal(await empty.telemetry.getByRole('button', { name: 'Add application', exact: true }).count(), canManageAccess ? 1 : 0, `${who}: Add application when nothing is listed`);
    assert.deepEqual(empty.errors, []);
    await empty.page.close();
  }
  // A hosted project has no repository connection; the instance's Signals still serves it.
  const unconnected = await open(true, [], { backendProjectId: null, telemetryConfigured: true });
  await unconnected.telemetry.getByText('No application credentials', { exact: true }).waitFor();
  assert.equal(await unconnected.telemetry.getByRole('button', { name: 'Add application', exact: true }).count(), 1, 'A project with no repository adds an application');
  assert.deepEqual(unconnected.errors, []);
  await unconnected.page.close();
  const unconfigured = await open(true, [], { backendProjectId: null, telemetryConfigured: false });
  await unconfigured.telemetry.getByText('Not configured', { exact: true }).waitFor();
  assert.equal(await unconfigured.telemetry.getByRole('button', { name: 'Add application', exact: true }).count(), 0, 'Without Signals there is nothing to add');
  await unconfigured.page.close();
  console.log('PASS Telemetry offers Add application and Revoke only to a member who manages access, with or without a repository.');
} finally {
  await browser.close();
  await server.close();
}
