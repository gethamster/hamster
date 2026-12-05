import assert from 'node:assert/strict';
import http from 'node:http';
import { readFile, stat } from 'node:fs/promises';
import { extname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { threadSnapshot } from './thread-activity-fixture.mjs';

const webRoot = fileURLToPath(new URL('..', import.meta.url));
const distDir = join(webRoot, 'dist');
const screenshotDir = process.env.SCREENSHOT_DIR || '';

function trackErrors(page) {
  const pageErrors = [];
  const consoleErrors = [];
  page.on('pageerror', error => pageErrors.push(String(error)));
  page.on('console', message => {
    if (message.type() === 'error') consoleErrors.push(message.text());
  });
  return {
    assertClean(label) {
      assert.deepEqual(pageErrors, [], `${label}: expected 0 page errors`);
      assert.deepEqual(consoleErrors, [], `${label}: expected 0 console errors`);
    },
  };
}

const orgId = '11111111-1111-4111-8111-111111111111';
const projectId = '22222222-2222-4222-8222-222222222222';
const threadId = 'b557ede5-c808-45e7-8295-1eaf54dfa895';
const docId = '55555555-5555-4555-8555-555555555555';
const at = '2026-12-05T06:00:00.000Z';

const session = {
  user: { id: 'owner', name: 'Edwin Chow', email: 'edwin@example.com' },
  csrfToken: 'fixture',
  organizations: [{ id: orgId, name: 'Hamster', role: 'owner', canManageOrganization: true }],
  projects: [{ id: projectId, orgId, name: 'System', archived: false, canReadGit: true, telemetryConfigured: true }],
  canManageInstance: true,
};

const threadDetail = {
  ...threadSnapshot({ kind: 'active', reason: 'running', version: 1 }),
  id: threadId,
  orgId,
  projectId,
  project: 'System',
  title: 'Consistent single loading indicator when opening a thread',
  creatorId: 'owner',
  creator: 'Edwin Chow',
  updatedAt: at,
  createdAt: at,
  members: [{ id: 'owner', name: 'Edwin Chow', role: 'owner' }],
  messages: [{ id: 'm1', authorId: 'owner', author: 'Edwin Chow', text: 'Opening a thread should show one steady loading indicator.', at }],
};

const mime = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.json': 'application/json; charset=utf-8',
};

function gate() {
  let release;
  const promise = new Promise(resolve => { release = resolve; });
  return { promise, release };
}

async function measureLoader(page) {
  await page.waitForSelector('.animate-pulse svg', { timeout: 5000 });
  await page.waitForTimeout(50);
  return page.evaluate(() => {
    const marks = Array.from(document.querySelectorAll('.animate-pulse svg'));
    assertVisibleCount: {
      // Only one loading indicator mark should be rendered.
    }
    const mark = marks[0];
    const rect = mark.getBoundingClientRect();
    let bg = null;
    let el = mark.parentElement;
    while (el) {
      const color = getComputedStyle(el).backgroundColor;
      if (color && color !== 'rgba(0, 0, 0, 0)' && color !== 'transparent') {
        bg = color;
        break;
      }
      el = el.parentElement;
    }
    return {
      count: marks.length,
      cx: Math.round((rect.left + rect.width / 2) * 10) / 10,
      cy: Math.round((rect.top + rect.height / 2) * 10) / 10,
      bg,
    };
  });
}

