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
const session = { user: { id: 'owner', name: 'Owner', email: 'owner@example.test' }, csrfToken: 'fixture', canManageInstance: true, organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project' }, { id: 'project-2', orgId: 'org-1', name: 'Other project' }] };
const settingsPath = '/api/v1/admin/organizations/org-1/chat/slack';
const verifyUrl = 'https://app.slack.com/app-settings/T1/A1/app-manifest';
const installed = { directMessages: true, workspaceId: 'T1', workspaceName: 'Acme', linkedPeople: 2, verifyUrl, updateAvailable: false, appVersion: 8, manifestVersion: 8, updateNotes: [], appUserId: 'UBOT', projectId: 'project-1', verifiedAt: '2026-11-20T00:00:00Z', connectedAt: '2026-11-20T00:00:00Z' };

async function run(theme) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
  page.setDefaultTimeout(10000);
  const errors = [], writes = [];
  page.on('pageerror', error => errors.push(error.message));
  let install = null, pending = null, failNextRead = false, readDelay = 0, updateConsent = false;
  let projectFailure, projectGate, readFailure;
  const threadListPath = `${settingsPath}/thread-list`;
  let threadList = { channel: null, options: [{ id: 'C1', name: 'private-list' }], unlinked: 0 };
  const snapshot = () => ({ provider: 'slack', available: true, requestUrl: 'https://team.example.test/api/v1/chat/slack/events/org-1', setup: { manifest: { display_information: { name: 'Hamster Fixture' } } }, install, pending, cooldownMinutes: 30 });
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
    if (path === `${settingsPath}/project` && method === 'PUT') {
      if (projectGate) await projectGate;
      if (projectFailure) return failure(route, projectFailure);
      install = { ...install, projectId: route.request().postDataJSON().projectId };
      return reply(route, snapshot());
    }
    if (path === threadListPath && method === 'GET') return reply(route, threadList);
    if (path === threadListPath && method === 'PUT') {
      const payload = route.request().postDataJSON();
      threadList = {
        ...threadList,
        channel: payload.channel,
        projectChannels: payload.projectChannels ?? threadList.projectChannels ?? [],
      };
      return reply(route, { channel: threadList.channel, projectChannels: threadList.projectChannels });
    }
    if (path === `${settingsPath}/decisions`) return reply(route, { decisions: [], next: null, summary: { posted: 0, postedLabelled: 0, helpful: 0, precision: null, silent: 0, silentLabelled: 0, shouldHavePosted: 0 } });
    if (path === `${settingsPath}/app` && method === 'PUT') return reply(route, { authorizeUrl: 'https://slack.com/oauth/v2/authorize?client_id=1.2&state=s' });
    if (path === `${settingsPath}/app/update`) {
      if (updateConsent) {
        updateConsent = false;
        pending = { appId: 'A1', failure: null, createdAt: '2026-11-20T00:00:00Z' };
        return reply(route, { authorizeUrl: 'https://slack.com/oauth/v2/authorize?client_id=1.2&state=s' });
      }
      pending = null;
      if (install) install = { ...install, updateAvailable: false };
      return reply(route, { authorizeUrl: null });
    }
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
    await showManifest.click();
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
    assert.equal(await slack.getByText(/message Hamster Fixture/).count(), 1, 'the next step is to message the app');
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
    await advanced.click();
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
    assert.equal(await slack.getByText(/message Hamster Fixture/).count(), 1, 'a new install says how to try it');
    assert.equal(await slack.getByText('/invite @Hamster Fixture').count(), 1);

    // A newer app version: Update takes a fresh token and needs no consent when no permission was added.
    install = { ...installed, updateAvailable: true, appVersion: 7, manifestVersion: 8, updateNotes: ['Image and file replies under a thread list parent become Hamster comments.'] };
    await open();
    await slack.getByRole('button', { name: 'Update', exact: true }).click();
    await slack.locator('#slack-config-token').fill('xoxe.xoxp-2-fixture');
    install = installed;
    await slack.getByRole('button', { name: 'Update', exact: true }).last().click();
    await page.getByText('Slack app updated.').waitFor();
    assert.deepEqual(writes.at(-1), { path: `${settingsPath}/app/update`, method: 'PUT', body: { providerToken: 'xoxe.xoxp-2-fixture' } });
    assert.equal(await slack.getByText('Update available').count(), 0, 'the Update button is the only notice');

    // New permissions: Allow in the popup finishes the update. The token form is not a second click.
    install = { ...installed, updateAvailable: true };
    updateConsent = true;
    await open();
    await slack.getByRole('button', { name: 'Update', exact: true }).click();
    await slack.locator('#slack-config-token').fill('xoxe.xoxp-3-fixture');
    const updatesBefore = writes.filter(write => write.path === `${settingsPath}/app/update`).length;
    const [consentPopup] = await Promise.all([
      page.waitForEvent('popup'),
      slack.getByRole('button', { name: 'Update', exact: true }).last().click(),
    ]);
    await consentPopup.waitForURL(/slack\.com\/oauth\/v2\/authorize/);
    await slack.getByText('Waiting for you in Slack').waitFor();
    assert.equal(await slack.getByRole('form', { name: 'Update the Slack app', exact: true }).count(), 0, 'Allow finishes the update; the token form does not stay up');
    install = { ...installed, updateAvailable: false };
    pending = null;
    await page.evaluate(() => window.dispatchEvent(new Event('focus')));
    await page.getByText('Slack app updated.').waitFor();
    assert.equal(writes.filter(write => write.path === `${settingsPath}/app/update`).length, updatesBefore + 1, 'Allow does not ask for the token again');

    // Connected and verified.
    await open();
    await slack.getByText('2 people linked').waitFor();
    const connectedTitle = slack.locator('.list-row-title').filter({ hasText: 'Acme' });
    assert.equal(await connectedTitle.getByText('2 people linked', { exact: true }).count(), 1, 'the workspace name and linked count share the title row');
    assert.equal(await connectedTitle.locator('.bg-success').count(), 1, 'a green dot marks the connected workspace');
    assert.equal(await slack.getByText('Connected', { exact: true }).count(), 0, 'the connected row does not say Connected');
    assert.equal(await slack.getByText('Needs one step: verify in Slack').count(), 0);
    assert.equal(await slack.getByText(/message Hamster Fixture/).count(), 0, 'the hint goes once someone is linked');

    // Split cards: Two-way sync card first, Mentions & DMs card below it. Quiet time and the org-wide direct-message switch do not exist.
    const projectRow = slack.locator('[data-slot="settings-row"]').filter({ hasText: 'Project Chief uses when someone @mentions Hamster or DMs it in Slack.' });
    const project = projectRow.getByRole('combobox', { name: 'Default project', exact: true });
    const projectWrites = () => writes.filter(write => write.path === `${settingsPath}/project`);
    const removedWrites = () => writes.filter(write => write.path.endsWith('/chat/decisions/cooldown') || write.path.endsWith('/direct-messages'));
    await slack.getByText('Mentions & DMs', { exact: true }).waitFor();
    await slack.getByText('Default project', { exact: true }).waitFor();
    await slack.getByText('Example project', { exact: true }).waitFor();
    await slack.getByText('Project Chief uses when someone @mentions Hamster or DMs it in Slack.', { exact: true }).waitFor();
    const threadListControl = slack.getByRole('combobox', { name: 'Two-way sync', exact: true });
    const threadListForm = slack.getByRole('form', { name: 'Two-way sync channel' });
    const threadListSave = threadListForm.getByRole('button', { name: 'Save changes', exact: true });
    await threadListControl.waitFor();
    assert.deepEqual(await threadListControl.locator('option').allTextContents(), ['Off', '#private-list']);
    assert.equal(await threadListSave.isDisabled(), true, 'Save changes is disabled when channel matches saved value');
    assert.equal(await slack.getByRole('spinbutton', { name: 'Minutes of quiet time', exact: true }).count(), 0);
    assert.equal(await slack.getByRole('switch', { name: 'Questions by direct message', exact: true }).count(), 0);
    assert.equal(await slack.getByRole('button', { name: 'Save', exact: true }).count(), 0, 'no inline Save button next to Refresh');
    assert.equal(await slack.getByRole('button', { name: 'Save changes', exact: true }).count(), 1, 'single card-footer Save changes button');
    // Verify Two-way sync card is above Mentions & DMs card.
    const syncBox = await threadListForm.boundingBox();
    const mentionsBox = await projectRow.boundingBox();
    assert.ok(syncBox && mentionsBox && syncBox.y < mentionsBox.y, 'Two-way sync card sits above Mentions & DMs card');

    // Saving a channel refreshes thread-list state (clearing stale problem and updating unlinked).
    threadList = { channel: 'C1', options: [{ id: 'C1', name: 'private-list' }], problem: 'Stale problem banner', unlinked: 0 };
    await open();
    await slack.getByText('Stale problem banner').waitFor();
    assert.equal(await threadListSave.isDisabled(), true, 'Save changes stays disabled when saved channel is unchanged');
    threadList = { channel: null, options: [{ id: 'C1', name: 'private-list' }], unlinked: 2 };
    await threadListControl.selectOption('');
    assert.equal(await threadListSave.isDisabled(), false, 'Save changes enables once channel changes');
    const refreshedAfterOff = page.waitForResponse(response => new URL(response.url()).pathname === threadListPath && response.request().method() === 'GET');
    await threadListSave.click();
    await refreshedAfterOff;
    await slack.getByText('Stale problem banner').waitFor({ state: 'hidden' });
    assert.equal(await slack.getByText('Stale problem banner').count(), 0, 'saving refreshes thread-list state and clears stale problem');
    assert.equal(await threadListSave.isDisabled(), true, 'Save changes disables again after saving');
    threadList = { channel: 'C1', options: [{ id: 'C1', name: 'private-list' }, { id: 'C2', name: 'platform-threads' }], unlinked: 1, projectChannels: [] };
    await threadListControl.selectOption('C1');
    const refreshedAfterOn = page.waitForResponse(response => new URL(response.url()).pathname === threadListPath && response.request().method() === 'GET');
    await threadListSave.click();
    await refreshedAfterOn;
    await slack.getByText(/1 person in this channel is not linked/).waitFor();
    assert.equal(await threadListSave.isDisabled(), true, 'Save changes disables after saving a channel');
    await shot('two-way-sync-collapsed');

    // Per-project channel overrides: expand, verify plain deduplicated #channel labels (no Default prefix),
    // verify untouched projects follow top default changes, override one project, save, and reset.
    const perProjectToggle = slack.getByRole('button', { name: /Route specific projects to different channels/ });
    assert.equal(await slack.getByText(/custom/).count(), 0, 'custom badge hidden when 0 overrides');
    await perProjectToggle.click();
    const perProjectRegion = slack.getByRole('region', { name: 'Route specific projects to different channels', exact: true });
    await perProjectRegion.waitFor();
    const exampleProjectSelect = perProjectRegion.getByRole('combobox', { name: 'Example project channel', exact: true });
    const otherProjectSelect = perProjectRegion.getByRole('combobox', { name: 'Other project channel', exact: true });
    assert.deepEqual(
      await exampleProjectSelect.locator('option').allTextContents(),
      ['Off', '#private-list', '#platform-threads'],
      'per-project options are plain deduplicated channel names with no Default prefix',
    );
    assert.equal(await exampleProjectSelect.inputValue(), 'channel:C1', 'untouched project displays current default channel');
    assert.equal(await otherProjectSelect.inputValue(), 'channel:C1');
    // Changing top default channel automatically updates untouched projects.
    await threadListControl.selectOption('C2');
    assert.equal(await exampleProjectSelect.inputValue(), 'channel:C2', 'untouched project follows top default change');
    assert.equal(await otherProjectSelect.inputValue(), 'channel:C2');
    await threadListControl.selectOption('C1');
    assert.equal(await threadListSave.isDisabled(), true, 'returning default channel to saved value clears dirty state');

    await otherProjectSelect.selectOption('channel:C2');
    assert.equal(await threadListSave.isDisabled(), false, 'Save changes enables when a per-project override changes');
    assert.equal(await slack.getByText('1 custom', { exact: true }).count(), 1, 'custom badge shows 1 custom');
    await shot('per-project-overrides');
    const refreshedAfterOverride = page.waitForResponse(response => new URL(response.url()).pathname === threadListPath && response.request().method() === 'GET');
    await threadListSave.click();
    await refreshedAfterOverride;
    assert.deepEqual(writes.at(-1), {
      path: threadListPath,
      method: 'PUT',
      body: {
        channel: 'C1',
        projectChannels: [{ projectId: 'project-2', mode: 'channel', channel: 'C2' }],
      },
    });
    assert.equal(await slack.getByText('1 custom', { exact: true }).count(), 1, 'custom badge persists after save');
    assert.equal(await threadListSave.isDisabled(), true, 'Save changes disables after saving overrides');
    // Selecting the current default channel clears the override back to inherit.
    await otherProjectSelect.selectOption('channel:C1');
    assert.equal(await slack.getByText('1 custom', { exact: true }).count(), 0, 'custom badge hides when override cleared');
    const refreshedAfterReset = page.waitForResponse(response => new URL(response.url()).pathname === threadListPath && response.request().method() === 'GET');
    await threadListSave.click();
    await refreshedAfterReset;
    assert.deepEqual(writes.at(-1), {
      path: threadListPath,
      method: 'PUT',
      body: {
        channel: 'C1',
        projectChannels: [],
      },
    });

    // Without a project chosen, two-way sync shows a clear note and prevents saving.
    install = { ...installed, projectId: null };
    threadList = { channel: null, options: [{ id: 'C1', name: 'private-list' }], unlinked: 0 };
    await open();
    await slack.getByText('Choose a default project below before turning on two-way sync.').waitFor();
    assert.equal(await threadListControl.isDisabled(), true, 'channel picker is disabled until a project is chosen');
    assert.equal(await threadListSave.isDisabled(), true, 'Save changes is disabled until a project is chosen');

    // Restore installed state with project for remaining layout & project-picker assertions.
    install = installed;
    await open();
    await threadListControl.waitFor();
    const manage = slack.getByRole('button', { name: 'Manage', exact: true });
    assert.equal(await manage.evaluate(button => getComputedStyle(button).backgroundColor === 'rgba(0, 0, 0, 0)'), false, 'Manage uses a visible standard button surface');
    for (const width of [1280, 390]) {
      await page.setViewportSize({ width, height: 1000 });
      await painted();
      const projectBox = await project.boundingBox();
      const projectLabel = await slack.getByText('Default project', { exact: true }).boundingBox();
      const region = await slack.boundingBox();
      assert.ok(projectBox && projectLabel && region, `Project stays on screen at ${width}px`);
      if (width >= 768) assert.ok(projectBox.x > projectLabel.x + projectLabel.width, `Project stays right of its label at ${width}px`);
      assert.ok(projectBox.x + projectBox.width <= region.x + region.width + 1, `Project stays inside Slack settings at ${width}px`);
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
    const focusedRefresh = page.waitForResponse(response => new URL(response.url()).pathname === settingsPath);
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await focusedRefresh; await painted();
    assert.equal(await slack.getByText('Example project', { exact: true }).count(), 1, 'Refreshing keeps the saved project');
    assert.equal(removedWrites().length, 0, 'The page does not save quiet time or the direct-message switch');
    const beforeProject = projectWrites().length;
    let releaseProject;
    projectGate = new Promise(resolve => { releaseProject = resolve; });
    await project.click();
    await page.getByRole('option', { name: 'Other project', exact: true }).click();
    await page.waitForFunction(() => document.querySelector('[data-slot="settings-row"] [role="combobox"]')?.closest('fieldset')?.disabled === true);
    assert.equal(await project.isDisabled(), true);
    assert.equal(await slack.getByText('Example project', { exact: true }).count(), 1, 'A pending save keeps the last persisted project');
    releaseProject(); projectGate = undefined;
    await slack.getByText('Other project', { exact: true }).waitFor();
    assert.equal(projectWrites().length, beforeProject + 1, 'Choosing a project sends one update');
    assert.deepEqual(projectWrites().at(-1).body, { projectId: 'project-2' });
    projectFailure = { code: 500, message: 'The project could not be saved.' };
    await project.click();
    await page.getByRole('option', { name: 'Example project', exact: true }).click();
    await page.locator('[data-sonner-toast]').filter({ hasText: projectFailure.message }).waitFor();
    assert.equal(await slack.getByText('Other project', { exact: true }).count(), 1, 'A failed save leaves the persisted project unchanged');
    projectFailure = undefined;
    await project.click();
    await page.getByRole('option', { name: 'Example project', exact: true }).click();
    await slack.getByText('Example project', { exact: true }).waitFor();
    assert.deepEqual(projectWrites().at(-1).body, { projectId: 'project-1' });
    assert.equal(removedWrites().length, 0);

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
    await project.waitFor();
    await manage.waitFor();
    await slack.getByRole('combobox', { name: 'Two-way sync', exact: true }).waitFor();
    readFailure = { code: 403, message: 'You no longer have access to Slack settings.' };
    const refused = page.waitForResponse(response => new URL(response.url()).pathname === settingsPath && response.status() === 403);
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await refused;
    await slack.getByRole('alert').filter({ hasText: readFailure.message }).waitFor();
    assert.equal(await project.count(), 0, 'Read refusal replaces the project control');
    assert.equal(await manage.count(), 0, 'Read refusal replaces Manage');
    assert.equal(await slack.getByRole('combobox', { name: 'Two-way sync', exact: true }).count(), 0, 'Read refusal replaces cached controls');
    assert.equal(await slack.getByRole('button', { name: 'Try again', exact: true }).count(), 0);
    assert.deepEqual(errors, []);
  } finally {
    await page.close();
  }
}

try {
  for (const theme of ['light', 'dark']) await run(theme);
  process.stdout.write('Slack settings: project row and private thread-list dropdown, skeleton and cached revisit, not connected, token form, waiting consent, connected without Verify, by-hand Request URL step and its refresh, next step, update and connected passed in light and dark.\n');
} finally {
  await browser.close();
  await server.close();
}
