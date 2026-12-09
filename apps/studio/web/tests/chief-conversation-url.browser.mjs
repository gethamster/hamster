// End-to-end browser test for syncing active Chief conversation ID into Studio's URL hash
// (#system&conversation=<id>), reload preservation, Cmd+K opening, New chat / Chief nav reset,
// Back/Forward history navigation, missing-conversation handling, and project switching.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const root = fileURLToPath(new URL('..', import.meta.url));
const ORG_ID = '11111111-1111-4111-8111-111111111111';
const PROJECT_A = '22222222-2222-4222-8222-222222222222';
const PROJECT_B = '33333333-3333-4333-8333-333333333333';
const CONV_CREATED = '44444444-4444-4444-8444-444444444444';
const CONV_EXISTING = '55555555-5555-4555-8555-555555555555';
const CONV_MISSING = '66666666-6666-4666-8666-666666666666';

const session = {
  user: { id: 'edwin', name: 'Edwin Chow', email: 'edwin@tryhamster.com' },
  csrfToken: 'test',
  organizations: [{ id: ORG_ID, name: 'Hamster' }],
  projects: [
    { id: PROJECT_A, orgId: ORG_ID, name: 'oss-system' },
    { id: PROJECT_B, orgId: ORG_ID, name: 'oss-website' },
  ],
};

const now = new Date().toISOString();
const conversations = new Map([
  [CONV_EXISTING, {
    id: CONV_EXISTING,
    orgId: ORG_ID,
    projectId: PROJECT_A,
    scope: 'personal',
    title: 'Release readiness check',
    startedBy: 'studio',
    client: null,
    createdAt: now,
    firstAsk: 'Check release readiness',
    produced: [],
    waiting: 0,
    endedQuestions: 0,
    state: 'active',
    agentSessionId: null,
    events: [
      { type: 'message.received', meta: { id: 'ex-1', at: now }, data: { sequence: 1, turnId: 't1', message: 'Check release readiness' } },
      { type: 'message.completed', meta: { id: 'ex-2', at: now }, data: { sequence: 1, turnId: 't1', stepIndex: 0, message: 'All checks are green.' } },
    ],
    pendingMessages: [],
  }],
]);

const sockets = new Set();
const json = (res, body, status = 200) => {
  res.statusCode = status;
  res.setHeader('Content-Type', 'application/json');
  res.end(JSON.stringify(body));
};

