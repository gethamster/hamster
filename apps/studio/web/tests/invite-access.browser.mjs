// Invitations carry their project access: People invites a pasted list with a role, chosen
// projects and a note, shows and edits each pending invitation's access, and a project's
// Access page invites to that project only. INVITE_ACCESS_SCREENSHOTS=<dir> saves light, dark
// and phone screenshots; INVITE_ACCESS_BEFORE=1 only takes them, for a build without the feature.
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const before = process.env.INVITE_ACCESS_BEFORE === '1';
const server = await createServer({ cacheDir: process.env.VITE_CACHE_DIR, root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
page.setDefaultTimeout(10000);
const errors = [], writes = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

const projects = [{ id: 'p1', name: 'Descubre' }, { id: 'p4', name: 'Customer onboarding and support portal for Europe, the Middle East and Africa 2026' }, { id: 'p3', name: 'Old storefront', archived: true },
  { id: 'p2', name: 'Atlas' }, { id: 'p5', name: 'Customer onboarding and support portal for Europe, the Middle East and Africa 2027' }];
let policyError = null;
const tiers = [
  { id: 'admin', name: 'Admin', tier: 3, actions: ['read', 'manage_org'], canGrant: true },
  { id: 'contributor', name: 'Contributor', tier: 2, actions: ['read', 'edit'], canGrant: true },
  { id: 'read-only', name: 'Read only', tier: 1, actions: ['read'], canGrant: true },
];
const members = [
  { id: 'owner', name: 'Santiago', email: 'santiago@example.test', active: true, kind: 'member', access: { tier: { roleId: 'admin', name: 'Admin', tier: 3, source: 'role', grantId: 'g-owner' }, accountSite: null, projects: [], customRoles: [] } },
  { id: 'lucia', name: 'Lucía', email: 'lucia@example.test', active: true, kind: 'member', access: { tier: null, accountSite: null, projects: [{ grantId: 'g-lucia', projectId: 'p1', projectName: 'Descubre', roleId: 'contributor', name: 'Contributor', tier: 2 }], customRoles: [] } },
];
const invitations = [
  { id: 'inv-1', subject: '4001', name: 'Mateo', email: 'mateo@example.test', expiresAt: '2026-12-18T00:00:00Z', access: { scope: 'projects', role: 'Contributor', projects: [{ projectId: 'p1', name: 'Descubre' }] }, note: 'Bienvenido al equipo' },
  { id: 'inv-2', subject: '4002', name: 'Ines', email: 'ines@example.test', expiresAt: '2026-12-18T00:00:00Z', access: { scope: 'workspace', role: 'Contributor', projects: [] }, note: null },
];
const session = { user: { id: 'owner', name: 'Santiago' }, csrfToken: 'fixture', canManageInstance: true, organizations: [{ id: 'org-1', name: 'Descubre team', canManageOrganization: true }], projects: projects.map(project => ({ ...project, orgId: 'org-1', canManageAccess: true })) };
const describe = body => body.projects?.length
  ? { scope: 'projects', role: body.role || 'Contributor', projects: body.projects.map(id => ({ projectId: id, name: projects.find(project => project.id === id)?.name })) }
  : { scope: 'workspace', role: body.role || 'Contributor', projects: [] };

await page.route('**/auth/session', route => reply(route, session));
await page.route('**/api/**', route => {
  const url = new URL(route.request().url());
  const path = url.pathname, method = route.request().method();
  if (method !== 'GET') writes.push({ path, method, body: route.request().postDataJSON() });
  if (path === '/api/v1/admin/organizations/org-1') return reply(route, { members, tiers, projects, units: [], groups: [], roles: [], resources: [{ id: 'org-1', name: 'Descubre team', kind: 'organization' }, ...projects.map(project => ({ ...project, kind: 'project', parentId: 'org-1', projectId: project.id }))], actions: [], audit: [] });
  if (path === '/api/v1/admin/organizations/org-1/projects/p1/access-options') return reply(route, { project: projects[0], members, groups: [], roles: [], tiers });
  if (path === '/api/v1/admin/organizations/org-1/resources/p1/access') return reply(route, { resource: { id: 'p1', name: 'Descubre', kind: 'project', parentId: 'org-1', projectId: 'p1', private: false }, grants: [{ id: 'g-lucia', resource_id: 'p1', subject_type: 'user', subject_id: 'lucia', subjectName: 'Lucía', roleName: 'Contributor', effect: 'allow', actions: [], depth: 0, delegable: false, canRevoke: true }], effectiveActions: ['read', 'manage_access'], canChangeInheritance: true });
  if (path === '/api/v1/identity/org-1') return reply(route, { issuer: 'https://identity.example.test', mode: 'hosted', users: [], invitations, providers: [], capabilities: { manageIdentity: true, inviteMembers: true, inviteNewIdentity: true, emailInvitations: true }, invitationPolicyError: policyError });
  if (path === '/api/v1/identity/org-1/invitations' && method === 'POST') {
    const body = route.request().postDataJSON();
    const id = `inv-${invitations.length + 1}`;
    invitations.push({ id, subject: id, name: body.email.split('@')[0], email: body.email, expiresAt: '2026-12-18T00:00:00Z', access: describe(body), note: body.note || null });
    return reply(route, { invitationId: id, sent: true, email: body.email, access: describe(body) });
  }
  const edited = path.match(/^\/api\/v1\/identity\/org-1\/invitations\/(.+)$/);
  if (edited && method === 'PATCH') {
    const body = route.request().postDataJSON();
    const invitation = invitations.find(item => item.id === edited[1]);
    invitation.access = describe(body); invitation.note = body.note || null;
    return reply(route, { invitationId: invitation.id, access: invitation.access, note: invitation.note });
  }
  if (path === '/api/v1/identity/me/welcome') return reply(route, { welcome: null });
  return reply(route, []);
});

const dialog = page.getByRole('dialog', { name: 'Settings', exact: true });
async function capture(name) {
  const directory = process.env.INVITE_ACCESS_SCREENSHOTS;
  if (!directory) return;
  await mkdir(directory, { recursive: true });
  for (const theme of ['light', 'dark']) for (const width of [1280, 390]) {
    await page.setViewportSize({ width, height: 1100 });
    await page.evaluate(theme => document.documentElement.classList.toggle('dark', theme === 'dark'), theme);
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    await page.screenshot({ path: `${directory}/${name}-${theme}-${width}.png`, animations: 'disabled' });
    assert.ok(await dialog.evaluate(element => element.scrollWidth <= element.clientWidth + 1), `${name} fits ${width}px`);
  }
  await page.setViewportSize({ width: 1280, height: 1000 });
  await page.evaluate(() => document.documentElement.classList.remove('dark'));
}
async function openPeople() {
  await page.goto(`${server.resolvedUrls.local[0]}#settings/people`);
  await dialog.getByRole('heading', { name: 'People', exact: true }).waitFor();
  await dialog.getByRole('tab', { name: 'Invitations', exact: true }).click();
  await dialog.getByRole('form', { name: 'Invite a member', exact: true }).waitFor();
}

try {
  await openPeople();
  if (before) {
    await capture('people-invitations');
    await page.goto(`${server.resolvedUrls.local[0]}#settings/projects/p1/access`);
    await dialog.getByRole('heading', { name: 'Access', exact: true }).waitFor();
    await dialog.getByText('Lucía', { exact: false }).first().waitFor();
    await capture('project-access');
  } else {
    // Pending invitations say what each grants.
    await dialog.getByText('Descubre · Contributor · With a note', { exact: true }).waitFor();
    await dialog.getByText('Every project · Contributor', { exact: true }).waitFor();

    // Two long names that differ only at the end can be told apart.
    const form = dialog.getByRole('form', { name: 'Invite a member', exact: true });
    for (const width of [1280, 390]) {
      await page.setViewportSize({ width, height: 1000 });
      const cut = await form.locator('label').filter({ hasText: 'Customer onboarding' }).locator('span').last().evaluate(name => name.scrollWidth - name.clientWidth);
      assert.ok(cut <= 1, `A project's whole name shows at ${width}px`);
      const offsets = await form.locator('label').filter({ has: page.locator('[data-slot="checkbox"]') }).evaluateAll(labels => labels.map(label => {
        const line = parseFloat(getComputedStyle(label).lineHeight), box = label.querySelector('[data-slot="checkbox"]').getBoundingClientRect(), name = label.lastElementChild.getBoundingClientRect();
        return box.y + box.height / 2 - (name.y + line / 2);
      }));
      assert.ok(offsets.length === 4 && offsets.every(offset => Math.abs(offset) < 1), `Each checkbox sits on its name's first line at ${width}px, got ${offsets}`);
      if (width === 1280) {
        const tops = await form.locator('[data-slot="checkbox"]').evaluateAll(boxes => boxes.map(box => box.getBoundingClientRect().y));
        assert.ok(Math.abs(tops[0] - tops[1]) < 1 && Math.abs(tops[2] - tops[3]) < 1, `Checkboxes in one row sit level, beside a wrapped name too, got ${tops}`);
      }
    }
    await page.setViewportSize({ width: 1280, height: 1000 });

    // A page message sits evenly between the tabs and the page.
    policyError = 'Studio could not check the sign-in policy.';
    await page.reload();
    await dialog.getByRole('tab', { name: 'Invitations', exact: true }).click();
    const gaps = await dialog.getByRole('alert').filter({ hasText: policyError }).evaluate(message => {
      const box = message.getBoundingClientRect(), root = message.closest('[data-orientation]');
      const panel = [...root.querySelectorAll('[role="tabpanel"]')].find(item => item.offsetHeight);
      return [box.top - root.querySelector('.panel-content-header').getBoundingClientRect().bottom, panel.firstElementChild.getBoundingClientRect().top - box.bottom];
    });
    assert.ok(gaps[0] >= 16 && Math.abs(gaps[0] - gaps[1]) <= 1, `The message has the same gap above and below: ${gaps}`);
    policyError = null;
    await openPeople();
    await page.reload();
    await dialog.getByRole('tab', { name: 'Invitations', exact: true }).click();

    // A pasted list, Read only, Descubre only, with a note: one invitation per address.
    const invite = dialog.getByRole('form', { name: 'Invite a member', exact: true });
    await invite.getByLabel('Email', { exact: true }).fill('ana@example.test, li@example.test\nana@example.test');
    await invite.getByRole('combobox', { name: 'Role' }).click();
    await page.getByRole('option', { name: /^Read only/ }).click();
    assert.equal(await invite.getByRole('checkbox', { name: 'Invite to Old storefront' }).count(), 0, 'An archived project takes no invitations, so it is not offered');
    await invite.getByRole('checkbox', { name: 'Invite to Descubre' }).click();
    await invite.getByLabel('Note (optional)').fill('Hola, os esperamos en Descubre');
    await capture('people-invite-form');
    await invite.getByRole('button', { name: 'Create' }).click();
    await page.getByText('Invited 2 people.', { exact: true }).waitFor();
    const posted = writes.filter(write => write.path === '/api/v1/identity/org-1/invitations');
    assert.deepEqual(posted.map(write => write.body.email), ['ana@example.test', 'li@example.test'], 'each address once');
    for (const write of posted) assert.deepEqual({ projects: write.body.projects, role: write.body.role, note: write.body.note }, { projects: ['p1'], role: 'Read only', note: 'Hola, os esperamos en Descubre' });
    await dialog.getByText('Descubre · Read only · With a note', { exact: true }).first().waitFor();
    await capture('people-invitations');

    // Edit a pending invitation's access before acceptance: Ines narrowed to Atlas.
    await dialog.getByRole('button', { name: 'Edit access for Ines' }).click();
    const editor = dialog.getByRole('region', { name: 'Edit access for Ines', exact: true });
    await editor.getByRole('checkbox', { name: 'Invite to Atlas' }).click();
    await editor.scrollIntoViewIfNeeded();
    await capture('people-edit-access');
    await editor.getByRole('button', { name: 'Save access' }).click();
    await dialog.getByText('Atlas · Contributor', { exact: true }).waitFor();
    await page.getByText('Access updated for Ines.', { exact: true }).waitFor();
    const patch = writes.find(write => write.method === 'PATCH');
    assert.equal(patch.path, '/api/v1/identity/org-1/invitations/inv-2');
    assert.deepEqual(patch.body.projects, ['p2']);

    // A project archived after the invitation was sent stays listed, and blocks saving until it is taken off.
    invitations.push({ id: 'inv-archived', subject: '4003', name: 'Noa', email: 'noa@example.test', expiresAt: '2026-12-18T00:00:00Z', access: { scope: 'projects', role: 'Contributor', projects: [{ projectId: 'p3', name: 'Old storefront' }] }, note: null });
    await openPeople();
    await page.reload();
    await dialog.getByRole('tab', { name: 'Invitations', exact: true }).click();
    await dialog.getByRole('button', { name: 'Edit access for Ines' }).click();
    assert.equal(await dialog.getByRole('region', { name: 'Edit access for Ines', exact: true }).getByText('Old storefront').count(), 0, 'an archived project the invitation does not name is not offered');
    await dialog.getByRole('button', { name: 'Edit access for Noa' }).click();
    const archived = dialog.getByRole('region', { name: 'Edit access for Noa', exact: true });
    const old = archived.getByRole('checkbox', { name: 'Invite to Old storefront Old storefront · Archived', exact: true });
    const save = archived.getByRole('button', { name: 'Save access' });
    const reason = 'Remove archived projects from this invitation or restore them in Projects.';
    await archived.getByText('Old storefront · Archived', { exact: true }).waitFor();
    assert.equal(await old.isChecked(), true);
    assert.equal(await save.isDisabled(), true);
    assert.equal(await save.evaluate(button => document.getElementById(button.getAttribute('aria-describedby'))?.textContent), reason);
    await archived.scrollIntoViewIfNeeded();
    await capture('people-edit-archived');
    // The sentence's link opens the page that restores a project.
    await archived.getByRole('link', { name: 'Projects', exact: true }).click();
    await dialog.getByRole('heading', { name: 'Projects', exact: true }).waitFor();
    assert.equal(new URL(page.url()).hash, '#settings/projects');
    await openPeople();
    await dialog.getByRole('button', { name: 'Edit access for Noa' }).click();
    await old.click();
    await archived.getByText('None chosen: they join every project.', { exact: true }).waitFor();
    assert.equal(await archived.getByText(reason).count(), 0);
    assert.equal(await save.isDisabled(), false);
    await old.click();
    assert.equal(await save.isDisabled(), true, 'it can be ticked again');
    await old.click();
    await archived.getByRole('checkbox', { name: 'Invite to Atlas Atlas', exact: true }).click();
    await save.click();
    await page.getByText('Access updated for Noa.', { exact: true }).waitFor();
    assert.deepEqual(writes.filter(write => write.method === 'PATCH').at(-1).body.projects, ['p2']);

    // A project archived elsewhere while it is ticked stays listed, so it can be taken off, in the new form and in the editor.
    await dialog.getByRole('button', { name: 'Edit access for Ines' }).click();
    const descubre = scope => scope.getByRole('checkbox', { name: /^Invite to Descubre/ });
    const forms = [[invite, invite.getByRole('button', { name: 'Create' })], [editor, editor.getByRole('button', { name: 'Save access' })]];
    for (const [form] of forms) await descubre(form).click();
    const comeBack = () => page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    projects[0].archived = true;
    await comeBack();
    for (const [form, submit] of forms) {
      await form.getByText('Descubre · Archived', { exact: true }).waitFor();
      assert.equal(await descubre(form).isChecked(), true);
      assert.equal(await submit.isDisabled(), true);
      await form.getByText(reason, { exact: true }).waitFor();
      assert.equal(await submit.evaluate(button => document.getElementById(button.getAttribute('aria-describedby'))?.textContent), reason, 'the button says why it is off');
    }
    await invite.scrollIntoViewIfNeeded();
    await capture('people-archived-while-open');
    for (const [form, submit] of forms) {
      await descubre(form).click();
      assert.equal(await form.getByText(reason, { exact: true }).count(), 0);
      assert.equal(await submit.isDisabled(), false);
      assert.equal(await submit.getAttribute('aria-describedby'), null);
    }
    assert.equal(await descubre(invite).count(), 0, 'a new invitation is not offered it again');
    await forms[1][1].click();
    await page.getByText('Access updated for Ines.', { exact: true }).waitFor();
    assert.deepEqual(writes.filter(write => write.method === 'PATCH').at(-1).body.projects, ['p2']);
    projects[0].archived = false;
    await comeBack();
    await descubre(invite).waitFor();

    // Members with project roles only read as such.
    await dialog.getByRole('tab', { name: 'Members', exact: true }).click();
    await dialog.getByText('Chosen projects only', { exact: false }).waitFor();

    // A project's Access page invites to that project only.
    await page.goto(`${server.resolvedUrls.local[0]}#settings/projects/p1/access`);
    await dialog.getByRole('heading', { name: 'Access', exact: true }).waitFor();
    await dialog.getByRole('button', { name: 'Invite people', exact: true }).click();
    const projectInvite = dialog.getByRole('form', { name: 'Invite people to Descubre', exact: true });
    await projectInvite.getByLabel('Email addresses').fill('pablo@example.test');
    assert.equal(await projectInvite.getByRole('checkbox').count(), 0, 'no project list: it is this project');
    await capture('project-invite');
    await projectInvite.getByRole('button', { name: 'Invite' }).click();
    await dialog.getByText('Invited 1 person to Descubre. They see only this project.', { exact: true }).waitFor();
    const fromProject = writes.filter(write => write.path === '/api/v1/identity/org-1/invitations').at(-1);
    assert.deepEqual({ email: fromProject.body.email, projects: fromProject.body.projects, role: fromProject.body.role }, { email: 'pablo@example.test', projects: ['p1'], role: 'Contributor' });
    await capture('project-invite-done');
  }
  assert.deepEqual(errors, []);
  console.log(before ? 'invite access: before screenshots taken' : 'invite access: ok');
} finally {
  await browser.close();
  await server.close();
}
