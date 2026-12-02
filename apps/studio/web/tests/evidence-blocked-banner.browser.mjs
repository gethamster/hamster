import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, value, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(value) });

const fullReason = [
  'Screenshots of passing and failing verdict checks on a real change were not produced because there is no live Studio stack; run Studio with the verdict service and real change verdicts to capture them.',
  'The controller-to-Studio journey was not run end to end because the judging runner is separate and there is no live Studio stack; configure the service and read credential, pass OSS_VERDICT_CHANGE, and exercise a delivery.',
  'Postgres change lookup and Studio approval and merge were not run because there is no Postgres stack; run the ignored service tests and Studio approval-and-merge database test against a database.',
].join(' ');

const shortReason = 'Live Slack delivery requires a workspace bot token not available in this sandbox.';

const baseChange = {
  provider: 'our_git',
  repositoryId: 'repo-1',
  repository: 'fixture/repo',
  branch: 'threads/thread-1',
  baseBranch: 'main',
  headSha: 'd'.repeat(40),
  baseSha: 'a'.repeat(40),
  threadId: 'thread-1',
  author: 'Eyal',
  state: 'pending',
  blockers: [],
  canReview: true,
  canApprove: true,
  canReject: true,
  checks: [],
};

const longChange = {
  ...baseChange,
  id: 'submission:2af3ad8a-5381-8104-890e-387b5821f98e',
  title: 'Show verdict checks with their evidence',
  evidenceCheck: {
    state: 'blocked',
    label: 'Evidence blocked',
    needs: ['screens', 'runtime'],
    required: 2,
    attached: 0,
    reason: fullReason,
  },
};

const shortChange = {
  ...baseChange,
  id: 'submission:11111111-2222-3333-4444-555555555555',
  title: 'Notify Slack channel on decision approval',
  evidenceCheck: {
    state: 'blocked',
    label: 'Evidence blocked',
    needs: ['runtime'],
    required: 1,
    attached: 0,
    reason: shortReason,
  },
};

await page.route('**/api/**', route => reply(route, []));
await page.route('**/projects/*/media?**', route => reply(route, { media: [], canAdd: true }));
await page.route('**/auth/session', route => reply(route, {
  user: { id: 'owner', name: 'Owner' },
  csrfToken: 'fixture',
  canManageInstance: true,
  organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }],
  projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project' }],
}));
await page.route('**/projects/project-1/releases', route => reply(route, { available: false, configuration: null, builds: [] }));
await page.route('**/releases/changes**', route => {
  const path = decodeURIComponent(new URL(route.request().url()).pathname);
  if (path.endsWith('/changes')) return reply(route, { changes: [longChange, shortChange], errors: [] });
  if (path.includes(shortChange.id)) return reply(route, shortChange);
  return reply(route, longChange);
});

try {
  const base = server.resolvedUrls.local[0];
  await page.goto(`${base}tests/managed-releases.html#releases?project=project-1&change=${encodeURIComponent(longChange.id)}`);
  await page.getByRole('button', { name: 'Evidence', exact: true }).click();

  const review = page.getByRole('region', { name: 'Change review', exact: true });
  const banner = review.getByRole('status').filter({ hasText: 'Evidence blocked:' });
  await banner.waitFor();

  const collapsedText = await banner.innerText();
  assert.ok(collapsedText.includes('Evidence blocked:'), 'uses concise prefix');
  assert.ok(!collapsedText.includes('The live check could not run:'), 'drops redundant prefix');
  assert.ok(collapsedText.includes('Screenshots of passing and failing verdict checks'), 'shows first sentence');
  assert.ok(!collapsedText.includes('Postgres change lookup'), 'hides later sentences when collapsed');

  const expandButton = banner.getByRole('button', { name: 'Show all 3 items', exact: true });
  assert.equal(await expandButton.getAttribute('aria-expanded'), 'false');
  await expandButton.click();

  const hideButton = banner.getByRole('button', { name: 'Hide details', exact: true });
  await hideButton.waitFor();
  assert.equal(await hideButton.getAttribute('aria-expanded'), 'true');
  const items = await banner.locator('li').allInnerTexts();
  assert.equal(items.length, 3);
  assert.ok(items[2].includes('Postgres change lookup'), 'reveals all sentences when expanded');

  await hideButton.click();
  await expandButton.waitFor();
  assert.equal(await banner.locator('li').count(), 0, 'collapses back cleanly');

  // Short single-sentence reason renders inline with no toggle button.
  await page.goto(`${base}tests/managed-releases.html#releases?project=project-1&change=${encodeURIComponent(shortChange.id)}`);
  await page.getByRole('button', { name: 'Evidence', exact: true }).click();
  const shortBanner = review.getByRole('status').filter({ hasText: shortReason });
  await shortBanner.waitFor();
  assert.equal(await shortBanner.locator('button[aria-expanded]').count(), 0, 'no toggle for short single sentence');
  assert.ok(!(await shortBanner.innerText()).includes('The live check could not run:'));

  assert.deepEqual(errors, []);
  console.log('Evidence blocked banner renders concise prefix, inline short reason, and collapsible multi-sentence list.');
} finally {
  await browser.close();
  await server.close();
}
