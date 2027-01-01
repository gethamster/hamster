// UI fixture: the Slack accounts linked to the member, in Settings > Agents.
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
const path = '/api/v1/organizations/org-1/chat/slack/accounts';
const all = [
  { id: 'link-1', userId: 'U0ANA', name: 'Ana Reyes', linkedAt: '2026-11-20T10:00:00Z' },
  { id: 'link-2', userId: 'U0OTHER', name: null, linkedAt: '2026-12-02T10:00:00Z' },
  { id: 'link-3', userId: 'U0CONTRACT', name: 'Ana (contractor workspace profile with a long name)', linkedAt: '2026-12-09T10:00:00Z' },
];
let accounts = all, refuse = false;
const deletes = [];

try {
  await page.route('**/api/**', route => reply(route, []));
  await page.route('**/auth/session', route => reply(route, {
    user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true,
    organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }],
    projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project', canManageAccess: true }],
  }));
  await page.route('**/api/v1/git-connections', route => reply(route, { connections: [], gitUrl: 'https://studio.example.test/git' }));
  await page.route('**/api/v1/agent-connections', route => reply(route, { connections: [], mcpUrl: 'https://studio.example.test/mcp', oauthClients: [], levels: [{ value: 'balanced', label: 'Balanced', meaning: 'Questions.' }] }));
  await page.route('**/api/v1/organizations/org-1/updates', route => reply(route, { setUp: false, declined: false, destinations: [], lastDeliveredAt: null, slack: null }));
  await page.route('**/api/v1/organizations/org-1/chat/slack/direct-messages', route => reply(route, { installed: true, linked: accounts.length > 0, enabled: true, profile: 'balanced' }));
  await page.route(`**${path}**`, route => {
    const url = new URL(route.request().url()).pathname;
    if (route.request().method() === 'DELETE') {
      deletes.push(url.slice(path.length));
      if (refuse) return reply(route, { error: 'Could not disconnect it. Try again.' }, 400);
      accounts = url === path ? [] : accounts.filter(account => !url.endsWith(account.id));
    }
    return reply(route, accounts);
  });
  const section = page.locator('section[data-slot="settings-section"]').filter({ has: page.getByRole('heading', { name: 'Linked Slack accounts' }) });
  const rows = section.getByRole('listitem');
  const open = async () => { await page.goto(`${server.resolvedUrls.local[0]}#settings/agents`); await page.reload(); await page.getByText('Slack direct messages', { exact: true }).waitFor(); };
  const capture = async name => {
    const directory = process.env.SLACK_ACCOUNTS_SCREENSHOTS;
    if (!directory) return;
    await mkdir(directory, { recursive: true });
    for (const [width, theme] of [[1280, 'light'], [1280, 'dark'], [390, 'light'], [390, 'dark']]) {
      await page.setViewportSize({ width, height: 1000 });
      await page.evaluate(theme => document.documentElement.classList.toggle('dark', theme === 'dark'), theme);
      await section.scrollIntoViewIfNeeded();
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, `${name} fits ${width}px`);
      await page.screenshot({ path: `${directory}/${name}-${width}-${theme}.png`, animations: 'disabled' });
    }
    await page.setViewportSize({ width: 1280, height: 1000 });
    await page.evaluate(() => document.documentElement.classList.remove('dark'));
  };

  // Every linked account is listed, one without a name by its Slack id.
  await open();
  await section.waitFor();
  assert.equal(await rows.count(), 3);
  await rows.nth(0).getByText('Slack user U0ANA', { exact: false }).waitFor();
  await rows.nth(1).getByText('U0OTHER', { exact: true }).waitFor();
  await capture('three-accounts');

  // Keyboard only: open, cancel with Escape (focus returns), open again, and confirm.
  const second = section.getByRole('button', { name: 'Disconnect U0OTHER', exact: true });
  await second.focus();
  await page.keyboard.press('Enter');
  const question = section.getByRole('region', { name: 'Disconnect U0OTHER' });
  await question.waitFor();
  await question.getByText('This Slack account can no longer use Hamster as you', { exact: false }).waitFor();
  assert.equal(await question.getByRole('button', { name: 'Cancel' }).evaluate(node => node === document.activeElement), true, 'a stray Enter never disconnects');
  await capture('confirm-one');
  await question.getByRole('button', { name: 'Cancel' }).focus();
  await page.keyboard.press('Escape');
  await question.waitFor({ state: 'detached' });
  assert.equal(await second.evaluate(node => node === document.activeElement), true, 'Cancel returns focus');
  assert.deepEqual(deletes, []);
  await page.keyboard.press('Enter');
  await question.waitFor();
  await page.keyboard.press('Shift+Tab');
  await page.keyboard.press('Enter');
  await page.waitForFunction(() => document.querySelectorAll('section[data-slot="settings-section"] li').length === 2);
  assert.deepEqual(deletes, ['/link-2']);

  // A refusal says why and keeps the list.
  refuse = true;
  await section.getByRole('button', { name: 'Disconnect Ana Reyes', exact: true }).click();
  await section.getByRole('region', { name: 'Disconnect Ana Reyes' }).getByRole('button', { name: 'Disconnect', exact: true }).click();
  await page.getByText('Could not disconnect it. Try again.').waitFor();
  assert.equal(await rows.count(), 2);
  refuse = false;
  await section.getByRole('button', { name: 'Cancel' }).click();

  // All at once; the direct-message row then says Slack is not linked.
  await section.getByRole('button', { name: 'Disconnect all', exact: true }).click();
  const every = section.getByRole('region', { name: 'Disconnect all Slack accounts' });
  await every.getByText('Disconnect all 2 Slack accounts?', { exact: false }).waitFor();
  await capture('confirm-all');
  await every.getByRole('button', { name: 'Disconnect all', exact: true }).click();
  await section.waitFor({ state: 'detached' });
  assert.equal(deletes.at(-1), '');
  await page.getByText("Slack isn't linked.", { exact: false }).waitFor();

  // One account: no "Disconnect all".
  accounts = all.slice(0, 1);
  await open();
  await section.waitFor();
  assert.equal(await section.getByRole('button', { name: 'Disconnect all' }).count(), 0);
  assert.deepEqual(errors, []);
  console.log('PASS linked Slack accounts: all listed, one or all disconnected, keyboard and Escape, refusal keeps the list, fits 390px');
} finally {
  await browser.close();
  await server.close();
}
