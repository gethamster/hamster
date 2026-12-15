import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const name = 'eyaltoledano/claude-task-master';
const routes = { issues: 'open', comments: 'push', pulls: 'open', reviews: 'push', failures: 'open', bugsOnly: false };
const reply = (route, json) => route.fulfill({ json });
try {
  for (const canManage of [true, false]) {
    const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
    page.setDefaultTimeout(15000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.route('**/auth/session', route => reply(route, {
      user: { id: 'user-1', name: 'Member' }, csrfToken: 'fixture', organizations: [{ id: 'org-1', name: 'Team' }],
      projects: [{ id: 'project-1', orgId: 'org-1', name: 'First project', telemetryConfigured: true, canManageAccess: canManage }],
    }));
    await page.route('**/api/**', route => reply(route, []));
    await page.route('**/telemetry**', route => reply(route, { items: [], endpoint: 'https://otel.example.test', grpc_endpoint: 'https://grpc.example.test' }));
    await page.route('**/telemetry/handoff', route => reply(route, { on: false, canManage }));
    let repo = { name, repositoryId: '9', enabled: false, paused: false, routes };
    const writes = [];
    await page.route('**/telemetry/github', route => {
      if (route.request().method() === 'PUT') {
        const body = route.request().postDataJSON();
        writes.push(body);
        repo = { ...repo, ...body };
      }
      return reply(route, { canManage, repositories: [repo, { name: 'org/paused', repositoryId: '10', enabled: true, paused: true, routes }] });
    });
    await page.goto(`${server.resolvedUrls.local[0]}tests/project-variables.html`);
    await page.getByRole('button', { name: 'Telemetry', exact: true }).click();
    const section = page.getByRole('region', { name: 'GitHub intake', exact: true });
    await section.getByText('Paused. Reconnect this repository in Source.').waitFor();
    const toggle = section.getByRole('switch', { name: `GitHub intake for ${name}` });
    const routing = section.getByRole('button', { name: `Routing for ${name}` });
    const picker = section.getByRole('combobox', { name: 'Reviews' });
    if (!canManage) {
      assert.equal(await toggle.count(), 0);
      await routing.click();
      assert(await picker.isDisabled());
      assert.deepEqual(writes, []);
    } else {
      assert.equal(await toggle.isChecked(), false);
      await routing.click();
      await picker.click();
      await page.getByRole('option', { name: 'Open or update' }).click();
      await section.getByRole('switch', { name: 'Only issues labeled bug' }).click();
      for (const [width, dark] of [[1280, false], [1280, true], [390, false], [390, true]]) {
        await page.setViewportSize({ width, height: 1000 });
        await page.evaluate(dark => document.documentElement.classList.toggle('dark', dark), dark);
        await section.scrollIntoViewIfNeeded();
        assert(await section.evaluate(el => el.scrollWidth <= el.clientWidth));
        if (process.env.GITHUB_INTAKE_SCREENSHOTS) await section.screenshot({
          path: `${process.env.GITHUB_INTAKE_SCREENSHOTS}/intake-${width}-${dark}.png`, animations: 'disabled',
        });
      }
      await section.getByRole('button', { name: 'Save', exact: true }).click();
      await picker.waitFor({ state: 'hidden' });
      await toggle.click();
      await section.getByText('On', { exact: true }).waitFor();
      await toggle.click();
      await section.getByText('Off', { exact: true }).waitFor();
      assert.deepEqual(writes, [false, true, false].map(enabled => ({
        repositoryId: '9', enabled, routes: { ...routes, reviews: 'open', bugsOnly: true },
      })));
    }
    assert.deepEqual(errors, []);
    await page.close();
  }
} finally {
  await browser.close();
  await server.close();
}
