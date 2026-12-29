// UI fixture: Settings → Agents shows what All, Balanced and None send, from the levels the server returns.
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
// Wording that exists only in this fixture, so the page can only have read it from the API.
const levels = [
  { value: 'all', label: 'All', meaning: 'Fixture: everything.' },
  { value: 'balanced', label: 'Balanced', meaning: 'Fixture: what needs you.' },
  { value: 'none', label: 'None', meaning: 'Fixture: nothing.' },
];
let profile = 'balanced';
const connection = () => ({
  id: 'agent-1', clientId: 'other', label: 'Fixture agent', orgId: 'org-1', projectId: 'project-1', projectName: 'Example project', alsoProjects: [],
  createdAt: '2026-11-01T00:00:00Z', expiresAt: '2026-12-01T00:00:00Z', lastUsedAt: null, status: 'connected', profile,
});

try {
  await page.route('**/api/**', route => reply(route, []));
  await page.route('**/auth/session', route => reply(route, {
    user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true,
    organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }],
    projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project', canManageAccess: true }],
  }));
  await page.route('**/api/v1/git-connections', route => reply(route, { connections: [], gitUrl: 'https://studio.example.test/git' }));
  await page.route('**/api/v1/agent-connections', route => reply(route, { connections: [connection()], mcpUrl: 'https://studio.example.test/mcp', oauthClients: [], levels }));
  await page.route('**/api/v1/organizations/org-1/updates', route => reply(route, { setUp: false, declined: false, destinations: [], lastDeliveredAt: null, slack: null }));
  await page.route('**/api/v1/organizations/org-1/updates/profiles', route => {
    profile = route.request().postDataJSON().profile;
    return reply(route, { setUp: false, declined: false, destinations: [], lastDeliveredAt: null, slack: null });
  });
  await page.route('**/api/v1/organizations/org-1/chat/slack/direct-messages', route => reply(route, { installed: true, linked: true, enabled: true, adminEnabled: true, profile: 'none' }));

  await page.goto(`${server.resolvedUrls.local[0]}#settings/agents`);
  const agentRow = page.getByRole('listitem').filter({ hasText: 'Fixture agent' });
  const slackRow = page.locator('[data-slot="settings-row"]').filter({ hasText: 'Slack direct messages' });

  // Each row shows its selected level's meaning as text, with no hover-only tooltip.
  await agentRow.getByText('Fixture: what needs you.', { exact: true }).waitFor();
  // Slack's None is Home only: the work still shows on the app's Home.
  await slackRow.getByText(/^No direct messages\./).waitFor();
  assert.equal(await slackRow.getByRole('combobox', { name: 'Notifications', exact: true }).innerText(), 'Home only');
  assert.equal(await agentRow.locator('[title="Fixture: what needs you."]').count(), 0);

  // The open picker shows each option by name, with its meaning as the option's description.
  const picker = agentRow.getByRole('combobox', { name: 'Notifications', exact: true });
  await picker.click();
  for (const level of levels) {
    const option = page.getByRole('option', { name: level.label, exact: true });
    await option.waitFor();
    const describedBy = await option.getAttribute('aria-describedby');
    assert.equal(await page.locator(`[id="${describedBy}"]`).innerText(), level.meaning);
  }

  // Choosing a level saves it, and the row shows the new meaning; the trigger shows only the name.
  await page.getByRole('option', { name: 'All', exact: true }).click();
  await agentRow.getByText('Fixture: everything.', { exact: true }).waitFor();
  assert.equal(profile, 'all');
  assert.equal(await picker.innerText(), 'All');

  // A server that sends no levels: the picker still offers All, Balanced and None, and no row shows a meaning.
  await page.unroute('**/api/v1/agent-connections');
  await page.route('**/api/v1/agent-connections', route => reply(route, { connections: [connection()], mcpUrl: 'https://studio.example.test/mcp', oauthClients: [] }));
  await page.reload();
  await agentRow.waitFor();
  for (const meaning of levels.map(level => level.meaning)) assert.equal(await page.getByText(meaning, { exact: true }).count(), 0);
  await agentRow.getByRole('combobox', { name: 'Notifications', exact: true }).click();
  for (const level of levels) {
    const option = page.getByRole('option', { name: level.label, exact: true });
    await option.waitFor();
    assert.equal(await option.getAttribute('aria-describedby'), null);
  }
  const saved = page.waitForResponse(response => response.url().endsWith('/updates/profiles'));
  await page.getByRole('option', { name: 'None', exact: true }).click();
  await saved;
  assert.equal(profile, 'none');

  // A webhook's row, its dot and its form all say what is wrong in the stored words, with no delivery beside it.
  const failed = 'Not delivered. The webhook answered with a client error status.';
  const lost = "This webhook's secret could not be restored. Set the webhook up again.";
  const time = '2026-11-20T10:00:00Z';
  const states = [
    { id: 'new', lastDeliveryAt: null, lastDeliveryError: null, row: 'No events delivered yet' },
    { id: 'delivered', lastDeliveryAt: time, lastDeliveryError: null, row: 'Last delivered', form: 'Last delivered' },
    { id: 'failed', lastDeliveryAt: time, lastDeliveryError: failed, error: failed },
    { id: 'lost-new', lastDeliveryAt: null, lastDeliveryError: lost, error: lost },
    { id: 'lost-delivered', lastDeliveryAt: time, lastDeliveryError: lost, error: lost },
  ];
  const webhook = state => ({ host: 'hooks.example.test', events: ['thread.updated'], lastDeliveryAt: state.lastDeliveryAt, lastDeliveryError: state.lastDeliveryError });
  await page.route('**/api/v1/organizations/org-1/updates', route => reply(route, { setUp: true, declined: false, lastDeliveredAt: time, slack: null,
    destinations: states.map(state => ({ kind: 'webhook', connectionId: state.id, label: `Webhook ${state.id}`, standalone: true, profile: 'all', ...webhook(state), ...(state.error && { failing: true }) })) }));
  for (const state of states) await page.route(`**/api/v1/agent-connections/${state.id}/webhook`, route => reply(route, { standalone: true, label: `Webhook ${state.id}`, webhook: { authorization: false, ...webhook(state) } }));
  await page.reload();
  const card = page.getByRole('region', { name: 'Webhooks & notifications', exact: true });
  for (const state of states) {
    const row = card.getByRole('listitem').filter({ has: page.getByText(`Webhook ${state.id}`, { exact: true }) });
    await row.waitFor();
    const said = await row.innerText();
    assert.ok(said.includes(state.error ?? state.row), `${state.id}: the row says ${state.error ?? state.row}, got ${said}`);
    assert.doesNotMatch(said, state.error ? /Last deliver|No events delivered/ : /Last delivery failed/, state.id);
    const dot = row.getByTestId('webhook-status-dot');
    assert.deepEqual([await dot.getAttribute('aria-label'), await dot.getAttribute('title')], [state.error ?? 'Active', state.error ?? 'Active'], state.id);
    await row.getByRole('button', { name: 'Edit', exact: true }).click();
    const form = row.getByRole('group', { name: 'Event webhook', exact: true });
    await form.waitFor();
    assert.deepEqual(await form.getByRole('alert').allInnerTexts(), state.error ? [state.error] : [], state.id);
    if (state.form) await form.getByText(state.form, { exact: false }).waitFor();
    else assert.equal(await form.getByText('Last delivered', { exact: false }).count(), 0, state.id);
    await row.getByRole('button', { name: 'Edit', exact: true }).click();
    await form.waitFor({ state: 'detached' });
  }
  assert.doesNotMatch(await card.innerText(), /The last delivery failed/, 'the card adds nothing about a failure its rows explain');
  // A test does not touch the stored error, so its result shows beside the error and never in place of it. The same
  // sentence from both shows once.
  const sent = 'Test delivered to hooks.example.test.', refused = 'The webhook could not be reached.';
  const tests = [
    { id: 'delivered', test: { delivered: true }, lines: [sent], dot: ['active', 'Test delivered', sent] },
    { id: 'failed', test: { delivered: true }, lines: [sent, failed], dot: ['error', failed, failed] },
    { id: 'failed', test: { delivered: false, error: refused }, lines: [refused, failed], dot: ['error', failed, failed] },
    { id: 'lost-delivered', status: 400, test: { error: lost }, lines: [lost], dot: ['error', lost, lost] },
  ];
  let testResult, testStatus;
  await page.route('**/api/v1/agent-connections/*/webhook/test', route => reply(route, { host: 'hooks.example.test', ...testResult }, testStatus));
  for (const { id, status = 200, test, lines, dot } of tests) {
    [testResult, testStatus] = [test, status];
    const row = card.getByRole('listitem').filter({ has: page.getByText(`Webhook ${id}`, { exact: true }) });
    const refreshed = status === 200 && page.waitForResponse('**/api/v1/organizations/org-1/updates');
    await row.getByRole('button', { name: /^Test/ }).click();
    await refreshed;
    await row.getByTestId('webhook-row-feedback').filter({ hasText: lines[0] }).waitFor();
    const said = await row.innerText();
    assert.deepEqual([sent, refused, failed, lost].flatMap(line => Array(said.split(line).length - 1).fill(line)), lines, `${id}: each sentence once after a test`);
    const mark = row.getByTestId('webhook-status-dot');
    assert.deepEqual(await Promise.all(['data-status', 'aria-label', 'title'].map(name => mark.getAttribute(name))), dot, id);
  }

  assert.deepEqual(errors, []);
  console.log('PASS Notification levels: agent and Slack rows show the API meaning as text, the picker describes each option, choosing one updates the row; with no levels from the server the picker still offers all three and no meaning shows');
} finally {
  await browser.close();
  await server.close();
}