async function verifyDirectLoad(browser, baseUrl, { name, path, colorScheme, viewport, collapsed = false }) {
  const authGate = gate();
  const threadGate = gate();
  const chunkGate = gate();

  const context = await browser.newContext({ viewport, colorScheme });
  if (collapsed) {
    await context.addInitScript(() => {
      window.localStorage.setItem('studio-sidebar', 'collapsed');
    });
  }
  const page = await context.newPage();
  const errors = trackErrors(page);

  // Register generic fallback first (Playwright routes match LIFO).
  await page.route('**/api/v1/**', route => {
    const u = route.request().url();
    if (u.includes('/pins')) return route.fulfill({ status: 200, contentType: 'application/json', body: '[]' });
    if (u.includes('/agent-connections')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ mcpUrl: null, connections: [], browserOnlyOrgIds: [] }) });
    if (u.includes('/intelligence')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ inputs: [] }) });
    if (u.includes('/model-settings') || u.includes('/models')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ providers: [{ id: 'p1', configured: true }], effective: { modelId: 'm1' } }) });
    return route.fulfill({ status: 200, contentType: 'application/json', body: '{}' });
  });
  await page.route('**/auth/session', async route => {
    await authGate.promise;
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(session) });
  });
  await page.route('**/api/v1/threads?*', route =>
    route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ items: [], nextCursor: null }) }),
  );
  await page.route('**/api/v1/threads', route =>
    route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify([]) }),
  );
  await page.route(`**/api/v1/threads/${threadId}`, async route => {
    await threadGate.promise;
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(threadDetail) });
  });
  await page.route('**/assets/ThreadDetail-*.js', async route => {
    await chunkGate.promise;
    await route.continue();
  });

  await page.goto(`${baseUrl}${path}`, { waitUntil: 'domcontentloaded' });
  const phase1 = await measureLoader(page);

  authGate.release();
  await page.waitForSelector('.workspace-nav:not([aria-hidden="true"])', { timeout: 5000 });
  const phase2 = await measureLoader(page);

  threadGate.release();
  await page.waitForTimeout(80);
  const phase3 = await measureLoader(page);

  chunkGate.release();
  await page.waitForSelector('text=Consistent single loading indicator when opening a thread', { timeout: 5000 });
  if (screenshotDir && name === 'dark hash thread URL (expanded sidebar)') {
    await page.screenshot({ path: join(screenshotDir, 'prod-direct-thread-open.png') });
  }
  errors.assertClean(name);

  assert.equal(phase1.count, 1, `${name}: phase1 loader count`);
  assert.equal(phase2.count, 1, `${name}: phase2 loader count`);
  assert.equal(phase3.count, 1, `${name}: phase3 loader count`);
  assert.equal(phase2.cx, phase1.cx, `${name}: horizontal position jumped (${phase1.cx} -> ${phase2.cx})`);
  assert.equal(phase2.cy, phase1.cy, `${name}: vertical position jumped (${phase1.cy} -> ${phase2.cy})`);
  assert.equal(phase2.bg, phase1.bg, `${name}: background changed (${phase1.bg} -> ${phase2.bg})`);
  assert.equal(phase3.cx, phase1.cx, `${name}: chunk phase horizontal position jumped (${phase1.cx} -> ${phase3.cx})`);
  assert.equal(phase3.cy, phase1.cy, `${name}: chunk phase vertical position jumped (${phase1.cy} -> ${phase3.cy})`);
  assert.equal(phase3.bg, phase1.bg, `${name}: chunk phase background changed (${phase1.bg} -> ${phase3.bg})`);

  await context.close();
}

async function verifyInAppNavigation(browser, baseUrl) {
  const threadGate = gate();
  const context = await browser.newContext({ viewport: { width: 1280, height: 800 }, colorScheme: 'dark' });
  const page = await context.newPage();
  const errors = trackErrors(page);

  await page.route('**/api/v1/**', route => {
    const u = route.request().url();
    if (u.includes('/pins')) return route.fulfill({ status: 200, contentType: 'application/json', body: '[]' });
    if (u.includes('/agent-connections')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ mcpUrl: null, connections: [], browserOnlyOrgIds: [] }) });
    if (u.includes('/intelligence')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ inputs: [] }) });
    if (u.includes('/model-settings') || u.includes('/models')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ providers: [{ id: 'p1', configured: true }], effective: { modelId: 'm1' } }) });
    return route.fulfill({ status: 200, contentType: 'application/json', body: '{}' });
  });
  await page.route('**/auth/session', route =>
    route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(session) }),
  );
  await page.route('**/api/v1/threads?*', route =>
    route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify([{ ...threadDetail, lastMessage: null }]) }),
  );
  await page.route('**/api/v1/threads', route =>
    route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify([{ ...threadDetail, lastMessage: null }]) }),
  );
  await page.route(`**/api/v1/threads/${threadId}`, async route => {
    await threadGate.promise;
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(threadDetail) });
  });

  await page.goto(`${baseUrl}/`, { waitUntil: 'domcontentloaded' });
  await page.getByText('Consistent single loading indicator when opening a thread').click();
  const loading = await measureLoader(page);
  assert.equal(loading.count, 1, 'in-app navigation: single loader');
  assert.equal(loading.cx, 749, 'in-app navigation: centered inside page-shell');

  threadGate.release();
  await page.waitForSelector('text=Opening a thread should show one steady loading indicator.', { timeout: 5000 });
  if (screenshotDir) {
    await page.screenshot({ path: join(screenshotDir, 'prod-list-to-thread-nav.png') });
  }
  errors.assertClean('in-app navigation');
  await context.close();
}

