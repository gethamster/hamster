import assert from 'node:assert/strict';
import http from 'node:http';
import { mkdir, readdir, readFile, stat } from 'node:fs/promises';
import { extname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';

const webRoot = fileURLToPath(new URL('..', import.meta.url));
const distDir = join(webRoot, 'dist');
const evidenceDir = process.env.WAVE1B_EVIDENCE_DIR || '';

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

async function startDistServer() {
  const server = http.createServer(async (req, res) => {
    const pathname = new URL(req.url || '/', 'http://127.0.0.1').pathname;
    const candidate = join(distDir, pathname === '/' ? 'index.html' : pathname.replace(/^\/+/, ''));
    let target = candidate;
    try {
      const info = await stat(candidate);
      if (info.isDirectory()) target = join(candidate, 'index.html');
    } catch {
      target = join(distDir, 'index.html');
    }
    try {
      const body = await readFile(target);
      res.writeHead(200, { 'Content-Type': mime[extname(target)] || 'application/octet-stream' });
      res.end(body);
    } catch {
      res.writeHead(404);
      res.end('Not found');
    }
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  return { server, origin: `http://127.0.0.1:${port}` };
}

const orgId = '11111111-1111-4111-8111-111111111111';
const projA = 'aaaa1111-1111-4111-8111-111111111111';
const projB = 'bbbb2222-2222-4222-8222-222222222222';
const convId = 'cccc3333-3333-4333-8333-333333333333';
const at = '2026-12-10T06:00:00.000Z';

// Verify SettingsPanel chunk size is small (shell + lazy tabs).
const assets = await readdir(join(distDir, 'assets'));
const settingsChunk = assets.find(name => /^SettingsPanel-.*\.js$/.test(name));
assert.ok(settingsChunk, 'expected built SettingsPanel chunk in dist/assets');
const settingsChunkStat = await stat(join(distDir, 'assets', settingsChunk));
assert.ok(
  settingsChunkStat.size < 40_000,
  `expected SettingsPanel shell chunk < 40 KB, got ${settingsChunkStat.size} bytes (${settingsChunk})`,
);

const { server, origin } = await startDistServer();
const browser = await chromium.launch({
  executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true,
});

const contextOptions = {
  viewport: { width: 1280, height: 840 },
  ...(evidenceDir ? { recordVideo: { dir: evidenceDir, size: { width: 1280, height: 840 } } } : {}),
};
if (evidenceDir) await mkdir(evidenceDir, { recursive: true });

const context = await browser.newContext(contextOptions);
const page = await context.newPage();
page.setDefaultTimeout(10_000);

const pageErrors = [];
const consoleErrors = [];
page.on('pageerror', err => pageErrors.push(String(err)));
page.on('console', msg => {
  if (msg.type() === 'error') consoleErrors.push(msg.text());
});

const loadedChunks = new Set();
page.on('request', req => {
  const url = new URL(req.url());
  if (url.pathname.startsWith('/assets/') && url.pathname.endsWith('.js')) {
    loadedChunks.add(url.pathname.slice('/assets/'.length));
  }
});

const counts = {
  modelSettings: 0,
  firstRun: 0,
  conversations: 0,
  knowledgeDocsA: 0,
  knowledgeDocsB: 0,
  knowledgeSearch: [],
  changesA: 0,
  presentation: 0,
  updates: 0,
  suggestions: 0,
};

let holdKnowledgeB = null;
const reply = (route, body, status = 200) => route.fulfill({
  status,
  contentType: 'application/json',
  body: JSON.stringify(body),
});

await page.route('**/auth/session', route => reply(route, {
  user: { id: 'owner-1', name: 'Owner', email: 'owner@example.com' },
  csrfToken: 'fixture-csrf',
  canManageInstance: true,
  organizations: [{ id: orgId, name: 'Acme', role: 'owner', canManageOrganization: true }],
  projects: [
    { id: projA, orgId, name: 'Alpha', canManageAccess: true, telemetryConfigured: true },
    { id: projB, orgId, name: 'Beta', canManageAccess: true, telemetryConfigured: true },
  ],
}));

await page.route('**/api/**', async route => {
  const url = new URL(route.request().url());
  const path = url.pathname;

  if (path === '/api/v1/models/settings') {
    counts.modelSettings += 1;
    return reply(route, {
      canManageInstance: true,
      chiefHasModel: true,
      installationDefault: { provider: 'openai', modelId: 'gpt-5', source: 'installation' },
      administrators: ['Owner'],
      connections: [{ id: 'conn-1', provider: 'openai', name: 'OpenAI', label: 'OpenAI', state: 'active', selected: true, usable: true }],
      unusable: [],
      defaults: [{ scope: 'instance', role: 'discovery', connectionId: 'conn-1', modelId: 'gpt-5' }],
      reasoning: [],
      reasoningOptions: {
        personal: { supported: [], default: null, adjustable: false },
        instance: { supported: [], default: null, adjustable: false },
      },
      decisions: { connections: [], models: [], platformConnectionId: '' },
    });
  }
  if (path.endsWith('/first-run')) {
    counts.firstRun += 1;
    return reply(route, {
      sourceConnected: true,
      ourGitAvailable: true,
      ourGitCreationAvailable: true,
      localAgentConnected: true,
      codingSubscription: true,
      hostedCoding: true,
    });
  }
  if (path === '/api/v1/conversations') {
    counts.conversations += 1;
    return reply(route, [{
      id: convId,
      title: 'Release readiness check',
      startedBy: 'studio',
      client: null,
      createdAt: at,
      firstAsk: 'Check release readiness before shipping.',
      produced: [],
      waiting: 1,
      endedQuestions: 0,
      state: 'waiting',
      question: {
        requestId: 'req-1',
        question: 'Ship to staging first?',
        options: [{ id: 'yes', label: 'Yes, stage first' }],
        allowFreeform: false,
        links: [],
      },
    }]);
  }
  if (path === '/api/v1/intelligence/presentation') {
    counts.presentation += 1;
    return reply(route, {
      inputs: [{
        id: 'input-1',
        inputRequestId: 'req-1',
        kind: 'question',
        prompt: 'Ship to staging first?',
        question: 'Ship to staging first?',
        options: [{ id: 'yes', label: 'Yes, stage first', style: 'primary' }],
        state: 'pending',
        canReply: true,
      }],
      records: [],
    });
  }
  if (path === `/api/v1/projects/${projA}/knowledge/documents`) {
    counts.knowledgeDocsA += 1;
    return reply(route, {
      documents: [{ id: 'doc-a1', title: 'Alpha Deploy Guide', type: 'guidance', snippet: 'Alpha rollout steps' }],
    });
  }
  if (path === `/api/v1/projects/${projA}/knowledge/search`) {
    counts.knowledgeSearch.push(url.searchParams.get('q') || '');
    return reply(route, {
      results: [{ id: 'doc-a1', title: 'Alpha Deploy Guide', type: 'guidance', snippet: 'Matched deploy query' }],
    });
  }
  if (path === `/api/v1/projects/${projB}/knowledge/documents`) {
    counts.knowledgeDocsB += 1;
    if (holdKnowledgeB) await holdKnowledgeB.promise;
    return reply(route, {
      documents: [{ id: 'doc-b1', title: 'Beta Architecture', type: 'guidance', snippet: 'Beta design notes' }],
    });
  }
  if (path === `/api/v1/admin/organizations/${orgId}/projects/${projA}/releases/changes`) {
    counts.changesA += 1;
    return reply(route, {
      changes: [{
        id: 'chg-1',
        title: 'Reduce bundle size',
        branch: 'perf/bundle',
        state: 'pending',
        threadId: 'thread-1',
        threadTitle: 'Performance wave',
      }],
      errors: [],
    });
  }
  if (path === `/api/v1/admin/organizations/${orgId}/projects/${projB}/releases/changes`) {
    return reply(route, { changes: [], errors: [] });
  }
  if (path === '/api/v1/system/updates') {
    counts.updates += 1;
    return reply(route, {
      status: {
        request_id: null,
        phase: 'ready',
        error: null,
        updated_at: 1,
        installed: { release_id: 'r1', artifacts: { studio: '1.0.0' } },
        available: null,
        services: [],
        schedule: { enabled: false, minute_utc: 180 },
        automatic_updates: true,
        track: 'general-release',
        installed_track: 'general-release',
        manifest_digest: 'a'.repeat(64),
      },
      pending: null,
    });
  }
  if (path === '/api/v1/system/features') {
    return reply(route, { track: 'general-release', manifest_digest: 'a'.repeat(64), flags: {} });
  }
  if (path.endsWith('/telemetry/sources')) {
    return reply(route, { items: [{ scope: 'product', environment: 'prod' }] });
  }
  if (path.endsWith('/telemetry/suggestions')) {
    counts.suggestions += 1;
    return reply(route, {
      items: [{ id: 'sug-1', kind: 'metric', title: 'Settled suggestion', status: 'suggested', summary: 'Already settled.' }],
    });
  }
  if (path.endsWith('/telemetry/traces') || path.endsWith('/telemetry/errors') || path.endsWith('/telemetry/metrics') || path.endsWith('/telemetry/incidents')) {
    return reply(route, { items: [], next_cursor: null });
  }
  if (path === '/api/v1/threads') {
    return reply(route, { items: [], nextCursor: null });
  }
  return reply(route, []);
});

try {
  // 1. Chief boot dedupe: /api/v1/models/settings must be fetched once, not twice.
  await page.goto(`${origin}/#system?project=${projA}`);
  await page.waitForTimeout(400);
  assert.equal(counts.modelSettings, 1, `expected 1 /models/settings fetch on Chief boot, got ${counts.modelSettings}`);
  assert.equal(counts.firstRun, 1, `expected 1 /first-run fetch on Chief boot, got ${counts.firstRun}`);

  // 2. Cmd+K caching & project isolation.
  await page.keyboard.press(process.platform === 'darwin' ? 'Meta+k' : 'Control+k');
  const searchInput = page.getByRole('combobox', { name: /Search/ });
  await searchInput.waitFor();
  await page.getByRole('option', { name: /Alpha Deploy Guide/ }).waitFor();
  await page.getByRole('option', { name: /Reduce bundle size/ }).waitFor();
  await page.getByRole('button', { name: 'Yes, stage first' }).waitFor();
  assert.equal(counts.knowledgeDocsA, 1);
  assert.equal(counts.changesA, 1);
  assert.equal(counts.presentation, 1);

  if (evidenceDir) {
    await page.screenshot({ path: join(evidenceDir, 'cmdk-cached-reopen.png') });
  }

  // Close and immediately reopen Cmd+K: 0 refetches (all served from TanStack Query cache).
  const beforeReopen = { ...counts };
  await page.keyboard.press('Escape');
  await searchInput.waitFor({ state: 'hidden' });
  await page.keyboard.press(process.platform === 'darwin' ? 'Meta+k' : 'Control+k');
  await page.getByRole('option', { name: /Alpha Deploy Guide/ }).waitFor();
  await page.getByRole('button', { name: 'Yes, stage first' }).waitFor();
  await page.waitForTimeout(250);
  assert.equal(counts.knowledgeDocsA, beforeReopen.knowledgeDocsA, 'Cmd+K reopen must reuse cached knowledge documents');
  assert.equal(counts.changesA, beforeReopen.changesA, 'Cmd+K reopen must reuse cached changes');
  assert.equal(counts.presentation, beforeReopen.presentation, 'Cmd+K reopen must reuse cached intelligence presentation');
  assert.equal(counts.conversations, beforeReopen.conversations, 'Cmd+K reopen must reuse cached conversations');

  // Type a search query quickly: debounced to a single search request.
  await searchInput.fill('dep');
  await page.waitForTimeout(40);
  await searchInput.fill('deploy');
  await page.waitForTimeout(300);
  assert.deepEqual(counts.knowledgeSearch, ['deploy'], 'Cmd+K knowledge search must debounce rapid input');

  await page.keyboard.press('Escape');
  await searchInput.waitFor({ state: 'hidden' });

  // Switch to Project B via the sidebar project switcher while holding Project B's knowledge response:
  // Project A's doc must NEVER leak.
  holdKnowledgeB = gate();
  await page.getByRole('combobox', { name: /Project/i }).click();
  await page.getByRole('option', { name: 'Beta', exact: true }).click();
  await page.waitForTimeout(150);
  await page.keyboard.press(process.platform === 'darwin' ? 'Meta+k' : 'Control+k');
  await searchInput.waitFor();
  await page.waitForTimeout(100);
  assert.equal(counts.knowledgeDocsB, 1, 'Project B knowledge documents request must be in flight');
  assert.equal(
    await page.getByRole('option', { name: /Alpha Deploy Guide/ }).count(),
    0,
    'Project A knowledge must never leak into Project B via placeholderData',
  );
  holdKnowledgeB.release();
  await page.getByRole('option', { name: /Beta Architecture/ }).waitFor();
  await page.keyboard.press('Escape');
  await searchInput.waitFor({ state: 'hidden' });

  // 3. Lazy-loaded SettingsPanel tabs + hover prefetch + idle Updates polling.
  await page.goto(`${origin}/#settings/appearance`);
  const settingsDialog = page.getByRole('dialog', { name: 'Settings', exact: true });
  await settingsDialog.waitFor();
  await settingsDialog.getByRole('heading', { name: 'Appearance' }).waitFor();
  assert.equal(
    [...loadedChunks].some(name => name.startsWith('SystemUpdates-')),
    false,
    'SystemUpdates chunk must not load when opening Appearance',
  );

  const updatesNav = settingsDialog.getByRole('button', { name: 'Updates', exact: true });
  await updatesNav.hover();
  await page.waitForTimeout(250);
  assert.equal(
    [...loadedChunks].some(name => name.startsWith('SystemUpdates-')),
    true,
    'Hovering Updates nav must prefetch the SystemUpdates chunk',
  );

  await updatesNav.click();
  await settingsDialog.getByRole('combobox', { name: 'Release track' }).waitFor();
  if (evidenceDir) {
    await page.screenshot({ path: join(evidenceDir, 'settings-lazy-updates.png') });
  }

  // Idle Updates polling: 0 polls over 3.5s while settled.
  const updatesBeforeIdle = counts.updates;
  await page.waitForTimeout(3500);
  assert.equal(counts.updates, updatesBeforeIdle, 'Settled SystemUpdates must perform 0 idle polls');

  // Visibility resume triggers a single refresh.
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  await page.waitForTimeout(200);
  assert.equal(counts.updates, updatesBeforeIdle + 1, 'visibilitychange must trigger a single Updates refresh');

  // Revisit Appearance -> Updates cleanly.
  await settingsDialog.getByRole('button', { name: 'Appearance', exact: true }).click();
  await settingsDialog.getByRole('heading', { name: 'Appearance' }).waitFor();
  await updatesNav.click();
  await settingsDialog.getByRole('combobox', { name: 'Release track' }).waitFor();
  await page.keyboard.press('Escape');
  await settingsDialog.waitFor({ state: 'hidden' });

  // 4. Settled SignalSuggestions must stop polling.
  await page.getByRole('button', { name: 'Signals', exact: true }).click();
  await page.getByRole('button', { name: 'Suggested Threads', exact: true }).click();
  await page.getByText('Settled suggestion', { exact: true }).waitFor();
  const suggestionsBeforeIdle = counts.suggestions;
  await page.waitForTimeout(4500);
  assert.equal(counts.suggestions, suggestionsBeforeIdle, 'Settled SignalSuggestions must perform 0 idle polls');

  assert.deepEqual(pageErrors, [], 'expected 0 page errors');
  assert.deepEqual(consoleErrors, [], 'expected 0 console errors');
  console.log(`PASS wave1b quick perf pack (SettingsPanel shell: ${settingsChunk} = ${settingsChunkStat.size} bytes)`);
} finally {
  const video = page.video();
  await context.close();
  if (video && evidenceDir) {
    const saved = await video.path();
    console.log(`Saved evidence video: ${saved}`);
  }
  await browser.close();
  server.close();
}
