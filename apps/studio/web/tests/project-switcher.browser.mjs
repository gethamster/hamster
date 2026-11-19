import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const context = await browser.newContext({ viewport: { width: 1440, height: 1100 } });
const page = await context.newPage();
context.setDefaultTimeout(10000);
const projects = ['Platform', 'Platform Operations', 'System'].map((name, index) => ({ id: `00000000-0000-4000-8000-00000000000${index}`, orgId: 'org-1', name, canReadGit: true, backendProjectId: `backend-${index}` }));
const summary = (project, index) => ({ id: `thread-${index}`, orgId: 'org-1', projectId: project.id, project: project.name, version: 1, runId: null, threadKind: 'work', parentThreadIds: [], title: `${project.name} work`, brief: '', summary: '', phase: 'discovery', revision: 0, stage: 'Working', state: 'Working', pinned: false, viewerId: 'owner', teamWork: { attention: { stage: 'Working', state: 'Working', waitingFor: null } }, lastMessage: null, discussions: [], records: { artifacts: [], prototypes: [] } });
const threads = projects.map(summary);
const reply = (route, value) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(value) });
await context.route('**/api/**', route => reply(route, []));
await context.route('**/auth/session', route => reply(route, { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects }));
await context.route(url => url.pathname === '/api/v1/projects', route => reply(route, projects));
await context.route('**/api/v1/intelligence/presentation**', route => reply(route, {}));
await context.route(url => url.pathname === '/api/v1/threads', route => reply(route, threads));
await context.route(url => url.pathname.startsWith('/api/v1/threads/'), route => {
  const thread = threads.find(item => route.request().url().endsWith(item.id));
  return reply(route, { ...thread, messages: [], members: [], permissions: {}, records: { artifacts: [], prototypes: [], releases: [], approvals: [] }, knowledgeProposals: [], acceptedKnowledge: [], conversationId: null });
});
await context.route('**/projects/*/knowledge/**', route => {
  const project = projects.find(item => route.request().url().includes(`/projects/${item.id}/`));
  return reply(route, { documents: [{ id: project.id, path: 'guidance/project.md', title: `${project.name} guidance`, type: 'guidance', standing: 'accepted', revision: project.id }] });
});
await context.route('**/projects/*/telemetry/**', route => {
  const url = new URL(route.request().url());
  const project = projects.find(item => url.pathname.includes(`/projects/${item.id}/`));
  return reply(route, { items: url.pathname.endsWith('/traces') ? [{
    trace_id: '1'.repeat(32), span_id: '2'.repeat(16), timestamp: new Date().toISOString(),
    operation: `${project.name} request`, service: 'fixture', status: 'ok', duration_ms: 10,
  }] : [] });
});
await context.route('**/projects/*/source', route => reply(route, { provider: 'github' }));
await context.route('**/projects/*/releases**', route => {
  const url = new URL(route.request().url());
  const project = projects.find(item => url.pathname.includes(`/projects/${item.id}/`));
  return reply(route, url.pathname.endsWith('/changes') ? { changes: [{
    id: `github:${project.id}`, provider: 'github', title: `${project.name} change`,
    repositoryId: '42', repository: 'example/studio', branch: 'fixture', baseBranch: 'main',
    headSha: 'a'.repeat(40), baseSha: 'b'.repeat(40), author: 'Owner', state: 'pending',
    blockers: [], canReview: true, canApprove: true, checks: [], files: [],
  }] } : { available: false, configuration: null, builds: [] });
});
const projectKey = 'studio.project:["owner","org-1"]';
const fixtureUrl = `${server.resolvedUrls.local[0]}tests/thread-list.html`;
const oldProject = projects[1];
const nextProject = projects[2];
const settle = tab => tab.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(resolve, 0)))));
async function choose(project) {
  await page.getByRole('combobox', { name: /^Project(?::|$)/ }).click();
  await page.getByRole('option', { name: project.name, exact: true }).click();
}
async function selected(tab, project, persisted = true) {
  await tab.waitForFunction(expected => {
    const trigger = document.querySelector('.nav-project button');
    return trigger?.getAttribute('title') === expected || trigger?.getAttribute('aria-label') === `Project: ${expected}`;
  }, project.name);
  if (persisted) assert.equal(await tab.evaluate(key => localStorage.getItem(key), projectKey), project.id);
}
async function threadList(tab, project) {
  await tab.getByRole('button', { name: new RegExp(`^${project.name} work`) }).waitFor();
  for (const other of projects.filter(item => item !== project)) {
    assert.equal(await tab.getByRole('button', { name: new RegExp(`^${other.name} work`) }).count(), 0);
  }
}
async function rail(name) {
  await page.getByRole('navigation', { name, exact: true }).getByRole('button', { name, exact: true }).click();
}
async function surface(tab, name, project) {
  if (name === 'Threads') return threadList(tab, project);
  if (name === 'Chief') return tab.getByRole('textbox', { name: 'Message Chief', exact: true }).waitFor();
  if (name === 'Knowledge') {
    await tab.getByRole('heading', { name, exact: true }).waitFor();
    await tab.getByText(`${project.name} guidance`, { exact: true }).waitFor();
  } else if (name === 'Signals') {
    await tab.getByRole('tablist', { name: 'Signals views' }).waitFor();
    await tab.getByRole('button', { name: `Open ${project.name} request`, exact: true }).waitFor();
  } else {
    await tab.getByRole('heading', { name: 'Releases', exact: true }).waitFor();
    await tab.getByRole('button', { name: new RegExp(project.name + ' change') }).waitFor();
  }
  const hash = new URL(tab.url()).hash;
  const params = new URLSearchParams(hash.startsWith('#releases?') ? hash.split('?')[1] : hash.slice(1));
  assert.equal(params.get('project'), project.id, `${name} route follows the project`);
}
async function preferenceRoundtrip() {
  const freshTab = await context.newPage();
  try {
    await freshTab.goto(fixtureUrl);
    await selected(freshTab, nextProject);
    await threadList(freshTab, nextProject);
  } finally {
    await freshTab.close();
  }
}
async function observeSelectionWrite(tab) {
  await tab.evaluate(key => {
    window.selectionWrite = null;
    const observe = event => {
      if (event.storageArea === localStorage && event.key === key) {
        window.removeEventListener('storage', observe);
        window.selectionWrite = event.newValue;
      }
    };
    window.addEventListener('storage', observe);
  }, projectKey);
}
try {
  await page.goto(fixtureUrl);
  await page.evaluate(({ key, id }) => localStorage.setItem(key, id), { key: projectKey, id: oldProject.id });
  await page.reload();
  await selected(page, oldProject);
  await threadList(page, oldProject);
  await choose(nextProject);
  await settle(page);
  await selected(page, nextProject);
  await threadList(page, nextProject);
  console.log('PASS Threads switches from Platform Operations to System with no other tab.');

  for (const [name, hash] of [
    ['Knowledge', `#knowledge&project=${oldProject.id}`],
    ['Signals', `#signals&view=traces&project=${oldProject.id}`],
    ['Releases', `#releases?project=${oldProject.id}`],
    ['Thread detail', '#thread=thread-1'],
  ]) {
    await choose(oldProject);
    await threadList(page, oldProject);
    const otherTab = await context.newPage();
    try {
      await otherTab.goto(`${fixtureUrl}${hash}`);
      await selected(otherTab, oldProject);
      if (name === 'Thread detail') {
        await otherTab.getByRole('combobox', { name: 'Message the thread', exact: true }).waitFor();
      } else {
        await surface(otherTab, name, oldProject);
      }
      const oldHash = new URL(otherTab.url()).hash;
      await page.bringToFront();
      await observeSelectionWrite(otherTab);
      await choose(nextProject);
      await otherTab.waitForFunction(id => window.selectionWrite === id, nextProject.id);
      await settle(otherTab);
      await settle(page);
      await selected(page, nextProject);
      await threadList(page, nextProject);
      await selected(otherTab, oldProject, false);
      assert.equal(new URL(otherTab.url()).hash, oldHash, `${name} keeps its own route`);
      if (name === 'Thread detail') {
        await otherTab.getByRole('heading', { name: `${oldProject.name} work`, exact: true }).waitFor();
        await otherTab.getByRole('combobox', { name: 'Message the thread', exact: true }).waitFor();
      } else {
        await surface(otherTab, name, oldProject);
      }
      console.log(`PASS Background ${name} retains its old project without reverting foreground Threads.`);
    } finally {
      await otherTab.close();
    }
  }

  assert.deepEqual(await page.locator('.desktop-navigation .nav-content > nav').evaluateAll(items => items.map(item => item.getAttribute('aria-label'))), ['Chief', 'Threads', 'Knowledge', 'Signals', 'Releases']);
  for (const name of ['Chief', 'Threads', 'Knowledge', 'Signals', 'Releases', 'Thread detail']) {
    await rail(name === 'Thread detail' ? 'Threads' : name);
    await choose(oldProject);
    await surface(page, name === 'Thread detail' ? 'Threads' : name, oldProject);
    if (name === 'Thread detail') {
      await page.getByRole('button', { name: /^Platform Operations work/ }).click();
      await page.waitForFunction(() => location.hash === '#thread=thread-1');
      await page.getByRole('combobox', { name: 'Message the thread', exact: true }).waitFor();
    }
    const chiefRead = name === 'Chief' ? page.waitForResponse(response => {
      const url = new URL(response.url());
      return url.pathname === '/api/v1/conversations' && url.searchParams.get('projectId') === nextProject.id;
    }) : null;
    await choose(nextProject);
    if (chiefRead) await chiefRead;
    await settle(page);
    await selected(page, nextProject);
    const activeSurface = name === 'Thread detail' ? 'Threads' : name;
    await surface(page, activeSurface, nextProject);
    if (name === 'Thread detail') assert.equal(new URLSearchParams(new URL(page.url()).hash.slice(1)).has('thread'), false);
    await preferenceRoundtrip();
    await page.reload();
    await selected(page, nextProject);
    await surface(page, activeSurface, nextProject);
    console.log(`PASS ${name} switching follows System and survives storage roundtrip and refresh.`);
  }
} finally {
  await browser.close();
  await server.close();
}