async function verifyStandaloneDocument(browser, baseUrl) {
  const authGate = gate();
  const chunkGate = gate();
  const docGate = gate();
  const context = await browser.newContext({ viewport: { width: 1280, height: 800 }, colorScheme: 'dark' });
  const page = await context.newPage();
  const errors = trackErrors(page);

  await page.route('**/auth/session', async route => {
    await authGate.promise;
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(session) });
  });
  await page.route('**/assets/SharedDocument-*.js', async route => {
    await chunkGate.promise;
    await route.continue();
  });
  await page.route(`**/api/v1/artifacts/${docId}`, async route => {
    await docGate.promise;
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        title: 'Architecture decision',
        documentId: docId,
        content: '# Architecture decision\n\nOne steady loading indicator across standalone routes.',
        path: 'decisions/loading.md',
        knowledgeRevision: '1234567890abcdef',
        permissions: { read: true },
      }),
    });
  });

  await page.goto(`${baseUrl}/#document=${docId}`, { waitUntil: 'domcontentloaded' });
  const phase1 = await measureLoader(page);

  authGate.release();
  await page.waitForTimeout(80);
  const phase2 = await measureLoader(page);

  chunkGate.release();
  await page.waitForSelector('.artifact-document', { timeout: 5000 });
  const phase3 = await measureLoader(page);

  docGate.release();
  await page.waitForSelector('text=One steady loading indicator across standalone routes.', { timeout: 5000 });
  errors.assertClean('standalone #document');

  for (const [label, phase] of [['chunk', phase2], ['fetch', phase3]]) {
    assert.equal(phase.count, 1, `standalone #document (${label}): single loader`);
    assert.equal(phase.cx, phase1.cx, `standalone #document (${label}): cx jumped (${phase1.cx} -> ${phase.cx})`);
    assert.equal(phase.cy, phase1.cy, `standalone #document (${label}): cy jumped (${phase1.cy} -> ${phase.cy})`);
    assert.equal(phase.bg, phase1.bg, `standalone #document (${label}): bg changed (${phase1.bg} -> ${phase.bg})`);
  }
  await context.close();
}

