import assert from 'node:assert/strict';
import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { toastWith } from './toasts.mjs';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const base = server.resolvedUrls.local[0];
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
const session = { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true, organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project' }] };
const callbackUrl = 'https://studio.example.test/api/v1/github/callback';
const githubWeb = 'https://github.example.test';
const hamster = { available: true, app: { slug: 'hamster-system', own: false }, callbackUrl };
const own = { available: true, app: { slug: 'acme-studio', own: true }, callbackUrl };
const key = '-----BEGIN RSA PRIVATE KEY-----\nfixture\n-----END RSA PRIVATE KEY-----';
const screenshotRoot = process.env.GITHUB_APP_SCREENSHOT_DIR;

async function run(theme) {
  const page = await browser.newPage({ viewport: { width: 1440, height: 1100 }, deviceScaleFactor: 1 });
  page.setDefaultTimeout(10000);
  const errors = [], writes = [];
  page.on('pageerror', error => errors.push(error.message));
  let navigationCount = 0;
  page.on('framenavigated', frame => { if (frame === page.mainFrame()) navigationCount++; });
  // The server reports what is connected on every load, and refuses a change of App while anything is.
  const thread = 'A running thread still uses GitHub. Wait a minute, then select Disconnect GitHub for everyone again.';
  let app = hamster, connected = { installations: 1, members: 2 }, threads = 1, administrator = true, recent = true, appLoads = 0, organizationLoads = 0;
  let createRequests = 0, releaseCreate, releaseSave, delaySave = false;
  let failNextOrganizationLoad = false, failNextAppLoad = false;
  // A failure every organization or account read answers with until reset: { status, error }.
  let organizationFailure = null, accountFailure = null;
  let personalAccount = { login: 'fixture-owner', linkedAt: '2026-11-01T12:00:00Z' };
  const repositorySelection = { installationId: 1, id: 101, fullName: 'acme/example', defaultBranch: 'main', projectId: 'project-1', baseBranch: 'main', binder: 'fixture-owner' };
  let projectRepositories = [{ ...repositorySelection }];
  let mixedInstallations = false;
  let githubWaitingAuthorizations = [], linkToListRepositories = false;
  let accountLoads = 0;
  const directory = screenshotRoot;
  const measurements = {};
  if (directory) await mkdir(directory, { recursive: true });
  await page.addInitScript(value => localStorage.setItem('studio.appearance', value), theme);
  await page.addInitScript(() => { window.open = () => null; }); // a blocked popup sends this tab, which the test follows
  await page.route('**/auth/session', route => reply(route, { ...session, canManageInstance: administrator }));
  await page.route('**/api/**', async route => {
    const path = new URL(route.request().url()).pathname, method = route.request().method();
    if (method !== 'GET') writes.push({ path, method, body: route.request().postDataJSON() });
    if (path === '/api/v1/admin/organizations/org-1/chat/slack') return reply(route, { provider: 'slack', available: false, requestUrl: '', setup: { manifest: {} }, install: null, pending: null, cooldownMinutes: 0 });
    if (path === '/api/v1/github/account') {
      accountLoads++;
      if (method === 'GET' && accountFailure) return reply(route, { error: accountFailure.error }, accountFailure.status);
      if (method === 'DELETE') personalAccount = null;
      return reply(route, { configured: true, account: personalAccount, githubWaitingAuthorizations });
    }
    if (path === '/api/v1/admin/github/app' && method === 'GET') {
      appLoads++;
      if (failNextAppLoad) {
        return reply(route, { error: 'Could not refresh the GitHub App.' }, 400);
      }
    }
    // The server's own words for a sign-in older than five minutes, which name another page.
    if (path.startsWith('/api/v1/admin/github/app') && method !== 'GET' && !recent) return reply(route, { error: 'Sign in again to manage identity security.', code: 'reauthentication_required' }, 403);
    if (path === '/api/v1/admin/github/app/manifest' && method === 'POST') {
      createRequests++;
      await new Promise(resolve => { releaseCreate = resolve; });
      return reply(route, { error: 'GitHub could not create this App. Try again.' }, 422);
    }
    if (path === '/api/v1/admin/github/app/disconnect') {
      // The installation goes at once. A member whose thread still runs stays until it is asked again.
      const remains = threads-- > 0 ? thread : null;
      connected = { installations: 0, members: remains ? 1 : 0 };
      projectRepositories = [];
      return reply(route, { ...app, connected, remains });
    }
    if (path === '/api/v1/admin/github/app' && method === 'PUT') {
      if (delaySave) await new Promise(resolve => { releaseSave = resolve; });
      app = { ...own, app: { slug: route.request().postDataJSON().slug, own: true } };
    }
    if (path === '/api/v1/admin/github/app' && method === 'DELETE') app = hamster;
    if (path === '/api/v1/admin/organizations/org-1/github/installations/1' && method === 'DELETE') {
      connected = { ...connected, installations: 0 };
      projectRepositories = projectRepositories.filter(repository => repository.installationId !== 1);
      return reply(route, {});
    }
    if (path === '/api/v1/admin/organizations/org-1/github/installations' && method === 'POST') return reply(route, { redirectUrl: `${base}?githubConnected=1&githubScope=organization` });
    if (path === '/api/v1/admin/organizations/org-1/projects/project-1/repositories' && method === 'PUT') {
      projectRepositories = route.request().postDataJSON().repositories.map(repository => ({ ...repositorySelection, baseBranch: repository.baseBranch }));
      return reply(route, { projectId: 'project-1', repositories: projectRepositories.map(repository => repository.fullName) });
    }
    if (path.startsWith('/api/v1/admin/github/app')) return reply(route, { ...app, connected });
    if (path === '/api/v1/admin/organizations/org-1/github' || path === '/api/v1/admin/organizations/org-1/projects/project-1/github') {
      organizationLoads++;
      if (organizationFailure) return reply(route, { error: organizationFailure.error }, organizationFailure.status);
      if (failNextOrganizationLoad) {
        failNextOrganizationLoad = false;
        return reply(route, { error: 'Could not refresh GitHub installations.' }, 400);
      }
      return reply(route, { configured: true, appSlug: app.app?.slug ?? null, installUrl: app.app?.slug ? `${githubWeb}/apps/${app.app.slug}/installations/new` : null, installations: connected.installations ? [{ id: 1, account: 'acme', accountType: 'Organization' }, ...(mixedInstallations ? [{ id: 404, account: 'stale', accountType: 'Organization' }] : [])] : [], repositories: mixedInstallations ? [repositorySelection] : [], repositoriesUnavailable: false, linkToListRepositories, githubWaitingAuthorizations, projectRepositories, projects: [{ id: 'project-1', name: 'Example project' }] });
    }
    return reply(route, []);
  });
  const section = page.getByRole('region', { name: 'GitHub App', exact: true });
  // Returns focus to the window and waits until the failed read it starts has been handled.
  const failedFocusReload = async path => {
    const failed = page.waitForResponse(response => new URL(response.url()).pathname === path && response.status() >= 400);
    await page.evaluate(() => window.dispatchEvent(new Event('focus')));
    await (await failed).finished();
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  };
  const button = name => section.getByRole('button', { name, exact: true });
  const open = async (expand = true) => {
    await page.goto(`${base}#settings/integrations`);
    await page.reload();
    if (administrator) {
      await section.waitFor();
      const manage = button('Manage App');
      if (expand && await manage.count()) await manage.click();
    }
  };
  const idle = () => page.waitForFunction(() => document.querySelector('section[aria-label="GitHub App"]')?.getAttribute('aria-busy') === 'false');
  const form = page.getByRole('form', { name: 'Use an existing App' });
  const fill = async slug => {
    await form.getByLabel('App ID').fill('42');
    await form.getByLabel('Client ID').fill('Iv1.fixture');
    if (slug) await form.getByLabel('App slug').fill(slug);
    await form.getByLabel('Private key').fill(key);
    await form.getByLabel('Client secret').fill('fixture-secret');
  };
  const capture = async name => {
    await page.evaluate(() => document.fonts.ready);
    await section.scrollIntoViewIfNeeded();
    if (directory) await page.screenshot({ path: join(directory, `${name}-${theme}.png`), fullPage: true });
    measurements[name] = await page.evaluate(() => {
      const rect = element => {
        if (!element) return null;
        const { x, y, width, height } = element.getBoundingClientRect();
        return { x, y, width, height, right: x + width, bottom: y + height };
      };
      const app = document.querySelector('section[aria-label="GitHub App"]');
      const heading = [...document.querySelectorAll('h3')].find(element => element.textContent === 'Installations');
      const form = app?.querySelector('form');
      const confirmation = app?.querySelector('section[aria-label]');
      return {
        viewport: { width: innerWidth, devicePixelRatio },
        app: rect(app), appHeading: rect(app?.querySelector('h3')),
        neighboringSection: rect(heading?.parentElement), neighboringHeading: rect(heading),
        form: rect(form), confirmation: rect(confirmation),
        actions: [...((form || confirmation || app)?.querySelectorAll('button') ?? [])].map(element => ({ label: element.textContent, ...rect(element) })),
      };
    });
    const { app, neighboringSection, viewport } = measurements[name];
    assert.equal(viewport.width, 1440);
    assert.equal(viewport.devicePixelRatio, 1);
    assert.ok(app && neighboringSection, 'Both neighboring sections have measurable bounds');
    assert.ok(Math.abs(app.x - neighboringSection.x) <= 1, 'Neighboring section left edges match');
    assert.ok(Math.abs(app.right - neighboringSection.right) <= 1, 'Neighboring section right edges match');
    assert.ok(Math.abs(app.y - neighboringSection.bottom - 20) <= 1, 'App management stays 20px below the full installations section, including an expanded confirmation');
    measurements[name].spacing = { sectionGap: app.y - neighboringSection.bottom, leftEdgeDifference: app.x - neighboringSection.x, rightEdgeDifference: app.right - neighboringSection.right };
    if (directory) await writeFile(join(directory, `measurements-${theme}.json`), JSON.stringify(measurements, null, 2));
  };
  const actionsInOrder = async (container, primary) => {
    const buttons = container.getByRole('button');
    const form = await container.evaluate(element => element.tagName === 'FORM');
    assert.deepEqual(await buttons.allTextContents(), form ? ['Cancel', primary] : [primary, 'Cancel']);
    const first = await buttons.nth(0).boundingBox(), second = await buttons.nth(1).boundingBox();
    const bounds = await container.boundingBox();
    assert.ok(first && second && bounds);
    assert.ok(first.x < second.x && Math.abs(first.y - second.y) <= 1, 'Actions stay on one row');
    if (form) assert.ok(bounds.x + bounds.width - second.x - second.width < 32, 'Form actions align to the end edge');
    else assert.ok(first.x - bounds.x < 32, 'Confirmation actions keep their shared placement');
  };
  const disconnectedFact = async text => {
    const reason = `App changes are unavailable. ${text}`;
    await section.getByText(reason, { exact: true }).waitFor();
    assert.equal(await section.getByText(reason, { exact: true }).count(), 1);
    assert.equal((await section.textContent()).split(text).length - 1, 1, 'Connected count appears only once, inside the expanded reason');
  };
  async function existingDeviceApprovalsReplaceReconnectGuidance() {
    const previousAccount = personalAccount;
    const previousRepositories = projectRepositories;
    const approval = organizationId => ({
      organizationId,
      githubNextStep: { action: 'wait_for_device_approval', codeExpiresAt: new Date(Date.now() + 900000).toISOString() },
      githubNextStepAdvice: `An existing GitHub approval for ${organizationId} is still pending. Its code and verification URL are unavailable; wait for that attempt to finish or expire. Do not start another authorization.`,
    });
    githubWaitingAuthorizations = [approval('org-1'), approval('org-2')];
    const assertApprovals = async container => {
      for (const authorization of githubWaitingAuthorizations) {
        await container.getByText(authorization.githubNextStepAdvice, { exact: true }).waitFor();
        assert.equal(await container.getByText(authorization.organizationId, { exact: true }).count(), 0, 'Raw organization IDs do not form decorative labels.');
        assert.equal(await container.getByText(authorization.githubNextStepAdvice, { exact: true }).count(), 1);
      }
      assert.equal(await container.getByRole('status').locator('a, code').count(), 0, 'Waiting progress does not redisplay approval codes or verification links');
    };
    for (const account of [null, { ...previousAccount, relinkToMint: true, relinkToList: true }]) {
      personalAccount = account;
      await page.goto(`${base}?githubConnectionError=expired&githubScope=organization#settings/github`);
      await page.reload();
      const personal = page.getByRole('region', { name: 'GitHub account', exact: true });
      await assertApprovals(personal);
      assert.equal(await personal.getByRole('button', { name: account ? 'Reconnect' : 'Connect', exact: true }).count(), 1, 'An installation attempt does not replace a personal identity action');
      assert.equal(await personal.getByRole('alert').count(), account ? 2 : 0);
    }
    const source = page.getByRole('region', { name: 'Project repositories', exact: true });
    for (const mustLink of [true, false]) {
      linkToListRepositories = mustLink;
      projectRepositories = ['binder_not_linked', 'binder_must_reconnect', 'installation_not_connected'].map((waiting, index) => ({
        ...repositorySelection, id: 101 + index, fullName: `acme/waiting-${index}`, waiting,
        nextStep: githubWaitingAuthorizations[0].githubNextStep,
        nextStepAdvice: githubWaitingAuthorizations[0].githubNextStepAdvice,
      }));
      projectRepositories.push({ ...repositorySelection, id: 200, fullName: 'acme/foreign-binder', waiting: 'binder_not_linked', nextStep: { action: 'ask_repository_binder' } });
      await page.goto(`${base}#settings/projects/project-1/source`);
      await page.reload();
      await assertApprovals(source);
      assert.equal(await source.getByRole('button', { name: 'Connect installations', exact: true }).count(), 0);
      assert.equal(await source.getByText('Connect your own GitHub account', { exact: false }).count(), mustLink ? 1 : 0);
      assert.equal(await source.getByRole('button', { name: 'Reconnect GitHub', exact: true }).count(), mustLink ? 0 : 1);
      assert.equal(await source.getByText('No member linked in Studio', { exact: false }).count(), 0);
      assert.equal(await source.getByText('must reconnect their GitHub account once', { exact: false }).count(), 0);
      await source.getByRole('alert').filter({ hasText: 'acme/foreign-binder' }).waitFor();
      assert.equal(await source.getByRole('alert').filter({ hasText: 'acme/waiting-' }).count(), 0, 'Only the current binder approval replaces binder guidance');
    }

    // A code for organization A must not hide organization B's connection action.
    githubWaitingAuthorizations = [approval('org-2')];
    projectRepositories = [];
    const previousConnected = connected;
    connected = { installations: 0, members: 1 };
    await page.goto(`${base}#settings/projects/project-1/source`);
    await page.reload();
    await source.getByText(githubWaitingAuthorizations[0].githubNextStepAdvice, { exact: true }).waitFor();
    assert.equal(await source.getByRole('button', { name: 'Connect installations', exact: true }).count(), 1, 'Another organization remains actionable');

    // Expiry is a local render boundary, not a reason to fetch or start another code.
    await page.clock.install();
    const expiring = approval('org-1');
    expiring.githubNextStep.codeExpiresAt = new Date(await page.evaluate(() => Date.now()) + 60000).toISOString();
    githubWaitingAuthorizations = [expiring];
    await page.reload();
    await source.getByText(expiring.githubNextStepAdvice, { exact: true }).waitFor();
    assert.equal(await source.getByRole('button', { name: 'Connect installations', exact: true }).count(), 0);
    const loadsBeforeExpiry = organizationLoads;
    const writesBeforeExpiry = writes.length;
    await page.clock.fastForward(60001);
    await source.getByRole('button', { name: 'Connect installations', exact: true }).waitFor();
    assert.equal(await source.getByText(expiring.githubNextStepAdvice, { exact: true }).count(), 0);
    assert.equal(organizationLoads, loadsBeforeExpiry, 'Expiry restores the action without a fetch');
    assert.equal(writes.length, writesBeforeExpiry);
    await page.clock.resume();

    // Approval happens elsewhere; focus and visibility return reuse the page loader.
    for (const event of ['focus', 'visibilitychange']) {
      githubWaitingAuthorizations = [approval('org-1')];
      connected = { installations: 0, members: 1 };
      await page.reload();
      await source.getByText(githubWaitingAuthorizations[0].githubNextStepAdvice, { exact: true }).waitFor();
      const pendingAdvice = githubWaitingAuthorizations[0].githubNextStepAdvice;
      githubWaitingAuthorizations = [];
      connected = { installations: 1, members: 1 };
      const beforeReturn = organizationLoads;
      await page.evaluate(type => (type === 'focus' ? window : document).dispatchEvent(new Event(type)), event);
      await source.getByText(pendingAdvice, { exact: true }).waitFor({ state: 'detached' });
      assert.ok(organizationLoads > beforeReturn, event + ' reloads organization state');
      assert.equal(await source.getByRole('button', { name: 'Connect installations', exact: true }).count(), 0, 'Approved installation no longer needs connecting');

      personalAccount = null;
      githubWaitingAuthorizations = [approval('org-1')];
      await page.goto(`${base}#settings/github`);
      await page.reload();
      const personal = page.getByRole('region', { name: 'GitHub account', exact: true });
      await personal.getByText(githubWaitingAuthorizations[0].githubNextStepAdvice, { exact: true }).waitFor();
      githubWaitingAuthorizations = [];
      personalAccount = previousAccount;
      const beforeAccountReturn = accountLoads;
      await page.evaluate(type => (type === 'focus' ? window : document).dispatchEvent(new Event(type)), event);
      await personal.getByText(previousAccount.login, { exact: true }).waitFor();
      assert.ok(accountLoads > beforeAccountReturn, event + ' reloads personal state');
      assert.equal(await personal.getByText(pendingAdvice, { exact: true }).count(), 0);
      await page.goto(`${base}#settings/projects/project-1/source`);
    }
    connected = previousConnected;
    githubWaitingAuthorizations = [];
    linkToListRepositories = false;
    personalAccount = previousAccount;
    projectRepositories = previousRepositories;
  }
  try {
    // A project with no installation must offer the same GitHub handoff as Integrations.
    connected = { installations: 0, members: 1 };
    projectRepositories = [];
    await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/source', route => reply(route, { provider: 'github', ourGitAvailable: false, ourGitRepositories: [], repositories: [] }));
    await page.goto(`${base}#settings/projects/project-1/source`);
    const projectSource = page.getByRole('region', { name: 'Project repositories', exact: true });
    await projectSource.waitFor();
    await page.evaluate(() => document.fonts.ready);
    if (directory) await page.screenshot({ path: join(directory, `project-source-disconnected-${theme}.png`), fullPage: true });
    assert.equal(await projectSource.getByRole('link', { name: 'Install on GitHub', exact: true }).getAttribute('href'), `${githubWeb}/apps/hamster-system/installations/new`);
    assert.equal(await projectSource.getByRole('button', { name: 'Connect installations', exact: true }).count(), 1);
    assert.equal(appLoads, 0, 'Project Source does not load installation App management');
    await projectSource.getByRole('button', { name: 'Connect installations', exact: true }).click();
    await page.waitForURL('**#settings/integrations');
    assert.deepEqual(writes.at(-1), { path: '/api/v1/admin/organizations/org-1/github/installations', method: 'POST', body: null });
    connected = { installations: 1, members: 2 };
    for (const waiting of ['installation_not_connected', 'installation_gone']) {
      projectRepositories = [{ ...repositorySelection, waiting }];
      await page.goto(`${base}#settings/projects/project-1/source`);
      await page.reload();
      await projectSource.getByRole('button', { name: 'Connect installations', exact: true }).waitFor();
      assert.equal(await projectSource.getByRole('link', { name: 'Install on GitHub', exact: true }).count(), 1);
    }
    mixedInstallations = true;
    projectRepositories = [];
    await page.goto(`${base}#settings/projects/project-1/source`);
    await page.reload();
    await projectSource.getByRole('button', { name: 'Choose', exact: true }).click();
    await projectSource.getByRole('checkbox', { name: 'acme/example', exact: true }).check();
    await projectSource.getByRole('button', { name: 'Save', exact: true }).click();
    await projectSource.getByRole('button', { name: 'Save', exact: true }).waitFor({ state: 'detached' });
    await projectSource.getByText('acme/example: main', { exact: true }).waitFor();
    assert.equal(await page.getByText('Repositories saved.', { exact: true }).count(), 0, 'The row shows the saved selection; no success line repeats it');
    assert.deepEqual(writes.at(-1), {
      path: '/api/v1/admin/organizations/org-1/projects/project-1/repositories', method: 'PUT',
      body: { repositories: [{ installationId: 1, repositoryId: 101, baseBranch: 'main' }] },
    });
    mixedInstallations = false;
    projectRepositories = [{ ...repositorySelection }];
    await existingDeviceApprovalsReplaceReconnectGuidance();
    // A deleted binder is claimed by one save, without removing its selection or base branch.
    mixedInstallations = true;
    projectRepositories = [{ ...repositorySelection, baseBranch: 'release', binder: null, waiting: 'binder_gone' }];
    await page.goto(`${base}#settings/projects/project-1/source`);
    await page.reload();
    await projectSource.getByText('To bind a repository to yourself, select Choose, keep it selected, then Save;', { exact: false }).waitFor();
    assert.equal(await projectSource.getByText('remove it, save, then choose it again', { exact: false }).count(), 0);
    await projectSource.getByRole('button', { name: 'Choose', exact: true }).click();
    assert.ok(await projectSource.getByRole('checkbox', { name: 'acme/example', exact: true }).isChecked());
    const writesBeforeBinderClaim = writes.length;
    await projectSource.getByRole('button', { name: 'Save', exact: true }).click();
    await projectSource.getByRole('button', { name: 'Save', exact: true }).waitFor({ state: 'detached' });
    await projectSource.getByText('acme/example: release', { exact: true }).waitFor();
    assert.equal(writes.length, writesBeforeBinderClaim + 1, 'Claiming a deleted binder sends one save');
    assert.deepEqual(writes.at(-1), {
      path: '/api/v1/admin/organizations/org-1/projects/project-1/repositories', method: 'PUT',
      body: { repositories: [{ installationId: 1, repositoryId: 101, baseBranch: 'release' }] },
    });
    mixedInstallations = false;
    projectRepositories = [{ ...repositorySelection }];
    // An App read failure must not discard the independently loaded installations.
    failNextAppLoad = true;
    await page.goto(`${base}#settings/integrations`);
    const initialConnections = page.getByRole('region', { name: 'GitHub connections', exact: true });
    await initialConnections.getByText('Could not refresh the GitHub App.', { exact: true }).waitFor();
    await initialConnections.getByText('acme', { exact: true }).waitFor();
    assert.equal(await initialConnections.getByRole('button', { name: 'Disconnect', exact: true }).count(), 1);
    failNextAppLoad = false;
    await open();
    await section.getByText('Hamster App', { exact: true }).waitFor();
    // A focus reload that fails keeps the installations on screen and says nothing.
    organizationFailure = { status: 400, error: 'Could not refresh GitHub installations.' };
    await failedFocusReload('/api/v1/admin/organizations/org-1/github');
    assert.equal(await initialConnections.getByText('acme', { exact: true }).count(), 1, 'A failed focus reload keeps the last installations');
    assert.equal(await page.getByText(organizationFailure.error, { exact: true }).count(), 0, 'A failed focus reload shows no inline message');
    assert.equal(await toastWith(page, organizationFailure.error).count(), 0, 'A failed focus reload shows no toast');
    // A focus reload that loses access shows the server's refusal in place of the installations.
    organizationFailure = { status: 403, error: 'You no longer have access to this organization.' };
    await page.evaluate(() => window.dispatchEvent(new Event('focus')));
    await initialConnections.getByRole('alert').filter({ hasText: organizationFailure.error }).waitFor();
    assert.equal(await initialConnections.getByText('acme', { exact: true }).count(), 0, 'A refused reload drops the stale installations');
    assert.equal(await section.count(), 1, 'An organization refusal leaves the App, whose own read succeeded');
    assert.equal(await toastWith(page, organizationFailure.error).count(), 0, 'A refusal stays in place, not in a toast');
    organizationFailure = null;
    await open();
    await section.getByText('Hamster App', { exact: true }).waitFor();
    assert.equal(await section.getByText('hamster-system', { exact: true }).count(), 0, 'The platform App card does not repeat its bare slug');
    const installationIntro = page.getByRole('region', { name: 'GitHub connections', exact: true }).locator('p').filter({ hasText: /^Install / });
    assert.equal(await installationIntro.textContent(), 'Install the Hamster GitHub App on GitHub, then connect it here.');
    assert.equal(await installationIntro.getByRole('link').count(), 0, 'The intro does not repeat the installation link');
    assert.equal(await page.getByRole('link', { name: 'Install on GitHub', exact: true }).getAttribute('href'), `${githubWeb}/apps/hamster-system/installations/new`);
    await disconnectedFact('2 members and 1 installation are still connected.');
    assert.ok(await button('Create your own App').isDisabled());
    assert.ok(await button('Use an existing App').isDisabled());
    assert.equal(await button('Return to the Hamster App').count(), 0);

    // Disconnect GitHub for everyone, with its warning. A running thread leaves a member: the page says so, and it is asked again.
    const loadsBefore = organizationLoads;
    await button('Disconnect GitHub for everyone').click();
    const confirm = section.getByRole('region', { name: 'Disconnect GitHub for everyone', exact: true });
    await confirm.getByText('This disconnects every installation and removes every project’s repository selections. Every member must connect GitHub again.', { exact: true }).waitFor();
    assert.equal(await confirm.getByText('Disconnect GitHub for everyone?', { exact: false }).count(), 0);
    await actionsInOrder(confirm, 'Disconnect GitHub for everyone');
    failNextOrganizationLoad = true;
    await confirm.getByRole('button', { name: 'Disconnect GitHub for everyone', exact: true }).click();
    await section.getByText(thread, { exact: true }).waitFor();
    const reloadWarning = toastWith(page, 'Changes saved, but the latest GitHub settings could not be loaded. Refresh the page.').and(page.locator('[data-type="warning"]'));
    await reloadWarning.waitFor();
    assert.deepEqual([await page.getByText('Could not refresh GitHub installations.').count(), await reloadWarning.locator('[data-description]').getByText('Could not refresh GitHub installations.').count()], [1, 1],
      'A failed reload after an App action says only the warning, with the server’s sentence as its description');
    assert.equal(await section.getByRole('status').textContent(), thread, 'Disconnect remains survives a failed organization refresh');
    await disconnectedFact('1 member is still connected.');
    assert.deepEqual(writes.at(-1), { path: '/api/v1/admin/github/app/disconnect', method: 'POST', body: null });
    assert.ok(organizationLoads > loadsBefore, 'Disconnecting reloads the organization’s installations');
    assert.ok(await button('Create your own App').isDisabled());
    await idle();
    await button('Disconnect GitHub for everyone').click();
    await confirm.getByRole('button', { name: 'Disconnect GitHub for everyone', exact: true }).click();
    const success = 'GitHub is disconnected for everyone.';
    await toastWith(page, success).waitFor();
    assert.equal(await section.getByRole('status').filter({ hasText: success }).count(), 0, 'Disconnect success is a toast, not an inline status');
    assert.equal(await button('Disconnect GitHub for everyone').count(), 0);
    await open(false);
    assert.equal(await section.getByText(success, { exact: true }).count(), 0, 'A fresh load does not show a stale action success');
    assert.equal(await section.getByRole('status').count(), 0);

    // Capture credential forms only before filling: screenshots contain no secrets.
    await capture('01-hamster-none-connected');
    await button('Manage App').click();
    await capture('10-neighboring-settings-reference');
    await button('Create your own App').click();
    const createForm = section.getByRole('form', { name: 'Create your own App' });
    await page.waitForFunction(() => document.activeElement?.getAttribute('name') === 'organization');
    assert.equal(await createForm.getByRole('heading', { name: 'Create your own App' }).count(), 0);
    assert.equal(await section.getByText('Create your own App', { exact: true }).count(), 1);
    assert.equal(await section.getByRole('tab').count(), 0);
    const personalGuidance = createForm.getByText('Leave empty to create the App on your personal GitHub account.', { exact: true });
    const publicGuidance = createForm.getByText('The App is public so every member can connect.', { exact: true });
    await personalGuidance.waitFor();
    await publicGuidance.waitFor();
    await createForm.getByLabel(/GitHub organization.*optional/i).waitFor();
    assert.notEqual(await personalGuidance.textContent(), await publicGuidance.textContent(), 'Personal-account and public-App guidance are separate lines');
    await actionsInOrder(createForm, 'Continue on GitHub');
    await capture('02-create-open');
    const createRequest = page.waitForRequest(request => request.url().endsWith('/api/v1/admin/github/app/manifest'));
    await createForm.getByRole('button', { name: 'Continue on GitHub', exact: true }).click();
    await createRequest;
    await createForm.getByRole('button', { name: 'Creating…', exact: true }).waitFor();
    assert.ok(await createForm.getByRole('button', { name: 'Creating…', exact: true }).isDisabled());
    await capture('08-submit-pending');
    await createForm.evaluate(element => {
      element.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
      element.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    });
    assert.equal(createRequests, 1, 'A pending create cannot submit twice');
    releaseCreate();
    const createError = createForm.getByRole('alert');
    await createError.waitFor();
    assert.equal(await createError.textContent(), 'GitHub could not create this App. Try again.');
    await page.waitForFunction(() => document.activeElement?.id === 'github-app-create-error');
    assert.equal(await createForm.getAttribute('aria-describedby'), await createError.getAttribute('id'));
    await capture('09-server-form-error');
    await createForm.getByRole('button', { name: 'Cancel', exact: true }).click();
    assert.ok(await button('Manage App').evaluate(element => element === document.activeElement), 'Create Cancel restores Manage App focus');
    await button('Use an existing App').click();
    await form.getByText(callbackUrl, { exact: true }).waitFor();
    await page.waitForFunction(() => document.activeElement?.getAttribute('name') === 'appId');
    assert.equal(await form.getByRole('heading', { name: 'Use an existing App' }).count(), 0);
    assert.equal(await section.getByText('Use an existing App', { exact: true }).count(), 1);
    await actionsInOrder(form, 'Use this App');
    assert.equal(await form.getByLabel('Private key').inputValue(), '');
    assert.equal(await form.getByLabel('Client secret').inputValue(), '');
    await capture('03-existing-open-empty');
    await form.getByRole('button', { name: 'Cancel', exact: true }).click();
    assert.ok(await button('Manage App').evaluate(element => element === document.activeElement), 'Existing-App Cancel restores Manage App focus');
    await button('Use an existing App').click();
    await page.waitForFunction(() => document.activeElement?.getAttribute('name') === 'appId');
    await fill('acme-studio');
    delaySave = true;
    const saveWritesBefore = writes.filter(write => write.method === 'PUT').length;
    const savingRequest = page.waitForRequest(request => request.method() === 'PUT' && request.url().endsWith('/api/v1/admin/github/app'));
    await form.getByRole('button', { name: 'Use this App', exact: true }).click();
    await savingRequest;
    const saving = form.getByRole('button', { name: 'Saving…', exact: true });
    await saving.waitFor();
    assert.ok(await saving.isDisabled());
    await form.evaluate(element => {
      element.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
      element.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    });
    assert.equal(writes.filter(write => write.method === 'PUT').length, saveWritesBefore + 1, 'A pending credential save cannot submit twice');
    delaySave = false;
    releaseSave();
    await section.getByText('Every member must connect GitHub again.', { exact: true }).waitFor();
    assert.deepEqual(writes.at(-1), { path: '/api/v1/admin/github/app', method: 'PUT', body: { appId: 42, clientId: 'Iv1.fixture', slug: 'acme-studio', privateKey: key, clientSecret: 'fixture-secret' } });
    await section.getByText('Your own App', { exact: true }).waitFor();
    assert.equal(await installationIntro.textContent(), 'Install your GitHub App on GitHub, then connect it here.');
    assert.equal(await installationIntro.getByRole('link').count(), 0);
    assert.equal(await section.getByRole('link', { name: 'acme-studio', exact: true }).getAttribute('href'), `${githubWeb}/apps/acme-studio`, 'The own-App slug remains linked to its public App page');
    assert.equal(await button('Create your own App').count(), 0);
    await capture('04-own-none-connected');

    // Connected own Apps cannot be changed; the reason is adjacent and accessible.
    connected = { installations: 1, members: 0 };
    projectRepositories = [{ ...repositorySelection }];
    await open(false);
    await section.getByText('1 installation is still connected.', { exact: true }).waitFor();
    assert.equal(await section.getByText(/App changes are unavailable/).count(), 0, 'Closed management shows only the plain count');
    assert.equal(await section.getByText('1 installation is still connected.', { exact: true }).count(), 1);
    await capture('11-manage-closed-connected');
    await open();
    await disconnectedFact('1 installation is still connected.');
    assert.ok(await button('Return to the Hamster App').isDisabled());
    assert.ok(await button('Use an existing App').isDisabled());
    assert.equal(await button('Use an existing App').getAttribute('aria-describedby'), 'github-app-change-reason');
    await capture('05-own-connected-counts-actions');
    await capture('07-disabled-action-reason');
    await button('Disconnect GitHub for everyone').click();
    await actionsInOrder(confirm, 'Disconnect GitHub for everyone');
    await capture('06-disconnect-confirmation');
    await confirm.getByRole('button', { name: 'Cancel', exact: true }).click();

    // The final individual installation updates counts and actions without navigation.
    const urlBeforeDisconnect = page.url(), appLoadsBeforeDisconnect = appLoads, navigationsBeforeDisconnect = navigationCount;
    const connections = page.getByRole('region', { name: 'GitHub connections', exact: true });
    const writesBeforeInstallationDisconnect = writes.length;
    const installationDisconnect = () => connections.getByRole('button', { name: 'Disconnect', exact: true });
    await installationDisconnect().click();
    const installationConfirm = connections.getByRole('region', { name: 'Disconnect acme', exact: true });
    await installationConfirm.getByText('This disconnects acme and removes its projects’ repository selections.', { exact: true }).waitFor();
    await actionsInOrder(installationConfirm, 'Disconnect');
    await capture('12-installation-confirmation');
    assert.equal(writes.length, writesBeforeInstallationDisconnect, 'Opening installation confirmation does not disconnect');
    assert.deepEqual(projectRepositories, [repositorySelection]);
    await installationConfirm.getByRole('button', { name: 'Cancel', exact: true }).click();
    assert.equal(await installationConfirm.count(), 0);
    assert.equal(writes.length, writesBeforeInstallationDisconnect, 'Installation Cancel does not disconnect');
    assert.deepEqual(projectRepositories, [repositorySelection], 'Cancel preserves project repository selections');
    await installationDisconnect().click();
    await installationConfirm.getByRole('button', { name: 'Cancel', exact: true }).press('Escape');
    assert.equal(await installationConfirm.count(), 0);
    assert.equal(writes.length, writesBeforeInstallationDisconnect, 'Installation Escape does not disconnect');
    assert.deepEqual(projectRepositories, [repositorySelection], 'Escape preserves project repository selections');
    await installationDisconnect().click();
    const refreshedOrganization = page.waitForResponse(response => new URL(response.url()).pathname === '/api/v1/admin/organizations/org-1/github' && response.request().method() === 'GET');
    await installationConfirm.getByRole('button', { name: 'Disconnect', exact: true }).click();
    await connections.getByText('acme', { exact: true }).waitFor({ state: 'detached' });
    assert.equal(await page.getByText('acme disconnected.', { exact: true }).count(), 0, 'The row leaving the list is the confirmation');
    assert.deepEqual(writes.at(-1), { path: '/api/v1/admin/organizations/org-1/github/installations/1', method: 'DELETE', body: null });
    assert.equal(writes.length, writesBeforeInstallationDisconnect + 1, 'Confirm disconnects the selected installation exactly once');
    const disconnectedOrganization = await (await refreshedOrganization).json();
    assert.deepEqual(disconnectedOrganization.installations, []);
    assert.deepEqual(disconnectedOrganization.projectRepositories, [], 'The refreshed organization has no repository selections from the disconnected installation');
    assert.deepEqual(projectRepositories, []);
    await page.waitForFunction(() => {
      const section = document.querySelector('section[aria-label="GitHub App"]');
      return [...section.querySelectorAll('button')].some(button => button.textContent === 'Use an existing App' && !button.disabled);
    });
    assert.equal(page.url(), urlBeforeDisconnect);
    assert.equal(navigationCount, navigationsBeforeDisconnect, 'Individual disconnect neither reloads nor navigates');
    assert.ok(appLoads > appLoadsBeforeDisconnect, 'Individual disconnect refreshes App counts in this page');
    assert.equal(await section.getByText(/still connected\./).count(), 0);
    assert.equal(await button('Disconnect GitHub for everyone').count(), 0);
    // A sign-in older than five minutes: the page asks to sign in again, in its own words only.
    recent = false;
    await button('Use an existing App').click();
    await fill();
    await form.getByRole('button', { name: 'Save App', exact: true }).click();
    await section.getByText('Sign in again to change the GitHub App.', { exact: true }).waitFor();
    assert.equal(await section.getByText('identity security', { exact: false }).count(), 0);
    assert.equal(await toastWith(page, 'identity security').count(), 0, 'A reauthentication refusal is not toasted in the server’s words');
    recent = true;

    // Nothing is connected: return to the Hamster App.
    connected = { installations: 0, members: 0 };
    await open();
    await button('Return to the Hamster App').click();
    await actionsInOrder(section.getByRole('region', { name: 'Return to the Hamster App', exact: true }), 'Return to the Hamster App');
    await section.getByRole('region', { name: 'Return to the Hamster App', exact: true }).getByRole('button', { name: 'Return to the Hamster App', exact: true }).click();
    await button('Create your own App').waitFor();
    assert.deepEqual(writes.at(-1), { path: '/api/v1/admin/github/app', method: 'DELETE', body: null });

    // This Studio cannot take its own App (an older sandbox access, or the App in its own settings): show the App by its slug, offer nothing.
    app = { available: false, app: { slug: 'hamster-system', own: null }, callbackUrl };
    connected = { installations: 1, members: 1 };
    await open();
    await section.getByText('hamster-system', { exact: true }).waitFor();
    assert.equal(await installationIntro.textContent(), 'Install the GitHub App on GitHub, then connect it here.');
    assert.equal(await installationIntro.getByRole('link').count(), 0);
    assert.equal(await section.getByText('Hamster App', { exact: true }).count(), 0);
    assert.equal(await section.getByRole('button').count(), 0);

    // Only installation administrators see the section, and no one else asks for it.
    app = hamster; administrator = false;
    const loads = appLoads;
    await open();
    await page.getByRole('heading', { name: 'Installations', exact: true }).waitFor();
    assert.equal(await section.count(), 0);
    assert.equal(appLoads, loads);
    administrator = true;

    // GitHub returns with an error: Integrations opens with the message, and the address bar drops the code.
    // No message says to delete an App: after a setup that could not be confirmed, the new App can be the one in use.
    for (const [code, message] of [
      ['expired', 'That App setup expired. To start again, select Create your own App.'],
      ['refused', 'GitHub did not accept the new App. The App in use did not change. To start again, select Create your own App.'],
      ['connected', 'GitHub was connected while you created the App, so the App in use did not change. Disconnect GitHub for everyone, then select Create your own App again.'],
      ['failed', 'Studio could not confirm the App setup. Reload this page to see which App is in use.'],
    ]) {
      await page.goto(`${base}?githubAppError=${code}`);
      await section.getByText(message, { exact: true }).waitFor();
      assert.equal(await section.getByText('delete', { exact: false }).count(), 0);
    }
    assert.match(page.url(), /#settings\/integrations$/);
    assert.equal(new URL(page.url()).search, '');

    // GitHub returns with the new App: it is in use.
    app = own; connected = { installations: 0, members: 0 };
    await page.goto(`${base}?githubApp=created`);
    await section.getByText('Every member must connect GitHub again.', { exact: true }).waitFor();
    await section.getByText('Your own App', { exact: true }).waitFor();
    // Personal unlink uses the same inline confirmation and safe cancellation.
    await page.goto(`${base}#settings/github`);
    const account = page.getByRole('region', { name: 'GitHub account', exact: true });
    const disconnect = () => account.getByRole('button', { name: 'Disconnect', exact: true });
    const writesBeforeUnlink = writes.length;
    await disconnect().click();
    const unlink = account.getByRole('region', { name: 'Disconnect GitHub account', exact: true });
    await actionsInOrder(unlink, 'Disconnect');
    assert.equal(writes.length, writesBeforeUnlink, 'Opening confirmation does not unlink');
    await unlink.getByRole('button', { name: 'Cancel', exact: true }).click();
    assert.equal(writes.length, writesBeforeUnlink, 'Cancel does not unlink');
    await disconnect().click();
    await unlink.getByRole('button', { name: 'Cancel', exact: true }).press('Escape');
    assert.equal(await unlink.count(), 0);
    assert.equal(writes.length, writesBeforeUnlink, 'Escape does not unlink');
    await disconnect().click();
    await unlink.getByRole('button', { name: 'Disconnect', exact: true }).click();
    await account.getByText('Not connected', { exact: true }).waitFor();
    assert.equal(await page.getByText('GitHub disconnected.', { exact: true }).count(), 0, 'The account row shows the result; no success line repeats it');
    assert.deepEqual(writes.at(-1), { path: '/api/v1/github/account', method: 'DELETE', body: null });
    // A focus reload that fails keeps the account row on screen and says nothing.
    accountFailure = { status: 400, error: 'Could not refresh your GitHub account.' };
    await failedFocusReload('/api/v1/github/account');
    assert.equal(await account.getByText('Not connected', { exact: true }).count(), 1, 'A failed focus reload keeps the account row');
    assert.equal(await page.getByText(accountFailure.error, { exact: true }).count(), 0, 'A failed focus reload shows no inline message');
    assert.equal(await toastWith(page, accountFailure.error).count(), 0, 'A failed focus reload shows no toast');
    // A focus reload that loses access shows the server's refusal in place of the account section.
    accountFailure = { status: 403, error: 'You no longer have access to GitHub settings.' };
    await page.evaluate(() => window.dispatchEvent(new Event('focus')));
    await account.getByRole('alert').filter({ hasText: accountFailure.error }).waitFor();
    assert.equal(await account.getByText('Not connected', { exact: true }).count(), 0, 'A refused reload drops the stale account row');
    assert.equal(await toastWith(page, accountFailure.error).count(), 0, 'A refusal stays in place, not in a toast');
    accountFailure = null;
    assert.deepEqual(errors, []);
  } finally {
    await page.close();
  }
}

try {
  for (const theme of ['light', 'dark']) await run(theme);
  process.stdout.write('GitHub App section: App transitions, inline confirmations, disabled reasons, form accessibility, pending submission, same-page installation refresh and GitHub return passed in light and dark.\n');
} finally {
  await browser.close();
  await server.close();
}
