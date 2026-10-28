import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';

const [dashboard, tenant, mode] = process.argv.slice(2);
assert.ok(dashboard && tenant, 'dashboard and tenant URLs are required');
const browser = await chromium.launch({ headless: true });
try {
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  await page.goto(dashboard);
  await page.getByRole('button', { name: 'Sign in with Test', exact: true }).click();
  await page.getByRole('heading', { name: 'Your teams', exact: true }).waitFor();
  if (mode === '--empty') {
    await page.getByText('You have not been added to a team.', { exact: true }).waitFor();
    if (process.env.FEDERATION_EVIDENCE_DIR) {
      await page.screenshot({ path: `${process.env.FEDERATION_EVIDENCE_DIR}/dashboard-empty.png` });
    }
    console.log('PASS: empty team selector');
  } else {
  await page.getByRole('button', { name: 'tenant-a', exact: true }).waitFor();
  await page.getByRole('button', { name: 'tenant-b', exact: true }).waitFor();
  if (process.env.FEDERATION_EVIDENCE_DIR) {
    await mkdir(process.env.FEDERATION_EVIDENCE_DIR, { recursive: true });
    await page.screenshot({ path: `${process.env.FEDERATION_EVIDENCE_DIR}/dashboard.png` });
  }
  await page.getByRole('button', { name: 'tenant-a', exact: true }).click();
  await page.waitForURL(`${tenant}/`);
  const session = await page.request.get(`${tenant}/auth/session`);
  assert.equal(session.status(), 200);
  assert.equal((await session.json()).federationMode, 'tenant');
  assert.equal(await page.getByRole('button', { name: 'Sign in', exact: true }).count(), 0);
  const response = await page.request.get(`${dashboard}/auth/session`);
  const central = await response.json();
  assert.equal((await page.request.post(`${dashboard}/auth/logout`, {
    headers: { Origin: dashboard, 'X-Foundry-CSRF': central.csrfToken }, data: {},
  })).status(), 200);
  await page.goto(tenant);
  await page.getByRole('button', { name: 'Sign in', exact: true }).waitFor();
  console.log('PASS: browser OIDC login, shared team selector, tenant handoff, and central logout');
  }
} finally {
  await browser.close();
}
