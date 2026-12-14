import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

// The first-run guide's GitHub card when the Hamster GitHub App is already installed on an
// organization: "+ Add repos" opens GitHub's installation Configure page, which never sends the
// person back to Studio unless they press Save there. Coming back to Hamster closes that window,
// and the picker lists the organization within a couple of seconds. Save shows the choice at once,
// and its confirmation with Continue with Chief stays after the page's setup read says the code is
// connected. Set SCREENSHOT_DIR to keep screenshots; TIMINGS_FILE to write the measured times.
const screenshots = process.env.SCREENSHOT_DIR;
if (screenshots) await mkdir(screenshots, { recursive: true });
const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const base = server.resolvedUrls.local[0];
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
// Studio's answers take as long as a hosted tenant's after this change: a forced read about two
// seconds, a cached read under one, and the save about two.
const FRESH_READ_MS = Number(process.env.FRESH_READ_MS ?? 1800);
const CACHED_READ_MS = Number(process.env.CACHED_READ_MS ?? 400);
const SAVE_MS = Number(process.env.SAVE_MS ?? 2000);

const configureUrl = 'https://github.example.test/organizations/the-burn-life/settings/installations/191441737';
const eyal = { id: 11, account: 'eyaltoledano', accountType: 'User', newRepositoryUrl: 'https://github.example.test/new?owner=eyaltoledano' };
const burn = { id: 191441737, account: 'the-burn-life', accountType: 'Organization', newRepositoryUrl: 'https://github.example.test/new?owner=the-burn-life' };
const taskMaster = { installationId: 11, id: 101, fullName: 'eyaltoledano/claude-task-master', defaultBranch: 'main' };
const burnApp = { installationId: 191441737, id: 202, fullName: 'the-burn-life/burn-app', defaultBranch: 'main' };
const session = { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true, organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project' }] };
const timings = {};
const errors = [];

try {
  const context = await browser.newContext({ viewport: { width: 1280, height: 1000 } });
  const page = await context.newPage();
  page.setDefaultTimeout(10000);
  page.on('pageerror', error => errors.push(error.message));
  let installedOnGitHub = false, selected = [], reads = [];
  const overview = () => ({
    configured: true, appSlug: 'hamster-system', installUrl: 'https://github.example.test/apps/hamster-system/installations/new',
    installations: installedOnGitHub ? [eyal, burn] : [eyal],
    repositories: installedOnGitHub ? [taskMaster, burnApp] : [taskMaster],
    repositoriesUnavailable: false, linkToListRepositories: false, githubWaitingAuthorizations: [],
    projectRepositories: selected.map(repository => ({ ...repository, projectId: 'project-1', baseBranch: 'main', waiting: null })),
    projects: [{ id: 'project-1', name: 'Example project' }],
  });
  await page.route('**/auth/session', route => reply(route, session));
  // GitHub's Configure page for an installation that already exists: no redirect back.
  await context.route('https://github.example.test/**', route => route.fulfill({ contentType: 'text/html', body: '<!doctype html><title>Installed GitHub App - Hamster System</title><h1>Hamster System</h1><p>Repository access</p>' }));
  await page.route('**/api/**', async route => {
    const url = new URL(route.request().url()), method = route.request().method();
    if (url.pathname === '/api/v1/admin/organizations/org-1/projects/project-1/github') {
      const fresh = url.searchParams.get('refresh') === '1';
      reads.push({ fresh, at: Date.now() });
      await sleep(fresh ? FRESH_READ_MS : CACHED_READ_MS);
      return reply(route, overview());
    }
    if (url.pathname === '/api/v1/admin/organizations/org-1/github/installations' && method === 'POST') return reply(route, { redirectUrl: 'https://github.example.test/login/oauth/authorize?state=1', connectUrl: configureUrl, installUrl: 'https://github.example.test/apps/hamster-system/installations/new' });
    if (url.pathname === '/api/v1/admin/organizations/org-1/projects/project-1/repositories' && method === 'PUT') {
      await sleep(SAVE_MS);
      selected = [burnApp];
      return reply(route, { projectId: 'project-1', repositories: ['the-burn-life/burn-app'] });
    }
    if (url.pathname.endsWith('/branches')) return reply(route, { branches: ['main'], defaultBranch: 'main' });
    if (url.pathname === '/api/v1/onboarding/events') return reply(route, {});
    return reply(route, {});
  });
  const capture = async name => {
    if (!screenshots) return;
    await page.evaluate(() => document.fonts.ready);
    await page.screenshot({ path: `${screenshots}/${name}.png`, fullPage: true, animations: 'disabled' });
  };

  await page.goto(`${base}tests/github-popup-return.html`);
  const card = page.locator('[data-chief-github-card]');
  await card.getByText('eyaltoledano/claude-task-master').waitFor();
  assert.equal(await card.getByText('the-burn-life', { exact: false }).count(), 0, 'The organization is not listed before it is shared');
  await capture('1-picker-before');

  // + Add repos: GitHub opens the installation's Configure page in a popup.
  const opened = page.waitForEvent('popup');
  await card.getByRole('button', { name: '+ Add repos' }).click();
  const popup = await opened;
  await popup.waitForURL(configureUrl);
  // The person left Hamster for the popup, shares the organization on GitHub, and does not press Save.
  await page.evaluate(() => window.dispatchEvent(new Event('blur')));
  installedOnGitHub = true;
  await sleep(300);
  assert.equal(popup.isClosed(), false, 'The popup stays open while the person is on GitHub');

  // They come back to Hamster by hand.
  const readsBefore = reads.length;
  const returned = Date.now();
  await page.bringToFront();
  await page.evaluate(() => window.dispatchEvent(new Event('focus')));
  await popup.waitForEvent('close', { timeout: 2000 });
  timings.popupClosedMs = Date.now() - returned;
  await card.getByText('burn-app', { exact: true }).waitFor();
  timings.orgListedMs = Date.now() - returned;
  const returnReads = reads.slice(readsBefore);
  assert.ok(returnReads.length >= 1 && returnReads[0].fresh, 'The return reads GitHub again');
  assert.equal(returnReads.length, 1, `One read answers the return (focus, visibility and the popup), not ${returnReads.length}`);
  assert.ok(timings.orgListedMs < FRESH_READ_MS + 1000, `New organization listed ${timings.orgListedMs} ms after return`);
  await capture('2-picker-after-return');

  // Save: the choice shows as connected at once, before the server answers.
    await card.getByRole('checkbox', { name: 'burn-app' }).check();
  const saveClicked = Date.now();
  await card.getByRole('button', { name: 'Save' }).click();
  await card.getByText('GitHub connected').waitFor({ timeout: 1000 });
  timings.saveShownMs = Date.now() - saveClicked;
  assert.ok(await card.getByText('the-burn-life/burn-app · main').isVisible());
  await capture('3-saving');
  await card.getByRole('button', { name: 'Continue with Chief' }).waitFor({ timeout: SAVE_MS + 2000 });
  timings.saveConfirmedMs = Date.now() - saveClicked;
  await capture('4-saved');

  // The page's setup read now says the code is connected. The confirmation stays until the person moves on.
  await page.evaluate(() => window.setSourceConnected?.(true));
  await sleep(500);
  assert.ok(await card.getByRole('button', { name: 'Continue with Chief' }).isVisible(), 'The confirmation stays after the setup read');
  await capture('5-saved-after-setup-read');
  if (screenshots) {
    for (const [suffix, width, dark] of [['dark', 1280, true], ['phone', 390, false], ['phone-dark', 390, true]]) {
      await page.setViewportSize({ width, height: 1000 });
      await page.evaluate(dark => document.documentElement.classList.toggle('dark', dark), dark);
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, `fits ${width}px`);
      await capture(`5-saved-after-setup-read-${suffix}`);
    }
    await page.setViewportSize({ width: 1280, height: 1000 });
    await page.evaluate(() => document.documentElement.classList.remove('dark'));
  }
  await card.getByRole('button', { name: 'Continue with Chief' }).click();
  await page.getByText('Code connected').waitFor();
  assert.equal(await page.evaluate(() => document.activeElement?.id), 'system-message', 'Continue with Chief puts the cursor in the message box');
  await capture('6-continued');
  assert.deepEqual(errors, []);
  console.log(JSON.stringify({ timings, reads: reads.length }));
  if (process.env.TIMINGS_FILE) await import('node:fs/promises').then(fs => fs.writeFile(process.env.TIMINGS_FILE, JSON.stringify(timings, null, 2)));
} finally {
  await browser.close();
  await server.close();
}
