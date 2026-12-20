// A "Give access" link from Slack Home opens a project's Access page with Add access open and
// the person who asked already chosen. GIVE_ACCESS_SCREENSHOTS=<dir> saves light, dark and
// phone screenshots; GIVE_ACCESS_BEFORE=1 only takes them, for a build without the feature.
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const before = process.env.GIVE_ACCESS_BEFORE === '1';
const server = await createServer({ cacheDir: process.env.VITE_CACHE_DIR, root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
page.setDefaultTimeout(10000);
const errors = [], writes = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

const vic = '0b9e1f2a-3c4d-4e5f-8a9b-0c1d2e3f4a5b';
const projects = [{ id: 'p1', name: 'Descubre' }];
const tiers = [
  { id: 'admin', name: 'Admin', tier: 3, actions: ['read', 'manage_org'], canGrant: true },
  { id: 'contributor', name: 'Contributor', tier: 2, actions: ['read', 'edit', 'approve', 'git_merge'], canGrant: true },
  { id: 'read-only', name: 'Read only', tier: 1, actions: ['read'], canGrant: true },
];
const members = [
  { id: 'owner', name: 'Santiago', email: 'santiago@example.test', active: true, kind: 'member', access: { tier: { roleId: 'admin', name: 'Admin', tier: 3, source: 'role', grantId: 'g-owner' }, accountSite: null, projects: [], customRoles: [] } },
  { id: 'lucia', name: 'Lucía', email: 'lucia@example.test', active: true, kind: 'member', access: { tier: null, accountSite: null, projects: [], customRoles: [] } },
  { id: vic, name: 'Vic', email: 'vic@example.test', active: true, kind: 'member', access: { tier: null, accountSite: null, projects: [{ grantId: 'g-vic', projectId: 'p1', projectName: 'Descubre', roleId: 'read-only', name: 'Read only', tier: 1 }], customRoles: [] } },
];
const session = { user: { id: 'owner', name: 'Santiago' }, csrfToken: 'fixture', canManageInstance: true, organizations: [{ id: 'org-1', name: 'Descubre team', canManageOrganization: true }], projects: projects.map(project => ({ ...project, orgId: 'org-1', canManageAccess: true })) };

await page.route('**/auth/session', route => reply(route, session));
await page.route('**/api/**', route => {
  const url = new URL(route.request().url());
  const path = url.pathname, method = route.request().method();
  if (method !== 'GET') writes.push({ path, method, body: route.request().postDataJSON() });
  if (path === '/api/v1/admin/organizations/org-1') return reply(route, { members, tiers, projects, units: [], groups: [], roles: [], resources: [{ id: 'org-1', name: 'Descubre team', kind: 'organization' }, ...projects.map(project => ({ ...project, kind: 'project', parentId: 'org-1', projectId: project.id }))], actions: [], audit: [] });
  if (path === '/api/v1/admin/organizations/org-1/projects/p1/access-options') return reply(route, { project: projects[0], members, groups: [], roles: [], tiers });
  if (path === '/api/v1/admin/organizations/org-1/resources/p1/access') return reply(route, { resource: { id: 'p1', name: 'Descubre', kind: 'project', parentId: 'org-1', projectId: 'p1', private: false }, grants: [{ id: 'g-vic', resource_id: 'p1', subject_type: 'user', subject_id: vic, subjectName: 'Vic', roleName: 'Read only', effect: 'allow', actions: [], depth: 0, delegable: false, canRevoke: true }], effectiveActions: ['read', 'manage_access'], canChangeInheritance: true });
  if (path === '/api/v1/admin/organizations/org-1/grants' && method === 'POST') return reply(route, { id: 'g-new' });
  if (path === '/api/v1/identity/me/welcome') return reply(route, { welcome: null });
  return reply(route, []);
});

const dialog = page.getByRole('dialog', { name: 'Settings', exact: true });
async function capture(name) {
  const directory = process.env.GIVE_ACCESS_SCREENSHOTS;
  if (!directory) return;
  await mkdir(directory, { recursive: true });
  for (const theme of ['light', 'dark']) for (const width of [1280, 390]) {
    await page.setViewportSize({ width, height: 1100 });
    await page.evaluate(theme => document.documentElement.classList.toggle('dark', theme === 'dark'), theme);
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    await page.screenshot({ path: `${directory}/${name}-${theme}-${width}.png`, animations: 'disabled' });
  }
  await page.setViewportSize({ width: 1280, height: 1000 });
  await page.evaluate(() => document.documentElement.classList.remove('dark'));
}

try {
  await page.goto(`${server.resolvedUrls.local[0]}#settings/projects/p1/access?member=${vic}`);
  await dialog.getByRole('heading', { name: 'Access', exact: true }).waitFor();
  await dialog.getByText('Vic', { exact: true }).first().waitFor();
  if (!before) {
    // Add access is open with Vic chosen: the admin picks a role and saves.
    const person = dialog.getByRole('combobox', { name: 'Person' });
    await person.waitFor();
    assert.match(await person.innerText(), /Vic/);
  }
  await capture('give-access');
  if (!before) {
    await dialog.getByRole('combobox', { name: 'Role', exact: true }).click();
    await page.getByRole('option', { name: /^Contributor/ }).click();
    await dialog.getByRole('button', { name: 'Save access', exact: true }).click();
    await page.waitForTimeout(300);
    const grant = writes.find(write => write.path.endsWith('/grants'));
    assert.deepEqual({ subjectId: grant?.body.subjectId, roleId: grant?.body.roleId, resourceId: grant?.body.resourceId }, { subjectId: vic, roleId: 'contributor', resourceId: 'p1' });
    // Without a member, Access opens as before: Add access stays closed.
    await page.goto(`${server.resolvedUrls.local[0]}#settings/projects/p1/access`);
    await page.reload();
    await dialog.getByRole('heading', { name: 'Access', exact: true }).waitFor();
    assert.equal(await dialog.getByRole('combobox', { name: 'Person' }).count(), 0);
  }
  assert.deepEqual(errors, []);
  console.log(before ? 'give access: before screenshots taken' : 'give access: ok');
} finally {
  await browser.close();
  await server.close();
}
