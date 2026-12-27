import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
const projects = [{ id: 'project-1', orgId: 'org-1', name: 'First project' }, { id: 'project-2', orgId: 'org-1', name: 'Second project', platform: true }];
let data = { projects, destinations: [], agents: [{ id: 'agent-1', label: 'Operations bot', projectIds: ['project-1'], webhookHost: 'grok.example.com' }], items: [] };
let rejectSave = false;
let refuseRead = false;
const requests = [];
const destinationRequests = [];
let testSent = false;
await page.route('**/auth/session', route => reply(route, { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects }));
await page.route('**/api/v1/alerts**', route => {
  const method = route.request().method();
  if (method === 'GET') return refuseRead ? reply(route, { error: 'You no longer have access to alerts.' }, 403) : reply(route, data);
  if (method === 'DELETE') { data = { ...data, items: [] }; return route.fulfill({ status: 204 }); }
  const input = route.request().postDataJSON();
  requests.push(input);
  if (rejectSave) return reply(route, { error: 'Choose another alert name.' }, 422);
  if (method === 'POST') assert.match(input.operationId, /^[a-f0-9-]{36}$/);
  const { operationId, ...fields } = input;
  const rule = { ...fields, id: 'alert-1', lastEvaluatedAt: '2026-11-15T20:00:00Z', lastValue: 53, lastDeliveryAt: null, lastDeliveryError: null, deliveryPending: true };
  data = { ...data, items: [rule] };
  return reply(route, rule);
});
await page.route('**/api/v1/alert-destinations**', route => {
  if (route.request().url().endsWith('/test')) { testSent = true; return reply(route, { delivered: true }); }
  if (route.request().method() === 'DELETE') { data = { ...data, destinations: [] }; return route.fulfill({ status: 204 }); }
  const input = route.request().postDataJSON();
  destinationRequests.push(input);
  const destination = { id: input.id, name: input.name, host: new URL(input.url).host, authConfigured: true };
  data = { ...data, destinations: [destination] };
  return reply(route, destination);
});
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
  const open = () => page.goto(`${server.resolvedUrls.local[0]}tests/alerts.html`);
  await open();
  await page.getByRole('heading', { name: 'Alerts', exact: true }).waitFor();
  await page.getByText('No alerts configured', { exact: true }).waitFor();
  await capture('alerts-empty');
  await page.getByRole('button', { name: 'Add alert', exact: true }).click();
  const form = page.getByRole('form', { name: 'New alert' });
  await form.getByLabel('Name', { exact: true }).fill('Stuck locks');
  for (const field of ['Environment', 'Service']) {
    const input = form.getByLabel(field, { exact: true });
    const before = await input.inputValue();
    for (const [value, works] of [['Checkout API', false], ['checkout-api', true]]) {
      await input.fill(value);
      assert.equal(await input.evaluate(element => element.checkValidity()), works, `${field} ${value}`);
    }
    await input.fill(before);
  }
  await form.getByLabel('Service', { exact: true }).fill('tenant-manager');
  await form.getByLabel('Exact message', { exact: true }).fill('mutation lock retained');
  await form.getByLabel('Lookback (minutes)', { exact: true }).fill('60');
  await capture('alert-form');
  const platformOnly = form.getByText('Alert rules in this project count platform records only. Failures of added applications open incidents.', { exact: true });
  assert.equal(await platformOnly.count(), 0, 'An ordinary project counts what its applications send');
  await form.getByRole('combobox', { name: 'Project', exact: true }).click();
  await page.getByRole('option', { name: 'Second project', exact: true }).click();
  await platformOnly.waitFor();
  await capture('alert-form-platform');
  await form.getByRole('combobox', { name: 'Project', exact: true }).click();
  await page.getByRole('option', { name: 'First project', exact: true }).click();
  await platformOnly.waitFor({ state: 'detached' });
  rejectSave = true;
  await form.getByRole('button', { name: 'Save', exact: true }).click();
  await form.getByRole('alert').filter({ hasText: 'Choose another alert name.' }).waitFor();
  const rejectedKey = requests.at(-1).operationId;
  await form.getByLabel('Name', { exact: true }).fill('Lock recovery');
  rejectSave = false;
  await form.getByRole('button', { name: 'Save', exact: true }).click();
  await page.getByText('Lock recovery', { exact: true }).waitFor();
  assert.notEqual(requests.at(-1).operationId, rejectedKey);
  assert.equal(requests.at(-1).windowSeconds, 3600);
  await page.getByText('Send to Operations bot', { exact: true }).waitFor();
  await page.getByText('Delivery pending', { exact: true }).waitFor();
  data = { ...data, items: [{ ...data.items[0], lastDeliveryError: 'The webhook answered with a client error status.' }] };
  await page.reload();
  await page.getByText('Delivery pending · last problem: The webhook answered with a client error status.', { exact: true }).waitFor();
  await capture('alert-delivery-failing');
  const waiting = data.items[0];
  for (const [state, says] of [
    [{ deliveryPending: false }, 'The webhook answered with a client error status.'],
    [{ deliveryPending: false, lastDeliveryError: null }, 'No notifications yet'],
  ]) {
    data = { ...data, items: [{ ...waiting, ...state }] };
    await page.reload();
    await page.getByText(says, { exact: true }).waitFor();
    assert.equal(await page.getByText('Delivery pending', { exact: false }).count(), 0, says);
  }
  data = { ...data, items: [waiting] };
  await page.reload();
  await page.getByRole('button', { name: 'Pause', exact: true }).click();
  await page.getByRole('button', { name: 'Enable', exact: true }).waitFor();
  assert.equal(data.items[0].enabled, false);
  await page.getByRole('button', { name: 'Edit', exact: true }).click();
  const edit = page.getByRole('form', { name: 'Edit Lock recovery' });
  const clientCallsHint = edit.getByText('Includes calls this service makes.', { exact: true });
  assert.equal(await clientCallsHint.count(), 0);
  await edit.getByRole('combobox', { name: 'Condition', exact: true }).click();
  await page.getByRole('option', { name: 'HTTP status count', exact: true }).click();
  await clientCallsHint.waitFor();
  await edit.getByLabel('HTTP status', { exact: true }).fill('423');
  await edit.getByLabel('Count above', { exact: true }).fill('50');
  await edit.getByLabel('Sustained for (minutes)', { exact: true }).fill('10');
  await edit.getByRole('button', { name: 'Save', exact: true }).click();
  await page.getByText('HTTP 423 above 50 in 60 minutes for 10 minutes', { exact: true }).waitFor();
  assert.equal(requests.at(-1).durationSeconds, 600);
  assert.equal(requests.at(-1).message, undefined);
  await page.getByRole('button', { name: 'Delete', exact: true }).click();
  const confirm = page.getByRole('region', { name: 'Delete Lock recovery', exact: true });
  assert.equal(await confirm.getByRole('button', { name: 'Cancel', exact: true }).evaluate(element => element === document.activeElement), true);
  await confirm.getByRole('button', { name: 'Delete', exact: true }).click();
  await page.getByText('No alerts configured', { exact: true }).waitFor();
  await page.getByRole('button', { name: 'Add alert', exact: true }).click();
  await page.getByRole('form', { name: 'New alert' }).getByRole('combobox', { name: 'Project', exact: true }).click();
  await page.getByRole('option', { name: 'Second project', exact: true }).click();
  await page.getByText('No notification destination for this project', { exact: true }).waitFor();
  assert.equal(await page.getByRole('button', { name: 'Save', exact: true }).isDisabled(), true);
  await page.setViewportSize({ width: 390, height: 844 });
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  if (process.env.ALERTS_SCREENSHOT) await page.screenshot({ path: process.env.ALERTS_SCREENSHOT });
  await page.getByRole('form', { name: 'New alert' }).getByRole('button', { name: 'Cancel', exact: true }).click();
  await page.getByRole('button', { name: 'Add API destination', exact: true }).click();
  const destinationForm = page.getByRole('form', { name: 'New API destination' });
  await destinationForm.getByLabel('Name', { exact: true }).fill('My bot');
  await destinationForm.getByLabel('Webhook URL', { exact: true }).fill('https://bots.example.com/notify');
  await destinationForm.getByLabel('Token', { exact: true }).fill('private-bot-key');
  await destinationForm.getByLabel('Request body (optional JSON)', { exact: true }).fill('{bad');
  await destinationForm.getByRole('button', { name: 'Save destination', exact: true }).click();
  await destinationForm.getByRole('alert').filter({ hasText: 'Enter a JSON request body.' }).waitFor();
  await destinationForm.getByLabel('Request body (optional JSON)', { exact: true }).fill(JSON.stringify({text:'{{summary}}'}));
  await destinationForm.getByRole('button', { name: 'Save destination', exact: true }).click();
  await page.getByText('My bot', { exact: true }).waitFor();
  assert.equal(destinationRequests[0].headers.Authorization, 'Bearer private-bot-key');
  assert.deepEqual(destinationRequests[0].bodyTemplate, { text: '{{summary}}' });
  assert.equal(await page.getByText('private-bot-key', { exact: false }).count(), 0);
  await page.getByRole('button', { name: 'Test', exact: true }).click();
  await page.getByText('Test notification accepted.', { exact: true }).waitFor();
  assert.equal(testSent, true);
  await page.getByRole('button', { name: 'Add alert', exact: true }).click();
  const customAlert = page.getByRole('form', { name: 'New alert' });
  await customAlert.getByLabel('Name', { exact: true }).fill('Bot alert');
  await customAlert.getByLabel('Service', { exact: true }).fill('studio');
  await customAlert.getByLabel('Exact message', { exact: true }).fill('failure');
  await customAlert.getByRole('combobox', { name: 'Send to', exact: true }).click();
  await page.getByRole('option', { name: 'My bot · bots.example.com', exact: true }).click();
  await customAlert.getByRole('button', { name: 'Save', exact: true }).click();
  await page.locator('.list-row-title').filter({ hasText: /^Bot alert$/ }).waitFor();
  assert.equal(requests.at(-1).agentId, null);
  assert.equal(requests.at(-1).destinationId, destinationRequests[0].id);
  const assignedAlerts = page.getByRole('list', { name: 'Alerts sent to My bot', exact: true });
  await assignedAlerts.getByRole('button', { name: 'Edit alert Bot alert', exact: true }).waitFor();
  await page.getByText('Send to My bot', { exact: true }).waitFor();
  if (process.env.ALERTS_SCREENSHOT) await page.screenshot({ path: process.env.ALERTS_SCREENSHOT.replace('.png', '-assigned.png') });
  await page.getByRole('button', { name: 'Pause', exact: true }).click();
  await assignedAlerts.getByText('Paused', { exact: true }).waitFor();
  await assignedAlerts.getByRole('button', { name: 'Edit alert Bot alert', exact: true }).click();
  const assignedEdit = page.getByRole('form', { name: 'Edit Bot alert' });
  await assignedEdit.getByRole('combobox', { name: 'Send to', exact: true }).click();
  await page.getByRole('option', { name: 'Operations bot · grok.example.com', exact: true }).click();
  await assignedEdit.getByRole('button', { name: 'Save', exact: true }).click();
  await page.getByText('No alerts send here. Choose this destination in an alert’s Send to field.', { exact: true }).waitFor();
  assert.equal(await assignedAlerts.count(), 0);
  await page.getByText('Send to Operations bot', { exact: true }).waitFor();
  await page.getByRole('button', { name: 'Replace', exact: true }).click();
  const replacement = page.getByRole('form', { name: 'Replace My bot' });
  assert.equal(await replacement.getByLabel('Webhook URL', { exact: true }).inputValue(), '');
  assert.equal(await replacement.getByLabel('Token', { exact: true }).inputValue(), '');
  await replacement.getByLabel('Webhook URL', { exact: true }).fill('https://bots.example.com/new');
  await replacement.getByLabel('Token', { exact: true }).fill('replacement-key');
  await replacement.getByRole('button', { name: 'Replace destination', exact: true }).click();
  await page.getByRole('button', { name: 'Replace', exact: true }).waitFor();
  assert.equal(destinationRequests.at(-1).id, destinationRequests[0].id);
  assert.equal(destinationRequests.at(-1).headers.Authorization, 'Bearer replacement-key');
  if (process.env.ALERTS_SCREENSHOT) await page.screenshot({ path: process.env.ALERTS_SCREENSHOT.replace('.png', '-populated.png') });
  refuseRead = true;
  await open();
  await page.getByRole('alert').filter({ hasText: 'You no longer have access to alerts.' }).waitFor();
  assert.equal(await page.getByRole('button', { name: 'Add alert', exact: true }).count(), 0);
  assert.deepEqual(errors, []);
  console.log('Alerts settings create/edit/pause/delete, idempotency, project-agent isolation, refusal and narrow layout passed.');
} finally { await browser.close(); await server.close(); }
