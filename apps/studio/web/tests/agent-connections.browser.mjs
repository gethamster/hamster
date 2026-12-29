// UI fixtures only: Settings → Agents (list poll, row actions, webhook) and a conversation's connection requests.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { noToast, toastWith } from './toasts.mjs';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 1000 }, permissions: ['clipboard-read', 'clipboard-write'] });
page.setDefaultTimeout(15000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
const alertWith = text => page.getByRole('alert').filter({ hasText: text });
// Lets the response just awaited reach the screen.
const settle = () => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const responded = (path, status) => page.waitForResponse(response => new URL(response.url()).pathname === path && response.status() === status);
const listPath = '/api/v1/agent-connections';
// The list polls every 10 seconds.
const poll = () => page.clock.runFor(10_000);

const connection = {
  id: 'agent-1', clientId: 'other', label: 'Fixture agent', orgId: 'org-1', projectId: 'project-1', projectName: 'Example project', alsoProjects: [],
  createdAt: '2026-11-01T00:00:00Z', expiresAt: '2026-12-01T00:00:00Z', lastUsedAt: null, status: 'connected',
};
const listed = { connections: [connection], mcpUrl: 'https://studio.example.test/mcp', connectGuideUrl: 'https://studio.example.test/connect.md', oauthClients: [] };
let list = { status: 500, body: { error: 'Fixture list failure' } };
let revokeReply = { status: 200, body: {} };
let webhookRead = { status: 403, body: { error: 'Fixture webhook read refused' } };
let webhookSave = { status: 400, body: { error: 'The receiver refused the test event.' } };

await page.route('**/api/**', route => reply(route, []));
let gitConnections = [];
await page.route('**/api/v1/git-connections', route => {
  if (route.request().method() !== 'POST') return reply(route, { connections: gitConnections, gitUrl: 'https://studio.example.test/git' });
  const input = route.request().postDataJSON();
  const connection = { id: 'git-1', label: input.label, ceiling: input.ceiling, createdAt: '2026-11-25T12:00:00Z', expiresAt: '2026-12-25T12:00:00Z', lastUsedAt: null, lastUsedAddress: null, status: 'connected', issuedBy: 'settings' };
  gitConnections = [connection];
  return reply(route, { connection, token: 'fixture-git-token' });
});
await page.route('**/auth/session', route => reply(route, {
  user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true,
  organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }],
  projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project', canManageAccess: true }, { id: 'project-2', orgId: 'org-1', name: 'Second project', canManageAccess: true }],
}));
const projectSaves = [];
const createdTokens = [];
await page.route('**/api/v1/agent-connections/agent-1/projects', route => {
  projectSaves.push(route.request().postDataJSON());
  return reply(route, { connection: { ...connection, alsoProjects: [{ id: 'project-2', name: 'Second project' }] } });
});
await page.route('**/api/v1/agent-connections', route => {
  if (route.request().method() !== 'POST') return reply(route, list.body, list.status);
  createdTokens.push(route.request().postDataJSON());
  list = { status: 403, body: { error: 'You no longer have access to these agent connections.' } };
  return reply(route, { connection: { ...connection, id: 'agent-2', label: 'Bot', status: 'pending' }, token: 'agent-token-1' });
});
await page.route('**/api/v1/agent-connections/agent-1', route => route.request().method() === 'DELETE' ? reply(route, revokeReply.body, revokeReply.status) : reply(route, {}));
await page.route('**/api/v1/agent-connections/agent-1/webhook', route => route.request().method() === 'PUT' ? reply(route, webhookSave.body, webhookSave.status)
  : route.request().method() === 'DELETE' ? reply(route, { error: 'Fixture webhook remove failure' }, 409) : reply(route, webhookRead.body, webhookRead.status));

