// UI fixture: the member's own Slack notification profile in Settings > Agents.
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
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
let state = { installed: true, linked: false, enabled: false, adminEnabled: false, profile: 'none' };
let puts = [];
let putFailure = null;
let putGate = null;
let updates = { setUp: false, declined: false, destinations: [], lastDeliveredAt: null, slack: null };
let updateTests = 0;

try {
  await page.route('**/api/**', route => reply(route, []));
  await page.route('**/auth/session', route => reply(route, {
    user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true,
    organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }],
    projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project', canManageAccess: true }],
  }));
  await page.route('**/api/v1/git-connections', route => reply(route, { connections: [], gitUrl: 'https://studio.example.test/git' }));
  await page.route('**/api/v1/agent-connections', route => reply(route, { connections: [], mcpUrl: 'https://studio.example.test/mcp', oauthClients: [], levels: [
    { value: 'all', label: 'All', meaning: 'Every update, including progress and results.' },
    { value: 'balanced', label: 'Balanced', meaning: 'Questions, direct messages, decisions, proposals, and reviews.' },
    { value: 'none', label: 'None', meaning: 'No updates.' },
  ] }));
  await page.route('**/api/v1/organizations/org-1/updates', route => reply(route, updates));
  await page.route('**/api/v1/organizations/org-1/updates/tests', route => {
    assert.equal(route.request().method(), 'POST'); updateTests++;
    return reply(route, { tests: [{ kind: 'webhook', host: 'hooks.example.test', delivered: true }], summary: 'Test sent.' });
  });
  await page.route(`**${path}`, async route => {
    if (route.request().method() === 'PUT') {
      puts.push(route.request().postDataJSON());
      if (putGate) await putGate;
      if (putFailure) return reply(route, { error: putFailure }, 400);
      const { profile } = puts.at(-1);
      assert.ok(['all', 'balanced', 'none'].includes(profile));
      state = { ...state, profile, enabled: profile !== 'none' };
    }
    return reply(route, state);
  });
  const row = () => page.locator('[data-slot="settings-row"]').filter({ hasText: 'Slack direct messages' })
    .getByRole('combobox', { name: 'Notifications', exact: true });
  // The open list also shows each level's meaning, so the row's meaning is found inside the row.
  const slackRow = () => page.locator('[data-slot="settings-row"]').filter({ hasText: 'Slack direct messages' });
  const choose = async label => {
    await row().click();
    await page.getByRole('option', { name: label, exact: true }).click();
  };
  const open = async () => { await page.goto(`${server.resolvedUrls.local[0]}#settings/agents`); await page.reload(); await page.getByText('Slack direct messages', { exact: true }).waitFor(); };

  // Not linked: says so, and no notification profile can be chosen.
  await open();
  await page.getByText("Slack isn't linked.").waitFor();
  assert.equal(await row().isDisabled(), true);

  assert.equal(await row().innerText(), 'None');

  // A linked member chooses None, All, or Balanced through the same member-scoped endpoint.
  state = { installed: true, linked: true, enabled: true, adminEnabled: true, profile: 'balanced' };
  await open();
  assert.equal(await row().innerText(), 'Balanced');
  await choose('None');
  await slackRow().getByText('No updates.', { exact: true }).waitFor();
  assert.deepEqual(puts, [{ profile: 'none' }]);
  assert.equal(await row().innerText(), 'None');

  let release;
  putGate = new Promise(resolve => { release = resolve; });
  const sent = page.waitForRequest(request => new URL(request.url()).pathname === path && request.method() === 'PUT');
  await choose('All');
  await sent;
  assert.equal(await row().isDisabled(), true, 'A pending profile save cannot be submitted again.');
  release(); putGate = null;
  await slackRow().getByText('Every update, including progress and results.', { exact: true }).waitFor();
  assert.equal(await row().innerText(), 'All');

  await choose('Balanced');
  await slackRow().getByText('Questions, direct messages, decisions, proposals, and reviews.', { exact: true }).waitFor();
  assert.equal(await row().innerText(), 'Balanced');

  // Keyboard selection reaches None and submits the profile rather than the former boolean contract.
  await row().focus();
  await page.keyboard.press('ArrowDown');
  await page.getByRole('listbox').waitFor();
  await page.waitForFunction(() => document.activeElement?.getAttribute('role') === 'option');
  await page.keyboard.press('End');
  await page.waitForFunction(() => document.activeElement?.querySelector('.overlay-item-label')?.textContent === 'None');
  await page.keyboard.press('Enter');
  await slackRow().getByText('No updates.', { exact: true }).waitFor();
  assert.equal(await row().innerText(), 'None');
  assert.deepEqual(puts, [{ profile: 'none' }, { profile: 'all' }, { profile: 'balanced' }, { profile: 'none' }]);

  // The server refuses: the reason shows in place.
  putFailure = 'Your Slack account is not linked.';
  await choose('All');
  await page.getByText('Your Slack account is not linked.', { exact: false }).first().waitFor();
  assert.equal(await row().innerText(), 'None', 'A refused save keeps the confirmed profile.');
  assert.equal(await row().isDisabled(), false, 'A refused save releases the pending control.');
  assert.deepEqual(puts.at(-1), { profile: 'all' });
  putFailure = null;

  // A stale adminEnabled: false flag does not hide the member's own profile meaning.
  state = { installed: true, linked: true, enabled: true, adminEnabled: false, profile: 'all' };
  await open();
  await slackRow().getByText('Every update, including progress and results.', { exact: true }).waitFor();
  assert.equal(await page.getByText('An admin turned off direct messages').count(), 0);
  assert.equal(await row().innerText(), 'All');

  // No Slack app: no row.
  state = { installed: false, linked: false, enabled: false, adminEnabled: false, profile: 'none' };
  await page.reload();
  await page.getByText('Notifications aren’t set up', { exact: false }).waitFor();
  assert.equal(await page.getByText('Slack direct messages', { exact: true }).count(), 0);

  const instruction = 'Ask your agent to set up notifications.';
  await page.getByText(instruction, { exact: true }).waitFor();
  assert.equal(await page.getByText(/Nowhere/).count(), 0);
  const capture = async name => {
    const directory = process.env.SETTINGS_NOTIFICATION_SCREENSHOTS;
    if (!directory) return;
    await mkdir(directory, { recursive: true });
    for (const [width, theme] of [[1280, 'light'], [390, 'dark']]) {
      await page.setViewportSize({ width, height: 1000 });
      await page.evaluate(theme => document.documentElement.classList.toggle('dark', theme === 'dark'), theme);
      await page.getByText(name === 'off' ? 'Notifications are off' : name === 'configured' ? 'Notifications go to a webhook at hooks.example.test' : 'Notifications aren’t set up', { exact: true }).scrollIntoViewIfNeeded();
      await page.evaluate(() => Promise.all(document.getAnimations().filter(animation => animation.effect?.getComputedTiming().iterations !== Infinity).map(animation => animation.finished.catch(() => undefined))));
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      await page.screenshot({ path: `${directory}/${name}-${width}-${theme}.png`, animations: 'disabled' });
    }
  };
  await capture('not-configured');
  updates = { ...updates, declined: true };
  await page.reload();
  await page.getByText('Notifications are off', { exact: true }).waitFor();
  assert.equal(await page.getByText(instruction, { exact: true }).count(), 0, 'A decline does not prompt setup again');
  assert.equal(await page.getByRole('button', { name: 'Send test', exact: true }).count(), 0);
  await capture('off');
  updates = { ...updates, setUp: true, declined: false, destinations: [{ kind: 'webhook', host: 'hooks.example.test' }] };
  await page.reload();
  await page.getByText('Notifications go to a webhook at hooks.example.test', { exact: true }).waitFor();
  await page.getByRole('button', { name: 'Send test', exact: true }).click();
  await page.getByRole('status').filter({ hasText: 'Sent a test to the webhook at hooks.example.test. Check that it arrived.' }).waitFor();
  assert.equal(updateTests, 1);
  await capture('configured');
  updates = { ...updates, destinations: [{ kind: 'agent' }] };
  await page.reload();
  await page.getByText('Notifications go to your connected agent', { exact: true }).waitFor();
  assert.equal(await page.getByRole('button', { name: 'Send test', exact: true }).count(), 0);
  assert.equal(await page.getByText(/In Slack, send/).count(), 0);

  // Turning automatic updates off still permits an explicitly requested delivery test.
  updates = { ...updates, destinations: [{ kind: 'webhook', host: 'hooks.example.test', profile: 'none' }] };
  await page.reload();
  await page.getByText('Notifications are off', { exact: true }).waitFor();
  assert.equal(await page.getByText(instruction, { exact: true }).count(), 0);
  assert.equal(await page.getByText(/Nowhere|The last delivery failed|Nothing delivered yet/).count(), 0);
  assert.equal(await page.getByRole('button', { name: 'Send test', exact: true }).isEnabled(), true);
  await page.getByRole('button', { name: 'Send test', exact: true }).click();
  await page.getByRole('status').filter({ hasText: 'Sent a test to the webhook at hooks.example.test. Check that it arrived.' }).waitFor();
  assert.equal(updateTests, 2, 'Explicit tests are available even when automatic delivery is off.');
  assert.deepEqual(errors, []);
  console.log('PASS Slack notification profiles: unlinked is disabled, All/Balanced/None submit member-scoped profiles, pending saves disable the control, keyboard selection works, refusal retains the confirmed choice, stale adminEnabled false does not gate copy, no app hides it; existing notification status/test scenarios pass');
} finally {
  await browser.close();
  await server.close();
}
