import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { toastWith } from './toasts.mjs';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 900, height: 1000 } });
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body, code = 200) => route.fulfill({ status: code, contentType: 'application/json', body: JSON.stringify(body) });
const forbidden = { error: 'You do not have access to this action.' };
const admin = {
  units: [], projects: [{ id: 'project-1', name: 'Foundry' }], groups: [], members: [], audit: [], actions: ['read', 'manage_org'],
  roles: [{ id: 'role-1', name: 'Organization administrator', actions: ['manage_org'], builtin: true }],
  resources: [{ id: 'org-1', name: 'Acme', kind: 'organization' }, { id: 'project-1', name: 'Foundry', kind: 'project', projectId: 'project-1' }],
};
let overview = route => reply(route, forbidden, 403);
let access = route => reply(route, forbidden, 403);
let accessOptions = route => reply(route, { project: admin.projects[0], members: admin.members, groups: admin.groups, roles: [{ ...admin.roles[0], canGrant: false }] });
await page.route('**/auth/session', route => reply(route, {
  user: { id: 'user-1', name: 'Member', email: null }, csrfToken: 'csrf',
  organizations: [{ id: 'org-1', name: 'Acme', canManageOrganization: true }],
  projects: [{ id: 'project-1', orgId: 'org-1', name: 'Foundry', canManageAccess: true }],
}));
await page.route('**/api/v1/admin/organizations/org-1', route => overview(route));
await page.route('**/api/v1/admin/organizations/org-1/resources/*/access', route => access(route));
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/access-options', route => accessOptions(route));
const open = async name => page.goto(`${server.resolvedUrls.local[0]}tests/organization-admin.html?page=${name}`);
const tryAgain = () => page.getByRole('button', { name: 'Try again' });
const unreachable = "Studio can't reach the server right now.";

