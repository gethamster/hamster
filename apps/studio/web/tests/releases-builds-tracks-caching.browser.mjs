import assert from 'node:assert/strict';
import http from 'node:http';
import { mkdir, readFile, stat } from 'node:fs/promises';
import { extname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';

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

const orgA = '11111111-1111-4111-8111-111111111111';
const projA = 'aaaa1111-1111-4111-8111-111111111111';
const projB = 'bbbb2222-2222-4222-8222-222222222222';
const at = '2026-12-09T03:00:00.000Z';

const session = {
  user: { id: 'user-a', name: 'Alice', email: 'alice@example.com' },
  csrfToken: 'fixture-csrf',
  organizations: [
    { id: orgA, name: 'Org Alpha', role: 'owner', canManageOrganization: true },
  ],
  projects: [
    { id: projA, orgId: orgA, name: 'Project Alpha', archived: false, canReadGit: true, telemetryConfigured: false, canManageAccess: true },
    { id: projB, orgId: orgA, name: 'Project Beta', archived: false, canReadGit: true, telemetryConfigured: false, canManageAccess: true },
  ],
  canManageInstance: true,
};

const repositories = [
  { repositoryId: 'repo-1', name: 'gethamster/oss-system' },
  { repositoryId: 'repo-2', name: 'gethamster/oss-releases' },
];

const repo1Builds = [
  {
    id: 'a'.repeat(64),
    state: 'succeeded',
    queued_at: 1_700_000_000,
    started_at: 1_700_000_060,
    finished_at: 1_700_000_360,
    source: { commit_sha: '1'.repeat(40), tree_sha: '2'.repeat(40), branch_ref: 'refs/heads/main' },
    configuration: { recipe: 'release.json', platform: 'linux/amd64' },
    change: { title: 'Repo 1 Build Alpha', files: ['apps/studio/web/src/ReleaseBuilds.tsx'], author: 'Alice' },
  },
];

const repo2Builds = [
  {
    id: 'b'.repeat(64),
    state: 'succeeded',
    queued_at: 1_700_000_100,
    started_at: 1_700_000_160,
    finished_at: 1_700_000_460,
    source: { commit_sha: '3'.repeat(40), tree_sha: '4'.repeat(40), branch_ref: 'refs/heads/main' },
    configuration: { recipe: 'release.json', platform: 'linux/amd64' },
    change: { title: 'Repo 2 Build Beta', files: ['crates/releases/src/lib.rs'], author: 'Bob' },
  },
];

const projBBuilds = [
  {
    id: 'c'.repeat(64),
    state: 'succeeded',
    queued_at: 1_700_000_200,
    started_at: 1_700_000_260,
    finished_at: 1_700_000_560,
    source: { commit_sha: '5'.repeat(40), tree_sha: '6'.repeat(40), branch_ref: 'refs/heads/main' },
    configuration: { recipe: 'release.json', platform: 'linux/amd64' },
    change: { title: 'Project Beta Exclusive Build', files: ['README.md'], author: 'Cara' },
  },
];

const component = (id, version, sha) => ({
  id,
  version,
  sourceCommit: sha.repeat(40),
  artifacts: [{ target: 'standalone-linux-x86_64', sha256: sha.repeat(64) }],
});

const systemReleases = {
  available: true,
  policy: 'automatic',
  observedAt: at,
  tracks: ['developer-preview', 'early-release', 'general-release'].map((id, i) => ({
    id,
    digest: String(i + 1).repeat(64),
    releaseId: `system-0.2.${10 - i}`,
    generation: 10 - i,
    components: [
      component('studio', `0.2.${10 - i}`, String(i + 1)),
      component('releases', '0.2.5', '4'),
    ],
    targets: ['standalone-linux-x86_64', 'local-darwin-arm64'],
    featureFlags: { 'studio.release-details': true },
  })),
  candidates: [],
  history: [],
  installed: { track: 'general-release', releaseId: 'system-0.2.8', manifestDigest: '3'.repeat(64) },
};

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
const browser = await chromium.launch({
  executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true,
});

try {
  const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
  const page = await context.newPage();
  page.setDefaultTimeout(10000);

  const pageErrors = [];
  const consoleErrors = [];
  page.on('pageerror', err => pageErrors.push(String(err)));
  page.on('console', msg => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });

  const counts = { repo1: 0, repo2: 0, projB: 0, tracks: 0 };
  let repo2Gate = null;
  let projBGate = null;

  await page.route('**/auth/session', route =>
    route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(session) }),
  );
  await page.route('**/api/v1/**', async route => {
    const u = new URL(route.request().url());
    const p = u.pathname;
    if (p.endsWith('/releases/changes') || p.endsWith('/releases/changes/recorded')) {
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ changes: [], errors: [] }) });
    }
    if (p.endsWith('/source')) {
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ provider: 'our_git' }) });
    }
    if (p === `/api/v1/admin/organizations/${orgA}/projects/${projA}/releases`) {
      const repoId = u.searchParams.get('repositoryId') || 'repo-1';
      if (repoId === 'repo-2') {
        counts.repo2++;
        if (repo2Gate) await repo2Gate.promise;
        return route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify({
            available: true,
            repositories,
            configuration: { mode: 'publish', revision: 1, recipe: 'release.json', platform: 'linux/amd64', requiredChecks: ['test'], source: { provider: 'our_git', repositoryId: 'repo-2', branch: 'main' } },
            builds: repo2Builds,
            source: { provider: 'our_git', repositoryId: 'repo-2', name: 'gethamster/oss-releases', branch: 'main' },
          }),
        });
      }
      counts.repo1++;
      return route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          available: true,
          repositories,
          configuration: { mode: 'publish', revision: 1, recipe: 'release.json', platform: 'linux/amd64', requiredChecks: ['test'], source: { provider: 'our_git', repositoryId: 'repo-1', branch: 'main' } },
          builds: repo1Builds,
          source: { provider: 'our_git', repositoryId: 'repo-1', name: 'gethamster/oss-system', branch: 'main' },
        }),
      });
    }
    if (p === `/api/v1/admin/organizations/${orgA}/projects/${projB}/releases`) {
      counts.projB++;
      if (projBGate) await projBGate.promise;
      return route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          available: true,
          configuration: { mode: 'publish', revision: 1, recipe: 'release.json', platform: 'linux/amd64', requiredChecks: ['test'], source: { provider: 'our_git', repositoryId: 'repo-b', branch: 'main' } },
          builds: projBBuilds,
          source: { provider: 'our_git', repositoryId: 'repo-b', name: 'gethamster/project-beta', branch: 'main' },
        }),
      });
    }
    if (p === '/api/v1/system/releases') {
      counts.tracks++;
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(systemReleases) });
    }
    if (p === '/api/v1/threads') {
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ threads: [], nextCursor: null }) });
    }
    return route.fulfill({ status: 200, contentType: 'application/json', body: '{}' });
  });

  // 1. Open Releases -> Builds (repo-1)
  await page.goto(`${baseUrl}/#releases?project=${projA}&view=builds&repository=repo-1`, { waitUntil: 'domcontentloaded' });
  await page.getByRole('button', { name: 'Repo 1 Build Alpha', exact: true }).waitFor();
  assert.equal(counts.repo1, 1, 'initial Builds load should fetch repo-1 once');

  // 2. Switch Builds -> Tracks (initial load)
  await page.getByRole('tab', { name: 'Tracks', exact: true }).click();
  await page.getByRole('table', { name: 'Track components', exact: true }).waitFor();
  assert.equal(counts.tracks, 1, 'initial Tracks load should fetch /api/v1/system/releases once');

  // 3. Switch Tracks -> Changes -> Builds -> Tracks: 0 LoadingPulse flashes, 0 duplicate fetches
  const trackPulse = async action => {
    await page.evaluate(() => {
      window.__sawLoadingPulse = false;
      const observer = new MutationObserver(() => {
        if (document.body.innerText.includes('Loading builds') || document.body.innerText.includes('Loading tracks')) {
          window.__sawLoadingPulse = true;
        }
      });
      observer.observe(document.body, { childList: true, subtree: true, characterData: true });
      window.__stopPulseObserver = () => observer.disconnect();
    });
    await action();
    return page.evaluate(() => {
      window.__stopPulseObserver?.();
      return window.__sawLoadingPulse;
    });
  };

  const tabFlash = await trackPulse(async () => {
    await page.getByRole('tab', { name: 'Changes', exact: true }).click();
    await page.getByRole('tab', { name: 'Builds', exact: true }).click();
    await page.getByRole('button', { name: 'Repo 1 Build Alpha', exact: true }).waitFor();
    await page.getByRole('tab', { name: 'Tracks', exact: true }).click();
    await page.getByRole('table', { name: 'Track components', exact: true }).waitFor();
  });
  assert.equal(tabFlash, false, 'switching Changes <-> Builds <-> Tracks must never flash LoadingPulse');
  assert.equal(counts.repo1, 1, 'warm Builds tab switch must issue 0 duplicate fetches');
  assert.equal(counts.tracks, 1, 'warm Tracks tab switch must issue 0 duplicate fetches');

  // 4. Repository dropdown switch repo-1 -> repo-2 while gated: placeholderData keeps repo-1 visible, 0 LoadingPulse flash
  await page.getByRole('tab', { name: 'Builds', exact: true }).click();
  await page.getByRole('button', { name: 'Repo 1 Build Alpha', exact: true }).waitFor();
  repo2Gate = gate();
  const repoSwitchFlash = await trackPulse(async () => {
    await page.getByRole('combobox', { name: 'Repository', exact: true }).click();
    await page.getByRole('option', { name: 'gethamster/oss-releases', exact: true }).click();
    await page.waitForTimeout(120);
    assert.equal(
      await page.getByRole('button', { name: 'Repo 1 Build Alpha', exact: true }).count(),
      1,
      'placeholderData should keep previous repo builds visible while switching repositories',
    );
    assert.equal(await page.getByText('Loading builds…').count(), 0, 'repo switch must not flash LoadingPulse');
    if (process.env.CACHE_SCREENSHOT_DIR) {
      await mkdir(process.env.CACHE_SCREENSHOT_DIR, { recursive: true });
      await page.screenshot({ path: join(process.env.CACHE_SCREENSHOT_DIR, 'after-repo-switch-light.png'), animations: 'disabled' });
    }
    repo2Gate.release();
    repo2Gate = null;
    await page.getByRole('button', { name: 'Repo 2 Build Beta', exact: true }).waitFor();
  });
  assert.equal(repoSwitchFlash, false, 'repository switch must never flash LoadingPulse');
  assert.equal(counts.repo2, 1);

  // 5. Switch back repo-2 -> repo-1: instant cache hit, 0 fetches, 0 LoadingPulse
  const backFlash = await trackPulse(async () => {
    await page.getByRole('combobox', { name: 'Repository', exact: true }).click();
    await page.getByRole('option', { name: 'gethamster/oss-system', exact: true }).click();
    await page.getByRole('button', { name: 'Repo 1 Build Alpha', exact: true }).waitFor();
  });
  assert.equal(backFlash, false, 'switching back to cached repo must not flash LoadingPulse');
  assert.equal(counts.repo1, 1, 'returning to cached repo within staleTime must not re-fetch');

  // Optional screenshots in light, dark, and phone widths
  if (process.env.CACHE_SCREENSHOT_DIR) {
    const dir = process.env.CACHE_SCREENSHOT_DIR;
    await mkdir(dir, { recursive: true });
    await page.screenshot({ path: join(dir, 'after-builds-light.png'), animations: 'disabled' });
    await page.getByRole('tab', { name: 'Tracks', exact: true }).click();
    await page.getByRole('table', { name: 'Track components', exact: true }).waitFor();
    await page.screenshot({ path: join(dir, 'after-tracks-light.png'), animations: 'disabled' });
    await page.evaluate(() => document.documentElement.classList.add('dark'));
    await page.screenshot({ path: join(dir, 'after-tracks-dark.png'), animations: 'disabled' });
    await page.getByRole('tab', { name: 'Builds', exact: true }).click();
    await page.getByRole('button', { name: 'Repo 1 Build Alpha', exact: true }).waitFor();
    await page.screenshot({ path: join(dir, 'after-builds-dark.png'), animations: 'disabled' });
    await page.setViewportSize({ width: 390, height: 844 });
    await page.waitForTimeout(100);
    await page.screenshot({ path: join(dir, 'after-builds-phone.png'), animations: 'disabled' });
    await page.evaluate(() => document.documentElement.classList.remove('dark'));
    await page.setViewportSize({ width: 1280, height: 900 });
  }

  // 6. Project switch isolation: switching Project Alpha -> Project Beta while gated must NOT leak Project Alpha builds
  projBGate = gate();
  await page.goto(`${baseUrl}/#releases?project=${projB}&view=builds`, { waitUntil: 'domcontentloaded' });
  await page.waitForTimeout(150);
  assert.equal(
    await page.getByRole('button', { name: 'Repo 1 Build Alpha', exact: true }).count(),
    0,
    'project switch must NEVER leak another project’s cached builds',
  );
  projBGate.release();
  projBGate = null;
  await page.getByRole('button', { name: 'Project Beta Exclusive Build', exact: true }).waitFor();

  assert.deepEqual(pageErrors, [], 'expected 0 page errors');
  assert.deepEqual(consoleErrors, [], 'expected 0 console errors');
  console.log('PASS: releases-builds-tracks-caching built-bundle verification passed with 0 page/console errors and 0 LoadingPulse flashes');
  await context.close();
} finally {
  await browser.close();
  server.close();
}
