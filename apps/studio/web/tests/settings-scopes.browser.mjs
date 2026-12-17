import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { noToast, toastWith } from './toasts.mjs';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(body) });
const projects = [{ id: 'project-1', orgId: 'org-1', name: 'First project', canManageAccess: true }, { id: 'project-2', orgId: 'org-1', name: 'Second project', canManageAccess: true }];
const member = { id: 'member-1', name: 'Fixture member', active: true, kind: 'human' };
let members = [member];
let roles = [{ id: 'reader', name: 'Reader', actions: ['read'], builtin: true, canGrant: true }];
const grantRequests = [];
const grants = [];
const revokedGrants = [];
let cappedResources = false;
let session = { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects };
const reads = [];
const overviewReads = [];
const optionsReads = [];
await page.route('**/api/**', route => reply(route, new URL(route.request().url()).pathname === '/api/v1/admin/organizations/org-1/chat/slack' ? { provider: 'slack', available: false, requestUrl: '', setup: { manifest: {} }, install: null, pending: null, cooldownMinutes: 0 } : []));
await page.route('**/auth/session', route => reply(route, session));
const buildWrites = [];
const buildSelections = {};
await page.route('**/api/v1/organizations/org-1/projects/*/build-connection', route => {
  const path = new URL(route.request().url()).pathname;
  if (route.request().method() === 'PUT') {
    buildSelections[path] = route.request().postDataJSON().connectionIds;
    buildWrites.push({ path, connectionIds: buildSelections[path] });
  }
  return reply(route, { connectionIds: buildSelections[path] ?? [], connections: [{ id: 'builder-1', name: 'Project builder', state: 'active' }] });
});
await page.route('**/api/v1/admin/organizations/org-1', route => {
  overviewReads.push(new URL(route.request().url()).pathname);
  return reply(route, {
    units: [], projects: session.projects, groups: [], members, audit: [], actions: ['read', 'manage_access'],
    roles,
    resources: cappedResources
      ? Array.from({ length: 500 }, (_, index) => ({ id: `document-${index}`, name: `Document ${index}`, kind: 'document', projectId: 'project-2' }))
      : session.projects.map(project => ({ id: project.id, name: project.name, kind: 'project', projectId: project.id })),
  });
});
await page.route('**/api/v1/admin/organizations/org-1/projects/*/access-options', route => {
  assert.equal(route.request().method(), 'GET');
  const path = new URL(route.request().url()).pathname;
  optionsReads.push(path);
  const project = session.projects.find(project => path === `/api/v1/admin/organizations/org-1/projects/${project.id}/access-options`);
  assert.ok(project?.canManageAccess, `Options must request an explicitly manageable project: ${path}`);
  return reply(route, { project: { id: project.id, name: project.name }, members, groups: [], roles, resources: [{ id: 'org-1', name: 'Fixture', kind: 'organization' }] });
});
await page.route('**/api/v1/admin/organizations/org-1/grants', route => {
  assert.equal(route.request().method(), 'POST');
  const body = route.request().postDataJSON();
  const role = roles.find(role => role.id === body.roleId);
  assert.equal(role?.canGrant, true, 'Grant must stay within the projected delegation ceiling');
  assert.equal(session.projects.find(project => project.id === body.resourceId)?.canManageAccess, true);
  grantRequests.push(body);
  const grant = {
    id: `grant-${grants.length + 1}`, resource_id: body.resourceId, subject_type: body.subjectType, subject_id: body.subjectId,
    roleName: role.name, effect: body.effect, actions: role.actions, depth: 0, delegable: body.delegable, expires_at: body.expiresAt, canRevoke: true,
  };
  grants.push(grant);
  return reply(route, grant);
});
await page.route('**/api/v1/admin/organizations/org-1/grants/*', route => {
  assert.equal(route.request().method(), 'DELETE');
  const id = new URL(route.request().url()).pathname.split('/').at(-1);
  const index = grants.findIndex(grant => grant.id === id);
  assert.notEqual(index, -1, `Revoke must name an existing grant: ${id}`);
  assert.equal(grants[index].canRevoke, true, 'Revoke must stay within the projected delegation ceiling');
  assert.equal(session.projects.find(project => project.id === grants[index].resource_id)?.canManageAccess, true);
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
    canChangeInheritance: session.organizations[0].canManageOrganization,
    grants: grants.filter(grant => grant.resource_id === project.id),
    effectiveActions: session.user.id === 'steward' && project.id === 'project-1'
      ? ['read', 'manage_access', 'delegate']
      : session.user.id === 'no-delegation' ? ['read', 'manage_access']
      : project.id === 'project-1' ? ['read'] : ['manage_access'],
  });
});
await page.route('**/api/v1/admin/organizations/org-1/{,projects/*/}github', route => reply(route, {
  configured: true, appSlug: 'fixture', installations: [], repositories: [], projects, projectRepositories: [],
}));
await page.route('**/api/v1/admin/organizations/*/usage*', route => reply(route, { billed: false, month: '2026-12', decisions: null }));
await page.route('**/api/v1/admin/organizations/org-1/projects/*/releases', route => {
  reads.push(new URL(route.request().url()).pathname);
  return reply(route, { available: false, configuration: null, builds: [] });
});
await page.route('**/api/v1/admin/organizations/*/projects/*/variables', route => {
  reads.push(new URL(route.request().url()).pathname);
  return reply(route, { variables: [], deliveryEnvironment: { name: '', revision: 1 } });
});
const emptyPreparations = { preparations: [], available: false, permissions: { retry: false } };
let preparations = emptyPreparations;
let preparationFailure;
let retryFailure;
const fail = (route, failure) => route.fulfill({ status: failure.code, contentType: 'application/json', body: JSON.stringify({ error: failure.error }) });
await page.route('**/api/v1/organizations/org-1/projects/*/dependency-preparations', route => {
  reads.push(new URL(route.request().url()).pathname);
  return preparationFailure ? fail(route, preparationFailure) : reply(route, preparations);
});
await page.route('**/api/v1/organizations/org-1/projects/*/dependency-preparations/retry', route => retryFailure ? fail(route, retryFailure) : reply(route, {}));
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
  await instance.getByRole('button', { name: 'Inference', exact: true }).waitFor();
  for (const name of ['Source', 'Build', 'Networks', 'Updates']) assert.equal(await instance.getByRole('button', { name, exact: true }).count(), 0);
  for (const name of ['Source', 'Agents', 'People']) await organization.getByRole('button', { name, exact: true }).waitFor();
  assert.equal(await organization.getByRole('button', { name: 'Slack decisions', exact: true }).count(), 0, 'decision review is not an organization setting');
  await organization.getByRole('button', { name: 'Projects', exact: true }).waitFor();
  assert.equal(await instance.getByRole('button', { name: 'Projects', exact: true }).count(), 0);
  // One Project section, whatever the project count: its switcher picks the project, its pages appear once.
  assert.deepEqual(await page.locator('.settings-navigation-group h3').allTextContents(), ['Personal', 'Instance', 'Project', 'Organization']);
  assert.deepEqual(await page.getByRole('region', { name: 'Personal', exact: true }).getByRole('button').allTextContents(), ['Profile', 'Appearance', 'Security', 'Agents', 'Inference', 'Source']);
  assert.deepEqual(await instance.getByRole('button').allTextContents(), ['Alerts', 'Inference']);
  assert.deepEqual(await project.getByRole('button').allTextContents(), ['Variables and secrets', 'Source', 'Delivery', 'Build', 'Knowledge', 'Telemetry', 'Access']);
  assert.deepEqual((await organization.getByRole('button').allTextContents()).slice(0, 3), ['Agents', 'Source', 'People']);
  assert.equal(await organization.getByRole('button', { name: 'Integrations', exact: true }).count(), 0);
  assert.equal(await organization.getByRole('button', { name: 'Telemetry', exact: true }).count(), 0);
  assert.equal(await instance.getByRole('button', { name: 'Updates', exact: true }).count(), 0);
  assert.equal(await organization.getByRole('button', { name: 'Releases', exact: true }).count(), 0);
  assert.equal(await organization.getByRole('button', { name: 'Source', exact: true }).count(), 1);
  for (const name of ['Source', 'Delivery', 'Build', 'Knowledge', 'Variables and secrets', 'Telemetry']) assert.equal(await project.getByRole('button', { name, exact: true }).count(), 1);
  assert.equal(await instance.getByRole('button', { name: 'Telemetry', exact: true }).count(), 0);
  assert.equal(await project.getByRole('button', { name: 'Releases', exact: true }).count(), 0);
  assert.equal(await project.getByRole('button', { name: 'Source', exact: true }).getAttribute('aria-current'), 'page');
  assert.equal(await switcher.textContent(), 'First project');
  await project.getByRole('button', { name: 'Build', exact: true }).click();
  await page.waitForURL(/#settings\/projects\/project-1\/build$/);
  await page.getByRole('region', { name: 'Build providers', exact: true }).getByRole('button', { name: 'Add provider', exact: true }).click();
  await choose(page.getByRole('combobox', { name: 'Provider', exact: true }), 'Project builder');
  await page.getByRole('form', { name: 'Add build provider', exact: true }).getByRole('button', { name: 'Add', exact: true }).click();
  await page.getByRole('button', { name: 'Remove Project builder', exact: true }).waitFor();
  assert.deepEqual(buildWrites.at(-1), { path: '/api/v1/organizations/org-1/projects/project-1/build-connection', connectionIds: ['builder-1'] });
  await choose(switcher, 'Second project');
  await page.waitForURL(/#settings\/projects\/project-2\/build$/);
  assert.equal(await page.getByRole('button', { name: 'Remove Project builder', exact: true }).count(), 0);
  await choose(switcher, 'First project');
  await page.getByRole('button', { name: 'Remove Project builder', exact: true }).waitFor();
  await project.getByRole('button', { name: 'Source', exact: true }).click();

  // A blank workspace project still uses the selector's explicitly manageable fallback.
  const access = page.getByRole('region', { name: 'Access settings', exact: true });
  const checkPermissions = async text => {
    await access.getByText(text, { exact: true }).waitFor();
    assert.equal(await access.getByRole('button', { name: 'Your permissions', exact: true }).count(), 0, 'Effective permissions are visible without an expansion control');
  };
  await project.getByRole('button', { name: 'Access', exact: true }).click();
  await access.getByText('Open a project to manage its access.', { exact: true })
    .or(access.getByRole('button', { name: 'Add access', exact: true })).first().waitFor();
  await captureAccess('access');
  await access.getByText(/^Your permissions:/).waitFor();
  await checkPermissions('Your permissions: View');
  await access.getByRole('button', { name: 'Add access', exact: true }).waitFor();
  assert.ok(reads.includes('/api/v1/admin/organizations/org-1/resources/project-1/access'));
  assert.equal(await access.getByText('Open a project to manage its access.', { exact: true }).count(), 0);
  assert.deepEqual(overviewReads, [], 'Project access uses access-options and never loads the organization overview');
  assert.deepEqual(optionsReads, ['/api/v1/admin/organizations/org-1/projects/project-1/access-options']);
  assert.equal(await access.getByRole('combobox', { name: 'Resource', exact: true }).count(), 0);
  // Switching projects stays on Access and preserves that scope in the deep link.
  const accessReadsBeforeSwitch = reads.length;
  await choose(switcher, 'Second project');
  await page.waitForURL(/#settings\/projects\/project-2\/access$/);
  assert.equal(await switcher.textContent(), 'Second project');
  await access.getByText(/^Your permissions:/).waitFor();
  await checkPermissions('Your permissions: Manage access');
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
    { id: 'organization-administrator', name: 'Organization administrator', actions: ['manage_org'], builtin: true, canGrant: false },
    { id: 'content-steward', name: 'Content steward', actions: ['read', 'create', 'comment', 'edit', 'review', 'approve', 'execute', 'release', 'git_read', 'git_write', 'git_merge', 'manage_access', 'delegate'], builtin: true, canGrant: true },
    { id: 'viewer', name: 'Viewer', actions: ['read'], builtin: true, canGrant: true },
    { id: 'commenter', name: 'Commenter', actions: ['read', 'comment'], builtin: true, canGrant: true },
    { id: 'editor', name: 'Editor', actions: ['read', 'comment', 'edit', 'create'], builtin: true, canGrant: true },
    { id: 'reviewer', name: 'Reviewer', actions: ['read', 'comment', 'review', 'approve'], builtin: true, canGrant: true },
    { id: 'executor', name: 'Executor', actions: ['read', 'execute'], builtin: true, canGrant: true },
    { id: 'release-manager', name: 'Release manager', actions: ['read', 'release'], builtin: true, canGrant: true },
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
      roleName, effect: 'allow', actions: role.actions, depth: 0, delegable: false, expires_at: null, canRevoke: true,
    });
  }
  session = { ...session, user: { ...session.user, name: 'Maya Chen' }, projects: [{ ...projects[1], name: 'System' }] };
  const accessReadsBeforeCap = reads.length;
  await open('project-2');
  await page.getByRole('heading', { name: 'Source', exact: true }).waitFor();
  assert.equal(await switcher.textContent(), 'System');
  await project.getByRole('button', { name: 'Access', exact: true }).click();
  await access.getByText(/^Your permissions:/).waitFor();
  assert.equal(await project.getByRole('button', { name: 'Access', exact: true }).getAttribute('aria-current'), 'page');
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
  await page.getByText('No variables or secrets configured', { exact: true }).waitFor();
  await page.waitForURL(/#settings\/projects\/project-2\/variables$/);
  assert.ok(reads.includes('/api/v1/admin/organizations/org-1/projects/project-2/variables'));
  await page.reload();
  await page.getByText('No variables or secrets configured', { exact: true }).waitFor();
  assert.equal(await project.getByRole('button', { name: 'Variables and secrets', exact: true }).getAttribute('aria-current'), 'page');
  assert.equal(await switcher.textContent(), 'Second project');
  // Choosing a project from another page opens that project's first page.
  await organization.getByRole('button', { name: 'Source', exact: true }).click();
  await page.getByRole('button', { name: 'Add source', exact: true }).waitFor();
  assert.equal(await page.getByRole('region', { name: 'Project repositories', exact: true }).count(), 0);
  await choose(switcher, 'First project');
  await page.getByRole('heading', { name: 'Source', exact: true }).waitFor();
  await page.waitForURL(/#settings\/projects\/project-1\/source$/);
  // Narrow layout: one page list, with the project switcher beside it on project pages.
  await page.setViewportSize({ width: 390, height: 844 });
  const pages = page.getByRole('combobox', { name: 'Settings page', exact: true });
  assert.equal(await pages.textContent(), 'Project · Source', 'The closed mobile picker keeps the selected scope visible');
  const desktopPageCount = await page.getByRole('navigation', { name: 'Settings pages', includeHidden: true }).getByRole('button', { includeHidden: true }).count();
  await pages.click();
  await page.getByRole('option', { name: 'Appearance', exact: true }).waitFor();
  const options = await page.getByRole('option').allTextContents();
  assert.equal(options.length, desktopPageCount);
  assert.equal(options.filter(label => label === 'Source').length, 3);
  assert.equal(options.filter(label => label === 'Inference').length, 2);
  for (const group of ['Personal', 'Instance', 'Project', 'Organization']) await page.getByRole('group', { name: group, exact: true }).waitFor();
  await page.getByRole('option', { name: 'Variables and secrets', exact: true }).click();
  await page.getByText('No variables or secrets configured', { exact: true }).waitFor();
  assert.equal(await pages.textContent(), 'Project · Variables and secrets');
  await page.waitForURL(/#settings\/projects\/project-1\/variables$/);
  await choose(page.getByRole('combobox', { name: 'Project', exact: true }), 'Second project');
  await page.waitForURL(/#settings\/projects\/project-2\/variables$/);
  await choose(pages, 'Access');
  await page.waitForURL(/#settings\/projects\/project-2\/access$/);
  await choose(page.getByRole('combobox', { name: 'Project', exact: true }), 'First project');
  await page.waitForURL(/#settings\/projects\/project-1\/access$/);
  await page.reload();
  await access.getByText(/^Your permissions:/).waitFor();
  assert.equal(await page.getByRole('combobox', { name: 'Project', exact: true }).textContent(), 'First project');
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
  // Organization administration does not substitute for explicit project access capability.
  session = { ...session, projects: [{ ...projects[0], canManageAccess: false }, { ...projects[1], canManageAccess: undefined }] };
  const optionsReadsBeforeOwnerDenied = optionsReads.length;
  await open('project-1');
  await page.getByRole('heading', { name: 'Source', exact: true }).waitFor();
  assert.equal(await project.getByRole('button', { name: 'Access', exact: true }).count(), 0);
  await choose(switcher, 'Second project');
  await page.getByRole('heading', { name: 'Source', exact: true }).waitFor();
  assert.equal(await project.getByRole('button', { name: 'Access', exact: true }).count(), 0);
  await page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html?projectId=project-2#settings/access`);
  await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
  await page.waitForURL(/#settings\/appearance$/);
  assert.deepEqual(optionsReads.slice(optionsReadsBeforeOwnerDenied), []);
  session = { ...session, projects: [] };
  await open();
  await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
  assert.equal(await project.count(), 0);
  const accessReadsBeforeEmpty = reads.length;
  const optionsReadsBeforeEmpty = optionsReads.length;
  assert.equal(await project.getByRole('button', { name: 'Access', exact: true }).count(), 0);
  await page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html#settings/access`);
  await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
  await page.waitForURL(/#settings\/appearance$/);
  assert.deepEqual(reads.slice(accessReadsBeforeEmpty).filter(path => path.endsWith('/access')), []);
  assert.deepEqual(optionsReads.slice(optionsReadsBeforeEmpty), []);
  // A project steward manages grants without organization administration.
  members = [member, { id: 'existing-editor', name: 'Existing editor', active: true, kind: 'human' }];
  roles = roles.filter(role => !role.actions.includes('manage_org')).map(role => ({ ...role, canGrant: role.id === 'viewer' }));
  grants.push({
    id: 'steward-existing-editor', resource_id: 'project-1', subject_type: 'user', subject_id: 'existing-editor',
    roleName: 'Editor', effect: 'allow', actions: ['read', 'comment', 'edit', 'create'], depth: 0, delegable: false, expires_at: null, canRevoke: false,
  });
  session = {
    ...session, user: { id: 'steward', name: 'Project steward' },
    projects: [projects[0], { ...projects[1], canManageAccess: false }],
    organizations: [{ ...session.organizations[0], canManageOrganization: false }],
  };
  const overviewReadsBeforeSteward = overviewReads.length;
  const stewardOptionsPath = '/api/v1/admin/organizations/org-1/projects/project-1/access-options';
  const optionsReadsBeforeSteward = optionsReads.length;
  await open('project-1');
  await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
  await captureAccess('steward-navigation');
  await project.getByRole('button', { name: 'Access', exact: true }).waitFor();
  for (const name of ['People', 'Groups', 'Roles']) assert.equal(await page.getByRole('navigation', { name: 'Settings pages' }).getByRole('button', { name, exact: true }).count(), 0);
  await project.getByRole('button', { name: 'Access', exact: true }).click();
  await access.getByText(/^Your permissions:/).waitFor();
  await checkPermissions('Your permissions: View, Manage access, Delegate permissions');
  assert.equal(await access.getByRole('button', { name: 'Change parent', exact: true }).count(), 0);
  assert.equal(await access.getByRole('button', { name: 'Change inheritance', exact: true }).count(), 0);
  const existingEditorRow = access.getByRole('listitem').filter({ has: page.getByText('Existing editor · Editor', { exact: true }) });
  await existingEditorRow.getByText('Allowed · Direct access', { exact: true }).waitFor();
  assert.equal(await existingEditorRow.getByRole('button', { name: /Revoke/ }).count(), 0);
  assert.deepEqual(optionsReads.slice(optionsReadsBeforeSteward), [stewardOptionsPath]);
  assert.deepEqual(overviewReads.slice(overviewReadsBeforeSteward), []);
  await access.getByRole('button', { name: 'Add access', exact: true }).click();
  assert.equal(await access.getByRole('button', { name: 'Save access', exact: true }).isDisabled(), true);
  await choose(access.getByRole('combobox', { name: 'Person', exact: true }), member.name);
  assert.equal(await access.getByRole('button', { name: 'Save access', exact: true }).isDisabled(), true);
  await access.getByRole('combobox', { name: 'Role', exact: true }).click();
  await page.getByRole('option', { name: 'Viewer', exact: true }).waitFor();
  for (const name of ['Commenter', 'Editor', 'Reviewer', 'Executor', 'Release manager', 'Content steward']) {
    assert.equal(await page.getByRole('option', { name, exact: true }).count(), 0, `${name} exceeds the steward delegation ceiling`);
  }
  await captureAccess('steward-role-selector');
  await page.getByRole('option', { name: 'Viewer', exact: true }).click();
  assert.equal(await access.getByRole('button', { name: 'Save access', exact: true }).isEnabled(), true);
  const stewardGrantsBeforeAdd = grantRequests.length;
  await access.getByRole('button', { name: 'Save access', exact: true }).click();
  const stewardRow = access.getByRole('listitem').filter({ has: page.getByText('Fixture member · Viewer', { exact: true }) });
  await stewardRow.getByText('Allowed · Direct access', { exact: true }).waitFor();
  await captureAccess('steward-access');
  assert.deepEqual(grantRequests.slice(stewardGrantsBeforeAdd), [{
    resourceId: 'project-1', subjectType: 'user', subjectId: member.id, roleId: 'viewer',
    effect: 'allow', delegable: false, expiresAt: null,
  }]);
  assert.deepEqual(optionsReads.slice(optionsReadsBeforeSteward), [stewardOptionsPath, stewardOptionsPath]);
  assert.deepEqual(overviewReads.slice(overviewReadsBeforeSteward), []);
  assert.equal(await existingEditorRow.getByRole('button', { name: /Revoke/ }).count(), 0);
  assert.equal(await access.getByRole('button', { name: 'Change inheritance', exact: true }).count(), 0);
  const stewardGrant = { ...grants.find(grant => grant.resource_id === 'project-1' && grant.roleName === 'Viewer') };
  const stewardRevokesBefore = revokedGrants.length;
  await stewardRow.getByRole('button', { name: 'Revoke Viewer for Fixture member', exact: true }).click();
  await stewardRow.getByRole('region', { name: 'Revoke Viewer for Fixture member', exact: true }).getByRole('button', { name: 'Revoke', exact: true }).click();
  await stewardRow.waitFor({ state: 'detached' });
  assert.deepEqual(revokedGrants.slice(stewardRevokesBefore), [stewardGrant]);
  assert.deepEqual(optionsReads.slice(optionsReadsBeforeSteward), [stewardOptionsPath, stewardOptionsPath, stewardOptionsPath]);
  assert.deepEqual(overviewReads.slice(overviewReadsBeforeSteward), []);
  assert.equal(await access.getByRole('button', { name: 'Change parent', exact: true }).count(), 0);
  // Managing access without a delegable grant still permits inspection, not mutations.
  session = { ...session, user: { id: 'no-delegation', name: 'Access inspector' } };
  roles = roles.map(role => ({ ...role, canGrant: false }));
  const optionsReadsBeforeNoDelegation = optionsReads.length;
  const grantsBeforeNoDelegation = grantRequests.length;
  const revokesBeforeNoDelegation = revokedGrants.length;
  await open('project-1');
  await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
  await project.getByRole('button', { name: 'Access', exact: true }).click();
  await access.getByText(/^Your permissions:/).waitFor();
  await checkPermissions('Your permissions: View, Manage access');
  await access.getByText('Existing editor · Editor', { exact: true }).waitFor();
  for (const name of ['Add access', 'Save access', 'Change inheritance', 'Change parent']) {
    assert.equal(await access.getByRole('button', { name, exact: true }).count(), 0);
  }
  assert.equal(await access.getByRole('button', { name: /Revoke/ }).count(), 0);
  assert.equal(await access.getByRole('combobox', { name: 'Role', exact: true }).count(), 0);
  assert.deepEqual(optionsReads.slice(optionsReadsBeforeNoDelegation), [stewardOptionsPath]);
  assert.equal(grantRequests.length, grantsBeforeNoDelegation);
  assert.equal(revokedGrants.length, revokesBeforeNoDelegation);
  await choose(switcher, 'Second project');
  await page.getByRole('heading', { name: 'Delivery', exact: true }).waitFor();
  await page.waitForURL(/#settings\/projects\/project-2\/dependencies$/);
  assert.equal(await page.getByRole('navigation', { name: 'Settings pages' }).getByRole('button', { name: 'Access', exact: true }).count(), 0);
  assert.equal(await page.getByRole('navigation', { name: 'Settings pages' }).getByRole('button', { name: 'Knowledge', exact: true }).count(), 0);
  await page.setViewportSize({ width: 390, height: 844 });
  await pages.click();
  assert.equal(await page.getByRole('option', { name: 'Access', exact: true }).count(), 0);
  await page.keyboard.press('Escape');
  const optionsReadsBeforeDeniedLink = optionsReads.length;
  await page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html?projectId=project-2#settings/access`);
  await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
  await page.waitForURL(/#settings\/appearance$/);
  await pages.click();
  assert.equal(await page.getByRole('option', { name: 'Access', exact: true }).count(), 0);
  await page.keyboard.press('Escape');
  assert.deepEqual(optionsReads.slice(optionsReadsBeforeDeniedLink), []);
  assert.deepEqual(overviewReads.slice(overviewReadsBeforeSteward), []);
  await page.setViewportSize({ width: 1280, height: 1000 });
  // A read-only member keeps the project section with only Delivery (its Dependencies tab) and Telemetry.
  session = { ...session, projects: projects.map(project => ({ ...project, canManageAccess: false })) };
  await open();
  await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
  assert.deepEqual(await page.locator('.settings-navigation-group h3').allTextContents(), ['Personal', 'Instance', 'Project']);
  assert.deepEqual(await project.getByRole('button').allTextContents(), ['Delivery', 'Telemetry']);
  assert.equal(await instance.getByRole('button', { name: 'Integrations', exact: true }).count(), 0);
  assert.equal(await instance.getByRole('button', { name: 'Telemetry', exact: true }).count(), 0);
  await choose(switcher, 'Second project');
  await page.getByRole('heading', { name: 'Delivery', exact: true }).waitFor();
  await page.waitForURL(/#settings\/projects\/project-2\/dependencies$/);
  assert.equal(await page.getByRole('navigation', { name: 'Delivery sections' }).count(), 0, 'A member who reads only Dependencies sees no Delivery tabs');
  assert.equal(await project.getByRole('button', { name: 'Delivery', exact: true }).getAttribute('aria-current'), 'page');
  assert.ok(reads.includes('/api/v1/organizations/org-1/projects/project-2/dependency-preparations'));
  // A Delivery link opens Dependencies for a member who cannot manage Delivery, never its settings.
  const deliveryReadsBefore = reads.length;
  await page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html#settings/projects/project-2/delivery`);
  await page.reload();
  await page.waitForURL(/#settings\/projects\/project-2\/dependencies$/);
  await page.getByRole('region', { name: 'Dependencies', exact: true }).waitFor();
  assert.equal(reads.slice(deliveryReadsBefore).some(path => path.endsWith('/delivery-settings')), false, 'No Delivery settings read for a read-only member');
  // Dependencies: a retry reports its outcome as a toast, a failed poll keeps the listing, a refusal replaces it.
  const painted = () => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  const failedPreparationRead = code => page.waitForResponse(response => response.url().endsWith('/dependency-preparations') && response.status() === code);
  preparations = { available: true, permissions: { retry: true }, preparations: [{ repositoryId: 'repo-1', workspace: '.', ecosystem: 'node', platform: 'linux/arm64', buildId: 'build-1', status: { result: { outcome: { status: 'failed', reason: 'The lockfile is out of date.' } } } }] };
  await page.reload();
  const dependencies = page.getByRole('region', { name: 'Dependencies', exact: true });
  const preparationRow = dependencies.getByRole('listitem').filter({ has: page.getByText('Node.js dependencies', { exact: true }) });
  const retryPreparation = dependencies.getByRole('button', { name: 'Rebuild caches', exact: true });
  await preparationRow.waitFor();
  // A retry whose outcome is not known says so under the button, never in a toast; the next retry clears it.
  retryFailure = { code: 503, error: 'The preparation may have been requested. Wait for its status before retrying.' };
  await retryPreparation.click();
  const retryUncertain = dependencies.locator('.uncertain-line[role="alert"]').filter({ hasText: retryFailure.error });
  await retryUncertain.waitFor();
  await noToast(page, 'A retry whose outcome is not known shows inline, not in a toast');
  retryFailure = undefined;
  await retryPreparation.click();
  await toastWith(page, 'Dependency cache rebuild requested.').waitFor();
  assert.equal(await retryUncertain.count(), 0, 'The next retry clears the line about the last one');
  retryFailure = { code: 500, error: 'The preparation queue is unavailable.' };
  await retryPreparation.click();
  await toastWith(page, retryFailure.error).waitFor();
  assert.equal(await dependencies.getByRole('alert').count(), 0, 'A failed retry toasts and leaves no inline alert');
  assert.equal(await preparationRow.isVisible(), true, 'A failed retry keeps the listing');
  retryFailure = undefined;
  preparationFailure = { code: 500, error: 'Preparation status is unavailable.' };
  await failedPreparationRead(500);
  await painted();
  assert.equal(await preparationRow.isVisible(), true, 'A failed poll keeps the listing');
  assert.equal(await dependencies.getByRole('alert').count(), 0, 'A failed poll with the listing on screen shows nothing');
  assert.equal(await toastWith(page, preparationFailure.error).count(), 0, 'A failed poll never toasts');
  preparationFailure = { code: 403, error: 'You no longer have access to this project.' };
  await dependencies.getByRole('alert').filter({ hasText: preparationFailure.error }).waitFor();
  assert.equal(await preparationRow.count(), 0, 'A refused poll replaces the listing');
  assert.equal(await retryPreparation.count(), 0, 'A refused poll removes the retry control');
  preparationFailure = undefined;
  preparations = emptyPreparations;
  // A link to a page the member cannot use falls back to Appearance.
  const readsBefore = reads.length;
  await page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html#settings/projects/project-1/variables`);
  await page.reload();
  await project.getByRole('button', { name: 'Delivery', exact: true }).waitFor();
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
  assert.equal(await instance.getByRole('button', { name: 'Inference', exact: true }).count(), 1);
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
  await page.getByText('No variables or secrets configured', { exact: true }).waitFor();
  read = variablesRead('org-1', 'project-1');
  await page.goto(`${server.resolvedUrls.local[0]}#settings/projects/project-1/variables`);
  await switcher.filter({ hasText: 'First project' }).waitFor();
  await read;
  await page.getByText('No variables or secrets configured', { exact: true }).waitFor();
  // An organization page's link opens the organization it names, and a link naming one this session does not belong to opens Appearance.
  const usageRead = org => page.waitForRequest(request => new URL(request.url()).pathname === `/api/v1/admin/organizations/${org}/usage`);
  read = usageRead('org-2');
  await page.goto(`${server.resolvedUrls.local[0]}#settings/usage?organization=org-2`);
  await read;
  await page.goto(`${server.resolvedUrls.local[0]}#settings/appearance`);
  await page.reload();
  await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
  const usageReads = [];
  page.on('request', request => { if (/^\/api\/v1\/admin\/organizations\/[^/]+\/usage$/.test(new URL(request.url()).pathname)) usageReads.push(request.url()); });
  for (const reload of [false, true, false]) {
    await page.goto(`${server.resolvedUrls.local[0]}#settings/usage?organization=elsewhere`);
    if (reload) await page.reload();
    await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
    await page.waitForURL(/#settings\/appearance$/);
  }
  assert.deepEqual(usageReads, []);
  assert.deepEqual(errors, []);
  console.log('Project section switcher, scoped links, selected-project Access, member and owner pages, empty state and narrow layout passed.');
} finally {
  await browser.close();
  await server.close();
}
