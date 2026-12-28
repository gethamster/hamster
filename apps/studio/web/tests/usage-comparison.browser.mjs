import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ locale: 'en-US', viewport: { width: 1280, height: 900 } });
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

const monthsAgo = count => {
  const now = new Date();
  return new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth() - count, 1)).toISOString().slice(0, 7);
};
const [current, nov, oct, sep, aug, jul] = [0, 1, 2, 3, 4, 5].map(monthsAgo);
const billed = { [nov]: 30, [oct]: 7, [sep]: 5, [aug]: 3 };
const listed = [true, true, false].map((running, index) => ({
  id: `thread-${index}`, title: `Thread ${index}`, projectName: 'Example project', memberName: 'Owner', running,
  billedUsd: 1, modelUsd: 1, sandboxUsd: 0, tokens: 1000, sandboxSeconds: 0,
}));
// Three threads run, one of them left out of the most-expensive list. They also ran in July.
const counted = { threadCount: 24, runningCount: 3, threads: listed };
const running = { [current]: counted, [jul]: counted };
const held = new Map();
const hold = month => {
  let release;
  held.set(month, new Promise(resolve => { release = resolve; }));
  return release;
};
const requested = [];

const session = {
  user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true,
  organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project' }],
};
await page.addInitScript(() => localStorage.setItem('studio.appearance', 'light'));
await page.route('**/auth/session', route => reply(route, session));
await page.route('**/api/**', async route => {
  const url = new URL(route.request().url());
  if (url.pathname !== '/api/v1/admin/organizations/org-1/usage') return reply(route, {});
  const month = url.searchParams.get('month');
  requested.push(month);
  await held.get(month);
  const amounts = { billedUsd: billed[month] ?? 12, modelUsd: billed[month] ?? 12, sandboxUsd: 0, tokens: 1000, sandboxSeconds: 0 };
  return reply(route, { billed: true, month, total: amounts, projects: [], members: [], threads: [], ...running[month] });
});

const cards = page.locator('dl > div');
const read = () => cards.evaluateAll(nodes => nodes.map(node => {
  const box = node.getBoundingClientRect();
  return { label: node.querySelector('dt').textContent, value: node.querySelector('dd').textContent, x: box.x, y: box.y, width: box.width, height: box.height };
}));
const pick = async month => { await page.locator('#usage-month').fill(month); };
const requestedBy = async month => { for (let wait = 0; wait < 50 && !requested.includes(month); wait++) await page.waitForTimeout(100); await page.waitForTimeout(300); };
const names = months => months.map(month => new Date(`${month}-01T00:00:00Z`).toLocaleString('en-US', { month: 'long', year: 'numeric', timeZone: 'UTC' }));

await page.goto(`${server.resolvedUrls.local[0]}#settings/usage`);
await page.reload();
await page.getByText('Loading usage…').waitFor({ state: 'detached' });
assert.equal(await page.getByLabel('Month (UTC)', { exact: true }).inputValue(), monthsAgo(0));
await pick(nov);
await page.locator('dl').getByText('$30.00', { exact: true }).waitFor();
await page.locator('dl').getByText('$7.00', { exact: true }).waitFor();
const settled = await read();
assert.deepEqual(settled.map(card => card.label), names([nov, oct]));

// Picking a month not read yet: the bill on screen and its comparison stay together, in place, until the picked month arrives.
const release = hold(sep);
await pick(sep);
await requestedBy(aug);
assert.deepEqual(await read(), settled, 'The stat cards stay as they were while the picked month loads');
release();
await page.locator('dl').getByText(names([aug])[0], { exact: true }).waitFor();
const loaded = await read();
assert.deepEqual(loaded.map(card => [card.label, card.value]), [[names([sep])[0], '$5.00'], [names([aug])[0], '$3.00']]);
assert.deepEqual(loaded.map(({ x, y, width, height }) => [x, y, width, height]), settled.map(({ x, y, width, height }) => [x, y, width, height]), 'The stat cards stay in their places when the picked month arrives');

// The picked month is there before its comparison: no figure from another month sits beside its label.
const releaseComparison = hold(jul);
await pick(aug);
await requestedBy(jul);
assert.deepEqual((await read()).map(card => [card.label, card.value]), [[names([aug])[0], '$3.00']]);
releaseComparison();
await page.locator('dl').getByText(names([jul])[0], { exact: true }).waitFor();

