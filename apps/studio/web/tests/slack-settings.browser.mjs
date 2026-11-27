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
const installed = { directMessages: true, workspaceId: 'T1', workspaceName: 'Acme', linkedPeople: 2, verifyUrl, updateAvailable: false, appUserId: 'UBOT', projectId: 'project-1', verifiedAt: '2026-11-20T00:00:00Z', connectedAt: '2026-11-20T00:00:00Z' };

async function run(theme) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
  page.setDefaultTimeout(10000);
  const errors = [], writes = [];
  page.on('pageerror', error => errors.push(error.message));
  let install = null, pending = null, failNextRead = false, readDelay = 0;
  let cooldownMinutes = 30, cooldownFailure, cooldownGate, directMessageFailure, directMessageGate, readFailure;
  const cooldownPath = '/api/v1/admin/organizations/org-1/chat/decisions/cooldown';
  const snapshot = () => ({ provider: 'slack', available: true, requestUrl: 'https://team.example.test/api/v1/chat/slack/events/org-1', setup: { manifest: { display_information: { name: 'Supabuild Fixture' } } }, install, pending, cooldownMinutes });
  const failure = (route, value) => reply(route, { error: value.message }, value.code);
  const painted = () => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  await page.addInitScript(value => localStorage.setItem('studio.appearance', value), theme);
  await page.route('**/auth/session', route => reply(route, session));
  // Studio's consent page is Slack's; the test only records that the browser was sent there.
  await page.route('https://slack.com/**', route => route.fulfill({ status: 200, contentType: 'text/html', body: 'slack' }));
  await page.route('**/api/**', async route => {
    const path = new URL(route.request().url()).pathname, method = route.request().method();
    if (method !== 'GET') writes.push({ path, method, body: route.request().postDataJSON() });
    if (path === settingsPath && readFailure) return failure(route, readFailure);
    if (path === settingsPath && failNextRead) { failNextRead = false; return reply(route, { error: { code: 'unavailable', message: 'Studio is restarting.' } }, 503); }
    if (path === settingsPath && readDelay) await new Promise(done => setTimeout(done, readDelay));
    if (path === settingsPath) return reply(route, snapshot());
    if (path === cooldownPath && method === 'PUT') {
      if (cooldownGate) await cooldownGate;
      if (cooldownFailure) return failure(route, cooldownFailure);
      cooldownMinutes = route.request().postDataJSON().cooldownMinutes;
      return reply(route, { cooldownMinutes });
    }
    if (path === `${settingsPath}/direct-messages` && method === 'PUT') {
      if (directMessageGate) await directMessageGate;
      if (directMessageFailure) return failure(route, directMessageFailure);
      install = { ...install, directMessages: route.request().postDataJSON().enabled };
      return reply(route, snapshot());
    }
    if (path === `${settingsPath}/decisions`) return reply(route, { decisions: [], next: null, summary: { posted: 0, postedLabelled: 0, helpful: 0, precision: null, silent: 0, silentLabelled: 0, shouldHavePosted: 0 } });
    if (path === `${settingsPath}/app` && method === 'PUT') return reply(route, { authorizeUrl: 'https://slack.com/oauth/v2/authorize?client_id=1.2&state=s' });
    if (path === `${settingsPath}/app/update`) return reply(route, { authorizeUrl: null });
    // The GitHub section on the same page, with nothing connected.
    if (path === '/api/v1/github/account') return reply(route, { configured: false, account: null, githubWaitingAuthorizations: [] });
    if (path.endsWith('/github') || path.startsWith('/api/v1/admin/github')) return reply(route, { configured: false, appSlug: null, installUrl: null, installations: [], repositories: [], repositoriesUnavailable: false, linkToListRepositories: false, githubWaitingAuthorizations: [], projectRepositories: [], projects: [], available: false, app: null, connected: { installations: 0, members: 0 } });
    return reply(route, []);
  });
  const slack = page.getByRole('region', { name: 'Slack', exact: true });
  const shot = async name => {
    if (!process.env.SLACK_SETTINGS_SCREENSHOTS) return;
    const viewer = page.getByRole('dialog', { name: /^(Show the manifest|Advanced: Request URL and manifest)$/ });
    await (await viewer.count() ? viewer : slack).screenshot({ path: `${process.env.SLACK_SETTINGS_SCREENSHOTS}/${name}-${theme}.png` });
  };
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
    const showManifest = slack.getByRole('button', { name: 'Show the manifest', exact: true });
    await showManifest.focus(); await page.keyboard.press('Enter');
    const manifestViewer = page.getByRole('dialog', { name: 'Show the manifest', exact: true });
    await manifestViewer.waitFor();
    const manifestText = manifestViewer.getByRole('textbox', { name: 'App manifest', exact: true });
    await manifestText.focus();
    assert.deepEqual(await manifestText.evaluate(input => [input.readOnly, input.selectionStart, input.selectionEnd]), [true, 0, (await manifestText.inputValue()).length], 'The readonly manifest still selects all when focused');
    assert.equal(await manifestViewer.getByRole('region', { name: 'Show the manifest content', exact: true }).count(), 1);
    await shot('by-hand-manifest-dialog');
    await page.keyboard.press('Escape');
    await manifestViewer.waitFor({ state: 'hidden' });
    assert.equal(await showManifest.evaluate(button => button === document.activeElement), true, 'Escape returns focus to the manifest action');
    await slack.getByRole('form', { name: 'Slack app credentials', exact: true }).waitFor();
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
    const replaceCredentials = slack.getByRole('button', { name: 'Replace credentials' });
    await replaceCredentials.waitFor();
    assert.equal(await replaceCredentials.evaluate(button => !!button.closest('.rounded-lg.border.bg-surface-control')), false, 'Replace credentials and Disconnect sit outside the bordered panel');
    assert.equal(await slack.getByText(/^Advanced/).count(), 0, 'no Advanced block for an app Studio made');
    assert.equal(await slack.getByText('Request URL').count(), 0, 'no Request URL for an app Studio made');
    assert.equal(await slack.getByRole('button', { name: 'Copy manifest' }).count(), 0, 'no manifest for an app Studio made');
    assert.equal(await slack.getByRole('link', { name: 'Open Slack' }).count(), 0, 'no Open Slack for an app Studio made');
    await shot('manage');
    await replaceCredentials.click();
    await slack.getByText('After you reinstall the app or change its signing secret. Linked people stay.').waitFor();
    await slack.getByRole('form', { name: 'Slack app credentials', exact: true }).waitFor();
    await slack.getByRole('button', { name: 'Cancel', exact: true }).click();
    await slack.getByRole('button', { name: 'Disconnect', exact: true }).click();
    await slack.getByRole('region', { name: 'Disconnect Slack', exact: true }).getByText('Disconnect Slack? The app stops answering and everyone\'s Slack link ends.').waitFor();
    await slack.getByRole('button', { name: 'Cancel', exact: true }).click();
    await slack.getByRole('button', { name: 'Close', exact: true }).click();

    // Made by hand, before Slack checks the Request URL: the step stays until Slack reaches Studio.
    install = { ...installed, verifyUrl: null, verifiedAt: null };
    await open();
    await slack.getByText('Needs one step: verify in Slack').waitFor();
    await slack.getByRole('button', { name: 'Manage' }).click();
    const advanced = slack.getByRole('button', { name: 'Advanced: Request URL and manifest', exact: true });
    await advanced.waitFor();
    assert.equal(await slack.getByText('Request URL', { exact: true }).count(), 0, 'Advanced details do not expand within the settings page');
    await shot('manage-by-hand');
    await advanced.focus(); await page.keyboard.press('Enter');
    const advancedViewer = page.getByRole('dialog', { name: 'Advanced: Request URL and manifest', exact: true });
    await advancedViewer.getByText('Request URL', { exact: true }).waitFor();
    await advancedViewer.getByRole('button', { name: 'Copy manifest' }).waitFor();
    await advancedViewer.getByRole('link', { name: 'Open Slack', exact: true }).waitFor();
    await advancedViewer.getByRole('textbox', { name: 'App manifest', exact: true }).waitFor();
    assert.equal(await advancedViewer.getByRole('button', { name: 'Show the manifest', exact: true }).count(), 0, 'Advanced contains the manifest directly, without a nested dialog');
    await shot('manage-by-hand-open');
    await page.keyboard.press('Escape');
    await advancedViewer.waitFor({ state: 'hidden' });
    assert.equal(await advanced.evaluate(button => button === document.activeElement), true, 'Closing Advanced returns to its action');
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
    assert.equal(await slack.getByRole('status').getByText('/invite @Supabuild Fixture').count(), 1);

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
    const connectedTitle = slack.locator('.list-row-title').filter({ hasText: 'Acme' });
    assert.equal(await connectedTitle.getByText('2 people linked', { exact: true }).count(), 1, 'the workspace name and linked count share the title row');
    assert.equal(await connectedTitle.locator('.bg-success').count(), 1, 'a green dot marks the connected workspace');
    assert.equal(await slack.getByText('Connected', { exact: true }).count(), 0, 'the connected row does not say Connected');
    assert.equal(await slack.getByText('Needs one step: verify in Slack').count(), 0);
    assert.equal(await slack.getByText(/message Supabuild Fixture/).count(), 0, 'the hint goes once someone is linked');

    // Inline controls keep the persisted setting separate from an unfinished edit or pending write.
    const quiet = slack.getByRole('spinbutton', { name: 'Minutes of quiet time', exact: true });
    const directMessages = slack.getByRole('switch', { name: 'Questions by direct message', exact: true });
    const quietWrites = () => writes.filter(write => write.path === cooldownPath);
    assert.equal(await quiet.inputValue(), '30');
    assert.equal(await directMessages.getAttribute('aria-checked'), 'true');
    assert.equal(await slack.getByRole('button', { name: 'Save', exact: true }).count(), await slack.getByRole('form', { name: 'Thread list channel' }).getByRole('button', { name: 'Save', exact: true }).count(), 'quiet time has no Save button of its own');
    const manage = slack.getByRole('button', { name: 'Manage', exact: true });
    assert.equal(await manage.evaluate(button => getComputedStyle(button).backgroundColor === 'rgba(0, 0, 0, 0)'), false, 'Manage uses a visible standard button surface');
    for (const width of [1280, 390]) {
      await page.setViewportSize({ width, height: 1000 });
      await painted();
      const switchBox = await directMessages.boundingBox();
      const switchLabel = await slack.getByText('Questions by direct message', { exact: true }).boundingBox();
      const inputBox = await quiet.boundingBox();
      assert.ok(switchBox.x > switchLabel.x + switchLabel.width, `The switch stays right of its label at ${width}px`);
      assert.ok(inputBox.width <= 80, `Quiet time remains compact at ${width}px`);
      await page.waitForFunction(wide => {
        const title = [...document.querySelectorAll('.list-row-title')].find(node => node.textContent.includes('Acme') && node.textContent.includes('2 people linked'));
        const name = title && [...title.querySelectorAll('span')].find(node => node.textContent === 'Acme');
        const count = title && [...title.querySelectorAll('span')].find(node => node.textContent.trim() === '2 people linked');
        if (!name || !count) return false;
        const nameBox = name.getBoundingClientRect(), countBox = count.getBoundingClientRect();
        const shared = Math.min(nameBox.bottom, countBox.bottom) - Math.max(nameBox.top, countBox.top);
        if (!(shared > Math.min(nameBox.height, countBox.height) / 2)) return false;
        if (!wide) return true;
        const manageButton = [...document.querySelectorAll('button')].find(node => node.textContent.trim() === 'Manage');
        if (!manageButton) return false;
        const manageBox = manageButton.getBoundingClientRect();
        return Math.min(nameBox.bottom, manageBox.bottom) - Math.max(nameBox.top, manageBox.top) > Math.min(nameBox.height, manageBox.height) / 2;
      }, width >= 1280, { timeout: 3000 });
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      await shot(`controls-${width}`);
    }
    await page.setViewportSize({ width: 1280, height: 1000 });
    await quiet.focus();
    cooldownMinutes = 31;
    const focusedRefresh = page.waitForResponse(response => new URL(response.url()).pathname === settingsPath);
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await focusedRefresh; await painted();
    assert.equal(await quiet.inputValue(), '30', 'Refreshing does not replace the value while it is being edited');
    const beforeEdit = quietWrites().length;
    await quiet.fill('45');
    assert.equal(quietWrites().length, beforeEdit, 'Typing does not save each keystroke');
    cooldownFailure = { code: 500, message: 'Quiet time could not be saved.' };
    await quiet.blur();
    await painted();
    await slack.getByRole('alert').filter({ hasText: cooldownFailure.message }).waitFor();
    assert.equal(await quiet.inputValue(), '45', 'A failed save keeps the user draft');
    assert.equal(cooldownMinutes, 31, 'A failed save leaves the persisted value unchanged');
    cooldownMinutes = 35;
    const refresh = page.waitForResponse(response => new URL(response.url()).pathname === settingsPath);
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await refresh; await painted();
    assert.equal(await quiet.inputValue(), '45', 'A background refresh does not overwrite the draft');
    cooldownFailure = undefined;
    let releaseCooldown;
    cooldownGate = new Promise(resolve => { releaseCooldown = resolve; });
    await quiet.press('Enter');
    assert.equal(await quiet.isDisabled(), true);
    assert.equal(await directMessages.isDisabled(), true);
    assert.equal(await quiet.getAttribute('aria-busy'), 'true');
    await quiet.blur();
    assert.equal(quietWrites().length, beforeEdit + 2, 'Enter followed by blur sends only one pending update');
    releaseCooldown(); cooldownGate = undefined;
    await page.waitForFunction(() => !document.querySelector('input[name="cooldownMinutes"]').disabled);
    assert.equal(cooldownMinutes, 45);
    assert.equal(await quiet.inputValue(), '45');
    assert.deepEqual(quietWrites().at(-1).body, { cooldownMinutes: 45 });
    const beforeInvalid = quietWrites().length;
    await quiet.fill('1441'); await quiet.press('Enter');
    assert.equal(await quiet.getAttribute('aria-invalid'), 'true');
    assert.equal(quietWrites().length, beforeInvalid, 'Out-of-range values do not leave the input');
    await quiet.fill('0'); await quiet.press('Enter');
    await page.waitForFunction(() => !document.querySelector('input[name="cooldownMinutes"]').disabled);
    assert.equal(cooldownMinutes, 0, 'Zero still turns quiet time off');
    assert.deepEqual(quietWrites().at(-1).body, { cooldownMinutes: 0 });
    const beforeUnchanged = quietWrites().length;
    await quiet.blur(); await painted();
    assert.equal(quietWrites().length, beforeUnchanged, 'Leaving an unchanged value does not save again');
    await quiet.fill('1440'); await quiet.blur();
    await page.waitForFunction(() => !document.querySelector('input[name="cooldownMinutes"]').disabled);
    assert.equal(cooldownMinutes, 1440, 'The existing upper limit remains valid');
    let releaseDirectMessages;
    directMessageGate = new Promise(resolve => { releaseDirectMessages = resolve; });
    await directMessages.click();
    assert.equal(await directMessages.isDisabled(), true);
    assert.equal(await directMessages.getAttribute('aria-checked'), 'true', 'Pending changes keep the last persisted switch value');
    releaseDirectMessages(); directMessageGate = undefined;
    await page.waitForFunction(() => document.querySelector('[role="switch"]').getAttribute('aria-checked') === 'false');
    directMessageFailure = { code: 500, message: 'Direct-message questions could not be changed.' };
    await directMessages.click();
    await page.locator('[data-sonner-toast]').filter({ hasText: directMessageFailure.message }).waitFor();
    assert.equal(await directMessages.getAttribute('aria-checked'), 'false');
    directMessageFailure = undefined;
    await directMessages.click();
    await page.waitForFunction(() => document.querySelector('[role="switch"]').getAttribute('aria-checked') === 'true');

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
    readFailure = { code: 503, message: 'Slack settings are temporarily unavailable.' };
    await page.reload();
    await slack.getByRole('alert').filter({ hasText: readFailure.message }).waitFor();
    readFailure = undefined;
    await slack.getByRole('button', { name: 'Try again', exact: true }).click();
    await directMessages.waitFor();
    readFailure = { code: 403, message: 'You no longer have access to Slack settings.' };
    const refused = page.waitForResponse(response => new URL(response.url()).pathname === settingsPath && response.status() === 403);
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await refused;
    await slack.getByRole('alert').filter({ hasText: readFailure.message }).waitFor();
    assert.equal(await directMessages.count(), 0, 'Read refusal replaces cached controls');
    assert.equal(await quiet.count(), 0);
    assert.equal(await slack.getByRole('button', { name: 'Try again', exact: true }).count(), 0);
    assert.deepEqual(errors, []);
  } finally {
    await page.close();
  }
}

try {
  for (const theme of ['light', 'dark']) await run(theme);
  process.stdout.write('Slack settings: inline switches and completed-edit quiet time with pending/errors/recovery, skeleton and cached revisit, not connected, token form, waiting consent, connected without Verify, by-hand Request URL step and its refresh, next step, update and connected passed in light and dark.\n');
} finally {
  await browser.close();
  await server.close();
}
