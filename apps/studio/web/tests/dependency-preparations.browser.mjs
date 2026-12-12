import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { noToast, toastWith } from './toasts.mjs';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
const project = { id: 'project-1', orgId: 'org-1', name: 'Example project', canManageAccess: true };
const preparation = (ecosystem, workspace, platform, status) => ({ repositoryId: 'repo-1', ecosystem, workspace, platform, buildId: `${ecosystem}-${platform}`, status });
const mixed = [
  preparation('node', '.', 'linux/arm64', { result: { outcome: { status: 'failed', reason: 'The lockfile is out of date.', code: 'dependency_install_failed' } }, logTail: ['npm ci', 'The package lock does not match package.json.', 'Update the lockfile and commit it.', ...Array.from({ length: 180 }, (_, index) => `Dependency output line ${index + 1}`)].join('\n') }),
  preparation('rust', 'tools/worker', 'linux/amd64', { result: { outcome: { status: 'succeeded' } } }),
  preparation('python', 'services/api', 'linux/arm64', { build: { state: 'running' } }),
  preparation('go', 'services/gateway', 'linux/amd64', { result: { outcome: { status: 'unsupported', reason: 'Dependencies are not pinned to immutable versions.' } } }),
];
let listing = { available: true, permissions: { retry: true }, preparations: mixed };
let readFailure;
let retryFailure;
let readGate;
let retryGate;
let writes = 0;
await page.route('**/api/**', route => reply(route, []));
await page.route('**/auth/session', route => reply(route, { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects: [project] }));
await page.route('**/api/v1/organizations/org-1/projects/project-1/dependency-preparations', async route => {
  if (readGate) await readGate;
  return readFailure ? reply(route, { error: readFailure.error }, readFailure.code) : reply(route, listing);
});
await page.route('**/api/v1/organizations/org-1/projects/project-1/dependency-preparations/retry', async route => {
  assert.equal(route.request().method(), 'POST');
  assert.deepEqual(route.request().postDataJSON(), {});
  writes++;
  if (retryGate) await retryGate;
  return retryFailure ? reply(route, { error: retryFailure.error }, retryFailure.code) : reply(route, { requested: true });
});
const dependencies = page.getByRole('region', { name: 'Dependencies', exact: true });
const rebuild = () => dependencies.getByRole('button', { name: 'Rebuild caches', exact: true });
const node = () => dependencies.getByRole('listitem').filter({ has: page.getByText('Node.js dependencies', { exact: true }) });
const open = () => page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html#settings/projects/project-1/dependencies`);
const painted = () => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const poll = async () => { const response = page.waitForResponse(r => r.url().endsWith('/dependency-preparations')); await page.clock.runFor(5100); await response; await painted(); };
const capture = async name => {
  const directory = process.env.DEPENDENCY_SCREENSHOTS;
  if (!directory) return;
  await mkdir(directory, { recursive: true });
  await page.screenshot({ path: `${directory}/${name}.png`, animations: 'disabled' });
};
try {
  await page.clock.install();
  let releaseRead;
  readGate = new Promise(resolve => { releaseRead = resolve; });
  await open();
  await dependencies.getByText('Loading dependencies…', { exact: true }).waitFor();
  assert.equal(await rebuild().count(), 0);
  releaseRead(); readGate = undefined;
  await node().waitFor();
  assert.equal(await dependencies.getByRole('listitem').count(), 4);
  await dependencies.getByText('Folder: Repository root · Linux ARM64', { exact: true }).waitFor();
  await dependencies.getByText('Folder: tools/worker · Linux x86-64', { exact: true }).waitFor();
  await dependencies.getByText('Ready for new threads', { exact: true }).waitFor();
  await dependencies.getByText('Preparing dependency cache…', { exact: true }).waitFor();
  await dependencies.getByText('Not supported. Threads install dependencies normally.', { exact: true }).waitFor();
  await dependencies.getByText('Preparation failed. Threads install dependencies normally.', { exact: true }).waitFor();
  await dependencies.getByText(/Rebuilding refreshes all dependency caches for this project\./).waitFor();
  const disclosure = node().getByRole('button', { name: 'Preparation log', exact: true });
  assert.equal(await disclosure.getAttribute('aria-expanded'), 'false');
  await disclosure.focus(); await page.keyboard.press('Enter');
  const viewer = page.getByRole('dialog', { name: 'Preparation log', exact: true });
  const log = viewer.getByRole('region', { name: 'Preparation log content', exact: true });
  await viewer.getByText('Build stopped: dependency install failed.', { exact: true }).waitFor();
  assert.equal(await viewer.locator('pre').isVisible(), true);
  const backdrops = page.locator('[data-slot="dialog-overlay"]');
  assert.equal(await backdrops.count(), 2, 'The nested log viewer has its own backdrop over Settings');
  const backdropStyle = await backdrops.last().evaluate(element => {
    const style = getComputedStyle(element);
    return { background: style.backgroundColor, blur: style.backdropFilter };
  });
  assert.notEqual(backdropStyle.background, 'rgba(0, 0, 0, 0)', 'The viewer darkens Settings behind it');
  assert.notEqual(backdropStyle.blur, 'none', 'The viewer blurs Settings behind it');
  for (const width of [1280, 390]) {
    await page.setViewportSize({ width, height: 1000 });
    for (const theme of ['light', 'dark']) {
      await page.evaluate(async theme => { const { setAppearance } = await import('/src/appearance.mjs'); setAppearance(theme, window, document); }, theme);
      await painted();
      await page.waitForFunction(() => document.getAnimations().every(animation => animation.playState !== 'running' || animation.effect?.getComputedTiming().iterations === Infinity));
      assert.equal(await viewer.evaluate(element => element.scrollWidth <= element.clientWidth && element.getBoundingClientRect().height < innerHeight), true, `The log viewer must fit ${width}px ${theme}`);
      assert.equal(await log.evaluate(element => element.scrollHeight > element.clientHeight), true, 'Long logs scroll inside the viewer');
      const titleTop = await viewer.getByRole('heading', { name: 'Preparation log', exact: true }).evaluate(element => element.getBoundingClientRect().top);
      await log.focus(); await page.keyboard.press('ControlOrMeta+End');
      await log.evaluate(element => { element.scrollTop = element.scrollHeight; });
      assert.ok(await log.evaluate(element => element.scrollTop > 0), 'The complete log is reachable');
      assert.ok(Math.abs(await viewer.getByRole('heading', { name: 'Preparation log', exact: true }).evaluate(element => element.getBoundingClientRect().top) - titleTop) < 1, 'The viewer heading stays fixed while its log scrolls');
      await capture(`dependencies-${width}-${theme}`);
    }
  }
  await page.setViewportSize({ width: 1280, height: 1000 });
  await page.evaluate(async () => { const { setAppearance } = await import('/src/appearance.mjs'); setAppearance('light', window, document); });
  await page.keyboard.press('Escape');
  await viewer.waitFor({ state: 'hidden' });
  assert.equal(await disclosure.evaluate(element => document.activeElement === element), true, 'Closing the log returns focus to its button');
  let releaseRetry;
  retryGate = new Promise(resolve => { releaseRetry = resolve; });
  await rebuild().click();
  const requesting = dependencies.getByRole('button', { name: 'Requesting rebuild…', exact: true });
  await requesting.waitFor();
  assert.equal(await requesting.isDisabled(), true);
  assert.equal(await dependencies.getAttribute('aria-busy'), 'true');
  assert.equal(writes, 1);
  releaseRetry(); retryGate = undefined;
  await toastWith(page, 'Dependency cache rebuild requested.').waitFor();
  await page.clock.runFor(4500);
  await rebuild().waitFor();
  retryFailure = { code: 503, error: 'The rebuild may have been requested. Wait for its status before retrying.' };
  await rebuild().click();
  const uncertain = dependencies.locator('.uncertain-line[role="alert"]');
  await uncertain.filter({ hasText: retryFailure.error }).waitFor();
  await noToast(page, retryFailure.error);
  retryFailure = undefined;
  await poll();
  assert.equal(await uncertain.count(), 0);
  retryFailure = { code: 500, error: 'The preparation queue is unavailable.' };
  await rebuild().click();
  await toastWith(page, retryFailure.error).waitFor();
  assert.equal(await dependencies.getByRole('alert').count(), 0);
  retryFailure = undefined;
  readFailure = { code: 500, error: 'Preparation status is unavailable.' };
  await poll();
  assert.equal(await node().isVisible(), true);
  assert.equal(await dependencies.getByRole('alert').count(), 0);
  readFailure = undefined;
  listing = { ...listing, preparations: [mixed[1]] };
  await poll();
  assert.equal(await rebuild().count(), 0, 'Healthy caches do not need manual rebuilding');
  await capture('dependencies-ready');
  listing = { ...listing, preparations: [mixed[2], preparation('node', '.', 'linux/amd64', { build: { state: 'queued' } })] };
  await poll();
  await dependencies.getByText('Queued for preparation…', { exact: true }).waitFor();
  assert.equal(await rebuild().count(), 0);
  listing = { ...listing, preparations: [mixed[3]] };
  await poll();
  assert.equal(await rebuild().count(), 0, 'Unsupported inputs need input changes, not a retry');
  listing = { ...listing, permissions: { retry: false }, preparations: [mixed[0]] };
  await poll();
  await node().waitFor();
  assert.equal(await rebuild().count(), 0, 'Read-only users can inspect failures without mutation controls');
  listing = { ...listing, permissions: { retry: true }, available: false };
  await poll();
  await dependencies.getByText('Dependency caches unavailable', { exact: true }).waitFor();
  assert.equal(await rebuild().count(), 0);
  assert.equal(await dependencies.getByRole('listitem').count(), 0, 'Unavailable caches must not claim to be ready for new threads');
  await capture('dependencies-unavailable');
  listing = { ...listing, available: true, preparations: [] };
  await poll();
  await dependencies.getByText('No dependency caches', { exact: true }).waitFor();
  assert.equal(await dependencies.getByRole('listitem').count(), 0);
  await capture('dependencies-empty');
  readFailure = { code: 500, error: 'Preparation status is unavailable.' };
  await page.reload();
  await dependencies.getByRole('alert').filter({ hasText: readFailure.error }).waitFor();
  assert.equal(await dependencies.getByRole('listitem').count(), 0);
  assert.equal(await rebuild().count(), 0);
  readFailure = undefined;
  listing = { ...listing, preparations: mixed };
  await poll();
  await node().waitFor();
  readFailure = { code: 403, error: 'You no longer have access to this project.' };
  await poll();
  await dependencies.getByRole('alert').filter({ hasText: readFailure.error }).waitFor();
  assert.equal(await dependencies.getByRole('listitem').count(), 0);
  assert.equal(await rebuild().count(), 0);
  await capture('dependencies-refused');
  // A large project: repositories start closed, counts drill down, search narrows, long groups page.
  readFailure = undefined;
  const many = [];
  for (const [repo, size] of [['acme/api', 25], ['acme/web', 6], ['acme/tools', 5]]) {
    for (let index = 0; index < size; index++) {
      const failed = repo === 'acme/web' && index === 0;
      many.push({ ...preparation('node', `packages/${repo.split('/')[1]}-${index}`, 'linux/amd64', failed ? mixed[0].status : { result: { outcome: { status: 'succeeded' } } }), repositoryId: repo, repository: repo });
    }
  }
  listing = { available: true, permissions: { retry: true }, preparations: many };
  await poll();
  const group = name => dependencies.getByRole('button', { name: new RegExp(`^${name} `) });
  await group('acme/api').waitFor();
  assert.equal(await dependencies.getByRole('listitem').count(), 0, 'Several repositories start closed');
  assert.equal(await group('acme/api').getAttribute('aria-expanded'), 'false');
  await group('acme/web').getByText('1 failed', { exact: true }).waitFor();
  const states = dependencies.getByRole('group', { name: 'Cache state', exact: true });
  await states.getByRole('button', { name: 'All 36', exact: true }).waitFor();
  await states.getByRole('button', { name: 'Failed 1', exact: true }).click();
  await node().waitFor();
  assert.equal(await dependencies.getByRole('listitem').count(), 1, 'A state shows only its caches, opened');
  await states.getByRole('button', { name: 'All 36', exact: true }).click();
  await dependencies.getByRole('textbox', { name: 'Search dependencies' }).fill('tools-3');
  await dependencies.getByText('Folder: packages/tools-3 · Linux x86-64', { exact: true }).waitFor();
  assert.equal(await dependencies.getByRole('listitem').count(), 1, 'Search opens the matching repository');
  await dependencies.getByRole('button', { name: 'Clear search', exact: true }).click();
  await group('acme/api').click();
  assert.equal(await dependencies.getByRole('listitem').count(), 20, 'A long repository shows its first page');
  await dependencies.getByRole('button', { name: 'Show 5 more', exact: true }).click();
  assert.equal(await dependencies.getByRole('listitem').count(), 25);
  // Delivery's header, tabs and the list's controls stay put while the caches scroll.
  await page.setViewportSize({ width: 1280, height: 600 });
  const heading = page.getByRole('heading', { name: 'Delivery', exact: true });
  const search = dependencies.getByRole('textbox', { name: 'Search dependencies' });
  const tops = async () => [await heading.evaluate(element => element.getBoundingClientRect().top), await search.evaluate(element => element.getBoundingClientRect().top)];
  const before = await tops();
  await page.locator('.settings-content').evaluate(element => { element.scrollTop = element.scrollHeight; });
  await painted();
  assert.ok(await page.locator('.settings-content').evaluate(element => element.scrollTop > 0), 'The caches scroll');
  assert.deepEqual(await tops(), before, 'The header and the search stay put');
  await capture('dependencies-large');
  // The old address opens Delivery's Dependencies tab; General opens Delivery's own settings.
  const sections = page.getByRole('navigation', { name: 'Delivery sections', exact: true });
  assert.equal(await sections.getByRole('button', { name: 'Dependencies', exact: true }).getAttribute('aria-current'), 'page');
  assert.equal(await page.getByRole('navigation', { name: 'Settings pages' }).getByRole('button', { name: 'Delivery', exact: true }).getAttribute('aria-current'), 'page');
  await sections.getByRole('button', { name: 'General', exact: true }).click();
  await page.waitForURL(/#settings\/projects\/project-1\/delivery$/);
  assert.equal(await page.getByRole('navigation', { name: 'Settings pages' }).getByRole('button', { name: 'Delivery', exact: true }).getAttribute('aria-current'), 'page');
  assert.deepEqual(errors, []);
  console.log('Dependency cache identity, platform, rebuild scope/permissions/busy/errors, async recovery, states, large-project grouping, fixed header and responsive themes passed.');
} finally { await browser.close(); await server.close(); }
