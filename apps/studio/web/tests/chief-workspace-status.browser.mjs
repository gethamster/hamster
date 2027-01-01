// The Chief pane's status line for a workspace that is not started yet goes away when it has started.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const root = fileURLToPath(new URL('..', import.meta.url));
const server = await createServer({ root, server: { host: '127.0.0.1', port: 0 } });
const sockets = new Set();
server.httpServer.on('connection', socket => { sockets.add(socket); socket.on('close', () => sockets.delete(socket)); });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage();
page.setDefaultTimeout(8000);
const waiting = "Starting Chief…";
const json = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
const events = [
  { type: 'message.received', meta: { id: 'asked' }, data: { message: 'What can you do?', turnId: 'turn' } },
  { type: 'message.completed', meta: { id: 'answered' }, data: { message: 'I can help the team.', turnId: 'turn' } },
  { type: 'turn.completed', meta: { id: 'finished' }, data: { turnId: 'turn' } },
];
let started = false, reads = 0;
const errors = [];
page.on('pageerror', error => errors.push(error.message));
try {
  await page.route('**/auth/session', route => json(route, { user: { id: 'recovery-user', name: 'Recovery test', email: null }, csrfToken: 'test', organizations: [{ id: 'org', name: 'Org' }], projects: [] }));
  await page.route('**/api/v1/**', async route => {
    const path = new URL(route.request().url()).pathname;
    if (path.endsWith('/outbound-connections')) return json(route, { requests: [] });
    if (path === '/api/v1/intelligence/presentation') {
      reads++;
      return started ? json(route, { inputs: [], records: [] }) : json(route, { error: waiting }, 503);
    }
    const conversation = { id: 'old', orgId: 'org', projectId: 'project', scope: 'personal', title: 'Chief', events, agentSessionId: 'ready' };
    if (path === '/api/v1/conversations') return json(route, [conversation]);
    if (path === '/api/v1/conversations/old') return json(route, conversation);
    if (path.endsWith('/stream')) return route.fulfill({ status: 200, contentType: 'application/x-ndjson', body: events.map(event => JSON.stringify(event)).join('\n') + '\n' });
    return json(route, {});
  });
  await page.goto(`${server.resolvedUrls.local[0]}tests/chief-workspace-status.html`);
  const log = page.getByRole('log', { name: 'Conversation', exact: true });
  await log.getByText('I can help the team.', { exact: true }).waitFor();
  await log.getByText(waiting, { exact: true }).waitFor();
  started = true;
  await log.getByText(waiting, { exact: true }).waitFor({ state: 'detached' });
  assert.ok(reads >= 2, 'The read is made again without a new message or a reload.');
  assert.deepEqual(errors, []);
  console.log('chief workspace status line clears once the workspace has started');
} finally {
  await browser.close();
  for (const socket of sockets) socket.destroy();
  await server.close();
}
