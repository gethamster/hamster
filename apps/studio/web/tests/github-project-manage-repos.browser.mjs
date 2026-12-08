import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

// Project Settings -> Source: "Add or manage repositories on GitHub" opens GitHub's interactive
// installation/repository selection page (never silently falling back to OAuth when installUrl is
// present) and forces a fresh (?refresh=1) reload on return/focus so newly shared repositories appear
// immediately. "Reconnect GitHub" gives clear status feedback ("GitHub connection refreshed.") when
// a fast silent OAuth round-trip finishes, and also forces a fresh reload.
const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const base = server.resolvedUrls.local[0];
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

const installUrl = 'https://github.example.test/apps/hamster-system/installations/new';
const connectUrl = `${installUrl}?state=flow-manage-1`;
const oauthRedirectUrl = 'https://github.example.test/login/oauth/authorize?state=flow-manage-1';
const linkRedirectUrl = 'https://github.example.test/login/oauth/authorize?state=link-1';

try {
  // Scenario 1: Organization admin (canConnect = true)
  // - Renders "Add or manage repositories on GitHub" + "Reconnect GitHub" in picker notes
  // - Clicking "Add or manage repositories on GitHub" opens connectUrl (and falls back to installUrl,
  //   never OAuth redirectUrl, when connectUrl is omitted)
  // - Returning focus triggers ?refresh=1 immediately (bypassing 5s focus debounce) so newly shared repos appear
  // - Clicking "Reconnect GitHub" shows "GitHub connection refreshed." and triggers ?refresh=1 on return
  {
    let returnConnectUrl = true;
    let repositories = [
      { installationId: 1, id: 101, fullName: 'chowed/noodler', defaultBranch: 'main' },
    ];
    let freshRepositories = null;
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', err => errors.push(err.message));
    await page.addInitScript(() => {
      window.__popupUrls = [];
      window.open = () => ({
        location: { set href(v) { window.__popupUrls.push(v); }, get href() { return window.__popupUrls.at(-1) ?? ''; } },
        opener: window,
        closed: false,
        close() { this.closed = true; },
      });
    });
    await page.route('**/auth/session', route => reply(route, {
      user: { id: 'owner', name: 'Owner' },
      csrfToken: 'fixture',
      canManageInstance: true,
      organizations: [{ id: 'org-1', name: 'Hamster', canManageOrganization: true }],
      projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project' }],
    }));
    await page.route('**/api/**', route => {
      const url = new URL(route.request().url());
      const path = url.pathname;
      const method = route.request().method();
      if (path === '/api/v1/admin/organizations/org-1/projects/project-1/source') {
        return reply(route, { provider: 'github', ourGitAvailable: false, ourGitRepositories: [], repositories: [] });
      }
      if (path === '/api/v1/admin/organizations/org-1/projects/project-1/github') {
        if (freshRepositories && url.searchParams.get('refresh') === '1') {
          repositories = freshRepositories;
          freshRepositories = null;
        }
        return reply(route, {
          configured: true,
          appSlug: 'hamster-system',
          installUrl,
          installations: [{ id: 1, account: 'chowed', accountType: 'User' }],
          repositories,
          repositoriesUnavailable: false,
          linkToListRepositories: false,
          githubWaitingAuthorizations: [],
          projectRepositories: [],
          projects: [{ id: 'project-1', name: 'Example project' }],
        });
      }
      if (path === '/api/v1/admin/organizations/org-1/github/installations' && method === 'POST') {
        return reply(route, returnConnectUrl
          ? { connectUrl, installUrl, redirectUrl: oauthRedirectUrl }
          : { redirectUrl: oauthRedirectUrl });
      }
      if (path === '/api/v1/github/account/link' && method === 'POST') {
        return reply(route, { redirectUrl: linkRedirectUrl });
      }
      return reply(route, []);
    });

    await page.goto(`${base}#settings/projects/project-1/source`);
    const section = page.getByRole('region', { name: 'Project repositories', exact: true });
    await section.getByRole('button', { name: 'Select repositories', exact: true }).click();
    const picker = section.locator('form');
    const manageBtn = picker.getByRole('button', { name: 'Add or manage repositories on GitHub', exact: true });
    const reconnectBtn = picker.getByRole('button', { name: 'Reconnect GitHub', exact: true });
    await manageBtn.waitFor();
    await reconnectBtn.waitFor();

    // 1. Clicking "Add or manage repositories on GitHub" opens connectUrl.
    await manageBtn.click();
    await page.waitForFunction(() => window.__popupUrls.length === 1);
    assert.equal((await page.evaluate(() => window.__popupUrls))[0], connectUrl, 'uses connectUrl when present');

    // 2. Returning focus within 5s triggers ?refresh=1 immediately and shows newly shared repo without reload.
    freshRepositories = [
      ...repositories,
      { installationId: 1, id: 102, fullName: 'chowed/newly-shared', defaultBranch: 'main' },
    ];
    const freshAfterManage = page.waitForRequest(req =>
      req.url().includes('/projects/project-1/github') && new URL(req.url()).searchParams.get('refresh') === '1',
    );
    await page.evaluate(() => window.dispatchEvent(new Event('focus')));
    await freshAfterManage;
    await picker.getByRole('checkbox', { name: 'chowed/newly-shared', exact: true }).waitFor();
    assert.equal(await section.getByRole('button', { name: 'Installed the app? Finish connecting', exact: true }).count(), 0);

    // 3. When connectUrl is absent, "Add or manage repositories on GitHub" falls back to data.installUrl,
    // never silently falling back to OAuth redirectUrl.
    returnConnectUrl = false;
    await manageBtn.click();
    await page.waitForFunction(() => window.__popupUrls.length === 2);
    assert.equal((await page.evaluate(() => window.__popupUrls))[1], installUrl, 'falls back to installUrl instead of OAuth redirectUrl');

    // 4. Clicking "Reconnect GitHub" opens linkGitHubAccount redirectUrl.
    // Focus before completion (or an error callback) must NOT show "GitHub connection refreshed.".
    await reconnectBtn.click();
    await page.waitForFunction(() => window.__popupUrls.length === 3);
    assert.equal((await page.evaluate(() => window.__popupUrls))[2], linkRedirectUrl);
    await page.evaluate(() => window.dispatchEvent(new Event('focus')));
    await page.waitForTimeout(100);
    assert.equal(await section.getByRole('status').filter({ hasText: 'GitHub connection refreshed.' }).count(), 0, 'focus before OAuth completion does not show refreshed notice');

    // An error callback clears any notice and shows the error alert, never "GitHub connection refreshed.".
    await page.evaluate(() => {
      const ch = new BroadcastChannel('studio-authorization');
      ch.postMessage({ type: 'error', code: 'forbidden' });
      ch.close();
    });
    await section.getByRole('alert').filter({ hasText: 'GitHub did not authorize your account.' }).waitFor();
    assert.equal(await section.getByRole('status').filter({ hasText: 'GitHub connection refreshed.' }).count(), 0, 'error callback does not show refreshed notice');

    // A completed OAuth callback ('done') shows "GitHub connection refreshed." and forces a ?refresh=1 reload.
    await reconnectBtn.click();
    await page.waitForFunction(() => window.__popupUrls.length === 4);
    const freshAfterReconnect = page.waitForRequest(req =>
      req.url().includes('/projects/project-1/github') && new URL(req.url()).searchParams.get('refresh') === '1',
    );
    await page.evaluate(() => {
      const ch = new BroadcastChannel('studio-authorization');
      ch.postMessage('done');
      ch.close();
    });
    await freshAfterReconnect;
    await section.getByRole('status').filter({ hasText: 'GitHub connection refreshed.' }).waitFor();

    assert.deepEqual(errors, []);
    await page.close();
  }

  // Scenario 2: Non-admin member (canConnect = false)
  // - Renders "Add or manage repositories on GitHub" as an external link to data.installUrl
  // - Clicking it and returning focus triggers ?refresh=1 immediately so newly shared repos appear
  {
    let repositories = [
      { installationId: 1, id: 101, fullName: 'chowed/noodler', defaultBranch: 'main' },
    ];
    let freshRepositories = null;
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', err => errors.push(err.message));
    await page.route('**/auth/session', route => reply(route, {
      user: { id: 'member', name: 'Member' },
      csrfToken: 'fixture',
      canManageInstance: false,
      organizations: [{ id: 'org-1', name: 'Hamster', canManageOrganization: false }],
      projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project', canManageSource: true }],
    }));
    await page.route('**/api/**', route => {
      const url = new URL(route.request().url());
      const path = url.pathname;
      if (path === '/api/v1/admin/organizations/org-1/projects/project-1/source') {
        return reply(route, { provider: 'github', ourGitAvailable: false, ourGitRepositories: [], repositories: [] });
      }
      if (path === '/api/v1/admin/organizations/org-1/projects/project-1/github') {
        if (freshRepositories && url.searchParams.get('refresh') === '1') {
          repositories = freshRepositories;
          freshRepositories = null;
        }
        return reply(route, {
          configured: true,
          appSlug: 'hamster-system',
          installUrl,
          installations: [{ id: 1, account: 'chowed', accountType: 'User' }],
          repositories,
          repositoriesUnavailable: false,
          linkToListRepositories: false,
          githubWaitingAuthorizations: [],
          projectRepositories: [],
          projects: [{ id: 'project-1', name: 'Example project' }],
        });
      }
      return reply(route, []);
    });

    await page.goto(`${base}#settings/projects/project-1/source`);
    const section = page.getByRole('region', { name: 'Project repositories', exact: true });
    await section.getByRole('button', { name: 'Select repositories', exact: true }).click();
    const picker = section.locator('form');
    const manageLink = picker.getByRole('link', { name: 'Add or manage repositories on GitHub', exact: true });
    await manageLink.waitFor();
    assert.equal(await manageLink.getAttribute('href'), installUrl);
    assert.equal(await manageLink.getAttribute('target'), '_blank');
    await picker.getByRole('button', { name: 'Reconnect GitHub', exact: true }).waitFor();

    // Prevent external navigation in test while still firing React's onClick handler.
    await manageLink.evaluate(anchor => { anchor.addEventListener('click', e => e.preventDefault(), { once: true }); });
    await manageLink.click();

    freshRepositories = [
      ...repositories,
      { installationId: 1, id: 103, fullName: 'chowed/member-shared', defaultBranch: 'main' },
    ];
    const freshAfterLink = page.waitForRequest(req =>
      req.url().includes('/projects/project-1/github') && new URL(req.url()).searchParams.get('refresh') === '1',
    );
    await page.evaluate(() => window.dispatchEvent(new Event('focus')));
    await freshAfterLink;
    await picker.getByRole('checkbox', { name: 'chowed/member-shared', exact: true }).waitFor();

    assert.deepEqual(errors, []);
    await page.close();
  }

  console.log('PASS Project Settings -> Source: Add or manage repositories on GitHub (connectUrl/installUrl, non-admin link, immediate ?refresh=1 on focus) and Reconnect GitHub refreshed status notice.');
} finally {
  await browser.close();
  await server.close();
}