async function verifyKnowledgeDeepLink(browser, baseUrl) {
  const authGate = gate();
  const listGate = gate();
  const docGate = gate();
  const context = await browser.newContext({ viewport: { width: 1280, height: 800 }, colorScheme: 'dark' });
  const page = await context.newPage();
  const errors = trackErrors(page);

  await page.route('**/api/v1/**', route => {
    const u = route.request().url();
    if (u.includes('/api/v1/projects') && !u.includes('/knowledge/')) {
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(session.projects) });
    }
    if (u.includes('/pins')) return route.fulfill({ status: 200, contentType: 'application/json', body: '[]' });
    if (u.includes('/agent-connections')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ mcpUrl: null, connections: [], browserOnlyOrgIds: [] }) });
    if (u.includes('/intelligence')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ inputs: [] }) });
    if (u.includes('/model-settings') || u.includes('/models')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ providers: [{ id: 'p1', configured: true }], effective: { modelId: 'm1' } }) });
    return route.fulfill({ status: 200, contentType: 'application/json', body: '{}' });
  });
  await page.route('**/auth/session', async route => {
    await authGate.promise;
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(session) });
  });
  await page.route('**/knowledge/documents*', async route => {
    await listGate.promise;
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        revision: 'rev1',
        documents: [{ id: docId, path: 'decisions/loading.md', revision: 'rev1', title: 'Steady loading indicator', type: 'decision', standing: 'accepted', status: 'accepted', excerpt: 'One steady indicator.', updatedAt: at }],
        nextOffset: null,
        total: 1,
      }),
    });
  });
  await page.route(`**/knowledge/documents/${docId}*`, async route => {
    await docGate.promise;
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        revision: 'rev1',
        head: 'rev1',
        canDecide: true,
        canEdit: true,
        document: { id: docId, path: 'decisions/loading.md', revision: 'rev1', title: 'Steady loading indicator', type: 'decision', standing: 'accepted', status: 'accepted', content: '# Steady loading indicator\n\nNo split-pane double spinner.', updatedAt: at },
        history: [],
        receipts: [],
        links: { outgoing: [], backlinks: [], unresolved: [] },
        sharedWith: [],
      }),
    });
  });

  await page.goto(`${baseUrl}/projects/${projectId}/knowledge/${docId}`, { waitUntil: 'domcontentloaded' });
  const phase1 = await measureLoader(page);

  authGate.release();
  await page.waitForSelector('.workspace-nav:not([aria-hidden="true"])', { timeout: 5000 });
  await page.waitForTimeout(120);
  const phase2 = await measureLoader(page);

  listGate.release();
  docGate.release();
  await page.waitForSelector('text=No split-pane double spinner.', { timeout: 5000 });
  errors.assertClean('knowledge deep-link');

  assert.equal(phase1.count, 1, 'knowledge deep-link (auth): single loader');
  assert.equal(phase2.count, 1, 'knowledge deep-link (fetch): single loader (no split-pane double spinner)');
  assert.equal(phase2.cx, phase1.cx, `knowledge deep-link: cx jumped (${phase1.cx} -> ${phase2.cx})`);
  assert.equal(phase2.cy, phase1.cy, `knowledge deep-link: cy jumped (${phase1.cy} -> ${phase2.cy})`);
  assert.equal(phase2.bg, phase1.bg, `knowledge deep-link: bg changed (${phase1.bg} -> ${phase2.bg})`);
  await context.close();
}

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, 'http://127.0.0.1');
  const p = url.pathname;
  if (p.startsWith('/api/') || p.startsWith('/auth/')) {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end('{}');
    return;
  }
  let filePath = join(distDir, p === '/' ? 'index.html' : p);
  try {
    const s = await stat(filePath);
    if (s.isDirectory()) filePath = join(filePath, 'index.html');
  } catch {
    filePath = join(distDir, 'index.html');
  }
  const data = await readFile(filePath);
  res.writeHead(200, { 'Content-Type': mime[extname(filePath)] || 'application/octet-stream' });
  res.end(data);
});

await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const { port } = server.address();
const baseUrl = `http://127.0.0.1:${port}`;
const browser = await chromium.launch();

try {
  await verifyDirectLoad(browser, baseUrl, {
    name: 'dark hash thread URL (expanded sidebar)',
    path: `/#thread=${threadId}`,
    colorScheme: 'dark',
    viewport: { width: 1280, height: 800 },
  });
  await verifyDirectLoad(browser, baseUrl, {
    name: 'light canonical thread URL (expanded sidebar)',
    path: `/threads/${threadId}`,
    colorScheme: 'light',
    viewport: { width: 1280, height: 800 },
  });
  await verifyDirectLoad(browser, baseUrl, {
    name: 'dark hash thread URL (collapsed sidebar)',
    path: `/#thread=${threadId}`,
    colorScheme: 'dark',
    viewport: { width: 1280, height: 800 },
    collapsed: true,
  });
  await verifyDirectLoad(browser, baseUrl, {
    name: 'dark mobile thread URL',
    path: `/#thread=${threadId}`,
    colorScheme: 'dark',
    viewport: { width: 390, height: 844 },
  });
  await verifyInAppNavigation(browser, baseUrl);
  await verifyStandaloneDocument(browser, baseUrl);
  await verifyKnowledgeDeepLink(browser, baseUrl);
  console.log('thread-loading-transition browser test passed');
} finally {
  await browser.close();
  server.close();
}