const server = await createServer({
  root,
  server: { host: '127.0.0.1', port: 0 },
  plugins: [{
    name: 'chief-conversation-url-fixture',
    configureServer(server) {
      server.middlewares.use(async (req, res, next) => {
        const url = new URL(req.url, 'http://fixture');
        const path = url.pathname;
        if (path === '/auth/session') return json(res, session);
        if (!path.startsWith('/api/v1/')) return next();
        if (path.endsWith('/first-run')) return json(res, { sourceConnected: true, localAgentConnected: true, codingSubscription: false, hostedCoding: true, ourGitAvailable: false, ourGitCreationAvailable: false });
        if (path === '/api/v1/threads') return json(res, []);
        if (path === '/api/v1/projects') return json(res, session.projects);
        if (path === '/api/v1/conversations' && req.method === 'GET') {
          const projectId = url.searchParams.get('projectId');
          const list = [...conversations.values()]
            .filter(item => !projectId || item.projectId === projectId)
            .map(({ events: _e, pendingMessages: _p, agentSessionId: _s, ...summary }) => summary);
          return json(res, list);
        }
        if (path === '/api/v1/conversations' && req.method === 'POST') {
          const created = {
            id: CONV_CREATED,
            orgId: ORG_ID,
            projectId: PROJECT_A,
            scope: 'personal',
            title: 'Sync Chief URL hash',
            startedBy: 'studio',
            client: null,
            createdAt: now,
            firstAsk: 'Sync Chief URL hash',
            produced: [],
            waiting: 0,
            endedQuestions: 0,
            state: 'active',
            agentSessionId: 'wrun_created_1',
            events: [],
            pendingMessages: [],
          };
          conversations.set(CONV_CREATED, created);
          return json(res, created);
        }
        const convMatch = /^\/api\/v1\/conversations\/([^/]+)$/.exec(path);
        if (convMatch && req.method === 'GET') {
          const id = decodeURIComponent(convMatch[1]);
          const found = conversations.get(id);
          if (!found) return json(res, { error: 'Conversation not found.' }, 404);
          return json(res, found);
        }
        const msgMatch = /^\/api\/v1\/conversations\/([^/]+)\/messages$/.exec(path);
        if (msgMatch && req.method === 'POST') {
          const id = decodeURIComponent(msgMatch[1]);
          let body = '';
          for await (const chunk of req) body += chunk;
          const post = JSON.parse(body);
          const found = conversations.get(id);
          const deliveryId = `edwin:${post.operationId}`;
          if (found) {
            found.firstAsk = found.firstAsk || post.text;
            found.events.push(
              { type: 'message.received', meta: { id: `m-${post.operationId}`, at: now, deliveryIds: [deliveryId] }, data: { sequence: 1, turnId: 't1', message: post.text } },
              { type: 'message.completed', meta: { id: `a-${post.operationId}`, at: now }, data: { sequence: 1, turnId: 't1', stepIndex: 0, message: 'Synced the Chief URL.' } },
            );
          }
          return json(res, { conversationId: id, operationId: post.operationId, deliveryId, state: 'complete', result: { agentSessionId: 'wrun_created_1' } });
        }
        const streamMatch = /^\/api\/v1\/conversations\/([^/]+)\/stream$/.exec(path);
        if (streamMatch) {
          const id = decodeURIComponent(streamMatch[1]);
          const found = conversations.get(id);
          res.setHeader('Content-Type', 'application/x-ndjson');
          res.flushHeaders();
          if (found) {
            for (const ev of found.events) res.write(JSON.stringify(ev) + '\n');
          }
          res.end();
          return;
        }
        if (path === '/api/v1/intelligence/presentation') return json(res, { inputs: [], records: [] });
        if (path.endsWith('/outbound-connections')) return json(res, { requests: [] });
        if (path.endsWith('/ended-questions')) return json(res, { endedQuestions: [] });
        if (path.includes('/knowledge/')) return json(res, { documents: [] });
        if (path.includes('/releases/changes')) return json(res, { changes: [] });
        return json(res, {});
      });
    },
  }],
});

await server.listen();
server.httpServer.on('connection', s => { sockets.add(s); s.on('close', () => sockets.delete(s)); });

