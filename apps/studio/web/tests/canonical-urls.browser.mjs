import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer, preview } from 'vite';
import { threadSnapshot } from './thread-activity-fixture.mjs';

const webRoot = fileURLToPath(new URL('..', import.meta.url));

const orgId = '11111111-1111-4111-8111-111111111111';
const projectId = '22222222-2222-4222-8222-222222222222';
const threadId = '33333333-3333-4333-8333-333333333333';
const changeUuid = '44444444-4444-4444-8444-444444444444';
const changeId = `submission:${changeUuid}`;
const docId = '55555555-5555-4555-8555-555555555555';
const incidentId = '66666666-6666-4666-8666-666666666666';
const inaccessibleConversationId = '99999999-9999-4999-8999-999999999999';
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
  title: 'Canonical path-based URLs for Studio',
  creatorId: 'owner',
  creator: 'Edwin Chow',
  updatedAt: at,
  createdAt: at,
  members: [{ id: 'owner', name: 'Edwin Chow', role: 'owner' }],
  messages: [{ id: 'm1', authorId: 'owner', author: 'Edwin Chow', text: 'Copy-pasting a Studio thread URL into Slack should survive fragment stripping and unfurl cleanly.', at }],
};

const changeRecord = {
  id: changeId,
  provider: 'our_git',
  title: 'Serve canonical path URLs in Studio',
  threadTitle: threadDetail.title,
  description: 'Updates SPA and server to use canonical path URLs.',
  repositoryId: '77777777-7777-4777-8777-777777777777',
  repository: 'gethamster/oss-system',
  branch: 'chowed/canonical-path-urls-unfurl',
  baseBranch: 'main',
  headSha: 'abcdef1234567890abcdef1234567890abcdef12',
  baseSha: '1234567890abcdef1234567890abcdef12345678',
  threadId,
  author: 'Edwin Chow',
  state: 'pending',
  blockers: [],
  canReview: true,
  canApprove: true,
  checks: [],
  files: [{ path: 'apps/studio/server/src/lib.rs', status: 'modified', additions: 12, deletions: 4, patch: '@@ -1,2 +1,2 @@\n-old\n+new' }],
};

const knowledgeDocSummary = {
  id: docId,
  path: 'decisions/canonical-path-urls.md',
  revision: '88888888-8888-4888-8888-888888888888',
  title: 'Canonical path URLs survive Slack unfurling',
  type: 'decision',
  standing: 'accepted',
  status: 'accepted',
  excerpt: 'Studio uses canonical path URLs for threads, changes, knowledge documents, and incidents.',
  updatedAt: at,
};

const knowledgeDocView = {
  revision: knowledgeDocSummary.revision,
  head: knowledgeDocSummary.revision,
  canDecide: true,
  canEdit: true,
  document: {
    ...knowledgeDocSummary,
    content: '---\ntype: decision\ntitle: Canonical path URLs survive Slack unfurling\nsupabuild:\n  status: accepted\n---\n\n# Canonical path URLs survive Slack unfurling\n\nStudio serves canonical path URLs directly with HTTP 200.',
  },
  history: [],
  receipts: [],
  links: { outgoing: [], backlinks: [], unresolved: [] },
  sharedWith: [],
};

const incidentRecord = {
  id: incidentId,
  title: 'Slack unfurl fragment stripping regression',
  summary: 'Legacy hash fragments were stripped by Slack clients.',
  status: 'open',
  severity: 'high',
  service: 'studio-server',
  environment: 'production',
  opened_at: at,
  updated_at: at,
};

function json(res, body, status = 200) {
  res.writeHead(status, { 'Content-Type': 'application/json; charset=utf-8' });
  res.end(JSON.stringify(body));
}

