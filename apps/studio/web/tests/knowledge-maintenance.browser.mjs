import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
try {
  const project = { id: '11111111-1111-4111-8111-111111111111', orgId: 'org-1', name: 'Foundry', canManageAccess: true };
  const file = '22222222-2222-4222-8222-222222222222';
  const revision = '33333333-3333-4333-8333-333333333333';
  const prior = '44444444-4444-4444-8444-444444444444';
  const page = await browser.newPage();
  const reply = (route, json) => route.fulfill({ json });
  const status = { enabled: false, comparisons: 7, canChange: true };
  const repair = { id: 'repair', survivor: file, other: file, reviewedRevision: prior, resultRevision: revision, reason: 'The later accepted decision removed the cap.', undone: false };
  let permissions = 0;
  let repairReads = 0;
  await page.route('**/auth/session', route => reply(route, { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture',
    organizations: [{ id: project.orgId, name: 'Foundry' }], projects: [project] }));
  await page.route('**/access-options', route => reply(route, { project, members: [], groups: [], roles: [] }));
  await page.route('**/resources/*/access', route => reply(route, { resource: { ...project, kind: 'project', private: false },
    effectiveActions: ['read', 'manage_access', 'approve', 'edit'], grants: [], canChangeInheritance: false }));
  const api = `**/api/v1/projects/${project.id}/knowledge`;
  await page.route(`${api}/maintenance?*`, route => {
    const params = new URL(route.request().url()).searchParams;
    if (params.get('permissionOnly') === 'true') {
      permissions++;
      if (route.request().method() === 'PUT') {
        const input = route.request().postDataJSON();
        assert.equal(input.comparisons, 7);
        status.enabled = input.enabled;
      }
      return reply(route, status);
    }
    assert.equal(params.get('document'), file);
    assert.equal(params.get('revision'), revision);
    repairReads++;
    return reply(route, { canChange: true, repairs: [repair] });
  });
  await page.route(`${api}/maintenance/repair/undo`, route => { repair.undone = true; return reply(route, { revision: prior }); });
  const root = server.resolvedUrls.local[0];
  const switcher = page.getByRole('switch', { name: 'Knowledge dreaming' });
  const openAccess = suffix => page.goto(`${root}tests/source-branches.html?projectId=${project.id}#settings/projects/${project.id}/${suffix}`);
  await openAccess('access');
  await switcher.waitFor();
  assert.equal(await switcher.isChecked(), false);
  await switcher.click();
  await page.getByRole('switch', { name: 'Knowledge dreaming', checked: true }).waitFor();
  assert.ok(status.enabled);
  assert.equal(await page.getByRole('button', { name: 'Knowledge', exact: true }).count(), 0);
  assert.equal(await page.getByRole('combobox', { name: 'Comparisons per review' }).count(), 0);
  assert.equal(repairReads, 0);
  for (const width of [1280, 390]) {
    await page.setViewportSize({ width, height: 850 });
    for (const mode of ['light', 'dark']) {
      await page.evaluate(async m => (await import('/src/appearance.mjs')).setAppearance(m, window, document), mode);
      await switcher.scrollIntoViewIfNeeded();
      if (process.env.KNOWLEDGE_REPAIR_SCREENSHOT) await page.screenshot({ path: `${process.env.KNOWLEDGE_REPAIR_SCREENSHOT}-${width}-${mode}.png`, animations: 'disabled' });
    }
  }
  await page.goto('about:blank');
  await openAccess('knowledge');
  await switcher.waitFor();
  assert.ok(await switcher.isChecked());
  await switcher.click();
  await page.getByRole('switch', { name: 'Knowledge dreaming', checked: false }).waitFor();
  assert.equal(status.enabled, false);
  const permissionCount = permissions;
  const doc = { id: file, revision, title: 'Lesson selection', type: 'decision', standing: 'accepted', path: 'decisions/selection.md', content: 'Every qualifying lesson is served.' };
  const history = [{ revision, maintenance: true, path: doc.path, actor: 'Knowledge maintenance', at: '2026-12-09T10:00:00Z' },
    { revision: prior, path: doc.path, actor: 'Owner', at: '2026-12-08T10:00:00Z' }];
  await page.route('**/api/v1/projects?*', route => reply(route, [project]));
  await page.route(`${api}/documents**`, route => reply(route, new URL(route.request().url()).pathname.endsWith(file)
    ? { revision, head: revision, document: doc, history, receipts: [], links: { outgoing: [], backlinks: [], unresolved: [] }, historyComplete: true }
    : { revision, documents: [doc], types: ['decision'], total: 1, nextOffset: null }));
  await page.setViewportSize({ width: 1280, height: 850 });
  await page.evaluate(async () => (await import('/src/appearance.mjs')).setAppearance('light', window, document));
  await page.goto(`${root}tests/knowledge.html#knowledge&project=${project.id}&doc=${file}`);
  const versions = page.getByRole('button', { name: 'Versions', exact: true });
  await versions.waitFor();
  assert.equal(repairReads, 0, 'opening an ordinary document made no repair requests');
  await versions.click();
  await page.getByText(repair.reason).waitFor();
  await page.getByText('Knowledge dreaming', { exact: true }).waitFor();
  await page.getByText('Owner', { exact: true }).waitFor();
  if (process.env.KNOWLEDGE_REPAIR_SCREENSHOT) await page.screenshot({ path: `${process.env.KNOWLEDGE_REPAIR_SCREENSHOT}-version.png`, animations: 'disabled' });
  await page.getByRole('button', { name: 'Undo repair' }).click();
  await page.getByText('Repair undone').waitFor();
  assert.equal(permissions, permissionCount);
  assert.ok(repair.undone);
} finally {
  await browser.close();
  await server.close();
}
