import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });

const baseProjects = [
  { id: '00000000-0000-4000-8000-000000000001', orgId: 'org-1', name: 'The Burn', canReadGit: true, backendProjectId: 'backend-1' },
  { id: '00000000-0000-4000-8000-000000000002', orgId: 'org-1', name: 'Platform', canReadGit: true, backendProjectId: 'backend-2' },
];
const projectKey = 'studio.project:["owner","org-1"]';
const fixtureUrl = `${server.resolvedUrls.local[0]}tests/thread-list.html`;

async function mount({ canManageOrganization, viewport = { width: 1280, height: 800 } }) {
  const projects = baseProjects.map(project => ({ ...project }));
  const threads = projects.map((project, index) => ({
    id: `thread-${index}`, orgId: 'org-1', projectId: project.id, project: project.name,
    version: 1, runId: null, title: `${project.name} work`, brief: '', summary: '',
    phase: 'discovery', revision: 0, stage: 'Working', state: 'Working', pinned: false,
    viewerId: 'owner', teamWork: { attention: { stage: 'Working', state: 'Working', waitingFor: null } },
    lastMessage: null, discussions: [], records: { artifacts: [], prototypes: [] },
  }));
  const adminProjectRequests = [];
  const context = await browser.newContext({ viewport });
  const page = await context.newPage();
  context.setDefaultTimeout(10000);
  const reply = (route, value, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(value) });
  await context.route('**/api/**', route => reply(route, []));
  await context.route('**/auth/session', route => reply(route, {
    user: { id: 'owner', name: 'Owner' },
    csrfToken: 'fixture',
    organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization }],
    projects,
  }));
  await context.route(url => url.pathname === '/api/v1/projects', route => reply(route, projects));
  await context.route('**/api/v1/intelligence/presentation**', route => reply(route, {}));
  await context.route(url => url.pathname === '/api/v1/threads', route => reply(route, threads));
  await context.route('**/api/v1/admin/organizations/org-1/projects', route => {
    const method = route.request().method();
    const body = method === 'POST' ? route.request().postDataJSON() : null;
    adminProjectRequests.push({ method, body });
    if (method === 'POST') {
      if (body?.name === 'Existing') {
        return reply(route, { error: 'A project with that name already exists.' }, 409);
      }
      const created = {
        id: '00000000-0000-4000-8000-000000000003',
        orgId: 'org-1',
        name: body.name,
        canReadGit: true,
        backendProjectId: 'backend-3',
      };
      projects.push(created);
      threads.push({
        id: 'thread-created', orgId: 'org-1', projectId: created.id, project: created.name,
        version: 1, runId: null, title: `${created.name} kickoff`, brief: '', summary: '',
        phase: 'discovery', revision: 0, stage: 'Working', state: 'Working', pinned: false,
        viewerId: 'owner', teamWork: { attention: { stage: 'Working', state: 'Working', waitingFor: null } },
        lastMessage: null, discussions: [], records: { artifacts: [], prototypes: [] },
      });
      return reply(route, created, 201);
    }
    return reply(route, projects);
  });
  await page.goto(`${fixtureUrl}#threads`);
  await page.getByRole('button', { name: /^The Burn work/ }).waitFor();
  return { context, page, adminProjectRequests };
}

