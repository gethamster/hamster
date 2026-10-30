// Real first-run local authentication and durable editing; no smoke identity.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { chromium } from 'playwright';

const fixturePath = process.env.STUDIO_LOCAL_BROWSER_FIXTURE;
assert.ok(fixturePath, 'Provide the private disposable local fixture file.');
const fixture = JSON.parse(fs.readFileSync(fixturePath, 'utf8'));
const base = new URL(fixture.origin);
assert.equal(base.protocol, 'http:');
assert.equal(base.hostname, 'localhost');
assert.match(fixture.database, /^studio_standalone_[0-9a-f]{32}$/);
const output = process.env.STUDIO_LOCAL_BROWSER_OUTPUT || '/private/tmp/studio-standalone-validation';
fs.mkdirSync(output, { recursive: true });
const browser = await chromium.launch({
  executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true,
});
const context = await browser.newContext({ baseURL: fixture.origin, viewport: { width: 1280, height: 900 } });
const external = [];
await context.route('**/*', route => {
  const url = new URL(route.request().url());
  if (url.origin !== base.origin) { external.push(url.origin); return route.abort('blockedbyclient'); }
  return route.continue();
});
const page = await context.newPage();
const failures = [];
page.on('pageerror', error => failures.push(error.message));
const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
try {
  await page.goto('/');
  await page.getByRole('form', { name: 'Set up local account' }).waitFor();
  assert.equal(await page.getByRole('button', { name: /Google|Hamster/ }).count(), 0);
  await page.getByLabel('Setup code', { exact: true }).fill(fixture.setupToken);
  await page.getByLabel('Name', { exact: true }).fill('Offline local owner');
  await page.getByLabel('Username', { exact: true }).fill('browser-owner');
  await page.getByLabel('Password', { exact: true }).fill(fixture.password);
  await page.getByRole('button', { name: 'Create local account', exact: true }).click();
  await page.getByRole('button', { name: 'New thread', exact: true }).first().waitFor();
  const session = await (await context.request.get('/auth/session')).json();
  assert.equal(session.organizations.length, 1);
  const title = 'Independent local work';
  await page.getByRole('button', { name: 'New thread', exact: true }).first().click();
  await page.getByRole('combobox', { name: 'What do you want to work on?' }).fill(title);
  await page.getByRole('button', { name: 'Start thread', exact: true }).click();
  await page.getByRole('heading', { name: title, exact: true }).waitFor();
  const editor = page.locator('.tiptap[contenteditable=true]').first();
  await editor.waitFor();
  await page.locator('[data-save-state="synced"]').first().waitFor();
  await editor.fill('Saved locally without a Dashboard connection.');
  await page.locator('[data-save-state="synced"]').first().waitFor();
  await page.reload();
  await page.locator('.tiptap').first().waitFor();
  assert.ok((await page.locator('.tiptap').first().innerText()).includes('Saved locally'));
  await page.screenshot({ path: path.join(output, 'standalone-workspace.png') });
  // Restart the owned fixture, then force a genuine password sign-in.
  fs.writeFileSync(fixturePath.replace(/\.[^.]+$/, '.control'), 'restart');
  for (let i = 0; i < 200; i++) {
    if (JSON.parse(fs.readFileSync(fixturePath, 'utf8')).pid !== fixture.pid) break;
    await wait(100);
  }
  const next = JSON.parse(fs.readFileSync(fixturePath, 'utf8'));
  assert.notEqual(next.pid, fixture.pid, 'fixture restarted');
  const logout = await context.request.post('/auth/logout', {
    headers: { Origin: fixture.origin, 'X-Foundry-CSRF': session.csrfToken }, data: {},
  });
  assert.equal(logout.status(), 200);
  await page.reload();
  await page.getByRole('form', { name: 'Local sign-in' }).waitFor();
  assert.equal(await page.getByLabel('Username', { exact: true }).count(), 0, 'single-account login needs no hidden handle');
  await page.getByLabel('Password', { exact: true }).fill(fixture.password);
  await page.getByRole('button', { name: 'Sign in locally', exact: true }).click();
  await page.getByRole('heading', { name: title, exact: true }).waitFor();
  const restored = await (await context.request.get('/auth/session')).json();
  assert.equal(restored.user.id, session.user.id);
  assert.ok((await page.locator('.tiptap').first().innerText()).includes('Saved locally'));
  assert.deepEqual(external, [], 'no external identity or Dashboard request');
  assert.deepEqual(failures, []);
  const result = { status: 'PASS', checks: ['first-run local account UI', 'no hosted provider required', 'durable collaborative edit', 'restart and fresh password sign-in', 'same local identity', 'no external browser requests'] };
  fs.writeFileSync(path.join(output, 'browser-result.json'), JSON.stringify(result, null, 2));
  console.log(JSON.stringify(result, null, 2));
} catch (error) {
  await page.screenshot({ path: path.join(output, 'standalone-failure.png') });
  console.error((await page.locator('body').innerText()).slice(0, 3000));
  throw error;
} finally { await context.close(); await browser.close(); }
