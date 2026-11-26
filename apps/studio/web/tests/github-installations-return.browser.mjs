import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

// Where the browser lands after GitHub returns from "Connect installations": the chat sentence is for a connect an assistant started.
const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const base = server.resolvedUrls.local[0];
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
const session = { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true, organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project' }] };
const callback = `${base}?githubConnected=1&githubScope=organization`;
const chatSentence = 'Return to the chat where you started setup';
const installation = { id: 1, account: 'Acme workspace', accountType: 'Organization' };
let configured = true, organizationFailure = null, installations = [installation], githubWaitingAuthorizations = [];
let starts = 0, organizationLoads = 0, releaseStart;
let holdStart = true;
const directory = process.env.GITHUB_SOURCE_SCREENSHOT_DIR;
const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
await page.addInitScript(() => { window.open = () => null; }); // a blocked popup sends this tab, which the test follows
await page.route('**/auth/session', route => reply(route, session));
await page.route('**/api/**', async route => {
  const path = new URL(route.request().url()).pathname, method = route.request().method();
  if (path === '/api/v1/github/account') return reply(route, { configured: true, account: null, githubWaitingAuthorizations: [] });
  if (path === '/api/v1/admin/organizations/org-1/github/installations' && method === 'POST') {
    starts++;
    if (holdStart) await new Promise(resolve => { releaseStart = resolve; });
    installations = [installation];
    return reply(route, { redirectUrl: callback });
  }
  if (path === '/api/v1/admin/organizations/org-1/github') {
    organizationLoads++;
    if (organizationFailure) return reply(route, { error: organizationFailure.error }, organizationFailure.status);
    return reply(route, { configured, unusable: configured ? null : 'The GitHub app is not available on this installation.', appSlug: 'hamster-system', installUrl: 'https://github.example.test/apps/hamster-system/installations/new', installations, repositories: [], repositoriesUnavailable: false, linkToListRepositories: false, githubWaitingAuthorizations, projectRepositories: [], projects: [] });
  }
  if (path === '/api/v1/admin/github/app') return reply(route, { available: true, app: { slug: 'hamster-system', own: false }, callbackUrl: `${base}api/v1/github/callback`, connected: { installations: 0, members: 0 } });
  if (path === '/api/v1/admin/organizations/org-1/chat/slack') return reply(route, { provider: 'slack', available: false, requestUrl: '', setup: { manifest: {} }, install: null, pending: null });
  return reply(route, []);
});
const connections = page.getByRole('region', { name: 'GitHub connections', exact: true });
async function capture(name) {
  if (!directory) return;
  await mkdir(directory, { recursive: true });
  for (const [width, theme] of [[1440, 'light'], [1440, 'dark'], [390, 'light'], [390, 'dark']]) {
    await page.setViewportSize({ width, height: 1000 });
    await page.evaluate(theme => document.documentElement.classList.toggle('dark', theme === 'dark'), theme);
    await page.evaluate(async () => {
      await document.fonts.ready;
      await Promise.all(document.getAnimations().filter(animation => animation.effect?.getComputedTiming().iterations !== Infinity).map(animation => animation.finished.catch(() => {})));
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    });
    assert.equal(await page.getByRole('dialog').count(), 1, 'One settings dialog remains after responsive layout settles');
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false, `${name} fits ${width}px`);
    await page.screenshot({ path: `${directory}/${name}-${width}-${theme}.png`, animations: 'disabled' });
  }
}
try {
  await page.goto(`${base}#settings/organization-source`);
  await connections.getByText('GitHub · Organization', { exact: true }).waitFor();
  assert.equal(await connections.getByRole('heading', { name: 'Source', exact: true }).count(), 1);
  assert.equal(await connections.getByRole('heading', { name: /^(GitHub|Installations)$/ }).count(), 0, 'Connected sources identify the provider in their row');
  assert.equal(await connections.getByRole('link', { name: 'Install GitHub app', exact: true }).count(), 0, 'Setup actions stay inside Add source');
  await capture('organization-connected');
  await connections.getByRole('button', { name: 'Add source', exact: true }).click();
  const setup = connections.getByRole('group', { name: 'Add GitHub source', exact: true });
  await setup.getByText('GitHub', { exact: true }).waitFor();
  const install = setup.getByRole('link', { name: 'Install GitHub app', exact: true });
  assert.equal(await install.getAttribute('href'), 'https://github.example.test/apps/hamster-system/installations/new');
  assert.equal(await install.getAttribute('data-slot'), 'button', 'Install uses the shared styled Button link');
  assert.equal(await install.getAttribute('target'), '_blank');
  assert.equal(await install.getAttribute('rel'), 'noopener noreferrer');
  await connections.getByRole('button', { name: 'Cancel', exact: true }).click();
  assert.equal(await setup.count(), 0);
  assert.equal(starts, 0, 'Opening and canceling setup starts no authorization');

  installations = [];
  await page.reload();
  await connections.getByText('No sources connected', { exact: true }).waitFor();
  await connections.getByRole('button', { name: 'Add source', exact: true }).click();
  await setup.waitFor();
  assert.equal(await connections.getByText('No sources connected', { exact: true }).count(), 0, 'Setup replaces the empty state');
  await capture('organization-add-source');
  const returned = page.waitForRequest(request => request.isNavigationRequest() && request.url().startsWith(callback));
  const started = page.waitForRequest(request => request.url().endsWith('/api/v1/admin/organizations/org-1/github/installations') && request.method() === 'POST');
  await setup.getByRole('button', { name: 'Connect installed app', exact: true }).evaluate(button => {
    button.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    button.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  });
  await started;
  await page.waitForFunction(() => document.querySelector('[aria-label="GitHub connections"]')?.getAttribute('aria-busy') === 'true');
  assert.equal(starts, 1, 'A pending connection starts OAuth once');
  assert.ok(await setup.getByRole('button', { name: 'Connect installed app', exact: true }).isDisabled());
  assert.ok(await connections.getByRole('button', { name: 'Cancel', exact: true }).isDisabled());
  await capture('organization-connect-pending');
  holdStart = false;
  releaseStart();
  // The mocked "GitHub" sends the browser straight back with the callback's parameters, which the page reads once and removes.
  await returned;
  await page.waitForFunction(() => !location.search);
  await connections.getByRole('button', { name: 'Add source', exact: true }).waitFor();
  await connections.getByText(installation.account, { exact: true }).waitFor();
  await connections.getByText('GitHub installations connected.', { exact: true }).waitFor();
  assert.equal(await connections.getByText(chatSentence, { exact: false }).count(), 0, 'a connect started on this page does not send the person to a chat');
  // The same callback reached by a link an assistant sent: nothing on this page started it.
  await page.goto(`${callback}#settings/organization-source`);
  await connections.getByText(chatSentence, { exact: false }).waitFor();

  // Device approval belongs to this organization and expires without starting a new authorization.
  await page.clock.install();
  githubWaitingAuthorizations = [{ organizationId: 'org-1', githubNextStep: { action: 'wait_for_device_approval', codeExpiresAt: new Date(await page.evaluate(() => Date.now()) + 60000).toISOString() }, githubNextStepAdvice: 'Waiting for GitHub approval.' }];
  await page.reload();
  await connections.getByText('Waiting for GitHub approval.', { exact: true }).waitFor();
  assert.equal(await connections.getByRole('button', { name: 'Add source', exact: true }).count(), 0);
  const loadsBeforeExpiry = organizationLoads;
  await page.clock.fastForward(60001);
  await connections.getByRole('button', { name: 'Add source', exact: true }).waitFor();
  assert.equal(organizationLoads, loadsBeforeExpiry);
  assert.equal(starts, 1);
  await page.clock.resume();
  githubWaitingAuthorizations = [];

  configured = false;
  await page.reload();
  await connections.getByText('The GitHub app is not available on this installation.', { exact: true }).waitFor();
  assert.equal(await connections.getByRole('button', { name: 'Add source', exact: true }).count(), 0);

  configured = true;
  organizationFailure = { status: 403, error: 'You no longer have access to this organization.' };
  await page.reload();
  await connections.getByRole('alert').filter({ hasText: organizationFailure.error }).waitFor();
  assert.equal(await connections.getByRole('button', { name: 'Add source', exact: true }).count(), 0);
  assert.equal(await connections.getByText(installation.account, { exact: true }).count(), 0);
  organizationFailure = { status: 503, error: 'GitHub settings are temporarily unavailable.' };
  await page.reload();
  await connections.getByRole('alert').filter({ hasText: organizationFailure.error }).waitFor();
  organizationFailure = null;
  await connections.getByRole('button', { name: 'Try again', exact: true }).click();
  await connections.getByRole('button', { name: 'Add source', exact: true }).waitFor();
  assert.deepEqual(errors, []);
  console.log('PASS Organization Source add/cancel, styled installation link, one OAuth start, scoped return, pending approval, unavailable/refusal/retry and chat handoff.');
} finally {
  await browser.close();
  await server.close();
}
