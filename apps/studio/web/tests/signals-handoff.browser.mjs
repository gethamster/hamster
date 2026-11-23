import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const reply = (route, json, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(json) });
const connection = { id: 'connection-1', label: 'Incidents', projectId: 'project-1', alsoProjects: [], status: 'connected', expiresAt: '2026-12-21T00:00:00Z' };
const on = { on: true, operator: false, canManage: true, active: true, stopped: null, startWork: false, canStartWork: true, turnedOnBy: { id: 'user-1', name: 'Member', at: '2026-11-22T00:00:00Z' }, connection };
const other = { id: 'user-2', name: 'Other', at: '2026-11-22T00:00:00Z' };

// The incident hand-off section of Settings > Telemetry, with the hand-off the server reports.
async function open(handoff, canManageAccess = true) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
  page.setDefaultTimeout(10000);
  const errors = [];
  const sent = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.route('**/auth/session', route => reply(route, {
    user: { id: 'user-1', name: 'Member' }, csrfToken: 'fixture', organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: false }],
    projects: [{ id: 'project-1', orgId: 'org-1', name: 'First project', backendProjectId: null, telemetryConfigured: true, canManageAccess }],
  }));
  await page.route('**/api/**', route => reply(route, []));
  await page.route('**/api/v1/agent-connections', route => reply(route, { connections: [connection, { ...connection, id: 'connection-2', label: 'Elsewhere', projectId: 'project-2' }] }));
  await page.route('**/api/v1/organizations/org-1/projects/project-1/telemetry**', route => reply(route, { items: [], endpoint: 'https://otel.example.test', grpc_endpoint: 'https://otel-grpc.example.test' }));
  await page.route('**/api/v1/organizations/org-1/projects/project-1/telemetry/handoff', route => {
    const method = route.request().method();
    sent.push({ method, body: route.request().postData() });
    if (method === 'PUT') return reply(route, on);
    if (method === 'DELETE') return reply(route, { on: false, canManage: true });
    return reply(route, handoff);
  });
  await page.route('**/api/v1/organizations/org-1/projects/project-1/telemetry/handoff/start-work', route => {
    const body = JSON.parse(route.request().postData());
    sent.push({ method: 'PUT start-work', body });
    return reply(route, { ...on, startWork: body.on });
  });
  await page.goto(`${server.resolvedUrls.local[0]}tests/project-variables.html`);
  await page.getByRole('button', { name: 'Telemetry', exact: true }).click();
  return { page, errors, sent, section: page.getByRole('region', { name: 'Incident hand-off', exact: true }) };
}
try {
  // The hand-off is one row named for itself: its state, who turned it on and its controls, with the picker opened from it.
  const off = await open({ on: false, canManage: true });
  await off.section.getByText('New incidents wait on the Signals page until a member starts work.', { exact: true }).waitFor();
  assert.equal(await off.section.getByText('State', { exact: true }).count(), 0, 'No row names nothing but a state');
  assert.equal(await off.section.getByRole('combobox', { name: 'Agent connection' }).count(), 0, 'The picker opens from the row');
  await off.section.getByRole('button', { name: 'Turn on', exact: true }).click();
  await off.section.getByRole('combobox', { name: 'Agent connection' }).click();
  assert.equal(await off.page.getByRole('option', { name: 'Elsewhere' }).count(), 0, 'Only connections that reach this project are offered');
  await off.page.getByRole('option', { name: 'Incidents' }).click();
  await off.section.getByRole('button', { name: 'Turn on', exact: true }).click();
  await off.section.getByText(/^Running as you until your Incidents connection expires on December/).waitFor();
  assert.equal(await off.section.getByRole('combobox', { name: 'Agent connection' }).count(), 0, 'The picker closes once the hand-off is on');
  assert.deepEqual(off.sent.filter(request => request.method === 'PUT').map(request => JSON.parse(request.body)), [{ connectionId: 'connection-1' }]);
  await off.section.getByRole('button', { name: 'Turn incident hand-off off', exact: true }).click();
  await off.section.getByText('New incidents wait on the Signals page until a member starts work.', { exact: true }).waitFor();
  assert.deepEqual(off.errors, []);
  await off.page.close();

  const changing = await open(on);
  await changing.section.getByRole('button', { name: 'Change connection', exact: true }).click();
  await changing.section.getByRole('button', { name: 'Cancel', exact: true }).click();
  assert.equal(await changing.section.getByRole('combobox', { name: 'Agent connection' }).count(), 0, 'Cancel closes the picker');
  await changing.section.getByRole('button', { name: 'Change connection', exact: true }).click();
  await changing.section.getByRole('combobox', { name: 'Agent connection' }).click();
  await changing.page.getByRole('option', { name: 'Incidents' }).click();
  await changing.section.getByRole('button', { name: 'Use this connection', exact: true }).click();
  await changing.section.getByRole('button', { name: 'Change connection', exact: true }).waitFor();
  assert.deepEqual(changing.sent.filter(request => request.method === 'PUT').map(request => JSON.parse(request.body)), [{ connectionId: 'connection-1' }]);
  assert.deepEqual(changing.errors, []);
  await changing.page.close();

  const starting = await open({ ...on, startWork: false });
  await starting.section.getByText('Incidents wait for a member to start work.', { exact: true }).waitFor();
  await starting.section.getByRole('button', { name: 'Turn Start work on', exact: true }).click();
  await starting.section.getByText(/^When Chief recommends work .* as you, with your edit and approve permission\./).waitFor();
  await starting.section.getByRole('button', { name: 'Turn Start work off', exact: true }).click();
  await starting.section.getByText('Incidents wait for a member to start work.', { exact: true }).waitFor();
  assert.deepEqual(starting.sent.filter(request => request.method === 'PUT start-work').map(request => request.body), [{ on: true }, { on: false }]);
  assert.deepEqual(starting.errors, []);
  await starting.page.close();

  const another = await open({ ...on, canStartWork: false });
  await another.section.getByText('Incidents wait for a member to start work.', { exact: true }).waitFor();
  assert.equal(await another.section.getByRole('button', { name: /Start work/ }).count(), 0, "Only the hand-off's own member changes Start work");
  await another.page.close();

  const operator = await open({ on: true, operator: true, canManage: false, active: true, stopped: null });
  await operator.section.getByText('Running, managed by this installation.', { exact: true }).waitFor();
  assert.equal(await operator.section.getByRole('button').count(), 0, "The operator's hand-off has no controls");
  await operator.page.close();

  // A hand-off that cannot run says so, and why, instead of reading as running.
  for (const [handoff, why] of [
    [{ ...on, active: false, stopped: 'signals' }, /^Stopped: Signals cannot be read for this project\.$/],
    [{ on: true, operator: true, canManage: false, active: false, stopped: 'signals' }, /^Stopped: Signals cannot be read for this project\.$/],
    [{ on: true, operator: true, canManage: false, active: false, stopped: 'connection' }, /^Stopped: this installation’s agent connection expired or no longer reaches this project\. Ask your instance operator\.$/],
    [{ ...on, active: false, stopped: 'connection' }, /^Stopped: your Incidents connection expired or no longer reaches this project\.$/],
    [{ ...on, turnedOnBy: other, active: false, stopped: 'connection' }, /^Stopped: Other’s Incidents connection expired or no longer reaches this project\.$/],
    [{ ...on, turnedOnBy: other, active: false, stopped: 'connection', connection: { ...connection, label: 'Incidents connection' } }, /^Stopped: Other’s Incidents connection expired/],
  ]) {
    const stopped = await open(handoff);
    await stopped.section.getByText(why).waitFor();
    assert.equal(await stopped.section.getByText(/^Running/).count(), 0, 'A hand-off that cannot run is not shown as running');
    assert.deepEqual(stopped.errors, []);
    await stopped.page.close();
  }

  const reader = await open({ ...on, turnedOnBy: other, canManage: false, canStartWork: false, startWork: true }, false);
  await reader.section.getByText(/^Running as Other until their Incidents connection expires on December/).waitFor();
  await reader.section.getByText(/^When Chief recommends work .* as Other, with their edit and approve permission\./).waitFor();
  assert.equal(await reader.section.getByRole('button').count(), 0, 'A member who does not manage access only reads it');
  await reader.page.close();
  console.log('PASS A member who manages access turns the incident hand-off and its Start work on and off; others only read it.');
} finally {
  await browser.close();
  await server.close();
}
