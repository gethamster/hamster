// A GitHub change its checks stop: the review names them, keeps Approve and merge visible and off, and turns it on
// by itself once they pass.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
page.setDefaultTimeout(10000);
await page.clock.install();
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, value, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(value) });
const AFTER = 'The change can merge after all checks pass.';
const failed = { state: 'failed', label: 'Checks failed', detail: 'Vercel – noodler (Deployment was blocked)', message: `Checks failed: Vercel – noodler (Deployment was blocked). ${AFTER}`, canApprove: true };
const running = { state: 'pending', label: 'Waiting for ci', detail: '', message: `Waiting for ci. ${AFTER}`, canApprove: true };
const base = { id: 'github:9:7', provider: 'github', title: 'Fix login', repositoryId: '9', repository: 'fixture/repo', branch: 'fix', baseBranch: 'main', headSha: 'd'.repeat(40), baseSha: 'a'.repeat(40), state: 'pending', blockers: [], canReview: true, canApprove: true, checks: [], files: [] };
const stopped = wait => ({ ...base, canApprove: false, checksWait: wait, blockers: [wait.message], checks: [{ name: 'ci', state: wait.state }] });
let detail = stopped(failed);
await page.route('**/api/**', route => reply(route, []));
await page.route('**/media?target=*', route => reply(route, { media: [], canAdd: false }));
await page.route('**/auth/session', route => reply(route, { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true,
  organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project' }] }));
await page.route('**/projects/project-1/source', route => reply(route, { provider: 'github', repositories: [] }));
await page.route('**/projects/project-1/releases', route => reply(route, { available: false, configuration: null, builds: [] }));
// The list never reads checks, as on the server.
await page.route('**/releases/changes**', route => reply(route, decodeURIComponent(new URL(route.request().url()).pathname).endsWith('/changes') ? { changes: [base] } : detail));

try {
  const open = async () => {
    await page.goto(`http://127.0.0.1:${server.config.server.port || server.httpServer.address().port}/#releases?project=project-1&change=github%3A9%3A7`);
    await page.reload();
  };
  const footer = page.getByRole('region', { name: 'Change review actions' });
  const approve = footer.getByRole('button', { name: 'Approve and merge' });
  await open();
  await footer.getByText('Checks failed', { exact: true }).waitFor();
  await footer.getByText(failed.detail).waitFor();
  assert.equal(await approve.isDisabled(), true);
  await page.getByText(failed.message).waitFor();
  assert.equal(await page.getByText('Awaiting approval', { exact: true }).filter({ visible: true }).count(), 0, 'the open review and its row agree');

  detail = stopped(running);
  await page.clock.runFor(16_000);
  await footer.getByText('Waiting for ci', { exact: true }).waitFor();
  assert.equal(await approve.isDisabled(), true);

  // A newer revision is offered, never swapped in under the reader.
  detail = { ...base, headSha: 'e'.repeat(40) };
  await page.clock.runFor(16_000);
  assert.equal(await approve.isDisabled(), true);

  // A read that can't reach the checks says so, and the next one recovers.
  detail = { ...base, canApprove: false, blockers: ['GitHub checks could not be verified.'], checks: [{ name: 'GitHub checks', state: 'pending' }] };
  await page.clock.runFor(16_000);
  await page.getByText('GitHub checks could not be verified.').waitFor();

  detail = base;
  await page.clock.runFor(16_000);
  await footer.getByText('Awaiting approval', { exact: true }).waitFor();
  assert.equal(await approve.isEnabled(), true);

  // Someone who can't merge reads why, and gets no button.
  detail = stopped({ ...failed, canApprove: false });
  await open();
  await footer.getByText('Someone with Merge Git approves and merges this change after its checks pass.').waitFor();
  assert.equal(await approve.count(), 0);
  assert.deepEqual(errors, []);
  console.log('checks-wait: passed');
} finally {
  await browser.close();
  await server.close();
}
