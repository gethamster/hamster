import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

// Settings → Organization → Agents → Slack against a mocked Studio: each state of an organization's app,
// what the token form sends, that an app Studio made needs no Verify step, and where Update goes.
const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const base = server.resolvedUrls.local[0];
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
const session = { user: { id: 'owner', name: 'Owner', email: 'owner@example.test' }, csrfToken: 'fixture', canManageInstance: true, organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project' }] };
const settingsPath = '/api/v1/admin/organizations/org-1/chat/slack';
const verifyUrl = 'https://app.slack.com/app-settings/T1/A1/app-manifest';
const installed = { workspaceId: 'T1', workspaceName: 'Acme', linkedPeople: 2, verifyUrl, updateAvailable: false, appUserId: 'UBOT', projectId: 'project-1', verifiedAt: '2026-11-20T00:00:00Z', connectedAt: '2026-11-20T00:00:00Z' };

async function run(theme) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
  page.setDefaultTimeout(10000);
  const errors = [], writes = [];
  page.on('pageerror', error => errors.push(error.message));
  let install = null, pending = null, failNextRead = false, readDelay = 0;
  await page.addInitScript(value => localStorage.setItem('studio.appearance', value), theme);
  await page.route('**/auth/session', route => reply(route, session));
  // Studio's consent page is Slack's; the test only records that the browser was sent there.
  await page.route('https://slack.com/**', route => route.fulfill({ status: 200, contentType: 'text/html', body: 'slack' }));
  await page.route('**/api/**', async route => {
    const path = new URL(route.request().url()).pathname, method = route.request().method();
    if (method !== 'GET') writes.push({ path, method, body: route.request().postDataJSON() });
    if (path === settingsPath && failNextRead) { failNextRead = false; return reply(route, { error: { code: 'unavailable', message: 'Studio is restarting.' } }, 503); }
    if (path === settingsPath && readDelay) await new Promise(done => setTimeout(done, readDelay));
    if (path === settingsPath) return reply(route, { provider: 'slack', available: true, requestUrl: 'https://team.example.test/api/v1/chat/slack/events/org-1', setup: { manifest: { display_information: { name: 'Supabuild Fixture' } } }, install, pending });
    if (path === `${settingsPath}/decisions`) return reply(route, { decisions: [], next: null, summary: { posted: 0, postedLabelled: 0, helpful: 0, precision: null, silent: 0, silentLabelled: 0, shouldHavePosted: 0 } });
    if (path === `${settingsPath}/app` && method === 'PUT') return reply(route, { authorizeUrl: 'https://slack.com/oauth/v2/authorize?client_id=1.2&state=s' });
    if (path === `${settingsPath}/app/update`) return reply(route, { authorizeUrl: null });
    // The GitHub section on the same page, with nothing connected.
    if (path === '/api/v1/github/account') return reply(route, { configured: false, account: null, githubWaitingAuthorizations: [] });
    if (path.endsWith('/github') || path.startsWith('/api/v1/admin/github')) return reply(route, { configured: false, appSlug: null, installUrl: null, installations: [], repositories: [], repositoriesUnavailable: false, linkToListRepositories: false, githubWaitingAuthorizations: [], projectRepositories: [], projects: [], available: false, app: null, connected: { installations: 0, members: 0 } });
    return reply(route, []);
  });
  const slack = page.getByRole('region', { name: 'Slack', exact: true });
  const shot = async name => { if (process.env.SLACK_SETTINGS_SCREENSHOTS) await slack.screenshot({ path: `${process.env.SLACK_SETTINGS_SCREENSHOTS}/${name}-${theme}.png` }); };
  const open = async () => { await page.goto(`${base}#settings/organization-agents`); await page.reload(); await slack.waitFor(); };
  try {
    // Not connected: one token, with the page that makes it one click away.
    await open();
    await slack.getByText('Not connected').waitFor();
    await slack.getByRole('button', { name: 'Connect' }).click();
    assert.equal(await slack.getByRole('link', { name: /api\.slack\.com\/apps/ }).count() > 0, true, 'the token step links the page that makes the token');
    assert.equal(await slack.getByText(/not the Refresh Token/).count(), 1, 'the steps name the token to copy before submit');
    await shot('setup');
    await slack.getByRole('button', { name: 'Set up by hand instead' }).click();
    await slack.getByRole('button', { name: 'Copy manifest' }).waitFor();
    await shot('by-hand');
    await slack.getByRole('button', { name: 'Cancel' }).click();
    await slack.getByRole('button', { name: 'Connect' }).click();
    await slack.locator('#slack-config-token').fill('xoxe.xoxp-1-fixture');
    const [slackPopup] = await Promise.all([
      page.waitForEvent('popup'),
      slack.getByRole('button', { name: 'Continue to Slack' }).click(),
    ]);
    await slackPopup.waitForURL(/slack\.com\/oauth\/v2\/authorize/);
    assert.deepEqual(writes.at(-1), { path: `${settingsPath}/app`, method: 'PUT', body: { providerToken: 'xoxe.xoxp-1-fixture', projectId: 'project-1' } }, 'the token goes to Studio once, under the provider-neutral name');

    // Waiting for consent: why the last try failed, and the way back to Slack.
    pending = { appId: 'A1', failure: 'The app was not allowed in Slack. Choose Continue in Slack to try again.', createdAt: '2026-11-20T00:00:00Z' };
    await open();
    await slack.getByText('Waiting for you in Slack').waitFor();
    assert.equal(await slack.getByText(/was not allowed in Slack/).count(), 1, 'a failed consent says why');
    assert.equal(await slack.getByRole('button', { name: 'Continue in Slack' }).count(), 1);
    pending = { ...pending, failure: null };
    await open();
    await slack.getByText(/This page updates by itself/).waitFor();
    await shot('pending');

    // Allowed, before any event: an app Studio made is connected at once, with the next step and no Verify step.
    pending = null; install = { ...installed, verifiedAt: null, linkedPeople: 0 };
    await open();
    await slack.getByText('No one linked yet').waitFor();
    assert.equal(await slack.getByText(/message Supabuild Fixture/).count(), 1, 'the next step is to message the app');
    assert.equal(await slack.getByText(/verify/i).count(), 0, 'no Verify step for an app Studio made');
    await shot('connected');
    // Manage shows neither the Request URL nor the manifest for an app Studio made: Studio set them and keeps them current.
    await slack.getByRole('button', { name: 'Manage' }).click();
    await slack.getByRole('button', { name: 'Replace credentials' }).waitFor();
    assert.equal(await slack.getByText(/^Advanced/).count(), 0, 'no Advanced block for an app Studio made');
    assert.equal(await slack.getByText('Request URL').count(), 0, 'no Request URL for an app Studio made');
    assert.equal(await slack.getByRole('button', { name: 'Copy manifest' }).count(), 0, 'no manifest for an app Studio made');
    assert.equal(await slack.getByRole('link', { name: 'Open Slack' }).count(), 0, 'no Open Slack for an app Studio made');
    await shot('manage');

    // Made by hand, before Slack checks the Request URL: the step stays until Slack reaches Studio.
    install = { ...installed, verifyUrl: null, verifiedAt: null };
    await open();
    await slack.getByText('Needs one step: verify in Slack').waitFor();
    await slack.getByRole('button', { name: 'Manage' }).click();
    await slack.getByText(/^Advanced/).waitFor();
    assert.equal(await slack.getByText('Request URL', { exact: true }).isVisible(), false, 'an app made by hand keeps its Request URL under Advanced, collapsed');
    await shot('manage-by-hand');
    await slack.getByText(/^Advanced/).click();
    await slack.getByText('Request URL', { exact: true }).waitFor();
    await slack.getByRole('button', { name: 'Copy manifest' }).waitFor();
    await shot('manage-by-hand-open');
    await slack.getByRole('button', { name: 'Close' }).click();
    // The check happens in Slack: the page notices without a reload or a tab switch, even after a failed read.
    failNextRead = true;
    await page.waitForTimeout(6000);
    assert.equal(await slack.getByText('Needs one step: verify in Slack').count(), 1, 'a failed background check keeps the step on screen');
    install = { ...installed, verifyUrl: null };
    await slack.getByText('2 people linked').waitFor({ timeout: 8000 });

    // Connected with nobody linked yet: the next thing to do in Slack.
    install = { ...installed, linkedPeople: 0 };
    await open();
    await slack.getByText('No one linked yet').waitFor();
    assert.equal(await slack.getByText(/message Supabuild Fixture/).count(), 1, 'a new install says how to try it');
    assert.equal(await slack.getByText('/invite @Supabuild Fixture').count(), 1);

    // A newer app version: Update takes a fresh token and needs no consent when no permission was added.
    install = { ...installed, updateAvailable: true };
    await open();
    await slack.getByText('Update available').waitFor();
    await slack.getByRole('button', { name: 'Update', exact: true }).click();
    await slack.locator('#slack-config-token').fill('xoxe.xoxp-2-fixture');
    install = installed;
    await slack.getByRole('button', { name: 'Update', exact: true }).last().click();
    await page.getByText('Slack app updated.').waitFor();
    assert.deepEqual(writes.at(-1), { path: `${settingsPath}/app/update`, method: 'PUT', body: { providerToken: 'xoxe.xoxp-2-fixture' } });

    // Connected and verified.
    await open();
    await slack.getByText('2 people linked').waitFor();
    assert.equal(await slack.getByText('Connected', { exact: true }).count(), 1, 'a Connected badge');
    assert.equal(await slack.getByText('Needs one step: verify in Slack').count(), 0);
    assert.equal(await slack.getByText(/message Supabuild Fixture/).count(), 0, 'the hint goes once someone is linked');

    // A slow read: a layout-matched skeleton, no blank gap, no spinner; the card replaces it in place.
    readDelay = 1500;
    await page.reload();
    await page.locator('[data-slot=settings-skeleton]').first().waitFor();
    assert.equal(await slack.count(), 0, 'the skeleton stands in until Slack settings arrive');
    await slack.waitFor();
    assert.equal(await page.locator('[data-slot=settings-skeleton]').count(), 0, 'the skeleton goes when data arrives');

    // Revisit: the last answer shows at once, and the read refreshes it in the background.
    await page.goto(`${base}#settings/organization`);
    await page.getByRole('heading', { name: 'Agents', exact: true }).waitFor({ state: 'detached' });
    install = { ...installed, linkedPeople: 5 };
    await page.goto(`${base}#settings/organization-agents`);
    await slack.getByText('2 people linked').waitFor({ timeout: 800 });
    assert.equal(await slack.locator('[data-slot=settings-skeleton]').count(), 0, 'a revisit shows cached Slack settings, not a skeleton');
    await slack.getByText('5 people linked').waitFor({ timeout: 6000 });
    readDelay = 0;
    assert.deepEqual(errors, []);
  } finally {
    await page.close();
  }
}

try {
  for (const theme of ['light', 'dark']) await run(theme);
  process.stdout.write('Slack settings: skeleton and cached revisit, not connected, token form, waiting consent, connected without Verify, by-hand Request URL step and its refresh, next step, update and connected passed in light and dark.\n');
} finally {
  await browser.close();
  await server.close();
}
