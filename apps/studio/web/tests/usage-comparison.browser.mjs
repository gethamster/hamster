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
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

const monthsAgo = count => {
  const now = new Date();
  return new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth() - count, 1)).toISOString().slice(0, 7);
};
const [current, last, before] = [monthsAgo(0), monthsAgo(1), monthsAgo(2)];
const billed = { [current]: 12, [last]: 30, [before]: 7 };
let release;
const held = new Promise(resolve => { release = resolve; });
const requested = [];

await page.addInitScript(() => localStorage.setItem('studio.appearance', 'light'));
await page.route('**/auth/session', route => reply(route, {
  user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true,
  organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project' }],
}));
await page.route('**/api/**', route => {
  const url = new URL(route.request().url());
  if (url.pathname !== '/api/v1/admin/organizations/org-1/usage') return reply(route, {});
  const month = url.searchParams.get('month');
  requested.push(month);
  const amounts = { billedUsd: billed[month], modelUsd: billed[month], sandboxUsd: 0, tokens: 1000, sandboxSeconds: 0 };
  const answer = () => reply(route, { billed: true, month, total: amounts, projects: [], members: [], threads: [] });
  return month === last ? held.then(answer) : answer();
});

await page.goto(`${server.resolvedUrls.local[0]}#settings/usage`);
await page.reload();
await page.getByText('Loading usage…').waitFor({ state: 'detached' });
const stats = page.locator('dl');
await stats.getByText('$12.00', { exact: true }).waitFor();

// The month before the current one is read at the same time as the page; hold it, then ask for it.
await page.locator('#usage-month').fill(last);
for (let wait = 0; wait < 50 && !requested.includes(before); wait++) await page.waitForTimeout(100);
await page.waitForTimeout(300);
assert.ok(requested.includes(before), 'The comparison month was requested while the picked month was still loading');
assert.equal(await stats.getByText('$12.00', { exact: true }).count(), 1, 'The previous month stays on screen while the picked month loads');
assert.equal(await stats.getByText('$7.00', { exact: true }).count(), 0, 'No comparison figure sits beside another month\'s bill while the picked month loads');

release();
await stats.getByText('$30.00', { exact: true }).waitFor();
await stats.getByText('$7.00', { exact: true }).waitFor();
assert.deepEqual(errors, []);
await browser.close();
await server.close();
console.log('Usage page comparison waits for its month');
