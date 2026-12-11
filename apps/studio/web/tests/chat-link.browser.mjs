// UI fixture: Link your Slack account flow (confirm, linked/resumed, linked/not-resumed, error).
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer, preview } from 'vite';

const webRoot = fileURLToPath(new URL('..', import.meta.url));
const usePreview = process.argv.includes('--preview');
if (usePreview) {
  const distIndex = path.join(webRoot, 'dist', 'index.html');
  assert.ok(existsSync(distIndex), `Missing built bundle at ${distIndex}. Run "npm --prefix apps/studio/web run build" first.`);
}

const server = usePreview
  ? await preview({ root: webRoot, preview: { host: '127.0.0.1', port: 0 } })
  : await createServer({ root: webRoot, server: { host: '127.0.0.1', port: 0 } });
if (!usePreview) await server.listen();

const baseUrl = server.resolvedUrls.local[0];
const browser = await chromium.launch({
  executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true,
});
const page = await browser.newPage({ viewport: { width: 1024, height: 640 } });
page.setDefaultTimeout(15000);
const pageErrors = [];
const consoleErrors = [];
page.on('pageerror', error => pageErrors.push(error.message));
page.on('console', message => {
  if (message.type() === 'error') consoleErrors.push(message.text());
});

const reply = (route, body, status = 200) =>
  route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

let lookupHandler = () => ({
  status: 200,
  body: {
    provider: 'Slack',
    externalUserId: 'U01SANTIAGO',
    userName: 'Santiago',
    workspaceId: 'T01500',
    workspaceName: '500',
    projectName: 'Descubre',
  },
});
let confirmHandler = () => ({ status: 200, body: { linked: true, resumed: true } });

try {
  await page.route('**/api/**', route => reply(route, []));
  await page.route('**/auth/session', route => reply(route, {
    user: { id: 'u-1', name: 'Santiago', email: 'santiago@500.co' },
    csrfToken: 'fixture',
    canManageInstance: false,
    organizations: [{ id: 'org-1', name: '500', canManageOrganization: false }],
    projects: [
      { id: 'proj-1', orgId: 'org-1', name: 'Descubre', canManageAccess: false },
      { id: 'proj-2', orgId: 'org-1', name: 'Platform', canManageAccess: false },
    ],
  }));
  await page.route('**/api/v1/chat/links/lookup', route => {
    const res = lookupHandler(route.request().postDataJSON());
    return reply(route, res.body, res.status);
  });
  await page.route('**/api/v1/chat/links/confirm', route => {
    const res = confirmHandler(route.request().postDataJSON());
    return reply(route, res.body, res.status);
  });

  // 1. Confirm state + linked (resumed) state with legacy projectName still present in API payload.
  await page.goto(`${baseUrl}#chatLink=tok-resumed`);
  await page.getByRole('heading', { name: 'Link your Slack account', exact: true }).waitFor();
  const confirmText = await page.locator('main, .app-shell').first().innerText();
  assert.match(
    confirmText,
    /Slack user Santiago in workspace 500 will ask your team's agent as you, santiago@500\.co, across the projects you can access in Hamster\./,
  );
  assert.doesNotMatch(confirmText, /in the project|Descubre|Studio|Supabuild/);

  await page.getByRole('button', { name: 'Link my Slack account', exact: true }).click();
  await page.getByRole('status').filter({ hasText: 'Linked. Your message is being answered now.' }).waitFor();
  const linkedText = await page.locator('main, .app-shell').first().innerText();
  assert.match(
    linkedText,
    /Slack user Santiago in workspace 500 now asks your team's agent as you, santiago@500\.co, across the projects you can access in Hamster\./,
  );
  assert.match(linkedText, /Go back to Slack to read the reply\./);
  assert.doesNotMatch(linkedText, /in the project|Descubre|Studio|Supabuild/);

  // 2. Linked (not resumed) state without projectName in the lookup payload.
  lookupHandler = () => ({
    status: 200,
    body: {
      provider: 'Slack',
      externalUserId: 'U01SANTIAGO',
      userName: 'Santiago',
      workspaceId: 'T01500',
      workspaceName: '500',
    },
  });
  confirmHandler = () => ({ status: 200, body: { linked: true, resumed: false } });
  await page.goto(`${baseUrl}#chatLink=tok-no-resume`);
  await page.getByRole('button', { name: 'Link my Slack account', exact: true }).click();
  await page.getByRole('status').filter({ hasText: 'Linked. Go back to Slack and send your message again.' }).waitFor();
  const noResumeText = await page.locator('main, .app-shell').first().innerText();
  assert.match(
    noResumeText,
    /Slack user Santiago in workspace 500 now asks your team's agent as you, santiago@500\.co, across the projects you can access in Hamster\./,
  );
  assert.match(noResumeText, /The message that opened this link was not started again\./);

  assert.deepEqual(consoleErrors, [], 'Happy-path states must log 0 console errors.');

  // 3. Expired / already-used link error state.
  lookupHandler = () => ({
    status: 409,
    body: { error: 'This link was used or has expired. Send the app a message in your chat to get a new link.' },
  });
  await page.goto(`${baseUrl}#chatLink=tok-expired`);
  await page.getByRole('alert').filter({
    hasText: 'This link was used or has expired. Send the app a message in your chat to get a new link.',
  }).waitFor();

  assert.deepEqual(pageErrors, []);
  assert.deepEqual(
    consoleErrors.filter(line => !line.includes('status of 409 (Conflict)')),
    [],
  );
  console.log(`PASS ChatLink (${usePreview ? 'preview dist/' : 'dev'}): confirm, linked/resumed, linked/not-resumed, and expired error states verified with 0 errors`);
} finally {
  await browser.close();
  if (usePreview) server.httpServer.close();
  else await server.close();
}
