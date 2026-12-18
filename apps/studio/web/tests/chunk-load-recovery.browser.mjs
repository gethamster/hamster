// On the built bundle: a lazy page file that keeps failing reloads the page once, then shows the
// Reload screen (focused) instead of a blank page, and reports the error as client_error.
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { preview } from 'vite';

const webRoot = fileURLToPath(new URL('..', import.meta.url));
assert.ok(existsSync(path.join(webRoot, 'dist', 'index.html')), 'Run "npm --prefix apps/studio/web run build" first.');

const session = {
  user: { id: 'owner', name: 'Edwin Chow', email: 'edwin@tryhamster.com' },
  csrfToken: 'fixture',
  organizations: [{ id: 'org-1', name: 'Hamster' }],
  projects: [{ id: 'project-1', orgId: 'org-1', name: 'Studio', telemetryConfigured: true }],
};

const server = await preview({ root: webRoot, preview: { host: '127.0.0.1', port: 0 }, logLevel: 'silent' });
const origin = server.resolvedUrls.local[0];
const browser = await chromium.launch({
  executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true,
});

try {
  const context = await browser.newContext({ viewport: { width: 1280, height: 800 } });
  const page = await context.newPage();
  page.setDefaultTimeout(15000);
  let loads = 0;
  const events = [];
  page.on('load', () => { loads += 1; });
  const reply = (route, body) => route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(body) });
  await context.route('**/auth/session', route => reply(route, session));
  await context.route('**/api/v1/**', route => {
    const { pathname } = new URL(route.request().url());
    if (pathname === '/api/v1/onboarding/events') {
      events.push(JSON.parse(route.request().postData() || '{}'));
      return route.fulfill({ status: 204 });
    }
    if (pathname === '/api/v1/threads') return reply(route, { threads: [], nextCursor: null });
    if (pathname === '/api/v1/conversations') return reply(route, []);
    return reply(route, {});
  });
  // A release replaced this page file: it is gone for good.
  await context.route('**/assets/SignalsPage-*.js', route => route.fulfill({ status: 404, body: '' }));

  await page.goto(`${origin}#signals`);
  const reload = page.getByRole('button', { name: 'Reload' });
  await reload.waitFor();
  await page.waitForTimeout(1500);

  assert.equal(loads, 2, 'expected exactly one automatic reload');
  assert.match(await page.getByRole('alert').innerText(), /This page did not load/);
  assert.equal(await reload.evaluate(button => button === document.activeElement), true, 'Reload button has focus');
  const errors = events.filter(event => event.event === 'client_error');
  assert.ok(errors.length >= 1 && errors.every(event => /^err_[0-9a-f]{8}$/.test(event.digest)), `client_error reported: ${JSON.stringify(events)}`);

  console.log('PASS: a missing page file reloads once, then shows a focused Reload screen and reports client_error');
} finally {
  await browser.close();
  await server.close();
}
