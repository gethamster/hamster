// UI fixture: the member's own Slack direct-message switch in Settings > Agents.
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
const path = '/api/v1/organizations/org-1/chat/slack/direct-messages';
let state = { installed: true, linked: false, enabled: false, adminEnabled: false };
let puts = [];
let putFailure = null;

try {
  await page.route('**/api/**', route => reply(route, []));
  await page.route('**/auth/session', route => reply(route, {
    user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true,
    organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }],
    projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project', canManageAccess: true }],
  }));
  await page.route('**/api/v1/git-connections', route => reply(route, { connections: [], gitUrl: 'https://studio.example.test/git' }));
  await page.route('**/api/v1/agent-connections', route => reply(route, { connections: [], mcpUrl: 'https://studio.example.test/mcp', oauthClients: [] }));
  await page.route('**/api/v1/organizations/org-1/updates', route => reply(route, { setUp: false, declined: false, destinations: [], lastDeliveredAt: null, slack: null }));
  await page.route(`**${path}`, route => {
    if (route.request().method() === 'PUT') {
      puts.push(route.request().postDataJSON());
      if (putFailure) return reply(route, { error: putFailure }, 400);
      state = { ...state, enabled: puts.at(-1).enabled };
    }
    return reply(route, state);
  });
  const row = () => page.getByRole('checkbox', { name: 'Slack direct messages' });
  const open = async () => { await page.goto(`${server.resolvedUrls.local[0]}#settings/agents`); await page.reload(); await page.getByText('Slack direct messages', { exact: true }).waitFor(); };

  // Not linked: says so, and the switch cannot be turned.
  await open();
  await page.getByText("Slack isn't linked.").waitFor();
  assert.equal(await row().isDisabled(), true);

  // Linked and on: turning it off sends the member's own choice and shows the new state.
  state = { installed: true, linked: true, enabled: true, adminEnabled: true };
  await open();
  assert.equal(await row().isChecked(), true);
  await row().click();
  await page.getByText('does not send you questions in Slack').waitFor();
  assert.deepEqual(puts, [{ enabled: false }]);
  assert.equal(await row().isChecked(), false);

  // The server refuses: the reason shows in place.
  putFailure = 'Your Slack account is not linked.';
  await row().click();
  await page.getByText('Your Slack account is not linked.', { exact: false }).first().waitFor();
  putFailure = null;

  // The admin's setting is off: the row says so.
  state = { installed: true, linked: true, enabled: true, adminEnabled: false };
  await open();
  await page.getByText('An admin turned off direct messages').waitFor();

  // No Slack app: no row.
  state = { installed: false, linked: false, enabled: false, adminEnabled: false };
  await page.reload();
  await page.getByText('Updates go to', { exact: false }).waitFor();
  assert.equal(await page.getByText('Slack direct messages', { exact: true }).count(), 0);

  assert.deepEqual(errors, []);
  console.log('PASS Slack direct messages switch: unlinked says so, own choice is sent, a refusal shows, admin-off is said, no app hides it');
} finally {
  await browser.close();
  await server.close();
}
