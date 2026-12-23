import assert from 'node:assert/strict';
import http from 'node:http';
import { readFile, stat } from 'node:fs/promises';
import { extname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { threadSnapshot } from './thread-activity-fixture.mjs';

const webRoot = fileURLToPath(new URL('..', import.meta.url));
const distDir = join(webRoot, 'dist');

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
  page.on('pageerror', err => pageErrors.push(String(err)));
  page.on('console', msg => {
    if (msg.type() === 'error') {
      const text = msg.text();
      // Ignore Chromium's network log for our intentional HTTP 500 rollback simulations.
      if (text.includes('status of 500 (Internal Server Error)')) return;
      consoleErrors.push(text);
    }
  });
  return {
    assertClean(label) {
      assert.deepEqual(pageErrors, [], `${label}: expected 0 page errors`);
      assert.deepEqual(consoleErrors, [], `${label}: expected 0 console errors`);
    },
  };
}

const orgA = '11111111-1111-4111-8111-111111111111';
const orgB = '22222222-2222-4222-8222-222222222222';
const projA = 'aaaa1111-1111-4111-8111-111111111111';
const projB = 'bbbb2222-2222-4222-8222-222222222222';
const at = '2026-12-05T06:00:00.000Z';

function makeSession(userId, userName) {
  return {
    user: { id: userId, name: userName, email: `${userId}@example.com` },
    csrfToken: 'fixture-csrf',
    organizations: [
      { id: orgA, name: 'Org Alpha', role: 'owner', canManageOrganization: true },
      { id: orgB, name: 'Org Beta', role: 'owner', canManageOrganization: true },
    ],
    projects: [
      { id: projA, orgId: orgA, name: 'Project Alpha', archived: false, canReadGit: true, telemetryConfigured: true, canManageAccess: true },
      { id: projB, orgId: orgB, name: 'Project Beta', archived: false, canReadGit: true, telemetryConfigured: true, canManageAccess: true },
    ],
    canManageInstance: true,
  };
}

function makeThreads(orgId, projectId, prefix) {
  return Array.from({ length: 12 }, (_, i) => {
    const id = `${prefix}-thread-${String(i + 1).padStart(2, '0')}`;
    const base = threadSnapshot({ kind: 'active', reason: 'running', version: 1 });
    return {
      ...base,
      id,
      orgId,
      projectId,
      project: orgId === orgA ? 'Project Alpha' : 'Project Beta',
      title: `${prefix} Thread ${String(i + 1).padStart(2, '0')}`,
      stage: 'Delivery',
      state: 'Open',
      creatorId: 'user-a',
      creator: 'Alice',
      updatedAt: at,
      createdAt: at,
      closure: { canClose: true },
      teamWork: {
        ...base.teamWork,
        attention: {
          ...base.teamWork.attention,
          stage: 'Delivery',
          state: 'Open',
          status: { key: 'in_progress', label: 'In progress', detail: null, waitingOn: null, action: null, closed: null },
        },
      },
      members: [{ id: 'user-a', name: 'Alice', role: 'owner' }],
      messages: [{ id: `m-${id}`, authorId: 'user-a', author: 'Alice', text: `Body for ${prefix} thread ${i + 1}.`, at }],
    };
  });
}

