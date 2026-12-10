// End-to-end browser test for hiding and reopening the first-run Get started guide
// while setup is unfinished, preserving hidden state across reloads, and disappearing
// once setup is complete.
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const root = fileURLToPath(new URL('..', import.meta.url));
const before = process.env.BEFORE === '1';
const screenshots = process.env.SCREENSHOT_DIR;
if (screenshots) await mkdir(screenshots, { recursive: true });

const session = {
  user: { id: 'max', name: 'Max Tuzzolino', email: 'max@tryhamster.com' },
  csrfToken: 'test',
  organizations: [{ id: 'org-1', name: 'The Burn' }],
  projects: [{ id: 'proj-1', orgId: 'org-1', name: 'The Burn' }],
};

let firstRunStatus = {
  sourceConnected: false,
  ourGitAvailable: false,
  ourGitCreationAvailable: false,
  localAgentConnected: false,
  codingSubscription: false,
  hostedCoding: true,
};

const sockets = new Set();
const json = (res, body, status = 200) => {
  res.statusCode = status;
  res.setHeader('Content-Type', 'application/json');
  res.end(JSON.stringify(body));
};

const server = await createServer({
  root,
  server: { host: '127.0.0.1', port: 0 },
  plugins: [{
    name: 'first-run-reopen-fixture',
    configureServer(srv) {
      srv.middlewares.use(async (req, res, next) => {
        const path = new URL(req.url, 'http://fixture').pathname;
        if (path === '/auth/session') return json(res, session);
        if (!path.startsWith('/api/v1/')) return next();
        if (path === '/api/v1/organizations/org-1/projects/proj-1/first-run') return json(res, firstRunStatus);
        if (path === '/api/v1/agent-connections') {
          return json(res, {
            mcpUrl: 'https://the-burn.tryhamster.dev/mcp',
            connectGuideUrl: 'https://the-burn.tryhamster.dev/connect',
            connections: [],
            browserOnlyOrgIds: [],
          });
        }
        if (path === '/api/v1/organizations/org-1/chat/slack/direct-messages') {
          return json(res, { installed: false, linked: false });
        }
        if (path === '/api/v1/threads') return json(res, []);
        if (path === '/api/v1/conversations' && req.method === 'GET') return json(res, []);
        if (path === '/api/v1/intelligence/presentation') return json(res, { inputs: [], records: [] });
        if (path.endsWith('/outbound-connections')) return json(res, { requests: [] });
        if (path.endsWith('/ended-questions')) return json(res, { questions: [] });
        if (path === '/api/v1/github/links/me') return json(res, { linked: false, installations: [] });
        if (path === '/api/v1/organizations/org-1/projects/proj-1/source') {
          return json(res, { provider: null, repositories: [], available: [] });
        }
        return json(res, {});
      });
    },
  }],
});

await server.listen();
server.httpServer.on('connection', s => { sockets.add(s); s.on('close', () => sockets.delete(s)); });

const browser = await chromium.launch({
  ...(process.env.CHROME_EXECUTABLE ? { executablePath: process.env.CHROME_EXECUTABLE }
    : process.platform === 'darwin' ? { executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' } : {}),
  headless: true,
});
const errors = [];

try {
  for (const [name, width, height, dark] of [
    ['desktop', 1280, 900, false],
    ['phone', 390, 844, false],
    ['dark', 1280, 900, true],
  ]) {
    firstRunStatus = {
      sourceConnected: false,
      ourGitAvailable: false,
      ourGitCreationAvailable: false,
      localAgentConnected: false,
      codingSubscription: false,
      hostedCoding: true,
    };

    const context = await browser.newContext({ viewport: { width, height } });
    const page = await context.newPage();
    page.setDefaultTimeout(10000);
    page.on('pageerror', error => errors.push(`${name}: ${error.message}`));

    if (dark) {
      await page.addInitScript(() => {
        localStorage.setItem('studio:appearance', 'dark');
      });
    }

    const applyThemeAndSettle = async () => {
      if (dark) await page.evaluate(() => document.documentElement.classList.add('dark'));
      await page.evaluate(() => document.fonts.ready);
      assert.equal(
        await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth),
        true,
        `${name} has no horizontal overflow`,
      );
    };

    await page.goto(`${server.resolvedUrls.local[0]}#system`);
    await page.getByTestId('first-run-guide').waitFor();
    await page.getByRole('button', { name: 'Hide for now' }).click();
    await page.getByRole('heading', { name: 'Start a thread' }).waitFor();
    await applyThemeAndSettle();

    if (before) {
      assert.equal(await page.getByRole('button', { name: 'Finish setup' }).count(), 0);
      if (screenshots) {
        await page.screenshot({ path: `${screenshots}/before-${name}.png`, animations: 'disabled' });
      }
      await context.close();
      continue;
    }

    // 1. After hiding, the calm Finish setup entry stays visible on Chief home.
    const finishSetup = page.getByRole('button', { name: 'Finish setup' });
    await finishSetup.waitFor();
    assert.equal(await page.getByTestId('first-run-guide').count(), 0);

    // 2. Hidden state persists across reload, and Finish setup remains available.
    await page.reload();
    await page.getByRole('heading', { name: 'Start a thread' }).waitFor();
    await finishSetup.waitFor();
    assert.equal(await page.getByTestId('first-run-guide').count(), 0);
    await applyThemeAndSettle();
    if (screenshots) {
      await page.screenshot({ path: `${screenshots}/after-${name}.png`, animations: 'disabled' });
    }

    // 3. Clicking Finish setup reopens the onboarding guide expanded.
    await finishSetup.click();
    const guide = page.getByTestId('first-run-guide');
    await guide.waitFor();
    assert.equal(
      await page.getByRole('button', { name: 'Collapse setup guide' }).getAttribute('aria-expanded'),
      'true',
      `${name}: reopened guide starts expanded`,
    );
    await page.getByRole('button', { name: 'Connect your code' }).waitFor();
    assert.equal(await finishSetup.count(), 0);
    await applyThemeAndSettle();
    if (screenshots) {
      await page.screenshot({ path: `${screenshots}/after-reopened-${name}.png`, animations: 'disabled' });
    }

    // 4. Hide again, then mark setup complete: both guide and Finish setup disappear.
    await page.getByRole('button', { name: 'Hide for now' }).click();
    await finishSetup.waitFor();
    firstRunStatus = { ...firstRunStatus, localAgentConnected: true, hostedCoding: true };
    await page.reload();
    await page.getByRole('heading', { name: 'Start a thread' }).waitFor();
    await applyThemeAndSettle();
    assert.equal(await page.getByTestId('first-run-guide').count(), 0);
    assert.equal(await finishSetup.count(), 0);

    await context.close();
  }
  assert.deepEqual(errors, []);
  console.log(before
    ? 'Captured BEFORE screenshots (no reopen entry) in desktop, phone and dark.'
    : 'Hide, persist, reopen expanded, and disappear on setup completion pass in desktop, phone and dark.');
} finally {
  await browser.close();
  for (const s of sockets) s.destroy();
  await server.close();
}