// Every running environment counts, also one whose thread is not listed.
const runningNow = page.locator('dl > div', { hasText: 'Environments running now' });
await pick(current);
await runningNow.getByText('3', { exact: true }).waitFor();

// A past month says nothing about now, although its threads still run.
await pick(jul);
await cards.first().getByText(names([jul])[0], { exact: true }).waitFor();
await page.getByRole('table', { name: 'Cost by thread' }).getByText('Running', { exact: true }).first().waitFor();
assert.equal(await runningNow.count(), 0);

// An older server sends no count: the page counts the listed threads that run, and still only for this month.
const uncounted = { threadCount: 3, threads: listed };
running[current] = uncounted;
running[jul] = uncounted;
await page.reload();
await runningNow.getByText('2', { exact: true }).waitFor();
await pick(jul);
await cards.first().getByText(names([jul])[0], { exact: true }).waitFor();
assert.equal(await runningNow.count(), 0);

// A page left open when the UTC month ends stops saying "now" for the month that is over.
const boundary = await browser.newPage({ locale: 'en-US', timezoneId: 'America/New_York' });
boundary.setDefaultTimeout(10000);
boundary.on('pageerror', error => errors.push(error.message));
await boundary.clock.setFixedTime(new Date('2027-01-31T23:59:00Z'));
await boundary.route('**/auth/session', route => reply(route, session));
await boundary.route('**/api/**', route => {
  const url = new URL(route.request().url());
  if (url.pathname !== '/api/v1/admin/organizations/org-1/usage') return reply(route, {});
  const total = { billedUsd: 12, modelUsd: 12, sandboxUsd: 0, tokens: 1000, sandboxSeconds: 0 };
  return reply(route, { billed: true, month: url.searchParams.get('month'), total, projects: [], members: [], ...counted });
});
await boundary.goto(`${server.resolvedUrls.local[0]}#settings/usage`);
await boundary.reload();
const boundaryNow = boundary.locator('dl > div', { hasText: 'Environments running now' });
await boundaryNow.getByText('3', { exact: true }).waitFor();
await boundary.clock.setFixedTime(new Date('2027-02-01T00:01:00Z'));
await boundary.getByRole('combobox', { name: 'Group by' }).click();
await boundary.getByRole('option', { name: 'Projects' }).click();
await boundary.getByRole('table', { name: 'Cost by project' }).waitFor();
assert.equal(await boundaryNow.count(), 0);
await boundary.locator('dl').getByText('January 2027', { exact: true }).waitFor();

// Months stay Gregorian for a reader whose own calendar starts its months on other days.
const persian = await browser.newPage({ locale: 'fa-IR', timezoneId: 'Asia/Tehran' });
persian.setDefaultTimeout(10000);
persian.on('pageerror', error => errors.push(error.message));
await persian.clock.setFixedTime(new Date('2027-02-01T00:00:00Z'));
await persian.route('**/auth/session', route => reply(route, session));
await persian.route('**/api/**', route => {
  const url = new URL(route.request().url());
  if (url.pathname !== '/api/v1/admin/organizations/org-1/usage') return reply(route, {});
  const total = { billedUsd: 12, modelUsd: 12, sandboxUsd: 0, tokens: 1000, sandboxSeconds: 0 };
  return reply(route, { billed: true, month: url.searchParams.get('month'), total, projects: [], members: [], threads: [] });
});
await persian.goto(`${server.resolvedUrls.local[0]}#settings/usage`);
await persian.reload();
await persian.locator('dl > div').nth(1).waitFor();
const gregorian = await persian.evaluate(() => ['2027-02-01', '2027-01-01'].map(day =>
  new Date(day).toLocaleString('fa-IR-u-ca-gregory', { month: 'long', year: 'numeric', timeZone: 'UTC' })));
assert.notEqual(gregorian[0], gregorian[1]);
assert.deepEqual(await persian.locator('dl > div dt').allTextContents(), gregorian);

assert.deepEqual(errors, []);
await browser.close();
await server.close();
console.log('Usage page keeps each month beside its own comparison');
