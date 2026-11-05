import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(body) });
const projects = [{ id: 'project-1', orgId: 'org-1', name: 'First project' }, { id: 'project-2', orgId: 'org-1', name: 'Second project' }];
let session = { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects };
const reads = [];
await page.route('**/api/**', route => reply(route, []));
await page.route('**/auth/session', route => reply(route, session));
await page.route('**/api/v1/admin/organizations/org-1/github', route => reply(route, {
  configured: true, appSlug: 'fixture', installations: [], repositories: [], projects, projectRepositories: [],
}));
await page.route('**/api/v1/admin/organizations/org-1/projects/*/releases', route => {
  reads.push(new URL(route.request().url()).pathname);
  return reply(route, { available: false, configuration: null, builds: [] });
});
await page.route('**/api/v1/admin/organizations/*/projects/*/variables', route => {
  reads.push(new URL(route.request().url()).pathname);
  return reply(route, { variables: [], deliveryEnvironment: { name: '', revision: 1 } });
});
try {
  const open = () => page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html`);
  await open();
  const organization = page.getByRole('region', { name: 'Organization', exact: true });
  const instance = page.getByRole('region', { name: 'Instance settings', exact: true });
  const first = page.getByRole('region', { name: 'Project: First project', exact: true });
  const second = page.getByRole('region', { name: 'Project: Second project', exact: true });
  await instance.getByRole('button', { name: 'Integrations', exact: true }).waitFor();
  await instance.getByRole('button', { name: 'Telemetry', exact: true }).waitFor();
  await instance.getByRole('button', { name: 'Providers', exact: true }).waitFor();
  await instance.getByRole('button', { name: 'Models', exact: true }).waitFor();
  await organization.getByRole('button', { name: 'Projects', exact: true }).waitFor();
  assert.equal(await instance.getByRole('button', { name: 'Projects', exact: true }).count(), 0);
  assert.deepEqual(await page.locator('.settings-navigation-group h3').allTextContents(), ['Personal', 'Instance', 'First project', 'Second project', 'Organization']);
  assert.equal(await organization.getByRole('button', { name: 'Integrations', exact: true }).count(), 0);
  assert.equal(await organization.getByRole('button', { name: 'Telemetry', exact: true }).count(), 0);
  assert.equal(await instance.getByRole('button', { name: 'Updates', exact: true }).count(), 0);
  assert.equal(await organization.getByRole('button', { name: 'Releases', exact: true }).count(), 0);
  assert.equal(await organization.getByRole('button', { name: 'Source', exact: true }).count(), 0);
  await first.getByRole('button', { name: 'Source', exact: true }).waitFor();
  assert.equal(await instance.getByRole('region', { name: 'Project: First project', exact: true }).count(), 0);
  assert.equal(await page.locator('.settings-page-links > section[aria-label="Project: First project"]').count(), 1);
  const picker = page.getByRole('combobox', { name: 'Project', exact: true });
  assert.equal(await picker.count(), 0);
  await second.getByRole('button', { name: 'Releases', exact: true }).click();
  await page.getByRole('heading', { name: 'Releases', exact: true }).waitFor();
  await page.getByRole('status').filter({hasText:'Managed Releases'}).getByText('Not configured', { exact: true }).waitFor();
  assert.ok(reads.includes('/api/v1/admin/organizations/org-1/projects/project-2/releases'));
  await second.getByRole('button', { name: 'Variables and secrets', exact: true }).click();
  await page.getByText('No variables configured', { exact: true }).waitFor();
  assert.match(page.url(), /#settings\/projects\/project-2\/variables$/);
  assert.ok(reads.includes('/api/v1/admin/organizations/org-1/projects/project-2/variables'));
  await page.reload();
  await page.getByText('No variables configured', { exact: true }).waitFor();
  assert.equal(await second.getByRole('button', { name: 'Variables and secrets', exact: true }).getAttribute('aria-current'), 'page');
  await first.getByRole('button', { name: 'Releases', exact: true }).click();
  await page.getByRole('status').filter({hasText:'Managed Releases'}).getByText('Not configured', { exact: true }).waitFor();
  assert.ok(reads.includes('/api/v1/admin/organizations/org-1/projects/project-1/releases'));
  await instance.getByRole('button', { name: 'Integrations', exact: true }).click();
  await page.getByRole('button', { name: 'Connect installations', exact: true }).waitFor();
  assert.equal(await picker.count(), 0);
  assert.equal(await page.getByRole('region', { name: 'Project repositories', exact: true }).count(), 0);
  await second.getByRole('button', { name: 'Source', exact: true }).click();
  assert.match(page.url(), /#settings\/projects\/project-2\/source$/);
  await page.setViewportSize({ width: 390, height: 844 });
  await page.getByRole('combobox', { name: 'Settings page', exact: true }).click();
  await page.getByRole('option', { name: 'Second project · Releases', exact: true }).click();
  await page.getByRole('heading', { name: 'Releases', exact: true }).waitFor();
  session = { ...session, projects: [] };
  await open();
  await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
  session = { ...session, organizations: [{ ...session.organizations[0], canManageOrganization: false }] };
  await open();
  await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
  await page.setViewportSize({ width: 1280, height: 1000 });
  assert.equal(await instance.getByRole('button', { name: 'Integrations', exact: true }).count(), 0);
  assert.equal(await instance.getByRole('button', { name: 'Projects', exact: true }).count(), 0);
  assert.equal(await instance.getByRole('button', { name: 'Telemetry', exact: true }).count(), 0);
  assert.equal(await instance.getByRole('button', { name: 'Providers', exact: true }).count(), 1);
  assert.equal(await first.count(), 0);
  assert.equal(await second.count(), 0);
  await page.setViewportSize({ width: 1280, height: 1000 });
  session = { ...session, organizations: [
    { id: 'org-1', name: 'First organization', canManageOrganization: true },
    { id: 'org-2', name: 'Second organization', canManageOrganization: true },
  ], projects: [...projects, { id: 'project-3', orgId: 'org-2', name: 'Third project' }] };
  await page.goto(`${server.resolvedUrls.local[0]}#settings/projects/project-3/variables`);
  await page.getByText('No variables configured', { exact: true }).waitFor();
  await page.getByRole('region', { name: 'Project: Third project', exact: true }).waitFor();
  assert.ok(reads.includes('/api/v1/admin/organizations/org-2/projects/project-3/variables'));
  await page.goto(`${server.resolvedUrls.local[0]}#settings/projects/project-1/variables`);
  await first.waitFor();
  await page.getByText('No variables configured', { exact: true }).waitFor();
  assert.ok(reads.includes('/api/v1/admin/organizations/org-1/projects/project-1/variables'));
  assert.deepEqual(errors, []);
  console.log('Per-project settings groups, scoped links, empty state, permissions and narrow layout passed.');
} finally {
  await browser.close();
  await server.close();
}
