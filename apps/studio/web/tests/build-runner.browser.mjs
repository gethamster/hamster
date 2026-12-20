import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
try {
  const page = await browser.newPage({ viewport: { width: 390, height: 844 } });
  const id = '07280347-397c-4daa-a5e3-a21a3a051f2f';
  const view = { label: 'Build Mac', code: 'BDF4-85C1', fingerprint: 'abcd'.repeat(24), platform: 'darwin/arm64',
    csrfToken: 'fixture', projects: [{ id: 'app', name: 'Application' }, { id: 'docs', name: 'Guides' }] };
  const decisions = [];
  await page.route('**/api/v1/build-runners/approval/' + id, route => {
    const request = route.request();
    if (request.method() === 'GET') return route.fulfill({ json: view });
    assert.equal(request.headers()['x-studio-csrf'], view.csrfToken);
    decisions.push(request.postDataJSON());
    return route.fulfill({ json: { status: decisions.at(-1).approve ? 'approved' : 'denied' } });
  });
  await page.goto(server.resolvedUrls.local[0] + 'build-runner?request=' + id);
  const approve = page.getByRole('button', { name: 'Approve Mac' });
  await approve.waitFor();
  assert.equal(await approve.isDisabled(), true);
  await page.getByText(view.code).waitFor();
  await page.getByText(view.fingerprint).waitFor();
  if (process.env.RUNNER_BEFORE) await page.screenshot({ path: process.env.RUNNER_BEFORE, fullPage: true });
  await page.getByRole('checkbox', { name: 'Application', exact: true }).click();
  assert.equal(await approve.isDisabled(), true);
  const release = page.getByRole('checkbox', { name: 'Allow release builds for Application' });
  assert.equal(await release.isChecked(), false);
  await release.click();
  await page.getByRole('checkbox', { name: /fingerprint match/ }).click();
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  if (process.env.RUNNER_SCREENSHOT) await page.screenshot({ path: process.env.RUNNER_SCREENSHOT, fullPage: true });
  await approve.click();
  await page.getByText('Mac approved').waitFor();
  if (process.env.RUNNER_AFTER) await page.screenshot({ path: process.env.RUNNER_AFTER, fullPage: true });
  await page.reload();
  await page.getByRole('button', { name: 'Deny' }).click();
  await page.getByText('Registration denied').waitFor();
  assert.deepEqual(decisions, [
    { approve: true, code: view.code, projects: [{ projectId: 'app', allowReleases: true }] },
    { approve: false, code: view.code, projects: [] },
  ]);
} finally {
  await browser.close();
  await server.close();
}