const browser = await chromium.launch({
  ...(process.env.CHROME_EXECUTABLE ? { executablePath: process.env.CHROME_EXECUTABLE }
    : process.platform === 'darwin' ? { executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' } : {}),
  headless: true,
});
const errors = [];

try {
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  page.on('pageerror', error => errors.push(error.message));
  const base = server.resolvedUrls.local[0];

  // 1. The instance root opens empty Chief home.
  await page.goto(base);
  await page.getByRole('heading', { name: 'What should Chief work on?' }).waitFor();
  assert.equal(await page.evaluate(() => window.location.hash), '');

  // 2. Sending the first message updates URL hash to #system&conversation=<id>.
  const composer = page.getByRole('textbox', { name: 'Message Chief', exact: true });
  await composer.fill('Sync Chief URL hash');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  await page.waitForFunction(expected => window.location.hash === expected, `#system&conversation=${CONV_CREATED}`);
  await page.getByText('Synced the Chief URL.', { exact: true }).waitFor();

  // 3. Reloading preserves the exact conversation (title + messages), not empty home.
  await page.reload();
  await page.getByText('Synced the Chief URL.', { exact: true }).waitFor();
  assert.equal(await page.evaluate(() => window.location.hash), `#system&conversation=${CONV_CREATED}`);
  assert.equal(await page.getByRole('heading', { name: 'What should Chief work on?' }).count(), 0);

  // 4. Opening an existing conversation via Search updates URL hash to #system&conversation=<existingId>.
  await page.getByRole('button', { name: 'Search', exact: true }).click();
  await page.getByRole('option', { name: /Release readiness check/ }).click();
  await page.waitForFunction(expected => window.location.hash === expected, `#system&conversation=${CONV_EXISTING}`);
  await page.getByText('All checks are green.', { exact: true }).waitFor();

  // 5. Browser Back navigates between conversations and bare #system cleanly; Forward returns.
  await page.goBack();
  await page.waitForFunction(expected => window.location.hash === expected, `#system&conversation=${CONV_CREATED}`);
  await page.getByText('Synced the Chief URL.', { exact: true }).waitFor();

  await page.goBack();
  await page.waitForFunction(() => window.location.hash === '');
  await page.getByRole('heading', { name: 'What should Chief work on?' }).waitFor();

  await page.goForward();
  await page.waitForFunction(expected => window.location.hash === expected, `#system&conversation=${CONV_CREATED}`);
  await page.getByText('Synced the Chief URL.', { exact: true }).waitFor();

  // 6. Clicking + (New chat) returns to bare #system empty home, and Back returns to the conversation.
  await page.getByRole('button', { name: 'New chat', exact: true }).click();
  await page.waitForFunction(() => window.location.hash === '#system');
  await page.getByRole('heading', { name: 'What should Chief work on?' }).waitFor();

  await page.goBack();
  await page.waitForFunction(expected => window.location.hash === expected, `#system&conversation=${CONV_CREATED}`);
  await page.getByText('Synced the Chief URL.', { exact: true }).waitFor();

  // 7. Clicking Chief in the sidebar returns to bare #system empty home, and Back returns.
  await page.getByRole('button', { name: 'Chief', exact: true }).click();
  await page.waitForFunction(() => window.location.hash === '#system');
  await page.getByRole('heading', { name: 'What should Chief work on?' }).waitFor();

  await page.goBack();
  await page.waitForFunction(expected => window.location.hash === expected, `#system&conversation=${CONV_CREATED}`);
  await page.getByText('Synced the Chief URL.', { exact: true }).waitFor();

  // 8. Switching projects while in a Chief conversation resets to bare #system empty home, and Back returns to the conversation & its project.
  await page.getByRole('combobox', { name: /^Project(?::|$)/ }).click();
  await page.getByRole('option', { name: 'oss-website', exact: true }).click();
  await page.waitForFunction(() => window.location.hash === '#system');
  await page.getByRole('heading', { name: 'What should Chief work on?' }).waitFor();

  await page.goBack();
  await page.waitForFunction(expected => window.location.hash === expected, `#system&conversation=${CONV_CREATED}`);
  await page.getByText('Synced the Chief URL.', { exact: true }).waitFor();
  await page.waitForFunction(() => document.querySelector('[role="combobox"][aria-label^="Project"]')?.getAttribute('aria-label') === 'Project: oss-system' || document.querySelector('[role="combobox"][aria-label^="Project"]')?.textContent?.includes('oss-system'));

  // 9. Unknown conversation ID shows refusal alert cleanly and New chat recovers to #system.
  await page.evaluate(id => { window.location.hash = `#system&conversation=${id}`; }, CONV_MISSING);
  await page.getByRole('alert').filter({ hasText: 'Conversation not found.' }).waitFor();
  await page.getByRole('button', { name: 'New chat', exact: true }).click();
  await page.waitForFunction(() => window.location.hash === '#system');
  await page.getByRole('heading', { name: 'What should Chief work on?' }).waitFor();

  // 10. Knowledge hash with system=true routes to Knowledge, not Chief.
  await page.evaluate(project => { window.location.hash = `#knowledge&project=${project}&system=true`; }, PROJECT_A);
  await page.getByRole('heading', { name: 'Knowledge', exact: true }).waitFor();

  assert.deepEqual(errors, [], `Unexpected page errors: ${errors.join('; ')}`);
  console.log('PASS Chief conversation URL hash sync: first send, reload, Search, Back/Forward, New chat, Chief nav, project switch, 404 recovery, and Knowledge system=true disambiguation.');
} finally {
  await browser.close();
  for (const s of sockets) s.destroy();
  await server.close();
}
