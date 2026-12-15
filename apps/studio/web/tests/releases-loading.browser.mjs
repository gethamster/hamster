import assert from 'node:assert/strict';
import http from 'node:http';
import { mkdir, readFile, stat } from 'node:fs/promises';
import { extname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';

const webRoot = fileURLToPath(new URL('..', import.meta.url));
const distDir = join(webRoot, 'dist');
const screenshotDir = process.env.SCREENSHOT_DIR || '';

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

const orgA = '11111111-1111-4111-8111-111111111111';
const projA = 'aaaa1111-1111-4111-8111-111111111111';
const projEmpty = 'bbbb2222-2222-4222-8222-222222222222';
const projRecover = 'cccc3333-3333-4333-8333-333333333333';

const session = {
  user: { id: 'user-a', name: 'Alice', email: 'alice@example.com' },
  csrfToken: 'fixture-csrf',
  organizations: [
    { id: orgA, name: 'Org Alpha', role: 'owner', canManageOrganization: true },
  ],
  projects: [
    { id: projA, orgId: orgA, name: 'Hamster Core', archived: false, canReadGit: true, telemetryConfigured: false, canManageAccess: true },
    { id: projEmpty, orgId: orgA, name: 'Empty Project', archived: false, canReadGit: true, telemetryConfigured: false, canManageAccess: true },
    { id: projRecover, orgId: orgA, name: 'Recovered Project', archived: false, canReadGit: true, telemetryConfigured: false, canManageAccess: true },
  ],
  canManageInstance: true,
};

const sampleChanges = [
  {
    id: 'submission:change-1',
    provider: 'our_git',
    title: 'Fix Releases page loading indicator transition',
    threadTitle: 'Releases loading state',
    description: 'Show the standard Hamster loading indicator while initial release changes are in flight.',
    repositoryId: 'repo-1',
    repository: 'gethamster/oss-system',
    branch: 'chowed/fix-releases-empty-flash',
    baseBranch: 'main',
    headSha: 'a'.repeat(40),
    baseSha: 'b'.repeat(40),
    author: 'Alice',
    state: 'pending',
    blockers: [],
    canReview: true,
    canApprove: true,
    canReject: true,
    checks: [{ name: 'studio-web', state: 'passed' }],
    merge: { baseSha: 'b'.repeat(40), clean: true },
  },
  {
    id: 'submission:change-2',
    provider: 'our_git',
    title: 'Publish signed release artifacts for general track',
    repositoryId: 'repo-1',
    repository: 'gethamster/oss-system',
    branch: 'release/signed-artifacts',
    baseBranch: 'main',
    headSha: 'c'.repeat(40),
    baseSha: 'b'.repeat(40),
    author: 'Bob',
    state: 'available',
    blockers: [],
    canReview: true,
    canApprove: false,
    canReject: true,
    checks: [{ name: 'studio-web', state: 'pending' }],
  },
  {
    id: 'submission:change-3',
    provider: 'our_git',
    title: 'Cache repository builds across Releases tab switches',
    repositoryId: 'repo-1',
    repository: 'gethamster/oss-system',
    branch: 'perf/releases-cache',
    baseBranch: 'main',
    headSha: 'd'.repeat(40),
    baseSha: 'b'.repeat(40),
    author: 'Cara',
    state: 'merged',
    mergeSha: 'e'.repeat(40),
    blockers: [],
    canReview: false,
    canApprove: false,
    canReject: false,
    checks: [{ name: 'studio-web', state: 'passed' }],
  },
];

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, 'http://127.0.0.1');
  const p = url.pathname;
  if (p.startsWith('/api/') || p.startsWith('/auth/')) {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end('{}');
    return;
  }
  const rel = p === '/' ? 'index.html' : p.replace(/^\/+/, '');
  let target = join(distDir, rel);
  try {
    const info = await stat(target);
    if (info.isDirectory()) target = join(distDir, 'index.html');
  } catch {
    target = join(distDir, 'index.html');
  }
  const body = await readFile(target);
  res.writeHead(200, { 'Content-Type': mime[extname(target)] || 'application/octet-stream' });
  res.end(body);
});

await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const { port } = server.address();
const baseUrl = `http://127.0.0.1:${port}`;

if (screenshotDir) {
  await mkdir(screenshotDir, { recursive: true });
}

