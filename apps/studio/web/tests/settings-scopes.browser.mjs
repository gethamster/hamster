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
await page.route('**/api/v1/organizations/org-1/projects/*/dependency-preparations', route => {
  reads.push(new URL(route.request().url()).pathname);
  return reply(route, { preparations: [], available: false, permissions: { retry: false } });
});
try {
  const open = () => page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html`);
  await open();
  const organization = page.getByRole('region', { name: 'Organization', exact: true });
  const instance = page.getByRole('region', { name: 'Instance settings', exact: true });
  const project = page.getByRole('dialog').getByRole('region', { name: 'Project', exact: true });
  const switcher = project.getByRole('combobox', { name: 'Project', exact: true });
  const choose = async (picker, name) => { await picker.click(); await page.getByRole('option', { name, exact: true }).click(); };
  await instance.getByRole('button', { name: 'Integrations', exact: true }).waitFor();
  await instance.getByRole('button', { name: 'Providers', exact: true }).waitFor();
  await instance.getByRole('button', { name: 'Models', exact: true }).waitFor();
  await organization.getByRole('button', { name: 'Projects', exact: true }).waitFor();
  assert.equal(await instance.getByRole('button', { name: 'Projects', exact: true }).count(), 0);
  // One Project section, whatever the project count: its switcher picks the project, its pages appear once.
  assert.deepEqual(await page.locator('.settings-navigation-group h3').allTextContents(), ['Personal', 'Instance', 'Project', 'Organization']);
  assert.equal(await organization.getByRole('button', { name: 'Integrations', exact: true }).count(), 0);
  assert.equal(await organization.getByRole('button', { name: 'Telemetry', exact: true }).count(), 0);
  assert.equal(await instance.getByRole('button', { name: 'Updates', exact: true }).count(), 0);
  assert.equal(await organization.getByRole('button', { name: 'Releases', exact: true }).count(), 0);
  assert.equal(await organization.getByRole('button', { name: 'Source', exact: true }).count(), 0);
  for (const name of ['Source', 'Dependencies', 'Variables and secrets', 'Telemetry']) assert.equal(await project.getByRole('button', { name, exact: true }).count(), 1);
  assert.equal(await instance.getByRole('button', { name: 'Telemetry', exact: true }).count(), 0);
  assert.equal(await project.getByRole('button', { name: 'Releases', exact: true }).count(), 0);
  assert.equal(await project.getByRole('button', { name: 'Source', exact: true }).getAttribute('aria-current'), 'page');
  assert.equal(await switcher.textContent(), 'First project');
  // The project is chosen once, in the nav; no page repeats the choice.
  assert.equal(await page.locator('.settings-content').getByRole('combobox', { name: 'Project', exact: true }).count(), 0);
  // Telemetry follows the switcher too, instead of asking for the project again.
  await project.getByRole('button', { name: 'Telemetry', exact: true }).click();
  await page.getByRole('heading', { name: 'Telemetry', exact: true }).waitFor();
  await page.waitForURL(/#settings\/projects\/project-1\/telemetry$/);
  assert.equal(await page.locator('.settings-content').getByRole('combobox', { name: 'Project', exact: true }).count(), 0);
  // Switching project keeps the page, and the link names the project.
  await project.getByRole('button', { name: 'Variables and secrets', exact: true }).click();
  await choose(switcher, 'Second project');
  await page.getByText('No variables configured', { exact: true }).waitFor();
  await page.waitForURL(/#settings\/projects\/project-2\/variables$/);
  assert.ok(reads.includes('/api/v1/admin/organizations/org-1/projects/project-2/variables'));
  await page.reload();
  await page.getByText('No variables configured', { exact: true }).waitFor();
  assert.equal(await project.getByRole('button', { name: 'Variables and secrets', exact: true }).getAttribute('aria-current'), 'page');
  assert.equal(await switcher.textContent(), 'Second project');
  // Choosing a project from another page opens that project's first page.
  await instance.getByRole('button', { name: 'Integrations', exact: true }).click();
  await page.getByRole('button', { name: 'Connect installations', exact: true }).waitFor();
  assert.equal(await page.getByRole('region', { name: 'Project repositories', exact: true }).count(), 0);
  await choose(switcher, 'First project');
  await page.getByRole('heading', { name: 'Source', exact: true }).waitFor();
  await page.waitForURL(/#settings\/projects\/project-1\/source$/);
  // Narrow layout: one page list, with the project switcher beside it on project pages.
  await page.setViewportSize({ width: 390, height: 844 });
  const pages = page.getByRole('combobox', { name: 'Settings page', exact: true });
  await pages.click();
  await page.getByRole('option', { name: 'Appearance', exact: true }).waitFor();
  const options = await page.getByRole('option').allTextContents();
  assert.equal(options.length, 4 + 3 + 4 + 8);
  assert.equal(new Set(options).size, options.length);
  assert.ok(options.includes('Source') && options.includes('Project · Source'));
  await page.getByRole('option', { name: 'Project · Variables and secrets', exact: true }).click();
  await page.getByText('No variables configured', { exact: true }).waitFor();
  await page.waitForURL(/#settings\/projects\/project-1\/variables$/);
  await choose(page.getByRole('combobox', { name: 'Project', exact: true }), 'Second project');
  await page.waitForURL(/#settings\/projects\/project-2\/variables$/);
  await choose(pages, 'Appearance');
  await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
  assert.equal(await page.getByRole('combobox', { name: 'Project', exact: true }).count(), 0);
  await page.setViewportSize({ width: 1280, height: 1000 });
  // A link naming a project this session cannot see opens Appearance; a project page then opens the first project.
  await page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html#settings/projects/missing/source`);
  await page.reload();
  await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
  assert.equal(await switcher.textContent(), 'First project');
  await project.getByRole('button', { name: 'Source', exact: true }).click();
  await page.getByRole('heading', { name: 'Source', exact: true }).waitFor();
  await page.waitForURL(/#settings\/projects\/project-1\/source$/);
  session = { ...session, projects: [] };
  await open();
  await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
  assert.equal(await project.count(), 0);
  // A member who cannot manage the organization keeps the project section with only Dependencies and Telemetry.
  session = { ...session, projects, organizations: [{ ...session.organizations[0], canManageOrganization: false }] };
  await open();
  await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
  assert.deepEqual(await page.locator('.settings-navigation-group h3').allTextContents(), ['Personal', 'Instance', 'Project']);
  assert.deepEqual(await project.getByRole('button').allTextContents(), ['Dependencies', 'Telemetry']);
  assert.equal(await instance.getByRole('button', { name: 'Integrations', exact: true }).count(), 0);
  assert.equal(await instance.getByRole('button', { name: 'Telemetry', exact: true }).count(), 0);
  await choose(switcher, 'Second project');
  await page.getByRole('heading', { name: 'Dependencies', exact: true }).waitFor();
  await page.waitForURL(/#settings\/projects\/project-2\/dependencies$/);
  assert.ok(reads.includes('/api/v1/organizations/org-1/projects/project-2/dependency-preparations'));
  // A link to a page the member cannot use falls back to Appearance.
  const readsBefore = reads.length;
  await page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html#settings/projects/project-1/variables`);
  await page.reload();
  await project.getByRole('button', { name: 'Dependencies', exact: true }).waitFor();
  await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
  assert.equal(await page.getByRole('navigation', { name: 'Settings pages' }).getByRole('button', { name: 'Appearance', exact: true }).getAttribute('aria-current'), 'page');
  await page.waitForURL(/#settings\/appearance$/);
  assert.equal(reads.slice(readsBefore).some(path => path.endsWith('/variables')), false);
  session = { ...session, projects: [] };
  await open();
  await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
  assert.equal(await instance.getByRole('button', { name: 'Integrations', exact: true }).count(), 0);
  assert.equal(await instance.getByRole('button', { name: 'Projects', exact: true }).count(), 0);
  assert.equal(await instance.getByRole('button', { name: 'Telemetry', exact: true }).count(), 0);
  assert.equal(await instance.getByRole('button', { name: 'Providers', exact: true }).count(), 1);
  assert.equal(await project.count(), 0);
  // Deep links select their project in the switcher, across organizations.
  session = { ...session, organizations: [
    { id: 'org-1', name: 'First organization', canManageOrganization: true },
    { id: 'org-2', name: 'Second organization', canManageOrganization: true },
  ], projects: [...projects, { id: 'project-3', orgId: 'org-2', name: 'Third project' }] };
  const variablesRead = (org, id) => page.waitForRequest(request => new URL(request.url()).pathname === `/api/v1/admin/organizations/${org}/projects/${id}/variables`);
  let read = variablesRead('org-2', 'project-3');
  await page.goto(`${server.resolvedUrls.local[0]}#settings/projects/project-3/variables`);
  await switcher.filter({ hasText: 'Third project' }).waitFor();
  await read;
  await page.getByText('No variables configured', { exact: true }).waitFor();
  read = variablesRead('org-1', 'project-1');
  await page.goto(`${server.resolvedUrls.local[0]}#settings/projects/project-1/variables`);
  await switcher.filter({ hasText: 'First project' }).waitFor();
  await read;
  await page.getByText('No variables configured', { exact: true }).waitFor();
  assert.deepEqual(errors, []);
  console.log('Project section switcher, scoped links, member and owner pages, empty state and narrow layout passed.');
} finally {
  await browser.close();
  await server.close();
}