try {
  // 1. Non-admin member cannot see "New project" in the sidebar dropdown.
  {
    const { context, page, adminProjectRequests } = await mount({ canManageOrganization: false });
    try {
      assert.equal(adminProjectRequests.length, 0, 'no extra project-create requests on page load');
      await page.getByRole('combobox', { name: /^Project(?::|$)/ }).click();
      await page.getByRole('option', { name: 'The Burn', exact: true }).waitFor();
      assert.equal(await page.getByRole('option', { name: 'New project', exact: true }).count(), 0);
      console.log('PASS Non-admin member does not see "New project" in sidebar dropdown.');
    } finally {
      await context.close();
    }
  }

  // 2. Admin flow: keyboard open, autofocus, Esc cancel, inline validation, server error, Enter create, switch to new project.
  {
    const { context, page, adminProjectRequests } = await mount({ canManageOrganization: true });
    try {
      assert.equal(adminProjectRequests.length, 0, 'no extra project-create requests on page load');
      const picker = page.getByRole('combobox', { name: /^Project(?::|$)/ });
      await picker.click();
      await page.getByRole('option', { name: 'The Burn', exact: true }).waitFor();
      const options = await page.getByRole('option').allTextContents();
      assert.deepEqual(options, ['The Burn', 'Platform', 'New project']);

      // Keyboard navigation to "New project" and Enter opens the modal with Name autofocused.
      await page.keyboard.press('End');
      await page.keyboard.press('Enter');
      const dialog = page.getByRole('dialog', { name: 'New project' });
      await dialog.waitFor();
      const input = dialog.getByLabel('Name');
      await page.waitForFunction(() => document.activeElement?.getAttribute('name') === 'name');

      // Escape cancels without changing selected project.
      await page.keyboard.press('Escape');
      await dialog.waitFor({ state: 'hidden' });
      assert.equal(await page.locator('.nav-project button').getAttribute('title'), 'The Burn');

      // Re-open, submit empty/whitespace -> inline validation error, no API call.
      await picker.click();
      await page.getByRole('option', { name: 'New project', exact: true }).click();
      await dialog.waitFor();
      await input.fill('   ');
      await page.keyboard.press('Enter');
      const alert = dialog.getByRole('alert');
      assert.equal(await alert.textContent(), 'Enter a project name.');
      assert.equal(await input.getAttribute('aria-invalid'), 'true');
      assert.equal(adminProjectRequests.length, 0);

      // Typing clears validation error; server 409 shows inline server error and keeps modal open.
      await input.fill('Existing');
      assert.equal(await alert.count(), 0);
      await page.keyboard.press('Enter');
      await alert.waitFor();
      assert.equal(await alert.textContent(), 'A project with that name already exists.');
      assert.equal(await input.inputValue(), 'Existing');

      // Create a new project with Enter -> closes modal and switches to the new project.
      await input.fill('Phoenix');
      await page.keyboard.press('Enter');
      await dialog.waitFor({ state: 'hidden' });
      await page.waitForFunction(() => document.querySelector('.nav-project button')?.getAttribute('title') === 'Phoenix');
      assert.equal(await page.evaluate(key => localStorage.getItem(key), projectKey), '00000000-0000-4000-8000-000000000003');
      await page.getByRole('button', { name: /^Phoenix kickoff/ }).waitFor();
      assert.deepEqual(adminProjectRequests.map(r => r.body?.name), ['Existing', 'Phoenix']);
      console.log('PASS Admin opens dropdown, validates, handles server error, creates project, and lands in it.');
    } finally {
      await context.close();
    }
  }

  // 3. Phone (390px) & dark mode: drawer closes and modal fits with no horizontal overflow.
  {
    const { context, page } = await mount({ canManageOrganization: true, viewport: { width: 390, height: 844 } });
    try {
      await page.evaluate(() => document.documentElement.classList.add('dark'));
      await page.getByRole('button', { name: 'Open navigation' }).click();
      await page.getByRole('combobox', { name: /^Project(?::|$)/ }).click();
      await page.getByRole('option', { name: 'New project', exact: true }).click();
      const dialog = page.getByRole('dialog', { name: 'New project' });
      await dialog.waitFor();
      await page.waitForFunction(() => document.activeElement?.getAttribute('name') === 'name');
      const box = await dialog.boundingBox();
      assert.ok(box && box.x >= 0 && box.x + box.width <= 390, `modal fits within 390px phone viewport (got ${JSON.stringify(box)})`);
      await dialog.getByRole('button', { name: 'Cancel', exact: true }).click();
      await dialog.waitFor({ state: 'hidden' });
      console.log('PASS Phone 390px and dark mode modal layout and Cancel work cleanly.');
    } finally {
      await context.close();
    }
  }
} finally {
  await browser.close();
  await server.close();
}
