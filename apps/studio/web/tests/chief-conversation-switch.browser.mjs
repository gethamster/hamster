// Built-bundle Playwright verification for Chief conversation switching UX:
// 1. Uncached conversation switch shows subtle loading skeleton (no blank flash, no composer jump).
// 2. Cached conversation switch renders immediately (stale-while-revalidate) while revalidating in background.
// 3. Rapid switching guards against stale out-of-order responses and isolates composer drafts & streams.
// 4. useChiefConversations caches sidebar/Cmd+K history via TanStack Query and invalidates on send.
// 5. Zero console errors and zero page errors across light, dark, and 390px viewports.
import assert from 'node:assert/strict';
import http from 'node:http';
import { readFile, stat } from 'node:fs/promises';
import { extname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';

const webRoot = fileURLToPath(new URL('..', import.meta.url));
const distDir = join(webRoot, 'dist');
const screenshotDir = process.env.SCREENSHOT_DIR || '';

const ORG_ID = '11111111-1111-4111-8111-111111111111';
const PROJECT_ID = '22222222-2222-4222-8222-222222222222';
const CONV_A = 'aaaa1111-1111-4111-8111-111111111111';
const CONV_B = 'bbbb2222-2222-4222-8222-222222222222';
const CONV_C = 'cccc3333-3333-4333-8333-333333333333';

const session = {
  user: { id: 'edwin', name: 'Edwin Chow', email: 'edwin@tryhamster.com' },
  csrfToken: 'fixture',
  organizations: [{ id: ORG_ID, name: 'Hamster', role: 'owner', canManageOrganization: true }],
  projects: [{ id: PROJECT_ID, orgId: ORG_ID, name: 'oss-system', archived: false, canReadGit: true, telemetryConfigured: true }],
  canManageInstance: true,
};

const now = '2026-12-09T03:30:00.000Z';

function makeConversations() {
  return new Map([
    [CONV_A, {
      id: CONV_A,
      orgId: ORG_ID,
      projectId: PROJECT_ID,
      scope: 'personal',
      title: 'Release readiness check',
      startedBy: 'studio',
      client: null,
      createdAt: now,
      firstAsk: 'Check release readiness for Studio',
      produced: [],
      waiting: 0,
      endedQuestions: 0,
      state: 'active',
      agentSessionId: null,
      events: [
        { type: 'message.received', meta: { id: 'a-1', at: now }, data: { sequence: 1, turnId: 'ta-1', message: 'Check release readiness for Studio' } },
        { type: 'message.completed', meta: { id: 'a-2', at: now }, data: { sequence: 1, turnId: 'ta-1', stepIndex: 0, message: 'All Studio release checks are green and ready.' } },
      ],
      pendingMessages: [],
    }],
    [CONV_B, {
      id: CONV_B,
      orgId: ORG_ID,
      projectId: PROJECT_ID,
      scope: 'personal',
      title: 'Telemetry latency investigation',
      startedBy: 'studio',
      client: null,
      createdAt: new Date(Date.now() - 130 * 60_000).toISOString(),
      firstAsk: 'Why did p95 latency spike?',
      produced: [],
      waiting: 0,
      endedQuestions: 0,
      state: 'active',
      agentSessionId: null,
      events: [
        { type: 'message.received', meta: { id: 'b-1', at: now }, data: { sequence: 1, turnId: 'tb-1', message: 'Why did p95 latency spike?' } },
        { type: 'message.completed', meta: { id: 'b-2', at: now }, data: { sequence: 1, turnId: 'tb-1', stepIndex: 0, message: 'The spike came from an unindexed background sweep.' } },
      ],
      pendingMessages: [],
    }],
    [CONV_C, {
      id: CONV_C,
      orgId: ORG_ID,
      projectId: PROJECT_ID,
      scope: 'personal',
      title: 'Draft onboarding checklist',
      startedBy: 'studio',
      client: null,
      createdAt: now,
      firstAsk: 'Draft the self-hosted onboarding checklist',
      produced: [],
      waiting: 0,
      endedQuestions: 0,
      state: 'active',
      agentSessionId: null,
      events: [
        { type: 'message.received', meta: { id: 'c-1', at: now }, data: { sequence: 1, turnId: 'tc-1', message: 'Draft the self-hosted onboarding checklist' } },
        { type: 'message.completed', meta: { id: 'c-2', at: now }, data: { sequence: 1, turnId: 'tc-1', stepIndex: 0, message: 'Here is the 4-step self-hosted checklist.' } },
      ],
      pendingMessages: [],
    }],
  ]);
}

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

// Serve the production dist/ bundle over a local HTTP server.
const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, 'http://127.0.0.1');
  const rel = url.pathname === '/' ? '/index.html' : url.pathname;
  const target = join(distDir, rel);
  try {
    const info = await stat(target);
    if (info.isFile()) {
      res.statusCode = 200;
      res.setHeader('Content-Type', mime[extname(target)] || 'application/octet-stream');
      res.end(await readFile(target));
      return;
    }
  } catch {
    // Fall back to index.html for SPA routes.
  }
  res.statusCode = 200;
  res.setHeader('Content-Type', 'text/html; charset=utf-8');
  res.end(await readFile(join(distDir, 'index.html')));
});

