import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || process.env.AGENT_BROWSER_EXECUTABLE_PATH, args: (process.env.AGENT_BROWSER_ARGS || '').split(',').filter(Boolean), headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
const reply = (route, json) => route.fulfill({ json });
let connections = [{ id: 'instance-key', libraryId: 'example', method: 'key', name: 'Example provider', scope: 'instance', state: 'active', selected: true, configuration: {}, revision: 1, canManage: true }];
let canManageInstance = true;
await page.route('**/auth/session', route => reply(route, { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance, organizations: [], projects: [] }));
await page.route('**/api/**', route => {
  const path = new URL(route.request().url()).pathname;
  if (path === '/api/v1/provider-library') return reply(route, { providers: [], canManageInstance });
  if (path === '/api/v1/providers') return reply(route, { connections, canManageInstance });
  return reply(route, []);
});
const open = async () => { await page.goto(`${server.resolvedUrls.local[0]}tests/thread-list.html#settings/personal-inference`); await page.getByText('No providers connected', { exact: true }).waitFor(); };
try {
  await open();
  if (process.env.BEFORE_SCREENSHOT) {
    await page.screenshot({ path: '/sandbox/.coding/screenshots/before.png', animations: 'disabled' });
  } else {
    await page.getByText('Personal connections override instance providers for your chats and threads.').waitFor();
    const link = page.getByRole('link', { name: 'View instance providers' });
    assert.equal(await link.getAttribute('href'), '#settings/instance-inference');
    if (process.env.AFTER_SCREENSHOT) await page.screenshot({ path: '/sandbox/.coding/screenshots/after.png', animations: 'disabled' });
    await link.click();
    await page.getByText('Example provider', { exact: true }).waitFor();
    assert.equal(new URL(page.url()).hash, '#settings/instance-inference');
    connections = [];
    await page.goto(`${server.resolvedUrls.local[0]}tests/thread-list.html#settings/instance-inference`);
    await page.getByText('No providers connected', { exact: true }).waitFor();
    assert.equal(await page.getByRole('link', { name: 'View instance providers' }).count(), 0);
    await open();
    assert.equal(await page.getByRole('link', { name: 'View instance providers' }).count(), 0);
    assert.equal(await page.getByText('Personal connections override instance providers for your chats and threads.').count(), 0);
    connections = [{ id: 'instance-key', libraryId: 'example', method: 'key', name: 'Example provider', scope: 'instance', state: 'active', selected: true, configuration: {}, revision: 1, canManage: false }];
    canManageInstance = false;
    await open();
    assert.equal(await page.getByRole('link', { name: 'View instance providers' }).count(), 0);
  }
} finally { await browser.close(); await server.close(); }
