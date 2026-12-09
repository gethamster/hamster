import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
try {
  const project = { id: 'project-1', orgId: 'org-1', name: 'Foundry', canManageAccess: true };
  const page = await browser.newPage();
  const reply = (route, body) => route.fulfill({ json: body });
  await page.route('**/auth/session', route => reply(route, { user: { id: 'owner', name: 'Project owner' }, csrfToken: 'fixture',
    organizations: [{ id: project.orgId, name: 'Foundry', canManageOrganization: true }], projects: [project] }));
  const repair = { id: 'review', survivor: 'lesson', other: 'earlier', reviewedRevision: 'version', title: 'Use a versioned bucket for knowledge storage', reason: 'Both lessons describe the same storage repair.', undone: false };
  const status = { enabled: false, comparisons: 3, compared: 2, repaired: 1, modelCalls: 1, canChange: true, repairs: [repair] };
  await page.route('**/api/v1/projects/project-1/knowledge/maintenance', route => {
    if (route.request().method() === 'PUT') Object.assign(status, route.request().postDataJSON());
    return reply(route, status);
  });
  await page.route('**/knowledge/maintenance/review/undo', route => { repair.undone = true; return reply(route, { revision: 'restored' }); });
  await page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html?projectId=project-1#settings/projects/project-1/knowledge`);
  const control = page.getByRole('switch', { name: 'Maintain shared knowledge' });
  assert.equal(await control.isChecked(), false);
  await control.click();
  await page.getByRole('combobox', { name: 'Comparisons per review' }).waitFor();
  assert.ok(status.enabled);
  for (const width of [1280, 390]) {
    await page.setViewportSize({ width, height: 850 });
    for (const mode of ['light', 'dark']) {
      await page.evaluate(async choice => (await import('/src/appearance.mjs')).setAppearance(choice, window, document), mode);
      assert.ok(await control.isVisible());
      const open = page.getByRole('link', { name: repair.title });
      assert.equal(await open.getAttribute('href'), '/projects/project-1/knowledge/lesson');
      if (process.env.KNOWLEDGE_REPAIR_SCREENSHOT) {
        const path = process.env.KNOWLEDGE_REPAIR_SCREENSHOT.replace(/\.png$/, `-${width}-${mode}.png`);
        await page.screenshot({ path, animations: 'disabled' });
      }
    }
  }
  await page.getByRole('button', { name: 'Undo' }).click();
  await page.getByText('Undone', { exact: true }).waitFor();
  assert.ok(repair.undone);
  await control.click();
  await page.waitForFunction(() => !document.querySelector('[role="combobox"][aria-label="Comparisons per review"]'));
  assert.equal(status.enabled, false);
} finally {
  await browser.close();
  await server.close();
}
