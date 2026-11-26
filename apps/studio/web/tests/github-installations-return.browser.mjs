import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

// Where the browser lands after GitHub returns from "Connect installations": the chat sentence is for a connect an assistant started.
const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const base = server.resolvedUrls.local[0];
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
const session = { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true, organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project' }] };
const callback = `${base}?githubConnected=1&githubScope=organization`;
const chatSentence = 'Return to the chat where you started setup';
const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
await page.addInitScript(() => { window.open = () => null; }); // a blocked popup sends this tab, which the test follows
await page.route('**/auth/session', route => reply(route, session));
await page.route('**/api/**', route => {
  const path = new URL(route.request().url()).pathname, method = route.request().method();
  if (path === '/api/v1/github/account') return reply(route, { configured: true, account: null, githubWaitingAuthorizations: [] });
  if (path === '/api/v1/admin/organizations/org-1/github/installations' && method === 'POST') return reply(route, { redirectUrl: callback });
  if (path === '/api/v1/admin/organizations/org-1/github') return reply(route, { configured: true, appSlug: 'hamster-system', installUrl: null, installations: [], repositories: [], repositoriesUnavailable: false, linkToListRepositories: false, githubWaitingAuthorizations: [], projectRepositories: [], projects: [] });
  if (path === '/api/v1/admin/github/app') return reply(route, { available: true, app: { slug: 'hamster-system', own: false }, callbackUrl: `${base}api/v1/github/callback`, connected: { installations: 0, members: 0 } });
  if (path === '/api/v1/admin/organizations/org-1/chat/slack') return reply(route, { provider: 'slack', available: false, requestUrl: '', setup: { manifest: {} }, install: null, pending: null });
  return reply(route, []);
});
const connections = page.getByRole('region', { name: 'GitHub connections', exact: true });
try {
  await page.goto(`${base}#settings/organization-source`);
  const returned = page.waitForRequest(request => request.isNavigationRequest() && request.url().startsWith(callback));
  await connections.getByRole('button', { name: 'Connect installations', exact: true }).click();
  // The mocked "GitHub" sends the browser straight back with the callback's parameters, which the page reads once and removes.
  await returned;
  await page.waitForFunction(() => !location.search);
  await connections.getByRole('button', { name: 'Connect installations', exact: true }).waitFor();
  await connections.getByText('GitHub installations connected.', { exact: true }).waitFor();
  assert.equal(await connections.getByText(chatSentence, { exact: false }).count(), 0, 'a connect started on this page does not send the person to a chat');
  // The same callback reached by a link an assistant sent: nothing on this page started it.
  await page.goto(`${callback}#settings/organization-source`);
  await connections.getByText(chatSentence, { exact: false }).waitFor();
  assert.deepEqual(errors, []);
  console.log('PASS The chat sentence follows only a connect an assistant started.');
} finally {
  await browser.close();
  await server.close();
}