let outbound = { status: 200, body: { requests: [{ id: 'out-1', label: 'Example service', credentialOwnerId: 'owner', state: 'verified', verified: true, challengeUrl: '/api/v1/outbound-connections/out-1/challenge' }] } };
// `outboundGate`/`challengeGate`: while set, the matching request waits for it, so a test can hold it.
let outboundGate = null, challengeGate = null;
await page.route('**/api/v1/conversations/conversation-1/outbound-connections', async route => { if (outboundGate) await outboundGate.promise; return reply(route, outbound.body, outbound.status); });
let challenge = { status: 409, body: { error: 'Fixture revoke refused' } };
const challenges = [];
await page.route('**/api/v1/outbound-connections/out-1/challenge', async route => {
  challenges.push(route.request().postDataJSON());
  if (challengeGate) await challengeGate.promise;
  return reply(route, challenge.body, challenge.status);
});
const gate = () => { let open; const promise = new Promise(resolve => { open = resolve; }); return { promise, open }; };

try {
  // A first load that fails shows its reason in place of the list, with Try again.
  await page.clock.install();
  await page.goto(`${server.resolvedUrls.local[0]}#settings/agents`);
  const agents = page.locator('section[aria-label="Agent connections"]');
  const openAgentActions = async (name = 'Fixture agent') => {
    await agents.getByRole('button', { name: `More actions for ${name}`, exact: true }).click();
    const menu = page.getByRole('menu', { name: `More actions for ${name}`, exact: true });
    await menu.waitFor();
    return menu;
  };
  const agentAction = async label => {
    const menu = await openAgentActions();
    await menu.getByRole('menuitem', { name: label, exact: true }).click();
  };
  await agents.getByRole('alert').filter({ hasText: 'Fixture list failure' }).waitFor();
  assert.equal(await toastWith(page, 'Fixture list failure').count(), 0, 'A failed first load stays in place, not in a toast.');
  list = { status: 200, body: listed };
  await agents.getByRole('button', { name: 'Try again', exact: true }).click();
  const row = agents.getByText('Fixture agent', { exact: true });
  await row.waitFor();
  assert.equal(await alertWith('Fixture list failure').count(), 0);
  // The Connect agent card is on the page at once: the prompt, Manual MCP URL and the bearer-token link, with no toggle.
  const connectCard = agents.getByRole('region', { name: 'Connect agent', exact: true });
  await connectCard.getByTestId('connect-prompt-text').waitFor();
  assert.match(await connectCard.getByTestId('connect-prompt-text').textContent(), /Follow the instructions at https?:\/\/\S+\/connect\.md to connect to Hamster\./);
  await connectCard.getByRole('button', { name: 'Manual MCP URL', exact: true }).waitFor();
  await connectCard.getByRole('button', { name: 'Need a bearer token instead?', exact: true }).waitFor();
  assert.equal(await agents.getByRole('button', { name: 'Connect agent', exact: true }).count(), 0, 'No toggle hides the card.');
  assert.equal(await agents.getByRole('button', { name: 'Cancel', exact: true }).count(), 0, 'No Cancel closes the card.');
  assert.equal(await row.isVisible(), true, 'The list shows below the card.');
  // A connected row says only where it works; replacing its token has one name.
  await agents.getByText('Example project', { exact: true }).waitFor();
  assert.equal(await agents.getByText('Connected', { exact: false }).count(), 0, 'A connected row does not say Connected.');
  assert.equal(await agents.getByRole('button', { name: 'Reconnect', exact: true }).count(), 0);
  assert.equal(await agents.getByRole('button', { name: 'Replace token', exact: true }).count(), 0, 'Infrequent actions do not crowd the row.');
  const actions = await openAgentActions();
  await actions.getByRole('menuitem', { name: 'Replace token', exact: true }).waitFor();
  assert.deepEqual(await actions.getByRole('menuitem').allTextContents(), ['Replace token', 'Revoke']);
  await page.keyboard.press('Escape');

  // Projects lists every project: the connection's default stays ticked and can't be changed; saving sends the rest.
  await agents.getByRole('button', { name: 'Projects', exact: true }).click();
  const rowProjects = agents.getByRole('group', { name: 'Projects', exact: true });
  const sharing = 'The agent can share information between selected projects.';
  assert.equal(await agents.getByText(sharing, { exact: true }).count(), 1, 'Editing projects says the agent can share information between them.');
  const home = rowProjects.getByRole('checkbox', { name: 'Example project' });
  assert.equal(await home.isChecked(), true);
  assert.equal(await home.isDisabled(), true);
  assert.match(await rowProjects.locator('label').filter({ hasText: 'Default' }).innerText(), /^Example project/);
  await rowProjects.getByRole('checkbox', { name: 'Second project' }).check();
  await agents.getByRole('button', { name: 'Save projects', exact: true }).click();
  await rowProjects.waitFor({ state: 'detached' });
  assert.deepEqual(projectSaves, [{ alsoProjectIds: ['project-2'] }]);

  // A revoke that succeeds removes the row even when the reload after it fails; one warning says both halves.
  list = { status: 500, body: { error: 'Fixture list reload failure' } };
  await agentAction('Revoke');
  await page.getByRole('region', { name: 'Revoke Fixture agent', exact: true }).getByRole('button', { name: 'Revoke access', exact: true }).click();
  const reloadWarning = toastWith(page, 'Changes saved, but the latest agent connections could not be loaded. Refresh the page.');
  await reloadWarning.waitFor();
  assert.equal(await reloadWarning.getAttribute('data-type'), 'warning', 'A failed reload after a revoke warns; it is not an error.');
  assert.equal(await row.count(), 0, 'The revoked row leaves the list although the reload failed.');
  assert.equal(await toastWith(page, 'Fixture list reload failure').filter({ hasNotText: 'Changes saved' }).count() + await toastWith(page, 'Couldn\'t revoke').count(), 0, 'Only the one warning: no reload error, no revoke failure.');
  list = { status: 200, body: listed };
  await poll();
  await row.waitFor();

  // A failed row action toasts and leaves no inline alert.
  revokeReply = { status: 409, body: { error: 'Fixture revoke failure' } };
  await agentAction('Revoke');
  await page.getByRole('region', { name: 'Revoke Fixture agent', exact: true }).getByRole('button', { name: 'Revoke access', exact: true }).click();
  const revokeFailed = toastWith(page, 'Couldn\'t revoke Fixture agent: Fixture revoke failure');
  await revokeFailed.waitFor();
  assert.equal(await alertWith('Fixture revoke failure').count(), 0, 'A failed revoke leaves no inline alert.');

  // A later successful revoke dismisses that error at once: with the clock held, the toast's own 4 s cannot have run out.
  revokeReply = { status: 200, body: {} };
  const reloadedAfterRevoke = responded(listPath, 200);
  await page.getByRole('region', { name: 'Revoke Fixture agent', exact: true }).getByRole('button', { name: 'Revoke access', exact: true }).click();
  await reloadedAfterRevoke;
  await revokeFailed.and(page.locator('[data-removed="true"]')).waitFor({ state: 'attached' });
  await row.waitFor();

  // Opening the webhook reads it first: a failed read, even a refusal, toasts; the panel stays closed and the list stays.
  const webhook = page.getByRole('group', { name: 'Event webhook', exact: true });
  await agents.getByRole('button', { name: 'Webhook', exact: true }).click();
  await toastWith(page, 'Fixture webhook read refused').waitFor();
  assert.equal(await webhook.count(), 0, 'A failed webhook read opens no panel.');
  assert.equal(await row.isVisible(), true, 'A refused webhook read keeps the list.');
  assert.equal(await alertWith('Fixture webhook read refused').count(), 0, 'A refused webhook read replaces nothing.');
  webhookRead = { status: 200, body: { webhook: null } };
  await agents.getByRole('button', { name: 'Webhook', exact: true }).click();

  // The webhook form shows the receiver's rejection at the form; a saved webhook auto-collapses and confirms.
  await webhook.getByLabel('Webhook URL', { exact: true }).fill('https://hooks.example.test/studio');
  await webhook.getByRole('button', { name: 'Save & test', exact: true }).click();
  await webhook.getByRole('alert').filter({ hasText: 'The receiver refused the test event.' }).waitFor();
  assert.equal(await toastWith(page, 'The receiver refused the test event.').count(), 0, 'A rejected webhook save stays at the form, not in a toast.');
  webhookSave = { status: 200, body: { webhook: { host: 'hooks.example.test', authorization: false, events: ['thread.updated'], lastDeliveryAt: '2026-11-04T09:24:00Z', lastDeliveryError: null } } };
  webhookRead = webhookSave;
  const saved = responded('/api/v1/agent-connections/agent-1/webhook', 200);
  await webhook.getByRole('button', { name: 'Save & test', exact: true }).click();
  await saved;
  await webhook.waitFor({ state: 'detached' });
  await settle();
  assert.equal(await alertWith('The receiver refused the test event.').count(), 0, 'A saved webhook clears the earlier rejection.');
  // Re-open the saved webhook to verify Remove failure toasts and leaves no inline alert.
  await agents.getByRole('button', { name: 'Webhook', exact: true }).click();
  await webhook.getByText('Last delivered', { exact: false }).waitFor();
  await webhook.getByRole('button', { name: 'Remove webhook', exact: true }).click();
  await webhook.getByRole('region', { name: 'Remove webhook', exact: true }).getByRole('button', { name: 'Remove webhook', exact: true }).click();
  await toastWith(page, 'Fixture webhook remove failure').waitFor();
  assert.equal(await alertWith('Fixture webhook remove failure').count(), 0, 'A failed remove toasts and leaves no inline alert.');
  await webhook.getByRole('button', { name: 'Close', exact: true }).click();

  // Studio-held connections (incident hand-off, Studio Web, standalone webhooks) are not shown in the Agents list.
  list = {
    status: 200,
    body: {
      ...listed,
      connections: [
        { ...connection, id: 'agent-handoff', clientId: 'incident-handoff', label: 'Incident hand-off' },
        { ...connection, id: 'agent-web', clientId: 'studio-web', label: 'Studio Web' },
        { ...connection, id: 'agent-webhook', clientId: 'webhook', label: 'Orca' },
      ],
    },
  };
  await poll();
  await agents.getByText('No agents connected', { exact: true }).waitFor();
  assert.equal(await agents.getByText('Incident hand-off', { exact: true }).count(), 0, 'The hand-off connection is not listed.');
  assert.equal(await agents.getByText('Studio Web', { exact: true }).count(), 0, 'The Studio Web connection is not listed.');
  assert.equal(await agents.getByText('Orca', { exact: true }).count(), 0, 'The standalone webhook connection is not listed.');
  list = { status: 200, body: { ...listed, connections: [{ ...connection, status: 'expired' }] } };
  await poll();
  await row.waitFor();
  assert.equal(await agents.getByRole('button', { name: 'Webhook', exact: true }).count(), 0, 'Expired connections do not offer webhook editing.');
  const expiredActions = await openAgentActions();
  assert.deepEqual(await expiredActions.getByRole('menuitem').allTextContents(), ['Replace token', 'Revoke'], 'An expired token can still be replaced or revoked.');
  await page.keyboard.press('Escape');
  list = { status: 200, body: listed };
  await poll();
  await row.waitFor();

  // A poll that fails while the list is on screen shows nothing and keeps the list.
  list = { status: 500, body: { error: 'Fixture poll failure' } };
  const polled = responded(listPath, 500);
  await poll();
  await polled;
  await settle();
  assert.equal(await row.isVisible(), true, 'A failed poll keeps the last good list.');
  assert.equal(await alertWith('Fixture poll failure').count(), 0, 'A failed poll shows no inline message.');
  assert.equal(await toastWith(page, 'Fixture poll failure').count(), 0, 'A failed poll never toasts.');

  // A poll that loses access drops the list and shows the refusal in its place.
  list = { status: 403, body: { error: 'You no longer have access to these agent connections.' } };
  await poll();
  await agents.getByRole('alert').filter({ hasText: 'You no longer have access to these agent connections.' }).waitFor();
  assert.equal(await row.count(), 0, 'A refused poll drops the stale list.');
  assert.equal(await toastWith(page, 'You no longer have access').count(), 0, 'A refused poll stays in place, not in a toast.');
  assert.equal(await agents.getByRole('button', { name: 'Try again', exact: true }).count(), 0, 'A refused poll offers no Try again: a retry cannot pass.');

  // A later failure that is not a refusal keeps the refusal on screen.
  list = { status: 500, body: { error: 'Fixture poll failure' } };
  const failedAfterRefusal = responded(listPath, 500);
  await poll();
  await failedAfterRefusal;
  await settle();
  assert.equal(await alertWith('You no longer have access to these agent connections.').count(), 1, 'A later failure keeps the refusal.');

  // A once-shown token stays beside a refusal of the reload after Create token, and still copies.
  list = { status: 200, body: listed };
  await poll();
  await row.waitFor();
  await agents.getByRole('button', { name: 'Need a bearer token instead?', exact: true }).click();
  await agents.getByLabel('Name', { exact: true }).fill('Bot');
  const newProjects = agents.getByRole('group', { name: 'Projects', exact: true });
  assert.equal(await agents.getByRole('button', { name: 'Create token', exact: true }).isEnabled(), false, 'No project is ticked yet.');
  assert.equal(await agents.getByText(sharing, { exact: true }).count(), 1, 'A token that can cover several projects says so.');
  await newProjects.getByRole('checkbox', { name: 'Second project' }).check();
  await newProjects.getByRole('checkbox', { name: 'Example project' }).check();
  await agents.getByRole('button', { name: 'Create token', exact: true }).click();
  await agents.getByRole('alert').filter({ hasText: 'You no longer have access to these agent connections.' }).waitFor();
  assert.deepEqual([createdTokens[0].projectId, createdTokens[0].alsoProjectIds], ['project-2', ['project-1']], 'The first ticked project is the default.');
  const token = agents.getByRole('group', { name: 'New access token', exact: true });
  assert.equal(await token.isVisible(), true, 'The token stays beside the refusal.');
  assert.equal(await token.getByText(listed.mcpUrl, { exact: true }).isVisible(), true, 'Its address stays with it.');
  await token.getByRole('button', { name: 'Copy token', exact: true }).click();
  await token.getByRole('button', { name: 'Token copied', exact: true }).waitFor();
  assert.equal(await page.evaluate(() => navigator.clipboard.readText()), 'agent-token-1');
  // Done stays available beside the refusal, so the token can be dismissed; the card comes back with a good load.
  await agents.getByRole('button', { name: 'Done', exact: true }).click();
  await token.waitFor({ state: 'detached' });
  assert.equal(await connectCard.count(), 0, 'The connect card waits for a good load.');
  list = { status: 200, body: listed };
  await poll();
  await connectCard.getByTestId('connect-prompt-text').waitFor();

  // On a phone the notifications card keeps its heading on one line, with its buttons under it.
  await page.route('**/api/v1/organizations/org-1/updates', route => reply(route, {
    setUp: true, declined: false, lastDeliveredAt: '2026-12-01T00:00:00Z', slack: { workspace: 'Fixture', linked: true, chosen: true },
    destinations: [
      { kind: 'webhook', connectionId: 'agent-webhook', label: 'Orca', host: 'hooks.example.test', profile: 'all', events: ['thread.updated'], lastDeliveryAt: '2026-12-01T00:00:00Z', lastDeliveryError: null },
      { kind: 'slack', profile: 'balanced', lastDeliveryAt: '2026-12-01T00:00:00Z', lastDeliveryError: null },
    ],
  }));
  await page.setViewportSize({ width: 390, height: 844 });
  await page.reload();
  const heading = page.getByRole('heading', { name: 'Webhooks & notifications', exact: true });
  await page.getByRole('button', { name: 'Send test', exact: true }).waitFor();
  const lines = await heading.evaluate(element => Math.round(element.getBoundingClientRect().height / parseFloat(getComputedStyle(element).lineHeight)));
  assert.equal(lines, 1, 'The notifications heading stays on one line at 390px.');
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, 'No sideways scroll at 390px.');
  await page.setViewportSize({ width: 1280, height: 1000 });

  // Personal Source owns Git access tokens; the name field submits by keyboard.
  await page.goto(`${server.resolvedUrls.local[0]}#settings/personal-source`);
  const git = page.getByRole('region', { name: 'Built-in Git access', exact: true });
  await git.getByRole('button', { name: 'Create access token', exact: true }).click();
  const gitForm = git.getByRole('form', { name: 'Create Git access token', exact: true });
  assert.equal(await gitForm.getByRole('button', { name: 'Create access token', exact: true }).isDisabled(), true);
  await gitForm.getByLabel('Name', { exact: true }).fill('Build script');
  await gitForm.getByLabel('Name', { exact: true }).press('Enter');
  const gitToken = git.getByRole('group', { name: 'New Git access token', exact: true });
  await gitToken.getByRole('button', { name: 'Copy token', exact: true }).click();
  assert.equal(await page.evaluate(() => navigator.clipboard.readText()), 'fixture-git-token');
  await gitToken.getByRole('button', { name: 'Done', exact: true }).click();
  await git.getByText('Build script', { exact: true }).waitFor();
  assert.equal(await gitToken.count(), 0, 'Done dismisses the shown-once token.');

  // Connection requests: a failed revoke toasts; a failed reload keeps the list; a refused reload replaces it.
  await page.goto(`${server.resolvedUrls.local[0]}tests/connection-requests.html`);
  const requests = page.getByRole('list', { name: 'Connection requests', exact: true });
  const service = requests.getByText('Example service', { exact: true });
  await service.waitFor();
  // A revoke whose outcome is not known closes the confirmation and says so in its row, never in a toast. A read of the
  // requests sent while the revoke was in flight, answered after its outcome, leaves the line.
  challenge = { status: 503, body: { error: 'The revoke may have gone through. Reload before revoking again.' } };
  challengeGate = gate();
  await requests.getByRole('button', { name: 'Revoke', exact: true }).click();
  const revokeSent = page.waitForRequest(request => request.url().endsWith('/api/v1/outbound-connections/out-1/challenge'));
  await page.getByRole('region', { name: 'Revoke Example service', exact: true }).getByRole('button', { name: 'Revoke', exact: true }).click();
  await revokeSent;
  outboundGate = gate();
  const earlyRead = page.waitForRequest(request => request.url().endsWith('/api/v1/conversations/conversation-1/outbound-connections'));
  await page.getByRole('button', { name: 'Reload fixture', exact: true }).click();
  await earlyRead;
  const revokeUncertain = requests.getByRole('listitem').filter({ hasText: 'Example service' }).locator('.uncertain-line[role="alert"]').filter({ hasText: challenge.body.error });
  challengeGate.open(); challengeGate = null;
  await revokeUncertain.waitFor();
  const earlyAnswer = responded('/api/v1/conversations/conversation-1/outbound-connections', 200);
  outboundGate.open(); outboundGate = null;
  await earlyAnswer;
  await settle();
  assert.equal(await revokeUncertain.count(), 1, 'A read sent before the revoke’s outcome leaves its line.');
  assert.equal(await page.getByRole('region', { name: 'Revoke Example service', exact: true }).count(), 0, 'A revoke whose outcome is not known closes its confirmation.');
  await noToast(page, 'A revoke whose outcome is not known shows inline, not in a toast');
  challenge = { status: 409, body: { error: 'Fixture revoke refused' } };
  await requests.getByRole('button', { name: 'Revoke', exact: true }).click();
  await page.getByRole('region', { name: 'Revoke Example service', exact: true }).getByRole('button', { name: 'Revoke', exact: true }).click();
  await toastWith(page, 'Fixture revoke refused').waitFor();
  assert.equal(await revokeUncertain.count(), 0, 'The next revoke clears the line about the last one.');
  assert.equal(challenges.length, 2, 'The revoke was tried again');
  assert.equal(challenges[1].operationId, challenges[0].operationId, 'A revoke tried again after an unknown outcome keeps its operation id.');
  assert.equal(await alertWith('Fixture revoke refused').count(), 0, 'A failed revoke leaves no inline alert.');
  await page.getByRole('region', { name: 'Revoke Example service', exact: true }).getByRole('button', { name: 'Cancel', exact: true }).click();
  // The next read sent after an unknown outcome clears its line.
  challenge = { status: 503, body: { error: 'The revoke may have gone through. Reload before revoking again.' } };
  await requests.getByRole('button', { name: 'Revoke', exact: true }).click();
  await page.getByRole('region', { name: 'Revoke Example service', exact: true }).getByRole('button', { name: 'Revoke', exact: true }).click();
  await revokeUncertain.waitFor();
  assert.equal(challenges[2].operationId, challenges[0].operationId, 'Every retry of the same revoke keeps its operation id.');
  await page.getByRole('button', { name: 'Reload fixture', exact: true }).click();
  await revokeUncertain.waitFor({ state: 'detached' });

  outbound = { status: 500, body: { error: 'Fixture reload failure' } };
  const reloaded = responded('/api/v1/conversations/conversation-1/outbound-connections', 500);
  await page.getByRole('button', { name: 'Reload fixture', exact: true }).click();
  await reloaded;
  await settle();
  assert.equal(await service.isVisible(), true, 'A failed reload keeps the listed connections.');
  assert.equal(await alertWith('Fixture reload failure').count(), 0, 'A failed reload shows no inline message.');
  assert.equal(await toastWith(page, 'Fixture reload failure').count(), 0, 'A failed reload never toasts.');

  outbound = { status: 403, body: { error: 'You no longer have access to this conversation.' } };
  await page.getByRole('button', { name: 'Reload fixture', exact: true }).click();
  await requests.getByRole('alert').filter({ hasText: 'You no longer have access to this conversation.' }).waitFor();
  assert.equal(await service.count(), 0, 'A refused reload drops the stale connections.');
  assert.equal(await toastWith(page, 'You no longer have access').count(), 0, 'A refused reload stays in place, not in a toast.');

  outbound = { status: 500, body: { error: 'Fixture reload failure' } };
  const failedAfterOutboundRefusal = responded('/api/v1/conversations/conversation-1/outbound-connections', 500);
  await page.getByRole('button', { name: 'Reload fixture', exact: true }).click();
  await failedAfterOutboundRefusal;
  await settle();
  assert.equal(await alertWith('You no longer have access to this conversation.').count(), 1, 'A later failure keeps the refusal.');

  assert.deepEqual(errors, []);
  console.log('PASS Agents settings and connection requests: action failures toast, a failed reload after a revoke warns and keeps the revoke, a failed webhook read toasts, the webhook form rejects at the form, failed polls keep data, refusals replace the list and stay, first-load failure keeps Try again');
} finally {
  await browser.close();
  await server.close();
}
