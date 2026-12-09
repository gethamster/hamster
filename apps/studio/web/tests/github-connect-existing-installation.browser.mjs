// Settings' one Connect GitHub action picks GitHub's page by what is connected. With no installation yet it starts
// with authorization (which connects an app already installed, and otherwise continues to the install page). With an
// installation connected, Connect is for another account or a gone installation, so it opens GitHub's install and
// configure page: authorization alone would find the connected installation and close without changing anything.
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const base = server.resolvedUrls.local[0];
const directory = process.env.GITHUB_CONNECT_SCREENSHOT_DIR;
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
const session = { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true, organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project' }] };
const installUrl = 'https://github.example.test/apps/hamster-system/installations/new';
const connectUrl = `${installUrl}?state=flow-1`;
const authorizeUrl = 'https://github.example.test/login/oauth/authorize?state=flow-1';
const acme = { id: 1, account: 'acme', accountType: 'Organization' };
const waitingRepository = waiting => ({ projectId: 'project-1', installationId: 1, id: 31, fullName: 'acme/api', defaultBranch: 'main', waiting });

async function run({ name, hash, installations, projectRepositories = [], open, expected }) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  page.setDefaultTimeout(10000);
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.addInitScript(() => {
    window.__popupUrls = [];
    window.open = () => ({
      location: { set href(value) { window.__popupUrls.push(value); }, get href() { return window.__popupUrls.at(-1) ?? ''; } },
      opener: window,
      close() {},
    });
  });
  await page.route('**/auth/session', route => reply(route, session));
  await page.route('**/api/**', route => {
    const path = new URL(route.request().url()).pathname, method = route.request().method();
    if (path === '/api/v1/github/account') return reply(route, { configured: true, account: { login: 'owner' }, githubWaitingAuthorizations: [] });
    if (path === '/api/v1/admin/organizations/org-1/github/installations' && method === 'POST') return reply(route, { installUrl, connectUrl, redirectUrl: authorizeUrl });
    if (path === '/api/v1/admin/organizations/org-1/github' || path === '/api/v1/admin/organizations/org-1/projects/project-1/github') {
      return reply(route, { configured: true, appSlug: 'hamster-system', installUrl, installations, repositories: [], repositoriesUnavailable: false, linkToListRepositories: false, githubWaitingAuthorizations: [], projectRepositories, projects: [{ id: 'project-1', name: 'Example project' }] });
    }
    if (path === '/api/v1/admin/organizations/org-1/projects/project-1/source') return reply(route, { provider: 'github', ourGitAvailable: false, ourGitRepositories: [], repositories: [] });
    if (path === '/api/v1/admin/github/app') return reply(route, { available: true, app: { slug: 'hamster-system', own: false }, callbackUrl: `${base}api/v1/github/callback`, connected: { installations: installations.length, members: 1 } });
    if (path === '/api/v1/admin/organizations/org-1/chat/slack') return reply(route, { provider: 'slack', available: false, requestUrl: '', setup: { manifest: {} }, install: null, pending: null });
    return reply(route, []);
  });
  await page.goto(`${base}${hash}`);
  const region = await open(page);
  assert.equal(await region.getByText('Already installed?').count(), 0, `${name}: no separate Reconnect line`);
  if (directory) {
    await mkdir(directory, { recursive: true });
    await page.evaluate(() => document.fonts.ready);
    await region.screenshot({ path: `${directory}/${name.replaceAll(' ', '-')}.png` });
  }
  await region.getByRole('button', { name: /^Connect( GitHub)?$/ }).click();
  await page.waitForFunction(() => window.__popupUrls.length === 1);
  assert.equal((await page.evaluate(() => window.__popupUrls))[0], expected, `${name}: Connect opens ${expected === connectUrl ? "GitHub's install and configure page" : 'GitHub authorization'}`);
  assert.deepEqual(errors, []);
  await page.close();
}

const addSource = async page => {
  const connections = page.getByRole('region', { name: 'GitHub connections', exact: true });
  await connections.getByRole('button', { name: 'Add source', exact: true }).click();
  const setup = connections.getByRole('group', { name: 'Add GitHub source', exact: true });
  await setup.getByRole('button', { name: 'Connect GitHub', exact: true }).waitFor();
  assert.equal(await setup.getByRole('button').count(), 1, 'Add GitHub source has one action');
  return setup;
};
const projectSource = async page => {
  const region = page.getByRole('region', { name: 'Project repositories', exact: true });
  await region.getByText('Install and authorize the GitHub app on the account that owns your code.', { exact: true }).waitFor();
  assert.equal(await region.getByRole('button', { name: 'Connect', exact: true }).count(), 1, 'The Connect GitHub row has one header action');
  return region;
};

try {
  // An admin with the app on acme adds another account or organization.
  await run({ name: 'organization add source with acme connected', hash: '#settings/organization-source', installations: [acme], open: addSource, expected: connectUrl });
  // The first connect: no installation yet, so authorization first.
  await run({ name: 'organization add source first connect', hash: '#settings/organization-source', installations: [], open: async page => {
    const connections = page.getByRole('region', { name: 'GitHub connections', exact: true });
    await connections.getByText('No sources connected', { exact: true }).waitFor();
    return addSource(page);
  }, expected: authorizeUrl });
  // A project whose repository's installation is not connected, or gone, while acme is connected.
  for (const waiting of ['installation_not_connected', 'installation_gone']) {
    await run({ name: `project ${waiting}`, hash: '#settings/projects/project-1/source', installations: [acme], projectRepositories: [waitingRepository(waiting)], open: projectSource, expected: connectUrl });
  }
  // A project with nothing connected yet: authorization first.
  await run({ name: 'project first connect', hash: '#settings/projects/project-1/source', installations: [], open: projectSource, expected: authorizeUrl });
  console.log('PASS Settings Connect GitHub: install and configure page with an installation connected (add source, installation not connected or gone); authorization first with none.');
} finally {
  await browser.close();
  await server.close();
}
