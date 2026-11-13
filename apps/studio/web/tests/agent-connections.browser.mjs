// UI fixtures only: Settings → Agents (list poll, row actions, webhook) and a conversation's connection requests.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
page.setDefaultTimeout(15000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
const toastWith = text => page.locator('[data-sonner-toaster] [data-sonner-toast]').filter({ hasText: text });
const alertWith = text => page.getByRole('alert').filter({ hasText: text });
async function until(check, timeout = 25000) {
  const end = Date.now() + timeout;
  while (!check()) {
    if (Date.now() > end) throw new Error('Timed out waiting for the fixture.');
    await new Promise(resolve => setTimeout(resolve, 100));
  }
}
// Lets the response of the request just counted reach the screen.
const settle = () => page.waitForTimeout(500);

const connection = {
  id: 'agent-1', clientId: 'other', label: 'Fixture agent', orgId: 'org-1', projectId: 'project-1', projectName: 'Example project', alsoProjects: [],
  createdAt: '2026-11-01T00:00:00Z', expiresAt: '2026-12-01T00:00:00Z', lastUsedAt: null, status: 'connected',
};
const listed = { connections: [connection], mcpUrl: 'https://studio.example.test/mcp', oauthClients: [] };
let list = { status: 500, body: { error: 'Fixture list failure' } };
let listReads = 0;
let webhookSave = { status: 400, body: { error: 'The receiver refused the test event.' } };

await page.route('**/api/**', route => reply(route, []));
await page.route('**/auth/session', route => reply(route, {
  user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true,
  organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }],
  projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project', canManageAccess: true }],
}));
await page.route('**/api/v1/agent-connections', route => { listReads++; return reply(route, list.body, list.status); });
await page.route('**/api/v1/agent-connections/agent-1', route => route.request().method() === 'DELETE' ? reply(route, { error: 'Fixture revoke failure' }, 409) : reply(route, {}));
await page.route('**/api/v1/agent-connections/agent-1/webhook', route => route.request().method() === 'PUT' ? reply(route, webhookSave.body, webhookSave.status) : reply(route, { webhook: null }));

let outbound = { status: 200, body: { requests: [{ id: 'out-1', label: 'Example service', credentialOwnerId: 'owner', state: 'verified', verified: true, challengeUrl: '/api/v1/outbound-connections/out-1/challenge' }] } };
let outboundReads = 0;
await page.route('**/api/v1/conversations/conversation-1/outbound-connections', route => { outboundReads++; return reply(route, outbound.body, outbound.status); });
await page.route('**/api/v1/outbound-connections/out-1/challenge', route => reply(route, { error: 'Fixture revoke refused' }, 409));

