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
  const page = await browser.newPage({ locale: 'en-US', timezoneId: 'America/New_York' });
  const reply = (route, json) => route.fulfill({ json });
  const status = { enabled: false, comparisons: 7, canChange: true, activeRun: null, cooldownUntil: null, lastReview: '2026-12-09T14:00:00Z' };
  const repair = { id: 'repair', survivor: file, other: file, reviewedRevision: prior, resultRevision: revision, reason: 'The later accepted decision removed the cap.', undone: false };
  let permissions = 0;
  let repairReads = 0;
  await page.route('**/auth/session', route => reply(route, { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture',
    organizations: [{ id: project.orgId, name: 'Foundry' }], projects: [project] }));
  await page.route('**/access-options', route => reply(route, { project, members: [], groups: [], roles: [] }));
  await page.route('**/resources/*/access', route => reply(route, { resource: { ...project, kind: 'project', private: false },
    effectiveActions: ['read', 'manage_access', 'approve', 'edit'], grants: [], canChangeInheritance: false }));
  const api = `**/api/v1/projects/${project.id}/knowledge`;
  let budgetWrites = 0;
  await page.route(`${api}/maintenance?*`, route => {
    const params = new URL(route.request().url()).searchParams;
    if (params.get('permissionOnly') === 'true') {
      permissions++;
      if (route.request().method() === 'PUT') {
        const input = route.request().postDataJSON();
        assert.equal(input.comparisons, status.comparisons, 'Turning dreaming on or off keeps the stored budget');
        status.enabled = input.enabled;
      }
      return reply(route, status);
    }
    assert.equal(params.get('document'), file);
    assert.equal(params.get('revision'), revision);
    repairReads++;
    return reply(route, { canChange: true, repairs: [repair] });
  });
  // Changing the budget saves the chosen number.
  await page.route(new RegExp(`/api/v1/projects/${project.id}/knowledge/maintenance$`), route => {
    assert.equal(route.request().method(), 'PUT');
    const input = route.request().postDataJSON();
    budgetWrites++;
    status.comparisons = input.comparisons;
    status.enabled = input.enabled;
    return reply(route, { ...status, compared: 0, repaired: 0, repairs: [] });
  });
  let runNowCalls = 0;
  await page.route(`${api}/maintenance/run`, route => {
    assert.equal(route.request().method(), 'POST');
    runNowCalls++;
    status.activeRun = { id: '55555555-5555-4555-8555-555555555555', state: 'running', trigger: 'manual', startedAt: '2026-12-12T08:50:00Z' };
    return reply(route, { run: status.activeRun, alreadyActive: false });
  });
  await page.route(`${api}/maintenance/repair/undo`, route => { repair.undone = true; return reply(route, { revision: prior }); });
  const root = server.resolvedUrls.local[0];
  const switcher = page.getByRole('switch', { name: 'Knowledge dreaming' });
  const budget = page.getByRole('combobox', { name: 'Comparisons per review' });
  const openSettings = suffix => page.goto(`${root}tests/source-branches.html?projectId=${project.id}#settings/projects/${project.id}/${suffix}`);
  // Project Access no longer carries the switch, nor reads it.
  await openSettings('access');
  await page.getByRole('heading', { name: 'Access', exact: true }).waitFor();
  assert.equal(await switcher.count(), 0);
  assert.equal(permissions, 0, 'Project Access makes no knowledge dreaming request');
  // Settings > Project > Knowledge holds it, with its budget.
  await page.getByRole('navigation', { name: 'Settings pages' }).getByRole('button', { name: 'Knowledge', exact: true }).click();
  await page.waitForURL(new RegExp(`#settings/projects/${project.id}/knowledge$`));
  await page.getByRole('heading', { name: 'Knowledge', exact: true }).waitFor();
  await switcher.waitFor();
  assert.equal(await switcher.isChecked(), false);
  assert.equal(await budget.count(), 0, 'The budget shows only while dreaming is on');
  await switcher.click();
  await page.getByRole('switch', { name: 'Knowledge dreaming', checked: true }).waitFor();
  assert.ok(status.enabled);
  await budget.waitFor();
  assert.equal(await budget.textContent(), '7', 'The stored budget is kept');
  await budget.click();
  await page.getByRole('option', { name: '4', exact: true }).click();
  await page.waitForFunction(() => document.querySelector('[aria-label="Comparisons per review"]')?.textContent === '4');
  assert.equal(budgetWrites, 1);
  assert.equal(status.comparisons, 4);
  assert.ok(status.enabled);
  assert.equal(repairReads, 0);
  // Run review now queues/starts one review and disables the button while active.
  const runNowBtn = page.getByRole('button', { name: 'Run review now' });
  await runNowBtn.waitFor();
  await page.getByText(/Last reviewed Dec 9\b/).waitFor();
  await runNowBtn.click();
  const runningBtn = page.getByRole('button', { name: 'Review running' });
  await runningBtn.waitFor();
  assert.equal(await runningBtn.isDisabled(), true, 'Run button is disabled while a review is running');
  assert.equal(runNowCalls, 1);
  await page.getByText(/Review running \(started /).waitFor();
  status.activeRun = { ...status.activeRun, state: 'queued', deferredReason: "Chief's workspace agent is older than this Studio; reviews resume after the agent updates" };
  await page.getByText(status.activeRun.deferredReason, { exact: true }).waitFor();
  assert.ok(await page.getByRole('button', { name: 'Review queued' }).isDisabled());
  for (const width of [1280, 390]) {
    await page.setViewportSize({ width, height: 850 });
    for (const mode of ['light', 'dark']) {
      await page.evaluate(async m => (await import('/src/appearance.mjs')).setAppearance(m, window, document), mode);
      await switcher.scrollIntoViewIfNeeded();
      if (process.env.KNOWLEDGE_REPAIR_SCREENSHOT) await page.screenshot({ path: `${process.env.KNOWLEDGE_REPAIR_SCREENSHOT}-${width}-${mode}.png`, animations: 'disabled' });
    }
  }
  await page.setViewportSize({ width: 1280, height: 850 });
  // An old Knowledge bookmark opens the Knowledge page with the stored state.
  await page.goto('about:blank');
  await openSettings('knowledge');
  await page.getByRole('heading', { name: 'Knowledge', exact: true }).waitFor();
  await switcher.waitFor();
  assert.ok(await switcher.isChecked());
  await switcher.click();
  await page.getByRole('switch', { name: 'Knowledge dreaming', checked: false }).waitFor();
  assert.equal(status.enabled, false);
  assert.equal(status.comparisons, 4, 'Turning dreaming off keeps the budget');
  const permissionCount = permissions;
  const doc = { id: file, revision, title: 'Lesson selection', type: 'decision', standing: 'accepted', path: 'decisions/selection.md', content: 'Every qualifying lesson is served.' };
  const history = [{ revision, maintenance: true, path: doc.path, actor: 'Knowledge maintenance', at: '2026-12-09T10:00:00Z' },
    { revision: prior, path: doc.path, actor: 'Owner', at: '2026-12-08T10:00:00Z' }];
  await page.route('**/api/v1/projects?*', route => reply(route, [project]));
  await page.route(`${api}/documents**`, route => reply(route, new URL(route.request().url()).pathname.endsWith(file)
    ? { revision, head: revision, document: doc, history, receipts: [], links: { outgoing: [], backlinks: [], unresolved: [] }, historyComplete: true }
    : { revision, documents: [doc], types: ['decision'], total: 1, nextOffset: null }));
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
