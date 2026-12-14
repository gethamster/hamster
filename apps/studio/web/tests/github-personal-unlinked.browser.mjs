import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { preview } from 'vite';

const server = await preview({
  root: fileURLToPath(new URL('..', import.meta.url)),
  preview: { host: '127.0.0.1', port: 0 },
});
const base = server.resolvedUrls.local[0];
const browser = await chromium.launch({
  executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true,
});
const reply = (route, body, status = 200) =>
  route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

const session = {
  user: { id: 'member-1', name: 'Alex Morgan' },
  csrfToken: 'fixture',
  canManageInstance: false,
  organizations: [{ id: 'org-1', name: 'Acme', canManageOrganization: false }],
  projects: [{ id: 'project-1', orgId: 'org-1', name: 'Web App' }],
};

try {
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
  page.setDefaultTimeout(10000);
  const errors = [];
  page.on('pageerror', err => errors.push(err.message));

  let personalAccount = null;
  await page.route('**/auth/session', route => reply(route, session));
  await page.route('**/api/**', async route => {
    const path = new URL(route.request().url()).pathname;
    if (path === '/api/v1/github/account') {
      return reply(route, { configured: true, account: personalAccount, githubWaitingAuthorizations: [] });
    }
    if (path === '/api/v1/git-connections') {
      return reply(route, { connections: [], gitUrl: `${base}git` });
    }
    return reply(route, []);
  });

  // 1. Unlinked state: configured = true, account = null -> warning banner visible.
  await page.goto(`${base}#settings/personal-source`);
  const githubSection = page.getByRole('region', { name: 'GitHub account', exact: true });
  await githubSection.waitFor();
  const alert = githubSection.getByRole('alert');
  await alert.waitFor();
  const alertText = (await alert.textContent())?.trim() ?? '';
  assert.match(
    alertText,
    /Deliveries you start cannot open pull requests on GitHub until your GitHub account is connected\./,
    `Unexpected alert text: ${alertText}`,
  );
  await githubSection.getByText('Not connected', { exact: true }).waitFor();
  await githubSection.getByRole('button', { name: 'Connect', exact: true }).waitFor();

  const screenshotPath = process.env.SCREENSHOT_PATH;
  if (screenshotPath) {
    await mkdir(dirname(screenshotPath), { recursive: true });
    await page.screenshot({ path: screenshotPath, fullPage: false });
  }

  // 2. Linked state: configured = true, account != null -> warning banner absent.
  personalAccount = { login: 'octocat', linkedAt: '2026-12-12T12:00:00Z' };
  await page.reload();
  await githubSection.getByText('octocat', { exact: true }).waitFor();
  assert.equal(await githubSection.getByRole('alert').count(), 0, 'Alert should not render when connected');
  assert.deepEqual(errors, [], `Unexpected page errors: ${errors.join('; ')}`);

  console.log(JSON.stringify({
    ok: true,
    unlinkedAlert: alertText,
    connectedAlertCount: 0,
    screenshotPath: screenshotPath ?? null,
  }));
} finally {
  await browser.close();
  server.httpServer.close();
}