try {
  await open('roles');
  await page.getByRole('alert').getByText(forbidden.error).waitFor();
  assert.equal(await tryAgain().count(), 0, 'A permission error cannot be retried');

  overview = route => reply(route, { error: "Studio can't reach the server right now." }, 503);
  await open('roles');
  await tryAgain().waitFor();
  overview = route => reply(route, admin);
  await tryAgain().click();
  await page.getByText('Organization administrator').waitFor();
  assert.equal(await page.getByRole('alert').count(), 0);

  // A rejected organization mutation stays inside and names its submitted form.
  for (const [screen, add] of [['units', 'Add business unit'], ['projects', 'Add project'], ['groups', 'Add group'], ['roles', 'Add custom role']]) {
    await page.route(`**/api/v1/admin/organizations/org-1/${screen}`, route => reply(route, { error: 'This name is already in use.' }, 409));
    await open(screen);
    await page.getByRole('button', { name: add, exact: true }).click();
    const form = page.locator('form');
    await form.getByLabel('Name', { exact: true }).fill('Existing name');
    if (screen === 'roles') await form.getByRole('checkbox', { name: 'View', exact: true }).check();
    await form.getByRole('button', { name: 'Create', exact: true }).click();
    const failure = form.getByRole('alert').filter({ hasText: 'This name is already in use.' });
    await failure.waitFor();
    assert.equal(await form.getAttribute('aria-describedby'), await failure.getAttribute('id'));
    assert.equal(await page.getByRole('alert').count(), 1, 'The rejection is shown only at its form');
  }

  // Renaming a project: a refusal stays at the form, only a version conflict moves the form to the current version, and the new name shows without a reload.
  const project = { id: 'project-1', name: 'Foundry', version: 3 };
  const renames = [];
  overview = route => reply(route, { ...admin, projects: [{ ...project }] });
  await page.route('**/api/v1/admin/organizations/org-1/projects/project-1', route => {
    const sent = route.request().postDataJSON();
    renames.push([route.request().method(), sent]);
    if (sent.expectedVersion !== project.version) return reply(route, { error: 'This changed since you opened it. Check its current name, then try again.' }, 409);
    if (sent.name === 'Taken') {
      // Another admin renames the project just after this refusal.
      Object.assign(project, { name: 'Newer', version: project.version + 1 });
      return reply(route, { error: 'Another project already uses this name. Choose a different name.' }, 400);
    }
    Object.assign(project, { name: sent.name, version: project.version + 1 });
    return reply(route, project);
  });
  await open('projects');
  const renameButton = name => page.getByRole('button', { name: `Rename ${name}`, exact: true });
  await renameButton('Foundry').focus();
  await page.keyboard.press('Enter');
  const renameForm = page.getByRole('form', { name: 'Rename Foundry', exact: true });
  const nameField = renameForm.getByLabel('Name', { exact: true });
  assert.equal(await nameField.evaluate(field => field === document.activeElement), true, 'Rename opens in the name field');
  assert.equal(await nameField.inputValue(), 'Foundry');
  await renameForm.getByText('Links to this project stay the same.').waitFor();
  for (const viewport of [{ width: 1280, height: 920 }, { width: 390, height: 844 }]) {
    await page.setViewportSize(viewport);
    for (const dark of [false, true]) {
      await page.locator('html').evaluate((element, dark) => element.classList.toggle('dark', dark), dark);
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      if (process.env.RENAME_SCREENSHOTS) {
        await mkdir(process.env.RENAME_SCREENSHOTS, { recursive: true });
        await page.screenshot({ path: `${process.env.RENAME_SCREENSHOTS}/rename-${viewport.width}-${dark ? 'dark' : 'light'}.png`, animations: 'disabled' });
      }
    }
  }
  await page.locator('html').evaluate(element => element.classList.remove('dark'));
  await page.setViewportSize({ width: 900, height: 1000 });
  Object.assign(project, { name: 'Elsewhere', version: 4 });
  await nameField.fill(' Platform ');
  await page.keyboard.press('Enter');
  await page.getByRole('alert').filter({ hasText: 'This changed since you opened it.' }).waitFor();
  const retry = page.getByRole('form', { name: 'Rename Elsewhere', exact: true });
  assert.equal(await retry.getByLabel('Name', { exact: true }).inputValue(), ' Platform ', 'A refusal keeps what was typed');
  const save = name => page.getByRole('form', { name: `Rename ${name}`, exact: true }).getByRole('button', { name: 'Save name', exact: true }).click();
  await retry.getByLabel('Name', { exact: true }).fill('Taken');
  await save('Elsewhere');
  await page.getByRole('alert').filter({ hasText: 'Another project already uses this name.' }).waitFor();
  await page.getByRole('form', { name: 'Rename Newer', exact: true }).getByLabel('Name', { exact: true }).fill('Platform');
  await save('Newer');
  await page.getByRole('alert').filter({ hasText: 'This changed since you opened it.' }).waitFor();
  assert.equal(project.name, 'Newer', 'A save after another refusal does not replace a newer rename unseen');
  await page.waitForLoadState('networkidle');
  await save('Newer');
  await renameButton('Platform').waitFor();
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Rename Platform');
  assert.equal(await page.getByRole('form').count(), 0);
  assert.deepEqual(renames, [['Platform', 3], ['Taken', 4], ['Platform', 4], ['Platform', 5]].map(([name, expectedVersion]) => ['PUT', { name, expectedVersion }]));

  // Archiving asks first and Restore doesn't; the only live project says why it can't be archived.
  const listed = [{ id: 'project-1', name: 'Foundry', version: 1 }, { id: 'project-2', name: 'Spare', version: 1, archived: false }];
  const archives = [];
  overview = route => reply(route, { ...admin, projects: listed.map(item => ({ ...item })) });
  await page.route('**/api/v1/admin/organizations/org-1/projects/*/archived', route => {
    const { archived } = route.request().postDataJSON();
    archives.push([route.request().method(), new URL(route.request().url()).pathname.split('/').at(-2), archived]);
    listed[1].archived = archived;
    return reply(route, { id: 'project-2', name: 'Spare', archived });
  });
  const archiveShot = async name => {
    if (!process.env.ARCHIVE_SCREENSHOTS) return;
    await mkdir(process.env.ARCHIVE_SCREENSHOTS, { recursive: true });
    await page.screenshot({ path: `${process.env.ARCHIVE_SCREENSHOTS}/archive-${name}.png`, animations: 'disabled' });
  };
  const button = name => page.getByRole('button', { name, exact: true });
  await open('projects');
  await button('Archive Spare').click();
  const confirmation = page.getByRole('region', { name: 'Archive Spare', exact: true });
  await confirmation.getByText('Its threads, knowledge and links stay').waitFor();
  await archiveShot('confirm');
  await page.keyboard.press('Escape');
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Archive Spare');
  assert.deepEqual(archives, [], 'Opening and leaving the confirmation archives nothing');
  await button('Archive Spare').click();
  await confirmation.getByRole('button', { name: 'Archive project', exact: true }).click();
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Restore Spare');
  await page.getByText('Archived', { exact: false }).first().waitFor();
  await button('Archive Foundry').click();
  await page.getByText('Foundry is the only live project, so it can’t be archived.').waitFor();
  assert.equal(await button('Archive project').count(), 0, 'The only live project offers no confirmation');
  await archiveShot('last-live');
  await button('Restore Spare').click();
  await button('Archive Spare').waitFor();
  assert.deepEqual(archives, [['PUT', 'project-2', true], ['PUT', 'project-2', false]]);

  overview = route => reply(route, forbidden, 403);
  await open('projects');
  await page.getByRole('alert').getByText(forbidden.error).waitFor();
  assert.equal(await page.getByRole('button', { name: /^(Rename|Archive|Restore)/ }).count(), 0, 'Someone who may not rename sees no control');

  await open('access');
  assert.equal(await page.getByRole('combobox', { name: 'Resource' }).count(), 0, 'Access is managed on the current project only');
  await page.getByRole('alert').getByText(forbidden.error).waitFor();
  assert.equal(await tryAgain().count(), 0, 'A permission error on the project cannot be retried');

  const catalog = {
    ...admin,
    members: [
      { id: 'member-1', name: 'Project member', active: true, kind: 'human' },
      { id: 'guest-1', name: 'Active guest', active: true, kind: 'guest' },
      { id: 'member-2', name: 'Inactive member', active: false, kind: 'human' },
    ],
    roles: [
      { ...admin.roles[0], canGrant: false },
      { id: 'mixed-admin', name: 'Custom organization manager', actions: ['read', 'manage_org'], builtin: false, canGrant: false },
      { id: 'reader', name: 'Reader', actions: ['read'], builtin: true, canGrant: true },
      { id: 'content-steward', name: 'Content steward', actions: ['read', 'edit', 'manage_access'], builtin: false, canGrant: true },
      { id: 'owner', name: 'Owner:project-1', actions: ['read'], builtin: true, canGrant: false },
    ],
  };
  overview = route => reply(route, catalog);
  accessOptions = route => {
    assert.equal(route.request().method(), 'GET');
    return reply(route, { project: catalog.projects[0], members: catalog.members, groups: catalog.groups, roles: catalog.roles, resources: [{ id: 'org-1', name: 'Acme', kind: 'organization' }] });
  };
  access = route => reply(route, {
    resource: { id: 'project-1', name: 'Foundry', kind: 'project', projectId: 'project-1', parentId: 'org-1', private: false },
    grants: [], effectiveActions: ['read', 'manage_access'], canChangeInheritance: true,
  });
  await open('access');
  await page.getByText(/^Your permissions:/).waitFor();
  assert.equal(await page.getByRole('heading', { name: 'Foundry', exact: true }).count(), 0, 'The project picker already names the access scope');
  const inheritanceAction = page.getByRole('button', { name: 'Change inheritance', exact: true });
  await inheritanceAction.waitFor();
  assert.equal(await inheritanceAction.innerText(), 'Change');
  assert.equal(await page.getByRole('button', { name: 'Change parent', exact: true }).innerText(), 'Change');
  await page.getByRole('button', { name: 'Add access', exact: true }).click();
  assert.equal(await page.getByRole('button', { name: 'Save access', exact: true }).isDisabled(), true);
  await page.getByRole('combobox', { name: 'Role', exact: true }).click();
  await page.getByRole('option', { name: 'Reader', exact: true }).waitFor();
  await page.getByRole('option', { name: 'Content steward', exact: true }).waitFor();

  const screenshots = process.env.SETTINGS_ACCESS_REACH_SCREENSHOTS;
  const captureSelectorScreenshots = async selector => {
    if (!screenshots) return;
    await mkdir(screenshots, { recursive: true });
    for (const mode of ['light', 'dark']) {
      await page.evaluate(async mode => {
        const { setAppearance } = await import('/src/appearance.mjs');
        setAppearance(mode, window, document);
        await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      }, mode);
      await page.screenshot({ animations: 'disabled', path: `${screenshots}/project-access-${selector}-selector-${mode}.png` });
    }
    await page.evaluate(async () => {
      const { setAppearance } = await import('/src/appearance.mjs');
      setAppearance('light', window, document);
    });
  };
  await captureSelectorScreenshots('role');
  assert.equal(await page.getByRole('option', { name: 'Organization administrator', exact: true }).count(), 0, 'Organization administration cannot be granted on a project');
  assert.equal(await page.getByRole('option', { name: 'Custom organization manager', exact: true }).count(), 0, 'Mixed custom roles containing manage_org cannot be granted on a project');
  assert.equal(await page.getByRole('option', { name: 'Owner:project-1', exact: true }).count(), 0, 'Owner roles are not assignable');

  await page.getByRole('option', { name: 'Reader', exact: true }).click();
  assert.equal(await page.getByRole('button', { name: 'Save access', exact: true }).isDisabled(), true, 'A role without an eligible selected subject cannot be saved');
  await page.getByRole('combobox', { name: 'Person', exact: true }).click();
  await page.getByRole('option', { name: 'Project member', exact: true }).waitFor();
  await captureSelectorScreenshots('person');
  assert.equal(await page.getByRole('option', { name: 'Active guest', exact: true }).count(), 0, 'Guests cannot be granted project access');
  assert.equal(await page.getByRole('option', { name: 'Inactive member', exact: true }).count(), 0, 'Inactive members cannot be granted project access');
  await page.keyboard.press('Escape');
  // A grantable role alone is not sufficient when no eligible subject exists.
  catalog.members = catalog.members.filter(member => member.kind === 'guest' || !member.active);
  await open('access');
  await page.getByText(/^Your permissions:/).waitFor();
  assert.equal(await page.getByRole('button', { name: 'Add access', exact: true }).count(), 0);
  assert.equal(await page.getByRole('button', { name: 'Save access', exact: true }).count(), 0);

  // Who has access: one row group per subject, filters, totals, and Revoke confirmed in a popover anchored to its button.
  const grant = (id, subject, roleName, extra = {}) => ({ id, resource_id: 'project-1', subject_type: subject.startsWith('group') ? 'group' : 'user', subject_id: subject,
    roleName, subjectName: { 'user-ada': 'Ada Lovelace', 'user-bo': 'Bo Tan', 'group-eng': 'Engineering' }[subject], effect: 'allow', actions: ['read'], depth: 0, delegable: false, canRevoke: true, expires_at: null, ...extra });
  let grants = [
    grant('g1', 'user-ada', 'Admin', { delegable: true }),
    grant('g2', 'user-ada', 'Read', { depth: 1, scopeName: 'Acme', canRevoke: false }),
    grant('g3', 'user-bo', 'Contributor', { expires_at: '2020-01-01T00:00:00Z' }),
    grant('g4', 'group-eng', 'Read', { effect: 'deny' }),
  ];
  const revoked = [];
  access = route => {
    if (route.request().method() === 'DELETE') { revoked.push(route.request().url().split('/').pop()); grants = grants.filter(item => item.id !== revoked.at(-1)); return reply(route, {}); }
    return reply(route, { resource: { id: 'project-1', name: 'Foundry', kind: 'project', projectId: 'project-1', parentId: 'org-1', private: false }, grants, effectiveActions: ['read', 'manage_access'], canChangeInheritance: true });
  };
  await page.route('**/api/v1/admin/organizations/org-1/grants/*', route => access(route));
  await open('access');
  const table = page.getByRole('table', { name: 'Who has access' });
  await table.waitFor();
  const summary = page.getByText(/ — showing \d+ of \d+$/);
  assert.equal(await summary.innerText(), '2 people · 1 group · 4 grants · 1 inherited · 1 denied · 1 expired — showing 4 of 4');
  assert.equal(await table.locator('tbody').count(), 3, 'One row group per person or group');
  assert.equal(await table.getByRole('button', { name: /^Revoke / }).count(), 3, 'Only direct, revocable grants offer Revoke');
  assert.equal(await table.getByText('Inherited from Acme').count(), 1);
  if (process.env.ACCESS_SCREENSHOTS) await mkdir(process.env.ACCESS_SCREENSHOTS, { recursive: true });
  const shot = async name => process.env.ACCESS_SCREENSHOTS && page.screenshot({ path: `${process.env.ACCESS_SCREENSHOTS}/access-${name}.png`, animations: 'disabled', fullPage: true });
  await shot('default');
  await page.getByRole('switch', { name: 'Show inherited' }).click();
  assert.equal(await summary.innerText(), '2 people · 1 group · 4 grants · 1 inherited · 1 denied · 1 expired — showing 3 of 4');
  assert.equal(await table.getByText('Inherited from Acme').count(), 0);
  await page.getByRole('switch', { name: 'Show inherited' }).click();
  await page.getByRole('combobox', { name: 'Filter by role' }).click();
  await page.getByRole('option', { name: 'Read', exact: true }).click();
  assert.match(await summary.innerText(), /showing 2 of 4$/);
  assert.equal(await table.locator('tbody').count(), 2);
  await page.getByRole('combobox', { name: 'Filter by role' }).click();
  await page.getByRole('option', { name: 'All roles', exact: true }).click();
  const revoke = table.getByRole('button', { name: 'Revoke Contributor for Bo Tan', exact: true });
  await revoke.click();
  const dialog = page.getByRole('dialog');
  await dialog.getByText('Revoke Contributor for Bo Tan?').waitFor();
  await dialog.getByText('You cannot undo this.').waitFor();
  await page.waitForFunction(() => document.activeElement?.textContent === 'Cancel');
  await shot('popover');
  await page.keyboard.press('Escape');
  await dialog.waitFor({ state: 'hidden' });
  assert.equal(await revoke.evaluate(element => element === document.activeElement), true, 'Escape returns focus to Revoke');
  await revoke.click();
  await dialog.getByRole('button', { name: 'Cancel' }).click();
  await dialog.waitFor({ state: 'hidden' });
  assert.equal(await revoke.evaluate(element => element === document.activeElement), true, 'Cancel returns focus to Revoke');
  await revoke.click();
  await page.mouse.click(5, 5);
  await dialog.waitFor({ state: 'hidden' });
  assert.deepEqual(revoked, [], 'Closing the popover revokes nothing');
  await revoke.click();
  await dialog.getByRole('button', { name: 'Revoke', exact: true }).click();
  await dialog.waitFor({ state: 'hidden' });
  await page.getByText(/showing 3 of 3$/).waitFor();
  assert.deepEqual(revoked, ['g3']);
  assert.equal(await page.evaluate(() => document.activeElement !== document.body && document.activeElement?.tagName === 'DIV' && !!document.activeElement.querySelector('table[aria-label="Who has access"]')), true, 'Focus stays at the table after the row goes');
  assert.equal(await table.getByRole('button', { name: 'Revoke Read denial for Engineering', exact: true }).count(), 1, 'Revoking a denial says so');

  // While a revoke is in flight, a second click sends nothing and other rows cannot start another.
  let release;
  const held = new Promise(resolve => { release = resolve; });
  const plain = access;
  access = async route => { if (route.request().method() === 'DELETE') await held; return plain(route); };
  await table.getByRole('button', { name: 'Revoke Read denial for Engineering', exact: true }).click();
  const confirm = page.getByRole('dialog').getByRole('button', { name: 'Revoke', exact: true });
  await confirm.click();
  await page.getByRole('dialog').getByRole('button', { name: 'Revoking…', exact: true }).waitFor();
  await page.getByRole('dialog').getByRole('button', { name: 'Revoking…', exact: true }).click({ force: true });
  assert.equal(await table.getByRole('button', { name: 'Revoke Admin for Ada Lovelace', exact: true }).isDisabled(), true, 'Other rows wait for the revoke in flight');
  release();
  await page.getByText(/showing 2 of 2$/).waitFor();
  assert.deepEqual(revoked, ['g3', 'g4'], 'A double click sends one DELETE');
  access = plain;

  // A revoke whose reload fails still removes the row, and the last revoke keeps focus in the section.
  access = route => route.request().method() === 'GET' ? reply(route, { error: unreachable }, 503) : plain(route);
  await table.getByRole('button', { name: 'Revoke Admin for Ada Lovelace', exact: true }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Revoke', exact: true }).click();
  await page.getByText(/showing 1 of 1$/).waitFor();
  assert.deepEqual(revoked, ['g3', 'g4', 'g1']);
  access = plain;
  grants = [grant('g9', 'user-bo', 'Contributor')];
  await open('access');
  await table.waitFor();
  await table.getByRole('button', { name: 'Revoke Contributor for Bo Tan', exact: true }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Revoke', exact: true }).click();
  await page.getByText('No direct or inherited assignments.', { exact: true }).waitFor();
  assert.equal(await page.evaluate(() => document.activeElement !== document.body && !!document.activeElement?.textContent?.includes('No direct or inherited assignments.')), true, 'Focus stays in the section after the last revoke');

  // A first access load that fails shows the reason in place with Try again.
  const projectAccess = {
    resource: { id: 'project-1', name: 'Foundry', kind: 'project', projectId: 'project-1', parentId: 'org-1', private: false },
    grants: [], effectiveActions: ['read', 'manage_access'], canChangeInheritance: true,
  };
  let accessRead = route => reply(route, { error: unreachable }, 503);
  let accessWrite = route => reply(route, {});
  access = route => route.request().method() === 'GET' ? accessRead(route) : accessWrite(route);
  await open('access');
  await page.getByRole('alert').getByText(unreachable).waitFor();
  assert.equal(await toastWith(page, unreachable).count(), 0, 'A first-load failure stays in place, not in a toast');
  accessRead = route => reply(route, projectAccess);
  await tryAgain().click();
  const changeInheritance = page.getByRole('button', { name: 'Change inheritance', exact: true });
  await changeInheritance.waitFor();
  assert.equal(await page.getByRole('alert').count(), 0, 'A good retry clears the load failure');

  // A failed button change (no form) toasts and leaves no inline alert.
  const conflict = 'Inheritance cannot change while the project is being moved.';
  accessWrite = route => reply(route, { error: conflict }, 409);
  await changeInheritance.click();
  await page.getByRole('button', { name: 'Restrict inherited access', exact: true }).click();
  await toastWith(page, conflict).waitFor();
  assert.equal(await page.getByRole('alert').filter({ hasText: conflict }).count(), 0, 'A failed change is not repeated inline');
  await page.getByText(/^Your permissions:/).waitFor();

  // A reload that fails after a saved change warns and keeps the access on screen.
  accessWrite = route => {
    accessRead = innerRoute => reply(innerRoute, { error: unreachable }, 503);
    return reply(route, {});
  };
  await page.getByRole('button', { name: 'Restrict inherited access', exact: true }).click();
  const accessReload = toastWith(page, 'Changes saved, but the latest access could not be loaded. Refresh the page.');
  await accessReload.waitFor();
  assert.equal(await page.getByRole('button', { name: 'Restrict inherited access', exact: true }).count(), 0, 'The saved change still closes its form');
  assert.deepEqual([await page.getByText(unreachable).count(), await accessReload.locator('[data-description]').getByText(unreachable).count()], [1, 1],
    'The reload failure is the saved-change warning only, with the server’s sentence as its description');
  await page.getByText(/^Your permissions:/).waitFor();
  assert.equal(await page.getByText('Inherits access from its parent', { exact: true }).count(), 1, 'The last loaded access stays on screen');

  // A page reload that fails after a saved change warns that the change saved, and the change still closes its form.
  const pageReloadFailure = 'Project access options are temporarily unavailable.';
  accessRead = route => reply(route, projectAccess);
  accessWrite = route => {
    accessOptions = innerRoute => reply(innerRoute, { error: pageReloadFailure }, 500);
    return reply(route, {});
  };
  await changeInheritance.click();
  await page.getByRole('button', { name: 'Restrict inherited access', exact: true }).click();
  const organizationReload = toastWith(page, 'Changes saved, but the latest organization settings could not be loaded. Refresh the page.');
  await organizationReload.waitFor();
  assert.equal(await toastWith(page, 'The change could not be saved').count(), 0, 'A failed reload is not reported as a failed save');
  await page.getByRole('button', { name: 'Restrict inherited access', exact: true }).waitFor({ state: 'detached' }); // the saved change still closes its form
  assert.deepEqual([await page.getByText(pageReloadFailure).count(), await organizationReload.locator('[data-description]').getByText(pageReloadFailure).count()], [1, 1],
    'The page reload failure is the saved-change warning only, with the server’s sentence as its description');
  await page.getByText(/^Your permissions:/).waitFor();

  // When both the page reload and the access reload fail after one change, one warning shows.
  accessWrite = route => {
    accessRead = innerRoute => reply(innerRoute, { error: unreachable }, 503);
    return reply(route, {});
  };
  const accessReloaded = page.waitForResponse(response => response.url().endsWith('/resources/project-1/access') && response.request().method() === 'GET');
  await changeInheritance.click();
  await page.getByRole('button', { name: 'Restrict inherited access', exact: true }).click();
  await accessReloaded;
  await toastWith(page, 'Changes saved, but the latest access could not be loaded. Refresh the page.').waitFor();
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  assert.equal(await toastWith(page, 'Changes saved, but').count(), 1, 'One change shows one reload warning');
  accessRead = route => reply(route, projectAccess);

  // Removing your own access: the reload after the change is refused, and the refusal replaces the access.
  accessOptions = route => reply(route, { project: catalog.projects[0], members: catalog.members, groups: catalog.groups, roles: catalog.roles });
  accessWrite = route => {
    accessRead = innerRoute => reply(innerRoute, forbidden, 403);
    return reply(route, {});
  };
  await changeInheritance.click();
  await page.getByRole('button', { name: 'Restrict inherited access', exact: true }).click();
  await page.getByRole('alert').getByText(forbidden.error).waitFor();
  assert.equal(await toastWith(page, forbidden.error).count(), 0, 'A refused reload is not toasted');
  assert.equal(await changeInheritance.count(), 0, 'The refusal replaces the access');
  assert.equal(await tryAgain().count(), 0, 'A refusal cannot be retried');

  // Workspace audit events use the same dated activity rail as documents and threads.
  overview = route => reply(route, { ...admin, audit: [
    { id: 1, action: 'project.create', created_at: '2026-11-24T15:37:00Z', actorName: 'Ada Lovelace', targetName: 'Foundry' },
    { id: 2, action: 'access.grant', created_at: '2026-11-23T09:05:00Z', actorName: 'Grace Hopper', targetName: 'Engineering' },
  ] });
  await open('activity');
  const activity = page.getByRole('list', { name: 'Workspace activity' });
  await activity.getByText('Created project', { exact: true }).waitFor();
  await activity.getByText('Ada Lovelace · Foundry', { exact: true }).waitFor();
  for (const viewport of [{ width: 1280, height: 920 }, { width: 390, height: 844 }]) {
    await page.setViewportSize(viewport);
    for (const dark of [false, true]) {
      await page.locator('html').evaluate((element, dark) => element.classList.toggle('dark', dark), dark);
      const rails = await activity.locator('.timeline-event-icon').evaluateAll(icons => icons.map(icon => icon.getBoundingClientRect().x));
      assert.ok(rails.every(x => Math.abs(x - rails[0]) < 1), 'Workspace events share one date rail');
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      assert.equal(await activity.locator('time').first().getAttribute('datetime'), '2026-11-24T15:37:00Z');
      if (process.env.ACTIVITY_SCREENSHOTS) {
        await mkdir(process.env.ACTIVITY_SCREENSHOTS, { recursive: true });
        await page.screenshot({ path: `${process.env.ACTIVITY_SCREENSHOTS}/admin-activity-${viewport.width}-${dark ? 'dark' : 'light'}.png`, animations: 'disabled' });
      }
    }
  }
  overview = route => reply(route, admin);
  await page.reload();
  await page.getByText('No recent activity.', { exact: true }).waitFor();

  assert.deepEqual(errors, []);
  console.log('organization admin retry and project role/person selector checks passed');
} finally {
  await browser.close();
  await server.close();
}
