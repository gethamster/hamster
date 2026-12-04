import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { preview } from 'vite';

const webRoot = fileURLToPath(new URL('..', import.meta.url));
const distIndex = path.join(webRoot, 'dist', 'index.html');
assert.ok(
  existsSync(distIndex),
  `Missing built production bundle at ${distIndex}. Run "npm --prefix apps/studio/web run build" first.`,
);

const now = '2026-12-05T07:00:00Z';
const markdownText = [
  '## Production Markdown Check',
  '',
  'This verifies **bold markdown**, `inline code`, and a GFM table in the built bundle:',
  '',
  '| Chunk | Status |',
  '| --- | --- |',
  '| vendor-markdown | loaded |',
  '',
  '```ts',
  'export const bundleOk = true;',
  '```',
].join('\n');

const threadFixture = {
  id: 'thread-prod-markdown',
  orgId: 'org-1',
  projectId: 'project-1',
  project: 'Studio',
  version: 1,
  runId: null,
  title: 'Production bundle markdown regression check',
  brief: 'Verifies vendor-markdown loads cleanly from built dist/',
  summary: '',
  phase: 'building',
  revision: 1,
  stage: 'Building',
  state: 'Working',
  pinned: false,
  viewerId: 'owner',
  creator: 'Edwin Chow',
  creatorId: 'owner',
  updatedAt: now,
  closure: { canClose: true },
  teamWork: {
    state: 'running',
    progress: 'Checking production bundle markdown rendering',
    questions: [],
    deliveries: [],
    sourceChanges: [],
    attention: {
      stage: 'Working',
      state: 'Working',
      waitingFor: null,
      status: { key: 'in_progress', label: 'In progress', detail: 'Active', action: null, waitingOn: null },
    },
    activity: { kind: 'none', reason: 'no_delegated_work', execution: null, observedAt: now },
  },
  messages: [
    {
      id: 'msg-1',
      authorId: 'owner',
      author: 'Edwin Chow',
      text: 'Verify production markdown bundle renders cleanly.',
      at: '2026-12-05T06:59:00Z',
    },
  ],
  members: [{ id: 'owner', name: 'Edwin Chow', role: 'owner' }],
  permissions: { comment: true, execute: true },
  records: { artifacts: [], prototypes: [], releases: [], approvals: [] },
  discussions: [],
  knowledgeProposals: [],
  acceptedKnowledge: [],
  conversationId: 'conv-prod-markdown',
};

const conversationFixture = {
  id: 'conv-prod-markdown',
  orgId: 'org-1',
  projectId: 'project-1',
  scope: 'thread',
  title: 'Production bundle markdown regression check',
  agentSessionId: 'sess-prod-markdown',
  events: [
    { type: 'session.started', meta: { id: 'ev-start', at: '2026-12-05T06:58:00Z' }, data: { sessionId: 'sess-prod-markdown' } },
    { type: 'turn.started', meta: { id: 'ev-t1', at: '2026-12-05T06:59:30Z' }, data: { turnId: 'turn-1', sequence: 1 } },
    { type: 'message.completed', meta: { id: 'ev-m1', at: now }, data: { turnId: 'turn-1', stepIndex: 0, message: markdownText } },
    { type: 'turn.completed', meta: { id: 'ev-tc1', at: now }, data: { turnId: 'turn-1' } },
  ],
  pendingMessages: [],
};

const session = {
  user: { id: 'owner', name: 'Edwin Chow', email: 'edwin@tryhamster.com' },
  csrfToken: 'fixture',
  organizations: [{ id: 'org-1', name: 'Hamster' }],
  projects: [{ id: 'project-1', orgId: 'org-1', name: 'Studio', telemetryConfigured: true }],
};

const server = await preview({
  root: webRoot,
  preview: { host: '127.0.0.1', port: 0 },
  logLevel: 'silent',
});

const origin = server.resolvedUrls.local[0];
const browser = await chromium.launch({
  executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true,
});

const pageErrors = [];
const consoleErrors = [];

try {
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  page.setDefaultTimeout(15000);
  page.on('pageerror', err => pageErrors.push(err.stack || err.message));
  page.on('console', msg => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });

  const reply = (route, body, status = 200) =>
    route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

  await page.context().route('**/auth/session', route => reply(route, session));
  await page.context().route('**/api/v1/**', route => {
    const pathname = new URL(route.request().url()).pathname;
    if (pathname === '/api/v1/threads') {
      const { messages, members, permissions, knowledgeProposals, acceptedKnowledge, conversationId, ...summary } = threadFixture;
      return reply(route, { threads: [{ ...summary, lastMessage: null }], nextCursor: null });
    }
    if (pathname === '/api/v1/threads/thread-prod-markdown') {
      return reply(route, threadFixture);
    }
    if (pathname === '/api/v1/conversations/conv-prod-markdown') {
      return reply(route, conversationFixture);
    }
    if (pathname === '/api/v1/conversations/conv-prod-markdown/stream') {
      return route.fulfill({ status: 200, contentType: 'application/x-ndjson', body: '\n' });
    }
    if (pathname === '/api/v1/conversations') return reply(route, []);
    if (pathname === '/api/v1/intelligence/presentation') return reply(route, { inputs: [], records: [] });
    if (pathname.endsWith('/outbound-connections')) return reply(route, { requests: [] });
    if (pathname.endsWith('/ended-questions')) return reply(route, { questions: [] });
    return reply(route, {});
  });

  await page.goto(`${origin}#thread=thread-prod-markdown`, { waitUntil: 'networkidle' });

  // Wait briefly for lazy ThreadDetail / MarkdownView chunks to load and render (or fail).
  try {
    await page.locator('.detail-pane .messages .chat-message').first().waitFor({ timeout: 5000 });
    await page.locator('.detail-pane .messages table').first().waitFor({ timeout: 5000 });
  } catch {
    // Allow assertions below to report any pageerror / console errors clearly.
  }

  if (process.env.SCREENSHOT_PATH) {
    await page.screenshot({ path: process.env.SCREENSHOT_PATH });
  }

  assert.deepEqual(pageErrors, [], `Expected 0 uncaught pageerrors on built dist/, got:\n${pageErrors.join('\n')}`);
  assert.deepEqual(consoleErrors, [], `Expected 0 console errors on built dist/, got:\n${consoleErrors.join('\n')}`);

  const heading = page.locator('.detail-pane .messages').getByText('Production Markdown Check', { exact: true });
  const bold = page.locator('.detail-pane .messages strong', { hasText: 'bold markdown' });
  const cell = page.locator('.detail-pane .messages td', { hasText: 'vendor-markdown' });
  const code = page.locator('.detail-pane .messages pre code', { hasText: 'export const bundleOk = true;' });

  assert.equal(await heading.isVisible(), true, 'Expected rendered markdown heading to be visible');
  assert.equal(await bold.isVisible(), true, 'Expected rendered bold markdown to be visible');
  assert.equal(await cell.isVisible(), true, 'Expected rendered GFM table cell to be visible');
  assert.equal(await code.isVisible(), true, 'Expected rendered fenced code block to be visible');

  console.log('PASS: built production bundle renders ThreadDetail + MarkdownView with 0 pageerrors and 0 console errors');
} finally {
  await browser.close();
  await server.close();
}