await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const { port } = server.address();
const baseUrl = `http://127.0.0.1:${port}`;

const browser = await chromium.launch({
  ...(process.env.CHROME_EXECUTABLE ? { executablePath: process.env.CHROME_EXECUTABLE }
    : process.platform === 'darwin' ? { executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' } : {}),
  headless: true,
});

async function runScenario({ label, colorScheme, viewport, capturePrefix }) {
  const conversations = makeConversations();
  let listFetchCount = 0;
  const gates = new Map();

  const context = await browser.newContext({ viewport, colorScheme });
  const page = await context.newPage();
  const errors = trackErrors(page);

  await page.route('**/api/v1/**', route => {
    const u = route.request().url();
    if (u.includes('/pins')) return route.fulfill({ status: 200, contentType: 'application/json', body: '[]' });
    if (u.includes('/agent-connections')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ mcpUrl: null, connections: [], browserOnlyOrgIds: [] }) });
    if (u.includes('/intelligence')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ inputs: [], records: [] }) });
    if (u.includes('/outbound-connections')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ requests: [] }) });
    if (u.includes('/ended-questions')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ endedQuestions: [] }) });
    if (u.includes('/model-settings') || u.includes('/models')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ providers: [{ id: 'p1', configured: true }], effective: { modelId: 'm1' } }) });
    if (u.includes('/threads')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ items: [], nextCursor: null }) });
    if (u.includes('/knowledge/')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ documents: [{ id: 'doc-untitled', title: '', path: 'docs/onboarding.md', type: 'spec' }] }) });
    if (u.includes('/releases/changes')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ changes: [] }) });
    return route.fulfill({ status: 200, contentType: 'application/json', body: '{}' });
  });

  await page.route('**/auth/session', route =>
    route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(session) }),
  );

  await page.route('**/api/v1/conversations?*', route => {
    listFetchCount += 1;
    const list = [...conversations.values()].map(({ events: _e, pendingMessages: _p, agentSessionId: _s, ...summary }) => summary);
    return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(list) });
  });

  await page.route(/\/api\/v1\/conversations\/[^/?]+$/, async route => {
    if (route.request().method() !== 'GET') return route.continue();
    const id = decodeURIComponent(route.request().url().split('/conversations/')[1]);
    const g = gates.get(id);
    if (g) await g.promise;
    const found = conversations.get(id);
    if (!found) return route.fulfill({ status: 404, contentType: 'application/json', body: JSON.stringify({ error: 'Conversation not found.' }) });
    return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(found) });
  });

  await page.route(/\/api\/v1\/conversations\/[^/]+\/messages$/, async route => {
    const id = decodeURIComponent(route.request().url().split('/conversations/')[1].split('/messages')[0]);
    const post = route.request().postDataJSON();
    const found = conversations.get(id);
    const deliveryId = `edwin:${post.operationId}`;
    if (found) {
      found.events.push(
        { type: 'message.received', meta: { id: `m-${post.operationId}`, at: now, deliveryIds: [deliveryId] }, data: { sequence: 2, turnId: 't-new', message: post.text } },
        { type: 'message.completed', meta: { id: `r-${post.operationId}`, at: now }, data: { sequence: 2, turnId: 't-new', stepIndex: 0, message: 'Acknowledged follow-up.' } },
      );
    }
    return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ conversationId: id, operationId: post.operationId, deliveryId, state: 'complete', result: { agentSessionId: null } }) });
  });

  await page.route(/\/api\/v1\/conversations\/[^/]+\/stream/, route =>
    route.fulfill({ status: 200, contentType: 'application/x-ndjson', body: '' }),
  );

  // 1. Open Conversation A directly.
  await page.goto(`${baseUrl}/#system&conversation=${CONV_A}`, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('text=All Studio release checks are green and ready.', { timeout: 10000 });
  const initialListFetches = listFetchCount;
  assert.ok(initialListFetches >= 1, `${label}: expected initial conversation list fetch`);

  // Type a draft in Conversation A so we can verify draft isolation across switches.
  const composer = page.locator('#system-message');
  await composer.fill('Draft saved for conversation A');

  // 2. Switch to uncached Conversation B while gating its snapshot response.
  const gateB = gate();
  gates.set(CONV_B, gateB);
  await page.evaluate(id => { window.location.hash = `#system&conversation=${id}`; }, CONV_B);

  // Verify subtle loading skeleton renders, header shows title, and composer does NOT jump (no data-empty).
  await page.waitForSelector('[data-slot="chief-conversation-loading"]', { timeout: 5000 });
  const duringLoad = await page.evaluate(() => {
    const section = document.querySelector('section.conversation');
    const heading = document.querySelector('h1')?.textContent?.trim() || '';
    const hasStart = [...document.querySelectorAll('h2')].some(heading => heading.textContent?.trim() === 'Start a thread');
    const draftValue = /** @type {HTMLTextAreaElement | null} */ (document.getElementById('system-message'))?.value ?? '';
    return {
      dataEmpty: section?.getAttribute('data-empty'),
      heading,
      hasStart,
      draftValue,
    };
  });
  assert.equal(duringLoad.dataEmpty, null, `${label}: section.conversation must not set data-empty while loading`);
  assert.equal(duringLoad.heading, 'Telemetry latency investigation', `${label}: header should show cached title while loading`);
  assert.equal(duringLoad.hasStart, false, `${label}: must never flash empty start screen`);
  assert.equal(duringLoad.draftValue, '', `${label}: draft from A must not leak into B`);

  if (screenshotDir && capturePrefix) {
    await page.screenshot({ path: join(screenshotDir, `${capturePrefix}-uncached-loading.png`) });
  }

  // Release B and verify B renders cleanly.
  gateB.release();
  gates.delete(CONV_B);
  await page.waitForSelector('text=The spike came from an unindexed background sweep.', { timeout: 5000 });
  assert.equal(await page.locator('[data-slot="chief-conversation-loading"]').count(), 0);

  // 3. Switch back to cached Conversation A while gating A's background revalidation!
  // Also append a newer server event to A so we verify SWR background merge too.
  conversations.get(CONV_A).events.push(
    { type: 'message.completed', meta: { id: 'a-3', at: now }, data: { sequence: 2, turnId: 'ta-2', stepIndex: 0, message: 'Revalidated fresh server note for A.' } },
  );
  const gateARevalidate = gate();
  gates.set(CONV_A, gateARevalidate);

  await page.evaluate(id => { window.location.hash = `#system&conversation=${id}`; }, CONV_A);
  // Cached A content must appear immediately with NO loading skeleton while revalidation is still gated!
  await page.waitForSelector('text=All Studio release checks are green and ready.', { timeout: 2000 });
  assert.equal(await page.locator('[data-slot="chief-conversation-loading"]').count(), 0, `${label}: cached switch must not show loading skeleton`);
  assert.equal(await composer.inputValue(), 'Draft saved for conversation A', `${label}: draft for A must be restored`);

  if (screenshotDir && capturePrefix) {
    await page.screenshot({ path: join(screenshotDir, `${capturePrefix}-cached-instant.png`) });
  }

  // Release background revalidation and verify newer event merges seamlessly.
  gateARevalidate.release();
  gates.delete(CONV_A);
  await page.waitForSelector('text=Revalidated fresh server note for A.', { timeout: 5000 });

  // 4. Rapid-switch race test: B (gated slow) -> C (fast). B resolves AFTER C and must NOT overwrite C!
  const gateBSlow = gate();
  gates.set(CONV_B, gateBSlow);
  await page.evaluate(id => { window.location.hash = `#system&conversation=${id}`; }, CONV_B);
  await page.evaluate(id => { window.location.hash = `#system&conversation=${id}`; }, CONV_C);
  await page.waitForSelector('text=Here is the 4-step self-hosted checklist.', { timeout: 5000 });
  gateBSlow.release();
  gates.delete(CONV_B);
  await page.waitForTimeout(150);
  const bodyAfterRace = await page.locator('section.conversation').textContent();
  assert.ok(bodyAfterRace.includes('Here is the 4-step self-hosted checklist.'), `${label}: C must stay visible after stale B resolves`);
  assert.ok(!bodyAfterRace.includes('unindexed background sweep'), `${label}: stale B response must never overwrite C`);

  // 5. Verify TanStack Query caches the conversation list across navigation & Cmd+K (no extra fetches within staleTime).
  const fetchesBeforeNav = listFetchCount;
  await page.evaluate(() => { window.location.hash = '#threads'; });
  await page.waitForTimeout(100);
  await page.evaluate(id => { window.location.hash = `#system&conversation=${id}`; }, CONV_C);
  await page.waitForSelector('text=Here is the 4-step self-hosted checklist.', { timeout: 5000 });
  await page.getByRole('button', { name: 'Search' }).click();
  await page.waitForSelector('#global-search-list', { timeout: 5000 });
  await page.locator('#global-search-list').getByText('2h ago', { exact: true }).first().waitFor({ timeout: 5000 });
  // The preview, which a phone has no room for, gives the date and time that the row's age leaves out.
  if (viewport.width >= 600) await page.getByRole('dialog').getByText(/^You, in .+ · [A-Z][a-z]{2} \d{1,2}(, \d{4})?, \d{1,2}:\d{2}\s[AP]M$/).waitFor({ timeout: 5000 });
  await page.locator('#global-search-list').getByText('docs/onboarding.md', { exact: true }).waitFor({ timeout: 5000 });
  assert.equal(listFetchCount, fetchesBeforeNav, `${label}: navigating back and opening Search within 30s staleTime should use cached list`);
  await page.keyboard.press('Escape');

  // 6. Verify sending a message invalidates the conversation list cache.
  await composer.fill('Follow-up question on C');
  await page.getByRole('button', { name: 'Send message' }).click();
  await page.waitForFunction(
    expected => window.__chiefListCount ? true : true,
    null,
  );
  // Wait briefly for invalidation refetch to fire.
  const deadline = Date.now() + 3000;
  while (listFetchCount <= fetchesBeforeNav && Date.now() < deadline) {
    await page.waitForTimeout(50);
  }
  assert.ok(listFetchCount > fetchesBeforeNav, `${label}: sending a message must invalidate and refetch the conversation list`);

  errors.assertClean(label);
  await context.close();
}

try {
  await runScenario({ label: 'light desktop', colorScheme: 'light', viewport: { width: 1280, height: 800 }, capturePrefix: 'after-light-desktop' });
  await runScenario({ label: 'dark desktop', colorScheme: 'dark', viewport: { width: 1280, height: 800 }, capturePrefix: 'after-dark-desktop' });
  await runScenario({ label: 'dark mobile 390px', colorScheme: 'dark', viewport: { width: 390, height: 844 }, capturePrefix: 'after-dark-mobile' });
  console.log('chief-conversation-switch browser verification passed (light, dark, 390px, 0 errors)');
} finally {
  await browser.close();
  server.close();
}