let signedIn = true;
let signInRequest;
const serveFixture = vite => {
    vite.middlewares.use((req, res, next) => {
      const url = new URL(req.url, 'http://127.0.0.1');
      const p = url.pathname;
      if (p === '/auth/session') return signedIn ? json(res, session) : json(res, {}, 401);
      if (p === '/auth/config') {
        return json(res, { instance: { name: 'Hamster', origin: base }, methods: { password: true, passkey: false }, configured: true, mode: 'off', identityMode: 'local', loginToken: 'binding', setupAvailable: false, signupAvailable: false, providers: [], autoProvider: null });
      }
      if (p === '/auth/password' && req.method === 'POST') {
        let body = '';
        req.on('data', chunk => { body += chunk; });
        req.on('end', () => {
          signInRequest = JSON.parse(body);
          signedIn = true;
          json(res, { redirectUrl: base + signInRequest.returnPath });
        });
        return;
      }
      if (!p.startsWith('/api/')) return next();
      if (p === '/api/v1/intelligence/presentation') {
        if (url.searchParams.get('conversationId') === inaccessibleConversationId || url.searchParams.get('conversation') === inaccessibleConversationId) {
          return json(res, { error: 'You do not have access to this action.' }, 403);
        }
        return json(res, {});
      }
      if (p === `/api/v1/conversations/${inaccessibleConversationId}`) {
        return json(res, { error: 'You do not have access to this action.' }, 403);
      }
      if (p === '/api/v1/conversations') return json(res, []);
      if (p.endsWith('/outbound-connections')) return json(res, { requests: [] });
      if (p === '/api/v1/projects') return json(res, session.projects);
      if (p === '/api/v1/threads') return json(res, [{ ...threadDetail, lastMessage: null }]);
      if (p === `/api/v1/threads/${threadId}`) return json(res, threadDetail);
      if (p.endsWith('/releases/changes')) return json(res, { changes: [changeRecord] });
      if (p.includes('/releases/changes/')) return json(res, changeRecord);
      if (p.endsWith('/releases')) return json(res, { available: true, configuration: null, builds: [] });
      if (p.endsWith('/source')) return json(res, { provider: 'our_git' });
      if (p.includes('/media')) return json(res, { media: [], canAdd: false });
      if (p.endsWith('/knowledge/documents') || p.endsWith('/knowledge/search')) {
        return json(res, { revision: knowledgeDocSummary.revision, documents: [knowledgeDocSummary], nextOffset: null, total: 1 });
      }
      if (p.includes(`/knowledge/documents/${docId}`)) return json(res, knowledgeDocView);
      if ((p.endsWith('/signals') || p.endsWith('/telemetry')) && url.searchParams.get('view') === 'incidents') {
        return json(res, { items: [incidentRecord] });
      }
      if (p.endsWith(`/incidents/${incidentId}/work`)) return json(res, { thread_id: threadId, releases: [], no_start_reason: null });
      if (p.endsWith(`/incidents/${incidentId}`)) return json(res, incidentRecord);
      if (p.includes('/issues/')) return json(res, { issue: {}, finding: { id: 'f1', summary: incidentRecord.summary }, occurrences: [], incidents: [], investigations: [], resolutions: [] });
      if (p.includes('/sources')) return json(res, { scopes: ['studio-server'], items: [] });
      return json(res, { items: [] });
    });
};
const apiPlugin = { name: 'canonical-urls-fixture', configureServer: serveFixture, configurePreviewServer: serveFixture };

// CANONICAL_URLS_DIST=1 runs the same checks on the built dist.
const options = { host: '127.0.0.1', port: 0, strictPort: false, proxy: {} };
const config = { root: webRoot, configFile: resolve(webRoot, 'vite.config.ts'), plugins: [apiPlugin], logLevel: 'error' };
const server = process.env.CANONICAL_URLS_DIST ? await preview({ ...config, preview: options }) : await createServer({ ...config, server: options });
await server.listen?.();
const base = server.resolvedUrls.local[0].replace(/\/$/, '');

// Also verify built dist/index.html uses root-absolute asset paths so nested canonical URLs load assets cleanly.
const indexHtml = await readFile(resolve(webRoot, 'index.html'), 'utf8');
assert.ok(indexHtml.includes('src="/appearance-boot.js"'), 'index.html must use root-absolute boot script');
assert.ok(indexHtml.includes('href="/hamster.svg"'), 'index.html must use root-absolute favicon');

const browser = await chromium.launch({
  executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true,
});

const errors = [];
const failedAssets = [];