function makeChange(id, title, state = 'pending') {
  return {
    id,
    provider: 'our_git',
    repositoryId: 'repo-1',
    repository: 'gethamster/oss-system',
    branch: `branch-${id}`,
    baseBranch: 'main',
    headSha: 'abc1234000000000000000000000000000000001',
    baseSha: 'def5678000000000000000000000000000000000',
    title,
    description: 'Wave 2 verification change.',
    author: 'Alice',
    state,
    canReview: state === 'available',
    canApprove: state === 'pending',
    canReject: true,
    checks: [{ name: 'studio-web', state: 'passed', reportOnly: false }],
    blockers: [],
    files: [{ path: 'apps/studio/web/src/App.tsx', status: 'modified', additions: 5, deletions: 2, patch: '@@ -1,1 +1,1 @@\n-a\n+b' }],
    evidenceCheck: { status: 'satisfied', missing: [] },
  };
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
  // =========================================================================
  // Suite 1: SWR caching, org/user scope isolation, hover-sweep, header seed,
  //          optimistic ThreadClosure (success + error rollback + ETag kept),
  //          optimistic ManagedReleases approve (success + error rollback)
  // =========================================================================
  {
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, colorScheme: 'dark' });
    const page = await context.newPage();
    const errors = trackErrors(page);

    let activeSession = makeSession('user-a', 'Alice');
    const threadsA = makeThreads(orgA, projA, 'Alpha');
    const threadsB = makeThreads(orgB, projB, 'Beta');
    const changesA = Array.from({ length: 6 }, (_, i) =>
      makeChange(`thread:a-${i + 1}:repo-1`, `Alpha Change ${i + 1}`, i === 0 ? 'pending' : 'available'),
    );
    const changesB = [makeChange('thread:b-1:repo-1', 'Beta Change 1', 'pending')];

    let orgBReleasesGate = null;
    let detailGate = null;
    let failCloseOnce = false;
    let failApproveOnce = false;
    let closeGate = null;
    let approveGate = null;
    const detailRequests = [];
    const changeDetailRequests = [];
    const listIfNoneMatchHeaders = [];

    await page.route('**/auth/session', route =>
      route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(activeSession) }),
    );
    await page.route('**/auth/session/end', route =>
      route.fulfill({ status: 200, contentType: 'application/json', body: '{}' }),
    );
    await page.route('**/api/v1/**', async route => {
      const req = route.request();
      const u = new URL(req.url());
      const p = u.pathname;
      const method = req.method();

      if (p.includes('/pins')) return route.fulfill({ status: 200, contentType: 'application/json', body: '[]' });
      if (p.includes('/agent-connections')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ mcpUrl: null, connections: [], browserOnlyOrgIds: [], oauthClients: [] }) });
      if (p.includes('/intelligence')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ inputs: [] }) });
      if (p.includes('/model-settings') || p.includes('/models')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ providers: [{ id: 'p1', configured: true }], effective: { modelId: 'm1' } }) });
      if (p.includes('/slack/direct-messages')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ linked: false }) });

      // Threads list
      if (p === '/api/v1/threads') {
        const reqOrg = u.searchParams.get('orgId');
        const inm = req.headers()['if-none-match'] || null;
        listIfNoneMatchHeaders.push(inm);
        const list = reqOrg === orgB ? threadsB : threadsA;
        return route.fulfill({
          status: 200,
          headers: { etag: `"list-etag-${reqOrg}"` },
          contentType: 'application/json',
          body: JSON.stringify({ threads: list.map(t => ({ ...t, lastMessage: t.messages[0] })), nextCursor: null }),
        });
      }

      // Thread commands (close / reopen)
      const cmdMatch = p.match(/^\/api\/v1\/threads\/([^/]+)\/commands$/);
      if (cmdMatch && method === 'POST') {
        if (closeGate) await closeGate.promise;
        if (failCloseOnce) {
          failCloseOnce = false;
          return route.fulfill({ status: 500, contentType: 'application/json', body: JSON.stringify({ error: 'Close rejected by server.' }) });
        }
        const id = decodeURIComponent(cmdMatch[1]);
        const t = [...threadsA, ...threadsB].find(x => x.id === id) || threadsA[0];
        const body = JSON.parse(req.postData() || '{}');
        const closed = body.action === 'close';
        t.version += 1;
        t.state = closed ? 'Done' : 'Open';
        t.teamWork.attention.state = closed ? 'Done' : 'Open';
        t.teamWork.attention.status = closed
          ? { key: 'closed', label: 'Finished', detail: 'Finished', waitingOn: null, action: null, closed: { reason: 'finished', note: null } }
          : { key: 'in_progress', label: 'In progress', detail: null, waitingOn: null, action: null, closed: null };
        return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(t) });
      }

      // Thread detail
      const detailMatch = p.match(/^\/api\/v1\/threads\/([^/]+)$/);
      if (detailMatch) {
        const id = decodeURIComponent(detailMatch[1]);
        detailRequests.push(id);
        if (detailGate) await detailGate.promise;
        const t = [...threadsA, ...threadsB].find(x => x.id === id) || threadsA[0];
        return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(t) });
      }

      // Releases
      if (p.endsWith('/releases/changes/recorded') || p.endsWith('/releases/changes')) {
        if (p.includes(orgB) && orgBReleasesGate) await orgBReleasesGate.promise;
        const list = p.includes(orgB) ? changesB : changesA;
        return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ changes: list, errors: [] }) });
      }
      const changeAct = p.match(/\/releases\/changes\/([^/]+)\/(approve|review|reject)$/);
      if (changeAct && method === 'POST') {
        if (approveGate) await approveGate.promise;
        if (failApproveOnce) {
          failApproveOnce = false;
          return route.fulfill({ status: 500, contentType: 'application/json', body: JSON.stringify({ error: 'Merge blocked by server.' }) });
        }
        const id = decodeURIComponent(changeAct[1]);
        const action = changeAct[2];
        const item = [...changesA, ...changesB].find(c => c.id === id) || changesA[0];
        item.state = action === 'approve' ? 'merged' : action === 'review' ? 'pending' : 'rejected';
        item.canApprove = item.state === 'pending';
        item.canReview = false;
        return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(item) });
      }
      const changeDetail = p.match(/\/releases\/changes\/([^/]+)$/);
      if (changeDetail) {
        const id = decodeURIComponent(changeDetail[1]);
        changeDetailRequests.push(id);
        const item = [...changesA, ...changesB].find(c => c.id === id) || changesA[0];
        return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(item) });
      }
      if (p.endsWith('/source')) {
        return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ provider: 'our_git' }) });
      }

      // Telemetry / Signals
      if (p.endsWith('/telemetry/sources')) {
        return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ items: [{ scope: 'studio', environment: 'prod' }] }) });
      }
      if (p.endsWith('/telemetry/traces')) {
        const op = p.includes(orgB) ? 'GET /beta/traces' : 'GET /alpha/traces';
        return route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify({
            items: [{ trace_id: 'a'.repeat(32), span_id: '1'.repeat(16), operation: op, service: 'studio', status: 'ok', duration_ms: 25, timestamp: at, scope: 'studio', environment: 'prod' }],
            next_cursor: null,
          }),
        });
      }

      // Settings OrganizationAdmin
      if (p === `/api/v1/admin/organizations/${orgA}` || p === `/api/v1/admin/organizations/${orgB}`) {
        const groupName = p.includes(orgB) ? 'Beta Team' : 'Alpha Team';
        return route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify({
            members: [{ id: activeSession.user.id, name: activeSession.user.name, email: activeSession.user.email, active: true, kind: 'person' }],
            units: [],
            projects: activeSession.projects,
            groups: [{ id: 'g-1', name: groupName, members: [] }],
            roles: [],
            resources: [],
            actions: [],
            audit: [],
          }),
        });
      }

      return route.fulfill({ status: 200, contentType: 'application/json', body: '{}' });
    });

    await page.goto(`${baseUrl}/#threads`, { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('text=Alpha Thread 01', { timeout: 10000 });

    // A) Hover-sweep across 10 ThreadTable rows -> 0 prefetch requests
    const countBeforeSweep = detailRequests.length;
    for (let i = 0; i < 10; i++) {
      const box = await page.locator('tr.list-row').nth(i).boundingBox();
      assert.ok(box, `row ${i} boundingBox`);
      await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
      await page.waitForTimeout(15);
    }
    await page.mouse.move(5, 5);
    await page.waitForTimeout(180);
    assert.equal(detailRequests.length - countBeforeSweep, 0, 'rapid hover sweep across 10 ThreadTable rows must fire 0 prefetch requests');

    // B) Deliberate 140ms hover on Thread 02 -> prefetches detail -> click opens instantly
    const row2Box = await page.locator('tr.list-row', { hasText: 'Alpha Thread 02' }).boundingBox();
    await page.mouse.move(row2Box.x + row2Box.width / 2, row2Box.y + row2Box.height / 2);
    await page.waitForTimeout(200);
    assert.ok(detailRequests.includes('Alpha-thread-02'), '120ms+ hover must prefetch thread detail');
    await page.locator('tr.list-row', { hasText: 'Alpha Thread 02' }).click();
    await page.waitForSelector('text=Body for Alpha thread 2.', { timeout: 2000 });
    await page.getByRole('button', { name: 'Threads', exact: true }).click();
    await page.waitForSelector('text=Alpha Thread 01', { timeout: 5000 });

    // C) ThreadDetail seeded header during slow fetch + 0px vertical layout jump
    detailGate = gate();
    await page.locator('tr.list-row', { hasText: 'Alpha Thread 03' }).click();
    const seededHeading = page.locator('.thread-detail h1').filter({ hasText: 'Alpha Thread 03' });
    await seededHeading.waitFor({ state: 'visible', timeout: 2000 });
    const seededBox = await seededHeading.boundingBox();
    assert.ok(seededBox, 'seeded header heading must be visible while detail fetch is pending');
    detailGate.release();
    detailGate = null;
    await page.waitForSelector('text=Body for Alpha thread 3.', { timeout: 5000 });
    const finalBox = await seededHeading.boundingBox();
    assert.ok(Math.abs(finalBox.y - seededBox.y) <= 1, `expected <=1px header layout shift, got ${seededBox.y} -> ${finalBox.y}`);
    await page.getByRole('button', { name: 'Threads', exact: true }).click();
    await page.waitForSelector('text=Alpha Thread 01', { timeout: 5000 });

    // D) Optimistic ThreadClosure: server-error rollback + error toast, AND success preserving listEtagRef
    failCloseOnce = true;
    closeGate = gate();
    const row4 = page.locator('tr.list-row', { hasText: 'Alpha Thread 04' });
    await row4.getByRole('button', { name: 'Thread status: Open' }).click();
    await page.getByRole('menuitem', { name: 'Mark as finished' }).click();
    await page.getByRole('dialog').getByRole('button', { name: 'Close thread' }).click();
    // Optimistically closed (filtered out of default Open list immediately while server call is still gated!)
    await page.waitForTimeout(50);
    assert.equal(await page.locator('tr.list-row', { hasText: 'Alpha Thread 04' }).count(), 0, 'Thread 04 should optimistically leave Open list before server responds');
    closeGate.release();
    closeGate = null;
    // Server returns 500 -> rolls back into Open list AND shows error toast
    await page.locator('tr.list-row', { hasText: 'Alpha Thread 04' }).waitFor({ state: 'visible', timeout: 5000 });
    await page.getByText('Close rejected by server.').waitFor({ state: 'visible', timeout: 5000 });

    // Now test ThreadClosure success and verify ETag was NOT cleared
    const etagCountBefore = listIfNoneMatchHeaders.length;
    await page.locator('tr.list-row', { hasText: 'Alpha Thread 04' }).getByRole('button', { name: 'Thread status: Open' }).click();
    await page.getByRole('menuitem', { name: 'Mark as finished' }).click();
    await page.getByRole('dialog').getByRole('button', { name: 'Close thread' }).click();
    await page.waitForTimeout(300);
    assert.equal(await page.locator('tr.list-row', { hasText: 'Alpha Thread 04' }).count(), 0, 'Thread 04 stays closed on success');
    // No forced ETag-clearing list refetch triggered by ThreadClosure!
    const newNullEtagRefetches = listIfNoneMatchHeaders.slice(etagCountBefore).filter(h => h === null);
    assert.equal(newNullEtagRefetches.length, 0, 'ThreadClosure must not clear listEtagRef or force uncached list refetch');

    // E) ManagedReleases: hover-sweep (0 requests), deliberate hover prefetch, optimistic approve rollback + success
    await page.getByRole('button', { name: 'Releases', exact: true }).click();
    await page.waitForSelector('text=Alpha Change 1', { timeout: 5000 });
    const changeReqBeforeSweep = changeDetailRequests.length;
    for (let i = 0; i < 6; i++) {
      const box = await page.locator('tr.list-row').nth(i).boundingBox();
      await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
      await page.waitForTimeout(15);
    }
    await page.mouse.move(5, 5);
    await page.waitForTimeout(180);
    assert.equal(changeDetailRequests.length - changeReqBeforeSweep, 0, 'rapid hover sweep across Releases rows must fire 0 prefetch requests');

    // Deliberate hover on Alpha Change 1 -> prefetches detail
    const ch1Box = await page.locator('tr.list-row', { hasText: 'Alpha Change 1' }).boundingBox();
    await page.mouse.move(ch1Box.x + ch1Box.width / 2, ch1Box.y + ch1Box.height / 2);
    await page.waitForTimeout(200);
    assert.ok(changeDetailRequests.includes('thread:a-1:repo-1'), '120ms+ hover on Release row must prefetch change detail');
    await page.locator('tr.list-row', { hasText: 'Alpha Change 1' }).click();
    await page.getByRole('button', { name: 'Approve and merge' }).waitFor({ state: 'visible', timeout: 3000 });

    // Optimistic approve -> server 500 -> rollback + error toast
    failApproveOnce = true;
    approveGate = gate();
    await page.getByRole('button', { name: 'Approve and merge' }).click();
    await page.waitForSelector('text=Merged', { timeout: 2000 });
    approveGate.release();
    approveGate = null;
    await page.getByRole('button', { name: 'Approve and merge' }).waitFor({ state: 'visible', timeout: 5000 });
    await page.getByText('Merge blocked by server.').waitFor({ state: 'visible', timeout: 5000 });

    // Optimistic approve -> success
    await page.getByRole('button', { name: 'Approve and merge' }).click();
    await page.waitForSelector('text=Merged', { timeout: 3000 });

    // F) Signals warm return + Org switch isolation (0 cross-org stale flash!)
    await page.getByRole('button', { name: 'Signals', exact: true }).click();
    await page.waitForSelector('text=GET /alpha/traces', { timeout: 5000 });

    // Settings warm return across Groups -> Roles -> Groups
    await page.getByRole('button', { name: /Account menu for/i }).click();
    await page.getByRole('menuitem', { name: 'Settings' }).click();
    await page.getByRole('button', { name: 'Groups', exact: true }).click();
    await page.waitForSelector('text=Alpha Team', { timeout: 5000 });
    await page.getByRole('button', { name: 'Roles', exact: true }).click();
    await page.getByRole('button', { name: 'Groups', exact: true }).click();
    await page.waitForSelector('text=Alpha Team', { timeout: 1000 });
    await page.getByRole('button', { name: 'Close settings' }).click();

    // Switch Org Alpha -> Org Beta while Org Beta Releases is gated: Alpha Change 1 must NEVER flash!
    orgBReleasesGate = gate();
    await page.getByRole('button', { name: /Account menu for/i }).click();
    await page.getByRole('menuitemradio', { name: 'Org Beta' }).click();
    await page.waitForSelector('text=Beta Thread 01', { timeout: 5000 });
    await page.getByRole('button', { name: 'Releases', exact: true }).click();
    await page.waitForTimeout(100);
    assert.equal(await page.getByText('Alpha Change 1').count(), 0, 'Org switch must NEVER flash Org Alpha cached releases in Org Beta');
    orgBReleasesGate.release();
    orgBReleasesGate = null;
    await page.waitForSelector('text=Beta Change 1', { timeout: 5000 });

    errors.assertClean('Suite 1 (SWR, prefetch, header seeding, optimistic closure & releases, org isolation)');
    await context.close();
  }

  // =========================================================================
  // Suite 2: DecisionRequest optimistic approve/decline (rollback + success)
  // =========================================================================
  {
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, colorScheme: 'dark' });
    const page = await context.newPage();
    const errors = trackErrors(page);

    const decisionId = '99999999-9999-4999-8999-999999999999';
    const baseDecision = {
      id: decisionId,
      action: 'release',
      state: 'pending',
      respondentId: 'user-a',
      canRespond: true,
      receipt: null,
      payload: { acceptanceOperationId: 'op-accept-1' },
      canonicalEvidence: {
        revision: {
          commit: 'a'.repeat(40),
          validationId: 'val-1',
          previewId: 'prev-1',
          artifactDigest: 'sha256:abc123',
        },
      },
      expiresAt: '2026-12-31T00:00:00.000Z',
    };
    let failRespond = true;
    let respondGate = null;

    await page.route('**/auth/session', route =>
      route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(makeSession('user-a', 'Alice')) }),
    );
    await page.route(`**/api/v1/decision-requests/${decisionId}`, route =>
      route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(baseDecision) }),
    );
    await page.route(`**/api/v1/decision-requests/${decisionId}/respond`, async route => {
      if (respondGate) await respondGate.promise;
      if (failRespond) {
        failRespond = false;
        return route.fulfill({ status: 500, contentType: 'application/json', body: JSON.stringify({ error: 'Decision service error' }) });
      }
      baseDecision.state = 'completed';
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(baseDecision) });
    });

    await page.goto(`${baseUrl}/#decision=${decisionId}`, { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('text=Awaiting your decision', { timeout: 10000 });

    // Optimistic approve -> server 500 -> rolls back + shows toast
    respondGate = gate();
    await page.getByRole('button', { name: /Approve release/i }).click();
    await page.waitForSelector('text=Approval recorded; completing action…', { timeout: 2000 });
    respondGate.release();
    respondGate = null;
    await page.waitForSelector('text=Awaiting your decision', { timeout: 5000 });

    // Retry saved response -> succeeds
    await page.getByRole('button', { name: /Retry saved response/i }).click();
    await page.waitForSelector('text=Decision completed', { timeout: 5000 });

    errors.assertClean('Suite 2 (DecisionRequest optimistic approve + rollback)');
    await context.close();
  }

  console.log('PASS: wave2-swr-prefetch-optimistic browser suite passed with 0 pageerrors and 0 console errors');
} finally {
  await browser.close();
  server.close();
}