try {
  // A first load that fails shows its reason in place of the list, with Try again.
  await page.goto(`${server.resolvedUrls.local[0]}#settings/agents`);
  const agents = page.locator('section[aria-label="Agent connections"]');
  await agents.getByRole('alert').filter({ hasText: 'Fixture list failure' }).waitFor();
  assert.equal(await toastWith('Fixture list failure').count(), 0, 'A failed first load stays in place, not in a toast.');
  list = { status: 200, body: listed };
  await agents.getByRole('button', { name: 'Try again', exact: true }).click();
  const row = agents.getByText('Fixture agent', { exact: true });
  await row.waitFor();
  assert.equal(await alertWith('Fixture list failure').count(), 0);

  // A failed row action toasts and leaves no inline alert.
  await agents.getByRole('button', { name: 'Revoke', exact: true }).click();
  await page.getByRole('region', { name: 'Revoke Fixture agent', exact: true }).getByRole('button', { name: 'Revoke access', exact: true }).click();
  await toastWith('Couldn\'t revoke Fixture agent: Fixture revoke failure').waitFor();
  assert.equal(await alertWith('Fixture revoke failure').count(), 0, 'A failed revoke leaves no inline alert.');
  await page.getByRole('region', { name: 'Revoke Fixture agent', exact: true }).getByRole('button', { name: 'Cancel', exact: true }).click();

  // The webhook's Test and save toasts its failure, then its success.
  await agents.getByRole('button', { name: 'Webhook', exact: true }).click();
  const webhook = page.getByRole('group', { name: 'Event webhook', exact: true });
  await webhook.getByLabel('Webhook URL', { exact: true }).fill('https://hooks.example.test/studio');
  await webhook.getByRole('button', { name: 'Test and save', exact: true }).click();
  await toastWith('The receiver refused the test event.').waitFor();
  assert.equal(await alertWith('The receiver refused the test event.').count(), 0, 'A failed webhook save leaves no inline alert.');
  webhookSave = { status: 200, body: { webhook: { host: 'hooks.example.test', authorization: false, events: ['thread.updated'], lastDeliveryAt: null, lastDeliveryError: null } } };
  await webhook.getByRole('button', { name: 'Test and save', exact: true }).click();
  await toastWith('Test event accepted by hooks.example.test. Studio will send events here.').waitFor();
  assert.equal(await webhook.getByText('Test event accepted by', { exact: false }).count(), 0, 'The accepted test event is said once, in the toast.');
  await webhook.getByRole('button', { name: 'Close', exact: true }).click();

  // A poll that fails while the list is on screen shows nothing and keeps the list.
  list = { status: 500, body: { error: 'Fixture poll failure' } };
  let before = listReads;
  await until(() => listReads > before);
  await settle();
  assert.equal(await row.isVisible(), true, 'A failed poll keeps the last good list.');
  assert.equal(await alertWith('Fixture poll failure').count(), 0, 'A failed poll shows no inline message.');
  assert.equal(await toastWith('Fixture poll failure').count(), 0, 'A failed poll never toasts.');

  // A poll that loses access drops the list and shows the refusal in its place.
  list = { status: 403, body: { error: 'You no longer have access to these agent connections.' } };
  await agents.getByRole('alert').filter({ hasText: 'You no longer have access to these agent connections.' }).waitFor({ timeout: 25000 });
  assert.equal(await row.count(), 0, 'A refused poll drops the stale list.');
  assert.equal(await toastWith('You no longer have access').count(), 0, 'A refused poll stays in place, not in a toast.');
  assert.equal(await agents.getByRole('button', { name: 'Try again', exact: true }).count(), 0, 'A refused poll offers no Try again: a retry cannot pass.');

  // Connection requests: a failed revoke toasts; a failed reload keeps the list; a refused reload replaces it.
  await page.goto(`${server.resolvedUrls.local[0]}tests/connection-requests.html`);
  const requests = page.getByRole('list', { name: 'Connection requests', exact: true });
  const service = requests.getByText('Example service', { exact: true });
  await service.waitFor();
  await requests.getByRole('button', { name: 'Revoke', exact: true }).click();
  await page.getByRole('region', { name: 'Revoke Example service', exact: true }).getByRole('button', { name: 'Revoke', exact: true }).click();
  await toastWith('Fixture revoke refused').waitFor();
  assert.equal(await alertWith('Fixture revoke refused').count(), 0, 'A failed revoke leaves no inline alert.');
  await page.getByRole('region', { name: 'Revoke Example service', exact: true }).getByRole('button', { name: 'Cancel', exact: true }).click();

  outbound = { status: 500, body: { error: 'Fixture reload failure' } };
  before = outboundReads;
  await page.getByRole('button', { name: 'Reload fixture', exact: true }).click();
  await until(() => outboundReads > before);
  await settle();
  assert.equal(await service.isVisible(), true, 'A failed reload keeps the listed connections.');
  assert.equal(await alertWith('Fixture reload failure').count(), 0, 'A failed reload shows no inline message.');
  assert.equal(await toastWith('Fixture reload failure').count(), 0, 'A failed reload never toasts.');

  outbound = { status: 403, body: { error: 'You no longer have access to this conversation.' } };
  await page.getByRole('button', { name: 'Reload fixture', exact: true }).click();
  await requests.getByRole('alert').filter({ hasText: 'You no longer have access to this conversation.' }).waitFor();
  assert.equal(await service.count(), 0, 'A refused reload drops the stale connections.');
  assert.equal(await toastWith('You no longer have access').count(), 0, 'A refused reload stays in place, not in a toast.');

  assert.deepEqual(errors, []);
  console.log('PASS Agents settings and connection requests: action failures toast, failed polls keep data, refusals replace the list, first-load failure keeps Try again');
} finally {
  await browser.close();
  await server.close();
}
