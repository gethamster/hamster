import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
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
const member = { id: 'member-1', name: 'Fixture member', active: true, kind: 'human' };
let members = [member];
let roles = [{ id: 'reader', name: 'Reader', actions: ['read'], builtin: true }];
const grantRequests = [];
const grants = [];
const revokedGrants = [];
let cappedResources = false;
let session = { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects };
const reads = [];
await page.route('**/api/**', route => reply(route, []));
await page.route('**/auth/session', route => reply(route, session));
await page.route('**/api/v1/admin/organizations/org-1', route => reply(route, {
  units: [], projects: session.projects, groups: [], members, audit: [], actions: ['read', 'manage_access'],
  roles,
  resources: cappedResources
    ? Array.from({ length: 500 }, (_, index) => ({ id: `document-${index}`, name: `Document ${index}`, kind: 'document', projectId: 'project-2' }))
    : session.projects.map(project => ({ id: project.id, name: project.name, kind: 'project', projectId: project.id })),
}));
await page.route('**/api/v1/admin/organizations/org-1/grants', route => {
  assert.equal(route.request().method(), 'POST');
  const body = route.request().postDataJSON();
  grantRequests.push(body);
  const grant = {
    id: `grant-${grants.length + 1}`, resource_id: body.resourceId, subject_type: body.subjectType, subject_id: body.subjectId,
    roleName: 'Reader', effect: body.effect, actions: ['read'], depth: 0, delegable: body.delegable, expires_at: body.expiresAt,
  };
  grants.push(grant);
  return reply(route, grant);
});
await page.route('**/api/v1/admin/organizations/org-1/grants/*', route => {
  assert.equal(route.request().method(), 'DELETE');
  const id = new URL(route.request().url()).pathname.split('/').at(-1);
  const index = grants.findIndex(grant => grant.id === id);
  assert.notEqual(index, -1, `Revoke must name an existing grant: ${id}`);
  assert.equal(grants[index].resource_id, 'project-2');
  revokedGrants.push(grants[index]);
  grants.splice(index, 1);
  return reply(route, {});
});
await page.route('**/api/v1/admin/organizations/org-1/resources/*/access', route => {
  assert.equal(route.request().method(), 'GET');
  const path = new URL(route.request().url()).pathname;
  reads.push(path);
  const project = session.projects.find(project => path.endsWith(`/resources/${project.id}/access`));
  assert.ok(project, `Access must request a project available in the session: ${path}`);
  return reply(route, {
    resource: { id: project.id, name: project.name, kind: 'project', private: false },
    grants: grants.filter(grant => grant.resource_id === project.id), effectiveActions: project.id === 'project-1' ? ['read'] : ['manage_access'],
  });
});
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
  const open = (projectId = '') => page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html?projectId=${projectId}`);
  const captureAccess = async prefix => {
    const screenshots = process.env.SETTINGS_ACCESS_SCREENSHOTS;
    if (!screenshots) return;
    await mkdir(screenshots, { recursive: true });
    for (const mode of ['light', 'dark']) {
      await page.evaluate(async mode => {
        const { setAppearance } = await import('/src/appearance.mjs');
        setAppearance(mode, window, document);
        await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      }, mode);
      await page.mouse.move(1000, 180);
      await page.screenshot({ animations: 'disabled', path: `${screenshots}/${prefix}-${mode}.png` });
    }
    await page.evaluate(async () => {
      const { setAppearance } = await import('/src/appearance.mjs');
      setAppearance('light', window, document);
    });
  };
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
  // A blank workspace project still uses the selector's fallback for organization Access.
  const access = page.getByRole('region', { name: 'Access settings', exact: true });
  await organization.getByRole('button', { name: 'Access', exact: true }).click();
  await access.getByText('Open a project to manage its access.', { exact: true })
    .or(access.getByRole('button', { name: 'Add access', exact: true })).first().waitFor();
  await captureAccess('access');
  await access.getByRole('heading', { name: 'First project', exact: true }).waitFor();
  await access.getByText('Your permissions: View', { exact: true }).waitFor();
  await access.getByRole('button', { name: 'Add access', exact: true }).waitFor();
  assert.ok(reads.includes('/api/v1/admin/organizations/org-1/resources/project-1/access'));
  assert.equal(await access.getByText('Open a project to manage its access.', { exact: true }).count(), 0);
  assert.equal(await access.getByRole('combobox', { name: 'Resource', exact: true }).count(), 0);
  // Choosing another project leaves Access; reopening must not read the original project.
  await choose(switcher, 'Second project');
  await page.getByRole('heading', { name: 'Source', exact: true }).waitFor();
  assert.equal(await switcher.textContent(), 'Second project');
  const accessReadsBeforeSwitch = reads.length;
  await organization.getByRole('button', { name: 'Access', exact: true }).click();
  await access.getByRole('heading', { name: 'Second project', exact: true }).waitFor();
  await access.getByText('Your permissions: Manage access', { exact: true }).waitFor();
  assert.deepEqual(reads.slice(accessReadsBeforeSwitch).filter(path => path.endsWith('/access')), [
    '/api/v1/admin/organizations/org-1/resources/project-2/access',
  ]);
  assert.equal(await access.getByRole('heading', { name: 'First project', exact: true }).count(), 0);
  await access.getByRole('button', { name: 'Add access', exact: true }).click();
  await choose(access.getByRole('combobox', { name: 'Person', exact: true }), member.name);
  await choose(access.getByRole('combobox', { name: 'Role', exact: true }), 'Reader');
  const accessReadsBeforeAdd = reads.length;
  await access.getByRole('button', { name: 'Save access', exact: true }).click();
  await access.getByText('Fixture member · Reader', { exact: true }).waitFor();
  assert.deepEqual(grantRequests, [{
    resourceId: 'project-2', subjectType: 'user', subjectId: member.id, roleId: 'reader',
    effect: 'allow', delegable: false, expiresAt: null,
  }]);
  assert.deepEqual(reads.slice(accessReadsBeforeAdd).filter(path => path.endsWith('/access')), [
    '/api/v1/admin/organizations/org-1/resources/project-2/access',
  ]);
  const readerRow = access.getByRole('listitem').filter({ has: page.getByText('Fixture member · Reader', { exact: true }) });
  await readerRow.getByText('Allowed · Direct access', { exact: true }).waitFor();
  assert.equal(await access.getByRole('combobox', { name: 'Person', exact: true }).count(), 0);
  const createdGrant = { ...grants[0] };
  assert.equal(createdGrant.resource_id, 'project-2');
  const accessReadsBeforeRevoke = reads.length;
  await readerRow.getByRole('button', { name: 'Revoke Reader for Fixture member', exact: true }).click();
  const confirmation = readerRow.getByRole('region', { name: 'Revoke Reader for Fixture member', exact: true });
  await confirmation.getByText('Revoke Reader for Fixture member? You cannot undo this.', { exact: true }).waitFor();
  await confirmation.getByRole('button', { name: 'Revoke', exact: true }).click();
  await readerRow.waitFor({ state: 'detached' });
  assert.deepEqual(revokedGrants, [createdGrant]);
  assert.deepEqual(reads.slice(accessReadsBeforeRevoke).filter(path => path.endsWith('/access')), [
    '/api/v1/admin/organizations/org-1/resources/project-2/access',
  ]);
  assert.equal(grants.some(grant => grant.id === createdGrant.id), false);
  // The all-kind resource directory can fill before the selected project appears.
  cappedResources = true;
  roles = [
    { id: 'organization-administrator', name: 'Organization administrator', actions: ['manage_org'], builtin: true },
    { id: 'content-steward', name: 'Content steward', actions: ['read', 'create', 'comment', 'edit', 'review', 'approve', 'execute', 'release', 'git_read', 'git_write', 'git_merge', 'manage_access', 'delegate'], builtin: true },
    { id: 'viewer', name: 'Viewer', actions: ['read'], builtin: true },
    { id: 'commenter', name: 'Commenter', actions: ['read', 'comment'], builtin: true },
    { id: 'editor', name: 'Editor', actions: ['read', 'comment', 'edit', 'create'], builtin: true },
    { id: 'reviewer', name: 'Reviewer', actions: ['read', 'comment', 'review', 'approve'], builtin: true },
    { id: 'executor', name: 'Executor', actions: ['read', 'execute'], builtin: true },
    { id: 'release-manager', name: 'Release manager', actions: ['read', 'release'], builtin: true },
  ];
  members = [
    { id: 'member-alex', name: 'Alex Morgan', active: true, kind: 'human' },
    { id: 'member-priya', name: 'Priya Shah', active: true, kind: 'human' },
    { id: 'member-daniel', name: 'Daniel Ortiz', active: true, kind: 'human' },
    { id: 'owner', name: 'Maya Chen', active: true, kind: 'human' },
    member,
  ];
  const rosterRoles = ['Viewer', 'Editor', 'Reviewer', 'Content steward'];
  for (const [index, roleName] of rosterRoles.entries()) {
    const role = roles.find(role => role.name === roleName);
    grants.push({
      id: `system-grant-${index + 1}`, resource_id: 'project-2', subject_type: 'user', subject_id: members[index].id,
      roleName, effect: 'allow', actions: role.actions, depth: 0, delegable: false, expires_at: null,
    });
  }
  session = { ...session, user: { ...session.user, name: 'Maya Chen' }, projects: [{ ...projects[1], name: 'System' }] };
  const accessReadsBeforeCap = reads.length;
  await open('project-2');
  await page.getByRole('heading', { name: 'Source', exact: true }).waitFor();
  assert.equal(await switcher.textContent(), 'System');
  await organization.getByRole('button', { name: 'Access', exact: true }).click();
  await access.getByRole('heading', { name: 'System', exact: true }).waitFor();
  assert.equal(await organization.getByRole('button', { name: 'Access', exact: true }).getAttribute('aria-current'), 'page');
  assert.notEqual(await page.getByRole('navigation', { name: 'Settings pages' }).getByRole('button', { name: 'Appearance', exact: true }).getAttribute('aria-current'), 'page');
  for (const [index, roleName] of rosterRoles.entries()) {
    const row = access.getByRole('listitem').filter({ has: page.getByText(`${members[index].name} · ${roleName}`, { exact: true }) });
    await row.getByText('Allowed · Direct access', { exact: true }).waitFor();
    await row.getByRole('button', { name: `Revoke ${roleName} for ${members[index].name}`, exact: true }).waitFor();
  }
  await captureAccess('capped-access');
  await captureAccess('access-roles');
  await access.getByRole('button', { name: 'Add access', exact: true }).waitFor();
  await access.getByRole('button', { name: 'Change parent', exact: true }).waitFor();
  assert.deepEqual(reads.slice(accessReadsBeforeCap).filter(path => path.endsWith('/access')), [
    '/api/v1/admin/organizations/org-1/resources/project-2/access',
  ]);
  assert.equal(await access.getByText('Open a project to manage its access.', { exact: true }).count(), 0);
  await access.getByRole('button', { name: 'Add access', exact: true }).click();
  await choose(access.getByRole('combobox', { name: 'Person', exact: true }), member.name);
  await access.getByRole('combobox', { name: 'Role', exact: true }).click();
  for (const roleName of rosterRoles) await page.getByRole('option', { name: roleName, exact: true }).waitFor();
  await captureAccess('access-change-role');
  await page.keyboard.press('Escape');
  await access.getByRole('button', { name: 'Cancel', exact: true }).click();
  assert.equal(await access.getByRole('combobox', { name: 'Person', exact: true }).count(), 0);
  cappedResources = false;
  session = { ...session, projects };
  await open('project-2');
  await page.getByRole('heading', { name: 'Source', exact: true }).waitFor();
  await choose(switcher, 'First project');
  await page.getByRole('heading', { name: 'Source', exact: true }).waitFor();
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
  const accessReadsBeforeEmpty = reads.length;
  await organization.getByRole('button', { name: 'Access', exact: true }).click();
  await access.getByText('No projects available', { exact: true }).waitFor();
  assert.equal(await access.getByRole('button', { name: 'Add access', exact: true }).count(), 0);
  assert.deepEqual(reads.slice(accessReadsBeforeEmpty).filter(path => path.endsWith('/access')), []);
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
  console.log('Project section switcher, scoped links, selected-project Access, member and owner pages, empty state and narrow layout passed.');
} finally {
  await browser.close();
  await server.close();
}