const browser = await chromium.launch();
try {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const page = await context.newPage();

  const consoleErrors = [];
  const pageErrors = [];
  page.on('console', msg => { if (msg.type() === 'error') consoleErrors.push(msg.text()); });
  page.on('pageerror', err => pageErrors.push(err.message));

  let projAGate = gate();
  let projEmptyGate = gate();
  let projRecoverMode = 'error';
  let projRecoverGate = gate();
  let detailGate = gate();
  let projARequests = 0;

  await page.route('**/auth/session', route =>
    route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(session) }),
  );
  await page.route('**/api/v1/**', async route => {
    const u = route.request().url();
    if (u.includes('/first-run') || u.includes('/connect-status')) {
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ configured: true, browserOnly: true, providers: [{ id: 'p1', configured: true }] }) });
    }
    if (u.includes('/model-settings') || u.includes('/models')) {
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ providers: [{ id: 'p1', configured: true }], effective: { modelId: 'm1' } }) });
    }
    if (u.includes('/pins')) return route.fulfill({ status: 200, contentType: 'application/json', body: '[]' });
    if (u.includes('/agent-connections')) {
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ mcpUrl: null, connections: [], browserOnlyOrgIds: [] }) });
    }
    if (u.includes('/intelligence')) return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ inputs: [] }) });
    if (u.includes('/source')) {
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ provider: 'our_git' }) });
    }
    if (u.includes('/releases/changes/')) {
      await detailGate.promise;
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(sampleChanges[0]) });
    }
    if (u.includes('/releases/changes')) {
      if (u.includes('recorded=true')) {
        return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ changes: [] }) });
      }
      if (u.includes(`/projects/${projA}/`)) {
        projARequests += 1;
        await projAGate.promise;
        return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ changes: sampleChanges }) });
      }
      if (u.includes(`/projects/${projEmpty}/`)) {
        await projEmptyGate.promise;
        return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ changes: [] }) });
      }
      if (u.includes(`/projects/${projRecover}/`)) {
        if (projRecoverMode === 'error') {
          return route.fulfill({ status: 403, contentType: 'application/json', body: JSON.stringify({ error: 'You no longer have access to this project’s releases.' }) });
        }
        await projRecoverGate.promise;
        return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ changes: [sampleChanges[0]] }) });
      }
    }
    if (u.includes('/threads')) {
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ items: [], nextCursor: null }) });
    }
    return route.fulfill({ status: 200, contentType: 'application/json', body: '{}' });
  });

  // Track any flash of "No source changes to review." via MutationObserver.
  await page.addInitScript(() => {
    window.__emptyFlashCount = 0;
    const check = () => {
      if (document.body && document.body.innerText.includes('No source changes to review.')) {
        window.__emptyFlashCount += 1;
      }
    };
    const observer = new MutationObserver(check);
    window.addEventListener('DOMContentLoaded', () => {
      observer.observe(document.documentElement, { childList: true, subtree: true, characterData: true });
      check();
    });
  });

  // 1. Initial Releases load with ~500ms delayed API response: show Hamster loading indicator, never empty state.
  await page.goto(`${baseUrl}/#releases?project=${projA}`, { waitUntil: 'domcontentloaded' });
  await page.getByText('Loading changes…', { exact: true }).waitFor({ timeout: 5000 });
  await page.waitForTimeout(500);

  assert.equal(await page.getByText('Loading changes…', { exact: true }).count(), 1, 'Hamster LoadingPulse must be visible while changes are loading');
  assert.equal(await page.getByText('No source changes to review.', { exact: true }).count(), 0, 'empty state must not be visible while loading');
  assert.equal(await page.evaluate(() => window.__emptyFlashCount), 0, 'empty state must never flash during initial load');

  if (screenshotDir) {
    await page.screenshot({ path: join(screenshotDir, 'releases-loading.png'), fullPage: false });
  }

  // Release the API response and verify items render cleanly.
  projAGate.release();
  await page.getByRole('button', { name: /Fix Releases page loading indicator transition/ }).waitFor({ timeout: 5000 });
  assert.equal(await page.getByText('Loading changes…', { exact: true }).count(), 0, 'loading indicator clears once changes load');
  assert.equal(await page.getByText('No source changes to review.', { exact: true }).count(), 0, 'empty state not shown when items are loaded');
  assert.equal(await page.evaluate(() => window.__emptyFlashCount), 0, 'empty state never flashed before items loaded');

  if (screenshotDir) {
    await page.screenshot({ path: join(screenshotDir, 'releases-loaded.png'), fullPage: false });
  }

  // 2. Background refetch while items are already visible must NOT blank the list back into a spinner.
  projAGate = gate();
  const requestsBefore = projARequests;
  await page.evaluate(() => {
    window.__sawSpinnerOnRefetch = false;
    const obs = new MutationObserver(() => {
      if (document.body.innerText.includes('Loading changes…')) window.__sawSpinnerOnRefetch = true;
    });
    obs.observe(document.body, { childList: true, subtree: true, characterData: true });
  });
  await page.waitForTimeout(5200);
  assert.ok(projARequests > requestsBefore, 'background poll should fire after 5s');
  assert.equal(await page.getByRole('button', { name: /Fix Releases page loading indicator transition/ }).count(), 1, 'loaded items stay visible during background refetch');
  assert.equal(await page.getByText('Loading changes…', { exact: true }).count(), 0, 'background refetch must not blank list into spinner');
  projAGate.release();
  await page.waitForTimeout(100);
  assert.equal(await page.evaluate(() => window.__sawSpinnerOnRefetch), false, 'spinner must never flash during background refetch');

  // 3. Switch to an empty project: loading indicator while in flight, then "No source changes to review." once resolved with [].
  await page.evaluate(() => { window.__emptyFlashCount = 0; });
  await page.evaluate(id => { window.location.hash = `#releases?project=${id}`; }, projEmpty);
  await page.getByText('Loading changes…', { exact: true }).waitFor({ timeout: 5000 });
  await page.waitForTimeout(300);
  assert.equal(await page.getByText('No source changes to review.', { exact: true }).count(), 0, 'empty state must not flash while switching to an uncached project');
  assert.equal(await page.evaluate(() => window.__emptyFlashCount), 0, 'empty state must never flash during project switch');

  projEmptyGate.release();
  await page.getByText('No source changes to review.', { exact: true }).waitFor({ timeout: 5000 });
  assert.equal(await page.getByText('Loading changes…', { exact: true }).count(), 0, 'loading indicator clears once empty list resolves');

  // 4. Recovery after a 403 refusal (cached null): returning to the project shows loading indicator, never empty state.
  await page.evaluate(id => { window.location.hash = `#releases?project=${id}`; }, projRecover);
  await page.getByRole('alert').filter({ hasText: 'You no longer have access to this project’s releases.' }).waitFor({ timeout: 5000 });
  // Switch away, grant access again, and switch back while request is gated.
  await page.evaluate(id => { window.location.hash = `#releases?project=${id}`; }, projA);
  await page.getByRole('button', { name: /Fix Releases page loading indicator transition/ }).waitFor({ timeout: 5000 });
  projRecoverMode = 'ok';
  projRecoverGate = gate();
  await page.evaluate(() => { window.__emptyFlashCount = 0; });
  await page.evaluate(id => { window.location.hash = `#releases?project=${id}`; }, projRecover);
  await page.getByText('Loading changes…', { exact: true }).waitFor({ timeout: 5000 });
  await page.waitForTimeout(300);
  assert.equal(await page.getByText('No source changes to review.', { exact: true }).count(), 0, 'empty state must not flash when refetching after a prior 403 refusal');
  assert.equal(await page.evaluate(() => window.__emptyFlashCount), 0, 'empty state never flashed during post-refusal reload');
  projRecoverGate.release();
  await page.getByRole('button', { name: /Fix Releases page loading indicator transition/ }).waitFor({ timeout: 5000 });

  // 5. Direct link to a selected change while both list and review are loading: never flash empty state in the list pane.
  projAGate = gate();
  detailGate = gate();
  await page.goto(`${baseUrl}/#releases?project=${projA}&change=${encodeURIComponent(sampleChanges[0].id)}`, { waitUntil: 'domcontentloaded' });
  await page.getByText('Loading review…', { exact: true }).waitFor({ timeout: 5000 });
  await page.waitForTimeout(300);
  assert.equal(await page.getByText('No source changes to review.', { exact: true }).count(), 0, 'direct-linked change review must not flash empty list state');
  assert.equal(await page.evaluate(() => window.__emptyFlashCount), 0, 'empty state never flashed on direct-linked change review');
  projAGate.release();
  detailGate.release();
  await page.getByRole('region', { name: 'Change review', exact: true }).waitFor({ timeout: 5000 });
  await page.getByRole('button', { name: /Fix Releases page loading indicator transition/ }).waitFor({ timeout: 5000 });

  assert.deepEqual(pageErrors, [], `unexpected page errors: ${pageErrors.join('; ')}`);
  assert.deepEqual(consoleErrors.filter(e => !e.includes('403')), [], `unexpected console errors: ${consoleErrors.join('; ')}`);
  console.log('PASS: releases-loading built-bundle verification passed with 0 empty-state flashes');
} finally {
  await browser.close();
  server.close();
}
