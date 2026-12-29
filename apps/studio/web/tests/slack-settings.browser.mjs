import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { liveToastWith } from './toasts.mjs';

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
  let readFailure, threadListWriteError = null, alignmentWriteError = null, writeDelay = 0;
  const threadListPath = `${settingsPath}/thread-list`;
  const alignmentPath = `${settingsPath}/alignment-channel`;
  const originFeedbackPath = `${settingsPath}/origin-feedback`;
  let originFeedbackReads = 0;
  let threadList = { channel: null, options: [{ id: 'C1', name: 'private-list' }], unlinked: 0 };
  let alignment = { channel: null, options: [{ id: 'C1', name: 'private-list' }], unlinked: 0 };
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
      install = { ...install, projectId: route.request().postDataJSON().projectId };
      return reply(route, snapshot());
    }
    if (path === threadListPath && method === 'GET') return reply(route, threadList);
    if (path === threadListPath && method === 'PUT') {
      if (writeDelay) await new Promise(done => setTimeout(done, writeDelay));
      if (threadListWriteError) {
        const err = threadListWriteError;
        threadListWriteError = null;
        return failure(route, err);
      }
      const payload = route.request().postDataJSON();
      threadList = {
        ...threadList,
        channel: payload.channel,
        projectChannels: payload.projectChannels ?? threadList.projectChannels ?? [],
      };
      return reply(route, { channel: threadList.channel, projectChannels: threadList.projectChannels });
    }
    if (path === alignmentPath && method === 'GET') return reply(route, alignment);
    if (path === alignmentPath && method === 'PUT') {
      if (writeDelay) await new Promise(done => setTimeout(done, writeDelay));
      if (alignmentWriteError) {
        const err = alignmentWriteError;
        alignmentWriteError = null;
        return failure(route, err);
      }
      const payload = route.request().postDataJSON();
      alignment = {
        ...alignment,
        channel: payload.channel,
        projectChannels: payload.projectChannels ?? alignment.projectChannels ?? [],
      };
      return reply(route, { channel: alignment.channel, projectChannels: alignment.projectChannels });
    }
    if (path === originFeedbackPath) {
      originFeedbackReads += 1;
      return reply(route, { enabled: true });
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
  const slack = page.locator('section[data-slot="settings-section"]').filter({ has: page.getByRole('heading', { name: /Slack/ }) });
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
    assert.equal(await slack.getByRole('form', { name: 'Make the Slack app', exact: true }).getByText('Project', { exact: true }).count(), 0, 'The app reaches every project, so connecting asks for none');
    const [slackPopup] = await Promise.all([
      page.waitForEvent('popup'),
      slack.getByRole('button', { name: 'Continue to Slack' }).click(),
    ]);
    await slackPopup.waitForURL(/slack\.com\/oauth\/v2\/authorize/);
    assert.deepEqual(writes.at(-1), { path: `${settingsPath}/app`, method: 'PUT', body: { providerToken: 'xoxe.xoxp-1-fixture' } }, 'the token goes to Studio once, under the provider-neutral name');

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
    await slack.getByText('No one linked').waitFor();
    assert.equal(await slack.getByText(/message Hamster Fixture/).count(), 1, 'the next step is to message the app');
    const padding = await slack.getByText(/message Hamster Fixture/).evaluate(text => {
      const { paddingTop, paddingBottom } = getComputedStyle(text.closest('.divided-list-card > *'));
      return [paddingTop, paddingBottom];
    });
    assert.ok(parseFloat(padding[0]) > 0 && padding[0] === padding[1], `The next step keeps clear of the line above it: ${padding}`);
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
    await slack.getByText('2 linked').waitFor({ timeout: 8000 });

    // Connected with nobody linked yet: the next thing to do in Slack.
    install = { ...installed, linkedPeople: 0 };
    await open();
    await slack.getByText('No one linked').waitFor();
    assert.equal(await slack.getByText(/message Hamster Fixture/).count(), 1, 'a new install says how to try it');
    assert.equal(await slack.getByText('/invite @Hamster Fixture').count(), 1, 'the invite command appears once, in the footer chip');
    assert.equal(await slack.getByRole('button', { name: 'Copy command', exact: true }).count(), 1, 'only the footer chip copies the invite command');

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
    // The person was in the Slack popup and comes back.
    await page.evaluate(() => { window.dispatchEvent(new Event('blur')); window.dispatchEvent(new Event('focus')); });
    await page.getByText('Slack app updated.').waitFor();
    assert.equal(writes.filter(write => write.path === `${settingsPath}/app/update`).length, updatesBefore + 1, 'Allow does not ask for the token again');

    // Connected and verified.
    await open();
    await slack.getByText('2 linked').waitFor();
    const connectedTitle = slack.locator('.list-row-title').filter({ hasText: 'Acme' });
    assert.equal(await connectedTitle.getByText('2 linked', { exact: true }).count(), 1, 'the workspace name and linked count share the title row');
    assert.equal(await connectedTitle.locator('.bg-success').count(), 1, 'a green dot marks the connected workspace');
    assert.equal(await slack.getByText('Connected', { exact: true }).count(), 0, 'the connected row does not say Connected');
    assert.equal(await slack.getByText('Needs one step: verify in Slack').count(), 0);
    assert.equal(await slack.getByText(/message Hamster Fixture/).count(), 0, 'the hint goes once someone is linked');
    assert.equal(await slack.getByRole('heading', { name: 'Work in Slack', exact: true }).count(), 1);
    assert.equal(await slack.getByText('Channel routing', { exact: true }).count(), 0, 'the Channel routing heading is gone');
    assert.equal(await slack.getByRole('button', { name: /Route specific projects/ }).count(), 0, 'project override toggles are gone');

    const removedWrites = () => writes.filter(write => write.path.endsWith('/chat/decisions/cooldown') || write.path.endsWith('/direct-messages') || write.path.endsWith('/project'));
    assert.equal(await slack.getByText('Mentions & DMs', { exact: true }).count(), 0, 'Mentions & DMs card is removed');
    assert.equal(await slack.getByText('Default project', { exact: true }).count(), 0, 'Default project row is removed');
    assert.equal(await slack.getByRole('combobox', { name: 'Default project', exact: true }).count(), 0, 'Default project combobox is removed');
    assert.equal(await slack.getByText('Updates in the starting conversation', { exact: true }).count(), 0, 'Updates in the starting conversation toggle is removed');
    assert.equal(await slack.getByRole('switch', { name: 'Updates in the starting conversation' }).count(), 0, 'Updates in the starting conversation switch is removed');
    assert.equal(originFeedbackReads, 0, 'origin-feedback endpoint is not fetched when toggle is removed');

    const threadListControl = slack.getByRole('combobox', { name: 'Default thread updates', exact: true });
    const alignmentControl = slack.getByRole('combobox', { name: 'Default decisions', exact: true });
    const refreshChannelsBtn = slack.getByRole('button', { name: 'Refresh channel list', exact: true });
    const routingTable = slack.getByRole('table', { name: 'Slack channel routing', exact: true });
    await threadListControl.waitFor();
    await alignmentControl.waitFor();
    assert.deepEqual(await threadListControl.locator('option').allTextContents(), ['Off', '#private-list']);
    assert.equal(await slack.getByRole('spinbutton', { name: 'Minutes of quiet time', exact: true }).count(), 0);
    assert.equal(await slack.getByRole('switch', { name: 'Questions by direct message', exact: true }).count(), 0);
    assert.equal(await slack.getByRole('button', { name: 'Save', exact: true }).count(), 0, 'no inline Save button');
    assert.equal(await slack.getByRole('button', { name: 'Save changes', exact: true }).count(), 0, 'zero Save changes buttons with auto-save');
    assert.equal(await refreshChannelsBtn.count(), 1, 'single shared Refresh channel list button');
    assert.equal(await slack.getByRole('button', { name: 'Copy command', exact: true }).count(), 1, 'invite chip has a copy control');

    threadList = { channel: 'C1', options: [{ id: 'C1', name: 'private-list' }], problem: 'Stale problem banner', unlinked: 0 };
    await open();
    await slack.getByText('Stale problem banner').waitFor();
    threadList = { channel: null, options: [{ id: 'C1', name: 'private-list' }], unlinked: 2 };
    writeDelay = 250;
    const refreshedAfterOff = page.waitForResponse(response => new URL(response.url()).pathname === threadListPath && response.request().method() === 'GET');
    await threadListControl.selectOption('');
    await routingTable.getByRole('status').filter({ hasText: 'Applying…' }).waitFor();
    assert.equal(await threadListControl.isDisabled(), true, 'picker disables while save is in flight');
    assert.equal(await refreshChannelsBtn.isDisabled(), true, 'Refresh channel list disables while save is in flight');
    await refreshedAfterOff;
    writeDelay = 0;
    await liveToastWith(page, 'Thread updates channel saved.');
    assert.equal(await routingTable.getByRole('status').filter({ hasText: 'Saved' }).count(), 0, 'no inline Saved indicator in Thread updates');
    await slack.getByText('Stale problem banner').waitFor({ state: 'hidden' });
    assert.equal(await slack.getByText('Stale problem banner').count(), 0, 'auto-saving refreshes thread-list state and clears stale problem');
    assert.equal(await threadListControl.isDisabled(), false, 'picker re-enables after save completes');

    threadList = { channel: 'C1', options: [{ id: 'C1', name: 'private-list' }, { id: 'C2', name: 'platform-threads' }], unlinked: 1, projectChannels: [] };
    alignment = { channel: null, options: [{ id: 'C1', name: 'private-list' }, { id: 'C2', name: 'platform-threads' }], unlinked: 0, projectChannels: [] };
    const refreshedAfterOn = page.waitForResponse(response => new URL(response.url()).pathname === threadListPath && response.request().method() === 'GET');
    await threadListControl.selectOption('C1');
    await refreshedAfterOn;
    await slack.getByText(/1 teammate can read but not reply/).waitFor();
    await liveToastWith(page, 'Thread updates channel saved.');
    assert.equal(await routingTable.getByRole('status').filter({ hasText: 'Saved' }).count(), 0, 'no inline Saved indicator after enabling Thread updates');

    threadListWriteError = { code: 400, message: 'Invite the app to #platform-threads before selecting it.' };
    await threadListControl.selectOption('C2');
    await routingTable.getByRole('alert').filter({ hasText: 'Invite the app to #platform-threads before selecting it.' }).waitFor();
    assert.equal(await threadListControl.inputValue(), 'C1', 'failed default save reverts dropdown to last saved channel');

    threadList = {
      channel: 'C1',
      options: [
        { id: 'C1', name: 'private-list' },
        { id: 'C2', name: 'platform-threads' },
        { id: 'C3', name: 'newly-invited' },
      ],
      unlinked: 1,
      projectChannels: [],
    };
    alignment = {
      channel: null,
      options: [
        { id: 'C1', name: 'private-list' },
        { id: 'C2', name: 'platform-threads' },
        { id: 'C3', name: 'newly-invited' },
      ],
      unlinked: 0,
      projectChannels: [],
    };
    const [explicitThreadRefresh, explicitAlignRefresh] = await Promise.all([
      page.waitForResponse(response => {
        const parsed = new URL(response.url());
        return parsed.pathname === threadListPath && response.request().method() === 'GET' && parsed.searchParams.get('refresh') === 'true';
      }),
      page.waitForResponse(response => {
        const parsed = new URL(response.url());
        return parsed.pathname === alignmentPath && response.request().method() === 'GET' && parsed.searchParams.get('refresh') === 'true';
      }),
      refreshChannelsBtn.click(),
    ]);
    assert.ok(explicitThreadRefresh && explicitAlignRefresh, 'Refresh channel list refreshes both columns');
    assert.deepEqual(
      await threadListControl.locator('option').allTextContents(),
      ['Off', '#private-list', '#platform-threads', '#newly-invited'],
      'Refresh channel list loads newly invited channels for Thread updates',
    );
    assert.deepEqual(
      await alignmentControl.locator('option').allTextContents(),
      ['Off', '#private-list', '#platform-threads', '#newly-invited'],
      'Refresh channel list loads newly invited channels for Decisions',
    );
    threadList = { channel: 'C1', options: [{ id: 'C1', name: 'private-list' }, { id: 'C2', name: 'platform-threads' }], unlinked: 1, projectChannels: [] };
    alignment = { channel: null, options: [{ id: 'C1', name: 'private-list' }, { id: 'C2', name: 'platform-threads' }], unlinked: 0, projectChannels: [], restrictedProjects: ['project-2'] };
    await refreshChannelsBtn.click();
    await page.waitForFunction(() => {
      const select = document.querySelector('#slack-thread-list');
      return select && select.options.length === 3;
    });
    await shot('two-way-sync-collapsed');

    const exampleProjectSelect = slack.getByRole('combobox', { name: 'Example project thread updates', exact: true });
    const otherProjectSelect = slack.getByRole('combobox', { name: 'Other project thread updates', exact: true });
    assert.deepEqual(
      await exampleProjectSelect.locator('option').allTextContents(),
      ['Default', 'Off', '#private-list', '#platform-threads'],
      'project rows offer Default, Off, and channel names',
    );
    assert.equal(await exampleProjectSelect.inputValue(), 'default', 'untouched project displays Default');
    assert.equal(await otherProjectSelect.inputValue(), 'default');
    const otherDecisions = slack.getByRole('combobox', { name: 'Other project decisions', exact: true });
    const exampleDecisions = slack.getByRole('combobox', { name: 'Example project decisions', exact: true });
    const otherRow = otherDecisions.locator('xpath=ancestor::tr[1]');
    const exampleRow = exampleProjectSelect.locator('xpath=ancestor::tr[1]');
    const privateHint = 'Private project, so its decisions skip the Default channel and stay off until you pick a private channel.';
    assert.equal(await slack.getByText('Needs its own private channel').count(), 0, 'the old restricted-project line is gone');
    assert.equal(await exampleRow.getByText('Private project', { exact: true }).count(), 0, 'an unrestricted project has no Private project subtext');
    assert.equal(await otherRow.getByText('Private project', { exact: true }).count(), 1, 'a restricted project shows Private project under its name');
    const privateLock = otherRow.getByRole('button', { name: privateHint, exact: true });
    await privateLock.waitFor();
    assert.equal(await privateLock.getAttribute('title'), privateHint, 'the lock names the private-project rule on hover');
    assert.equal(await privateLock.evaluate(node => node.tabIndex >= 0), true, 'the lock is keyboard focusable');
    await privateLock.hover();
    await page.getByRole('tooltip').filter({ hasText: privateHint }).waitFor();
    await page.mouse.move(0, 0);
    await otherProjectSelect.focus();
    await page.keyboard.press('Shift+Tab');
    await page.getByRole('tooltip').filter({ hasText: privateHint }).waitFor();
    const lockFocusFill = await privateLock.evaluate(node => getComputedStyle(node).backgroundColor);
    assert.notEqual(lockFocusFill, 'rgba(0, 0, 0, 0)', 'keyboard focus on the lock shows a visible fill');
    assert.notEqual(lockFocusFill, 'transparent', 'keyboard focus on the lock shows a visible fill');
    assert.equal(await exampleDecisions.inputValue(), 'default', 'an unrestricted project still shows Default for Decisions');
    assert.equal(await otherDecisions.inputValue(), 'off', 'a restricted project with no override shows Off for Decisions');
    assert.deepEqual(
      await otherDecisions.locator('option').allTextContents(),
      ['Off', '#private-list', '#platform-threads'],
      'a restricted Decisions select lists Off first, then private channels',
    );
    assert.deepEqual(
      await exampleDecisions.locator('option').allTextContents(),
      ['Default', 'Off', '#private-list', '#platform-threads'],
      'an unrestricted Decisions select still offers Default',
    );
    assert.deepEqual(
      await otherProjectSelect.locator('option').allTextContents(),
      ['Default', 'Off', '#private-list', '#platform-threads'],
      'Thread updates for a restricted project still offer Default',
    );
    const rowHeights = await page.evaluate(() => {
      const rows = [...document.querySelectorAll('table[aria-label="Slack channel routing"] tbody tr')];
      return rows.map(row => Math.round(row.getBoundingClientRect().height));
    });
    assert.ok(rowHeights.length >= 3, 'the routing table has a Default row and project rows');
    assert.ok(Math.abs(rowHeights[1] - rowHeights[2]) <= 8, 'a private project row stays the same height as the other project rows');
    await page.setViewportSize({ width: 375, height: 1000 });
    await painted();
    assert.equal(await otherRow.getByText('Private project', { exact: true }).count(), 1, 'the stacked phone layout keeps Private project subtext');
    assert.equal(await otherRow.getByRole('button', { name: privateHint, exact: true }).count(), 1, 'the stacked phone layout keeps the lock');
    await page.setViewportSize({ width: 1280, height: 1000 });
    await painted();

    const refreshedAfterDefaultC2 = page.waitForResponse(response => new URL(response.url()).pathname === threadListPath && response.request().method() === 'GET');
    await threadListControl.selectOption('C2');
    await refreshedAfterDefaultC2;
    assert.equal(await exampleProjectSelect.inputValue(), 'default', 'untouched project still shows Default after the default channel changes');
    assert.equal(await otherProjectSelect.inputValue(), 'default');
    assert.equal(await otherDecisions.inputValue(), 'off', 'a restricted project still shows Off after the Default decisions channel changes');
    const refreshedAfterDefaultC1 = page.waitForResponse(response => new URL(response.url()).pathname === threadListPath && response.request().method() === 'GET');
    await threadListControl.selectOption('C1');
    await refreshedAfterDefaultC1;

    const refreshedAfterOverride = page.waitForResponse(response => new URL(response.url()).pathname === threadListPath && response.request().method() === 'GET');
    await otherProjectSelect.selectOption('channel:C2');
    await refreshedAfterOverride;
    await shot('per-project-overrides');
    assert.deepEqual(writes.at(-1), {
      path: threadListPath,
      method: 'PUT',
      body: {
        channel: 'C1',
        projectChannels: [{ projectId: 'project-2', mode: 'channel', channel: 'C2' }],
      },
    });
    const refreshedAfterReset = page.waitForResponse(response => new URL(response.url()).pathname === threadListPath && response.request().method() === 'GET');
    await otherProjectSelect.selectOption('default');
    await refreshedAfterReset;
    assert.equal(await otherProjectSelect.inputValue(), 'default', 'Default clears a project override');
    assert.deepEqual(writes.at(-1), {
      path: threadListPath,
      method: 'PUT',
      body: {
        channel: 'C1',
        projectChannels: [],
      },
    });

    const refreshedAfterAlignDefault = page.waitForResponse(response => new URL(response.url()).pathname === alignmentPath && response.request().method() === 'GET');
    await alignmentControl.selectOption('C1');
    await refreshedAfterAlignDefault;
    await liveToastWith(page, 'Decisions channel saved.');
    assert.equal(await routingTable.getByRole('status').filter({ hasText: 'Saved' }).count(), 0, 'no inline Saved indicator in Decisions');
    assert.deepEqual(writes.at(-1), {
      path: alignmentPath,
      method: 'PUT',
      body: { channel: 'C1', projectChannels: [] },
    });

    const alignOtherSelect = slack.getByRole('combobox', { name: 'Other project decisions', exact: true });
    const refreshedAfterAlignProject = page.waitForResponse(response => new URL(response.url()).pathname === alignmentPath && response.request().method() === 'GET');
    await alignOtherSelect.selectOption('channel:C2');
    await refreshedAfterAlignProject;
    assert.equal(await slack.getByText('Needs its own private channel').count(), 0, 'the old restricted-project line stays gone after a dedicated channel');
    assert.equal(await alignOtherSelect.locator('xpath=ancestor::tr[1]').getByText('Private project', { exact: true }).count(), 1, 'the lock and Private project subtext stay after a dedicated channel');
    const refreshedAfterAlignOff = page.waitForResponse(response => new URL(response.url()).pathname === alignmentPath && response.request().method() === 'GET');
    await alignOtherSelect.selectOption('off');
    await refreshedAfterAlignOff;
    assert.equal(await alignOtherSelect.inputValue(), 'off', 'Off on a restricted project returns to the inherited Off');
    assert.deepEqual(writes.at(-1), {
      path: alignmentPath,
      method: 'PUT',
      body: {
        channel: 'C1',
        projectChannels: [],
      },
    });
    const refreshedAfterAlignProjectAgain = page.waitForResponse(response => new URL(response.url()).pathname === alignmentPath && response.request().method() === 'GET');
    await alignOtherSelect.selectOption('channel:C2');
    await refreshedAfterAlignProjectAgain;
    assert.deepEqual(writes.at(-1), {
      path: alignmentPath,
      method: 'PUT',
      body: {
        channel: 'C1',
        projectChannels: [{ projectId: 'project-2', mode: 'channel', channel: 'C2' }],
      },
    });
    alignmentWriteError = { code: 400, message: '#private-list has 1 human member not linked to Hamster.' };
    await alignOtherSelect.selectOption('off');
    await routingTable.getByRole('alert').filter({ hasText: '#private-list has 1 human member not linked to Hamster.' }).waitFor();
    assert.equal(await alignOtherSelect.inputValue(), 'channel:C2', 'failed per-project save reverts dropdown to last saved channel');

    await page.context().grantPermissions(['clipboard-read', 'clipboard-write']);
    await slack.getByRole('button', { name: 'Copy command', exact: true }).click();
    assert.equal(await page.evaluate(() => navigator.clipboard.readText()), '/invite @Hamster Fixture');
    await slack.getByText('Copied', { exact: true }).waitFor();

    // Even when install.projectId is null, two-way sync stays usable because org projects exist and routing is automatic.
    install = { ...installed, projectId: null };
    threadList = { channel: null, options: [{ id: 'C1', name: 'private-list' }], unlinked: 0 };
    await open();
    assert.equal(await threadListControl.isDisabled(), false, 'channel picker stays enabled when org projects exist');

    // Restore installed state for remaining layout assertions.
    install = installed;
    await open();
    await threadListControl.waitFor();
    const manage = slack.getByRole('button', { name: 'Manage', exact: true });
    assert.equal(await manage.evaluate(button => getComputedStyle(button).backgroundColor === 'rgba(0, 0, 0, 0)'), false, 'Manage uses a visible standard button surface');
    for (const width of [1280, 390]) {
      await page.setViewportSize({ width, height: 1000 });
      await painted();
      const syncBox = await routingTable.boundingBox();
      const region = await slack.boundingBox();
      assert.ok(syncBox && region, `channel routing stays on screen at ${width}px`);
      assert.ok(syncBox.x + syncBox.width <= region.x + region.width + 1, `channel routing stays inside Slack settings at ${width}px`);
      const selectLayout = await page.evaluate(() => {
        const box = id => {
          const node = document.getElementById(id);
          const rect = node.getBoundingClientRect();
          return { left: Math.round(rect.left), right: Math.round(rect.right), width: Math.round(rect.width) };
        };
        const label = [...document.querySelectorAll('span')].find(node => node.textContent === 'Thread updates' && node.className.includes('@xl/table:hidden'));
        return {
          thread: box('slack-thread-list'),
          decisions: box('slack-alignment-channel'),
          threadLabelHeight: label ? Math.round(label.getBoundingClientRect().height) : 0,
        };
      });
      assert.equal(selectLayout.thread.width, selectLayout.decisions.width, `Thread updates and Decisions selects share one width at ${width}px`);
      if (width < 1280) {
        assert.equal(selectLayout.thread.left, selectLayout.decisions.left, `stacked selects share a left edge at ${width}px`);
        assert.equal(selectLayout.thread.right, selectLayout.decisions.right, `stacked selects share a right edge at ${width}px`);
        assert.ok(selectLayout.threadLabelHeight > 0 && selectLayout.threadLabelHeight < 24, `Thread updates stays on one line at ${width}px`);
      }
      await page.waitForFunction(wide => {
        const title = [...document.querySelectorAll('.list-row-title')].find(node => node.textContent.includes('Acme') && node.textContent.includes('2 linked'));
        const name = title && [...title.querySelectorAll('span')].find(node => node.textContent === 'Acme');
        const count = title && [...title.querySelectorAll('span')].find(node => node.textContent.trim() === '2 linked');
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
    assert.equal(removedWrites().length, 0, 'The page does not save quiet time, direct-message switch, or manual project override');

    // A slow read: a layout-matched skeleton, no blank gap, no spinner; the card replaces it in place.
    readDelay = 1500;
    await page.reload();
    await page.locator('[data-slot=settings-skeleton]').first().waitFor();
    assert.equal(await slack.count(), 0, 'the skeleton stands in until Slack settings arrive');
    await slack.waitFor();
    assert.equal(await page.locator('[data-slot=settings-skeleton]').count(), 0, 'the skeleton goes when data arrives');

    // Revisit: the last answer shows at once, and the read refreshes it in the background.
    // Thread-list options are served immediately from TanStack React Query cache (staleTime: 60s)
    // without refetching or emptying the channel picker.
    let threadListRevisitReads = 0;
    const countRevisitThreadList = request => {
      if (new URL(request.url()).pathname === threadListPath && request.method() === 'GET') {
        threadListRevisitReads += 1;
      }
    };
    page.on('request', countRevisitThreadList);
    await page.goto(`${base}#settings/organization`);
    await page.getByRole('heading', { name: 'Agents', exact: true }).waitFor({ state: 'detached' });
    install = { ...installed, linkedPeople: 5 };
    await page.goto(`${base}#settings/organization-agents`);
    await slack.getByText('2 linked').waitFor({ timeout: 800 });
    assert.equal(await slack.locator('[data-slot=settings-skeleton]').count(), 0, 'a revisit shows cached Slack settings, not a skeleton');
    assert.deepEqual(
      await slack.getByRole('combobox', { name: 'Default thread updates', exact: true }).locator('option').allTextContents(),
      ['Off', '#private-list'],
      'revisiting Slack settings renders cached channels immediately without emptying the picker',
    );
    assert.equal(threadListRevisitReads, 0, 'revisiting within staleTime reuses React Query cache without refetching thread-list');
    page.off('request', countRevisitThreadList);
    await slack.getByText('5 linked').waitFor({ timeout: 6000 });
    readDelay = 0;
    readFailure = { code: 503, message: 'Slack settings are temporarily unavailable.' };
    await page.reload();
    await slack.getByRole('alert').filter({ hasText: readFailure.message }).waitFor();
    readFailure = undefined;
    await slack.getByRole('button', { name: 'Try again', exact: true }).click();
    await manage.waitFor();
    await slack.getByRole('combobox', { name: 'Default thread updates', exact: true }).waitFor();
    readFailure = { code: 403, message: 'You no longer have access to Slack settings.' };
    const refused = page.waitForResponse(response => new URL(response.url()).pathname === settingsPath && response.status() === 403);
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await refused;
    await slack.getByRole('alert').filter({ hasText: readFailure.message }).waitFor();
    assert.equal(await manage.count(), 0, 'Read refusal replaces Manage');
    assert.equal(await slack.getByRole('combobox', { name: 'Default thread updates', exact: true }).count(), 0, 'Read refusal replaces cached controls');
    assert.equal(await slack.getByRole('button', { name: 'Try again', exact: true }).count(), 0);
    assert.deepEqual(errors, []);
  } finally {
    await page.close();
  }
}

// With no project, the channel rows send the admin to the page that creates one.
async function noProjects() {
  const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
  page.setDefaultTimeout(10000);
  try {
    await page.route('**/auth/session', route => reply(route, { ...session, projects: [] }));
    await page.route('**/api/**', route => {
      const path = new URL(route.request().url()).pathname;
      if (path === settingsPath) return reply(route, { provider: 'slack', available: true, requestUrl: 'https://team.example.test/api/v1/chat/slack/events/org-1', setup: { manifest: {} }, install: { ...installed, projectId: null }, pending: null, cooldownMinutes: 30 });
      if (path === `${settingsPath}/thread-list` || path === `${settingsPath}/alignment-channel`) return reply(route, { channel: null, options: [{ id: 'C1', name: 'private-list' }], unlinked: 0 });
      if (path === `${settingsPath}/origin-feedback`) return reply(route, { enabled: true });
      return reply(route, []);
    });
    await page.goto(`${base}#settings/organization-agents`);
    const links = page.getByRole('link', { name: /^Create a project in / });
    await links.first().waitFor();
    assert.equal(await links.count(), 1, 'the Work in Slack card links to project creation');
    assert.deepEqual(await links.evaluateAll(all => all.map(link => link.getAttribute('href'))), ['#settings/projects']);
    await links.first().click();
    await page.waitForFunction(() => location.hash === '#settings/projects');
  } finally {
    await page.close();
  }
}

try {
  for (const theme of ['light', 'dark']) await run(theme);
  await noProjects();
  process.stdout.write('Slack settings: Work in Slack routing table, Default and override, copy chip, skeleton and cached revisit, not connected, token form, waiting consent, connected without Verify, by-hand Request URL step and its refresh, next step, update and connected passed in light and dark; with no project, the card links to the Projects page.\n');
} finally {
  await browser.close();
  await server.close();
}