try {
  const context = await browser.newContext({ viewport: { width: 1280, height: 800 } });
  const page = await context.newPage();
  page.setDefaultTimeout(10000);
  page.on('pageerror', err => errors.push(err.message));
  page.on('response', res => {
    if (res.status() >= 400 && !res.url().includes('/api/')) {
      failedAssets.push(`${res.status()} ${res.url()}`);
    }
  });

  // (a1) Clicking a thread updates browser address bar to /threads/<uuid>
  await page.goto(`${base}/#threads`, { waitUntil: 'networkidle' });
  await page.getByText('Canonical path-based URLs for Studio').first().click();
  await page.getByText('Copy-pasting a Studio thread URL into Slack').waitFor();
  assert.equal(new URL(page.url()).pathname, `/threads/${threadId}`);
  assert.equal(new URL(page.url()).hash, '');

  // (b1) Hard-reloading /threads/<uuid> loads the exact thread view with HTTP 200 and intact assets
  const threadReload = await page.reload({ waitUntil: 'networkidle' });
  assert.equal(threadReload.status(), 200);
  await page.getByText('Copy-pasting a Studio thread URL into Slack').waitFor();
  assert.equal(new URL(page.url()).pathname, `/threads/${threadId}`);

  // (b1b) Direct navigation to nested /projects/<project>/threads/<uuid> opens the thread view and normalizes to /threads/<uuid>
  const nestedThreadResp = await page.goto(`${base}/projects/${projectId}/threads/${threadId}`, { waitUntil: 'networkidle' });
  assert.equal(nestedThreadResp.status(), 200);
  await page.getByText('Copy-pasting a Studio thread URL into Slack').waitFor();
  assert.equal(new URL(page.url()).pathname, `/threads/${threadId}`);
  assert.equal(new URL(page.url()).hash, '');

  // (b2) Hard-reloading nested /projects/<project>/changes/submission:<id> loads the change review with intact assets
  const changeResp = await page.goto(`${base}/projects/${projectId}/changes/${changeId}`, { waitUntil: 'networkidle' });
  assert.equal(changeResp.status(), 200);
  await page.getByText('Serve canonical path URLs in Studio').first().waitFor();
  assert.equal(new URL(page.url()).pathname, `/projects/${projectId}/changes/${changeId}`);

  // (b3) Hard-reloading nested /projects/<project>/knowledge/<doc> loads the knowledge doc with intact assets
  const docResp = await page.goto(`${base}/projects/${projectId}/knowledge/${docId}`, { waitUntil: 'networkidle' });
  assert.equal(docResp.status(), 200);
  await page.getByText('Canonical path URLs survive Slack unfurling').first().waitFor();
  assert.equal(new URL(page.url()).pathname, `/projects/${projectId}/knowledge/${docId}`);

  // (b4) Hard-reloading nested /projects/<project>/incidents/<id> loads the incident view with intact assets
  const incResp = await page.goto(`${base}/projects/${projectId}/incidents/${incidentId}`, { waitUntil: 'networkidle' });
  assert.equal(incResp.status(), 200);
  await page.getByText('Legacy hash fragments were stripped by Slack clients.').first().waitFor();
  assert.equal(new URL(page.url()).pathname, `/projects/${projectId}/incidents/${incidentId}`);

  // (c) Legacy #thread=<uuid> URL still loads cleanly and normalizes to /threads/<uuid> via replaceState
  await page.goto(`${base}/#thread=${threadId}`, { waitUntil: 'networkidle' });
  await page.getByText('Copy-pasting a Studio thread URL into Slack').waitFor();
  assert.equal(new URL(page.url()).pathname, `/threads/${threadId}`);
  assert.equal(new URL(page.url()).hash, '');

  // Legacy #knowledge&project=...&doc=... URL still loads cleanly and normalizes
  await page.goto(`${base}/#knowledge&project=${projectId}&doc=${docId}`, { waitUntil: 'networkidle' });
  await page.getByText('Canonical path URLs survive Slack unfurling').first().waitFor();
  assert.equal(new URL(page.url()).pathname, `/projects/${projectId}/knowledge/${docId}`);
  assert.equal(new URL(page.url()).hash, '');

  // (d) Inaccessible Chief conversation shows a single 403 alert, hides the composer, and recovers via Start new conversation
  await page.goto(`${base}/#system&conversation=${inaccessibleConversationId}`, { waitUntil: 'networkidle' });
  await page.getByText("You don't have access to this conversation.").waitFor();
  const alerts = await page.locator('[role="alert"]').allInnerTexts();
  assert.deepEqual(alerts.map(text => text.trim()), ["You don't have access to this conversation."]);
  assert.equal(await page.locator('#system-message').count(), 0);
  await page.getByRole('button', { name: 'Start new conversation', exact: true }).click();
  await page.locator('#system-message').waitFor({ state: 'visible' });
  assert.equal(new URL(page.url()).hash, '#system');
  assert.equal(await page.locator('#system-message').isEnabled(), true);
  assert.equal(await page.locator('[role="alert"]').count(), 0);

  // (e) A typed or copied /settings address opens Settings at its /#settings address
  const address = () => page.url().slice(base.length);
  const dialog = page.getByRole('dialog', { name: 'Settings', exact: true });
  const opens = async (from, to, current) => {
    // A blank page first: two addresses that differ only in their hash would not load again.
    await page.goto('about:blank');
    await page.goto(base + from, { waitUntil: 'networkidle' });
    await dialog.waitFor();
    if (current) await dialog.locator(`nav [aria-current="page"]`).getByText(current, { exact: true }).waitFor();
    console.log(`${from} -> ${address()}`);
    assert.equal(address(), to, from);
  };
  // The default and the unknown page are whatever the #settings links open.
  const today = async from => {
    await page.goto('about:blank');
    await page.goto(base + from, { waitUntil: 'networkidle' });
    await dialog.waitFor();
    return address();
  };
  const defaultPage = await today('/#settings');
  await opens('/settings', defaultPage);
  if (process.env.CANONICAL_URLS_SCREENSHOT) await page.screenshot({ path: process.env.CANONICAL_URLS_SCREENSHOT });
  await opens('/settings/', defaultPage);
  await opens('/settings/no-such-page', await today('/#settings/no-such-page'));
  await opens('/settings/profile', '/#settings/profile', 'Profile');
  await opens('/settings/instance-inference?tab=models', '/#settings/instance-inference?tab=models', 'Inference');
  // The dev server's StrictMode mounts Settings twice, which drops `?control=` from #settings links too.
  const control = '/#settings/web-search?control=provider';
  await opens('/settings/web-search?control=provider', process.env.CANONICAL_URLS_DIST ? control : await today(control), 'Web search');
  await opens(`/settings/projects/${projectId}/telemetry`, `/#settings/projects/${projectId}/telemetry`, 'Telemetry');
  await opens('/settings#settings/profile', '/#settings/profile', 'Profile');
  await page.keyboard.press('Escape');
  await dialog.waitFor({ state: 'hidden' });
  assert.equal(new URL(page.url()).pathname, '/');

  // Settings over a thread keeps the thread's path; Back and close return to it
  for (const leave of [() => page.goBack(), () => page.keyboard.press('Escape')]) {
    await page.goto('about:blank');
    await page.goto(`${base}/threads/${threadId}`, { waitUntil: 'networkidle' });
    await page.evaluate(() => { window.location.hash = '#settings/profile'; });
    await dialog.waitFor();
    assert.equal(address(), `/threads/${threadId}#settings/profile`);
    await leave();
    await dialog.waitFor({ state: 'hidden' });
    await page.waitForURL(`${base}/threads/${threadId}`);
    await page.getByText('Copy-pasting a Studio thread URL into Slack').waitFor();
  }

  // Signed out: sign-in returns to the Settings page the address named
  signedIn = false;
  failedAssets.length = 0;
  await page.goto('about:blank');
  await page.goto(`${base}/settings/instance-inference?tab=models`, { waitUntil: 'networkidle' });
  await page.getByLabel('Email', { exact: true }).fill('person@example.test');
  await page.getByLabel('Password', { exact: true }).fill('Fixture-password-1!');
  await page.getByRole('button', { name: 'Sign in', exact: true }).click();
  await dialog.waitFor();
  assert.equal(signInRequest.returnPath, '/#settings/instance-inference?tab=models');
  assert.equal(address(), '/#settings/instance-inference?tab=models');
  console.log(`signed out /settings/instance-inference?tab=models -> ${address()}`);
  assert.deepEqual(failedAssets.filter(asset => !asset.endsWith('/auth/session')), []);
  failedAssets.length = 0;

  assert.deepEqual(errors, [], `Unexpected page errors: ${errors.join('; ')}`);
  assert.deepEqual(failedAssets, [], `Failed static asset loads: ${failedAssets.join('; ')}`);
  console.log('PASS canonical-urls.browser.mjs: navigation, nested hard reloads, asset loading, and legacy #fragment compatibility verified.');
} finally {
  await browser.close();
  await server.close();
}
