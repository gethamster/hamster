// Verifies that clicking "Set up updates" from the Get started "Connect your agent" dialog
// preserves `?section=updates` in SettingsPanel, scrolls `#agent-updates` into view, and renders
// the Updates explanation and copyable prompt directly inside the card.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const base = server.resolvedUrls.local[0];
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

const session = {
  user: { id: 'owner', name: 'Owner', email: 'owner@example.test' },
  csrfToken: 'fixture',
  canManageInstance: true,
  organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }],
  projects: [{ id: 'proj-1', orgId: 'org-1', name: 'Example project', canManageAccess: true }],
};

try {
  // Short viewport so `#agent-updates` starts below the fold inside Settings and requires scrolling.
  const page = await browser.newPage({ viewport: { width: 1280, height: 520 } });
  page.setDefaultTimeout(10000);
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));

  // Spy on scrollIntoView calls on `#agent-updates`.
  await page.addInitScript(() => {
    window.__scrolledIds = [];
    const orig = Element.prototype.scrollIntoView;
    Element.prototype.scrollIntoView = function (...args) {
      if (this.id) window.__scrolledIds.push(this.id);
      return orig.apply(this, args);
    };
  });

  await page.route('**/auth/session', route => reply(route, session));
  await page.route('**/api/**', route => {
    const path = new URL(route.request().url()).pathname;
    if (path === '/api/v1/first-run') {
      return reply(route, {
        show: true,
        sourceConnected: false,
        ourGitAvailable: true,
        ourGitCreationAvailable: true,
        localAgentConnected: false,
        hostedCoding: true,
        codingSubscription: false,
      });
    }
    if (path === '/api/v1/agent-connections') {
      return reply(route, {
        connections: [],
        mcpUrl: 'https://studio.example.test/mcp',
        connectGuideUrl: 'https://studio.example.test/connect.md',
        oauthClients: [],
        levels: [],
      });
    }
    if (path.endsWith('/updates')) {
      return reply(route, { destinations: [], declined: false, lastDeliveredAt: null });
    }
    if (path.endsWith('/chat/slack/dm')) {
      return reply(route, { installed: false, linked: false });
    }
    if (path === '/api/v1/git-connections') {
      return reply(route, { connections: [], gitUrl: 'https://studio.example.test/git' });
    }
    if (path.endsWith('/projects/proj-1/github') || path.endsWith('/organizations/org-1/github')) {
      return reply(route, {
        configured: true,
        appSlug: 'hamster-system',
        installUrl: 'https://github.com/apps/hamster-system/installations/new',
        installations: [],
        repositories: [],
        repositoriesUnavailable: false,
        linkToListRepositories: false,
        githubWaitingAuthorizations: [],
        projectRepositories: [],
        projects: [{ id: 'proj-1', name: 'Example project' }],
      });
    }
    if (path.includes('/chief/conversations')) return reply(route, { conversations: [] });
    if (path.includes('/intelligence/inputs')) return reply(route, { inputs: [] });
    return reply(route, []);
  });

  await page.goto(base);
  const guide = page.getByTestId('first-run-guide');
  await guide.waitFor();
  await guide.getByRole('button', { name: 'Connect your agent' }).click();
  const link = page.getByRole('link', { name: 'Set up updates' });
  await link.waitFor();
  assert.equal(await link.getAttribute('href'), '#settings/agents?section=updates');
  await link.click();

  const updatesGuide = page.getByTestId('updates-setup-guide');
  await updatesGuide.waitFor();
  await page.waitForFunction(() => window.__scrolledIds.includes('agent-updates'));

  assert.equal(await page.evaluate(() => window.location.hash), '#settings/agents?section=updates', 'SettingsPanel preserves ?section=updates');
  assert.match(await updatesGuide.textContent(), /teammates’ messages/);
  assert.match(await page.getByTestId('updates-prompt-text').textContent(), /Set up Hamster updates/);
  assert.deepEqual(errors, []);
  console.log('PASS Get started Set up updates link lands on #settings/agents?section=updates and scrolls #agent-updates into view.');
} finally {
  await browser.close();
  await server.close();
}
