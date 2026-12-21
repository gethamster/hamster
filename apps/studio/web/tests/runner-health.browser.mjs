import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
try {
  const page = await browser.newPage({ viewport: { width: 1240, height: 860 } });
  page.setDefaultTimeout(20000);
  const session = { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true,
    organizations: [{ id: 'org-1', name: 'Workspace', canManageOrganization: true }],
    projects: [{ id: 'project-1', orgId: 'org-1', name: 'Application', canManageAccess: true }] };
  const runner = { id: 'mac', label: 'Release Mac', state: 'active', platform: 'darwin/arm64', capabilities: ['native'],
    online: true, lastSeen: new Date().toISOString(), freeCpu: 6.5, freeDiskBytes: 64 * 1024 ** 3,
    freeMemoryBytes: 12 * 1024 ** 3, slots: 1, freeSlots: 1 };
  const runners = [runner, { ...runner, id: 'other', label: 'Office Mac', online: false, lastSeen: new Date(Date.now() - 1200000).toISOString() }];
  await page.route('**/api/**', route => route.fulfill({ json: [] }));
  await page.route('**/auth/session', route => route.fulfill({ json: session }));
  await page.route('**/api/v1/infrastructure/*', route => route.fulfill({ json: { connections: [] } }));
  await page.route('**/api/v1/build-runners', route => route.fulfill({ json: { runners } }));
  await page.route('**/api/v1/build-runners/mac/revoke', route => {
    assert.equal(route.request().method(), 'POST');
    assert.equal(route.request().headers()['x-studio-csrf'], session.csrfToken);
    Object.assign(runner, { state: 'revoked', online: false, revokedAt: new Date().toISOString() });
    return route.fulfill({ status: 204 });
  });
  await page.goto(server.resolvedUrls.local[0] + 'tests/source-branches.html#settings/build-providers');
  const panel = page.getByRole('region', { name: 'Registered Macs' });
  await panel.getByText(/Online · Last seen/).waitFor();
  await panel.getByText(/Offline · Last seen/).waitFor();
  assert.equal(await panel.getByText(/GiB memory/).count(), 1);
  for (const [theme, width] of [['light', 1240], ['dark', 1240], ['phone', 390]]) {
    await page.setViewportSize({ width, height: 860 });
    await page.evaluate(dark => document.documentElement.classList.toggle('dark', dark), theme === 'dark');
    await page.evaluate(async () => {
      await document.fonts.ready;
      await Promise.allSettled(document.getAnimations().filter(a => a.effect?.getTiming().iterations !== Infinity).map(a => a.finished));
    });
    assert.ok(await panel.evaluate(el => el.scrollWidth <= el.clientWidth));
    if (process.env.RUNNER_SCREENSHOTS) await page.screenshot({ path: process.env.RUNNER_SCREENSHOTS + '/' + theme + '.png' });
  }
  await panel.getByRole('button', { name: 'Revoke' }).first().click();
  await panel.getByRole('button', { name: 'Cancel' }).click();
  assert.equal(runner.state, 'active');
  await panel.getByRole('button', { name: 'Revoke' }).first().click();
  await panel.getByRole('button', { name: 'Revoke access', exact: true }).click();
  await panel.getByText(/Revoked on/).waitFor();
  assert.equal(await panel.getByRole('button', { name: 'Revoke' }).count(), 1);
} finally {
  await browser.close();
  await server.close();
}
