// Real HTTP response bodies stay open after a reply, as the live agent stream does.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium, webkit } from 'playwright';
import { createServer } from 'vite';

const requests = [];
const streams = [];
const streamQueries = [];
const sockets = new Set();
const root = fileURLToPath(new URL('..', import.meta.url));
const json = (response, body) => { response.setHeader('Content-Type', 'application/json'); response.end(JSON.stringify(body)); };
const server = await createServer({ root, server: { host: '127.0.0.1', port: 0 }, plugins: [{
  name: 'open-conversation-stream-fixture',
  configureServer(server) {
    server.middlewares.use(async (request, response, next) => {
      const path = new URL(request.url, 'http://fixture').pathname;
      if (!path.startsWith('/api/v1/')) return next();
      if (path === '/api/v1/intelligence/presentation') return json(response, {});
      if (path.endsWith('/outbound-connections')) return json(response, { requests: [] });
      const conversation = { id: 'old', orgId: 'org', projectId: 'project', scope: 'personal', title: 'Conversation', messages: [], agentSessionId: 'active-session', streamCursor: { sessionId: 'active-session', nextIndex: 7 } };
      if (path === '/api/v1/conversations') return json(response, [conversation]);
      if (path === '/api/v1/conversations/old') return json(response, conversation);
      if (path.endsWith('/messages')) {
        let body = ''; for await (const chunk of request) body += chunk;
        requests.push({ body: JSON.parse(body), acknowledge: () => json(response, {}) });
        return; // The test controls delivery acknowledgement independently of streaming.
      }
      if (path.endsWith('/stream')) {
        response.setHeader('Content-Type', 'application/x-ndjson');
        response.flushHeaders();
        streamQueries.push(new URL(request.url, 'http://fixture').searchParams);
        if (requests.length) response.write(JSON.stringify({ type: 'message.received', meta: { id: `received-${requests.length}` }, data: { turnId: `turn-${streams.length}`, message: requests.at(-1).body.text } }) + '\n');
        response.write(JSON.stringify({ type: 'message.completed', meta: { id: `reply-${streams.length}` }, data: { turnId: `turn-${streams.length}`, message: streams.length ? 'Reply received' : 'Live history' } }) + '\n');
        streams.push(response);
        return; // Deliberately no EOF after the completed response event.
      }
      response.statusCode = 404; json(response, { error: `Unexpected fixture request: ${path}` });
    });
  },
}] });
await server.listen();
server.httpServer.on('connection', socket => { sockets.add(socket); socket.on('close', () => sockets.delete(socket)); });
const browser = process.env.BROWSER === 'webkit'
  ? await webkit.launch({ headless: true })
  : await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage();
const errors = []; page.on('pageerror', error => errors.push(error.message));
const input = page.getByRole('textbox', { name: 'Message Chief', exact: true });
const settle = () => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
async function waitFor(predicate) { for (let i = 0; i < 100; i++) { if (predicate()) return; await new Promise(resolve => setTimeout(resolve, 20)); } assert.ok(predicate(), 'Expected fixture request'); }

try {
  await page.addInitScript(() => sessionStorage.setItem('studio:recovery-user:org:project:chief', 'old'));
  await page.goto(`${server.resolvedUrls.local[0]}tests/conversation-recovery.html`);
  await page.getByText('Live history', { exact: true }).waitFor();
  assert.equal(streamQueries[0].get('sessionId'), 'active-session');
  assert.equal(streamQueries[0].get('startIndex'), '7', 'Opening Chief resumes live events from the stored snapshot.');
  await input.fill('First message');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  await waitFor(() => requests.length === 1);
  assert.equal(await input.isDisabled(), true, 'Delivery acknowledgement is still pending.');
  assert.equal(await page.getByRole('log', { name: 'Conversation', exact: true }).getByText('First message', { exact: true }).count(), 1, 'The outgoing message appears before acknowledgement.');
  await waitFor(() => streams[0].destroyed);
  requests[0].acknowledge();
  await page.getByText('Reply received', { exact: true }).waitFor();
  await settle();
  assert.equal(streams[1].writableEnded, false, 'The HTTP reply stream remains open.');
  assert.equal(await input.isEditable(), true, 'An accepted message must not lock the composer until stream EOF.');
  assert.equal(await input.evaluate(element => document.activeElement === element), true, 'Accepted sends restore input focus.');
  assert.equal(await page.getByRole('button', { name: 'New conversation', exact: true }).isEnabled(), true);
  await page.keyboard.type('Second message');
  assert.equal(await input.inputValue(), 'Second message');
  await input.press('Enter');
  await waitFor(() => requests.length === 2 && streams[1].destroyed);
  await settle();
  assert.equal(await input.isDisabled(), true, 'Cancelling the first stream must not release a newer pending send.');
  assert.equal(await input.inputValue(), 'Second message', 'Old stream cleanup cannot clear the newer draft.');
  assert.equal(requests[1].body.text, 'Second message');
  assert.notEqual(requests[1].body.operationId, requests[0].body.operationId);
  requests[1].acknowledge();
  await waitFor(() => streams.length === 3);
  await settle();
  assert.equal(await input.isEditable(), true);
  assert.equal(await input.evaluate(element => document.activeElement === element), true, 'Enter submission also restores focus while its stream remains open.');
  await page.keyboard.type('Keep this next draft');
  streams[2].write('invalid stream event\n');
  await page.getByRole('alert').waitFor();
  assert.equal(await input.isEditable(), true, 'An observation error does not undo accepted delivery.');
  assert.equal(await input.inputValue(), 'Keep this next draft');
  assert.equal(await page.getByRole('button', { name: 'Retry message', exact: true }).count(), 0);
  assert.equal(await page.evaluate(() => sessionStorage.getItem('studio:recovery-user:operation:chief-message:old')), null);
  await input.press('Enter');
  await waitFor(() => requests.length === 3);
  await page.getByRole('button', { name: 'Conversation history', exact: true }).click();
  await page.getByRole('button', { name: 'Conversation history', exact: true }).click();
  assert.equal(await input.isDisabled(), true);
  requests[2].acknowledge();
  await page.waitForFunction(() => !document.querySelector('#system-message')?.disabled);
  assert.equal(await input.isEditable(), true, 'Navigation may cancel observation but cannot leave an acknowledged send pending.');
  assert.equal(await input.inputValue(), '', 'An accepted draft is cleared even when navigation cancelled observation.');
  assert.deepEqual(errors, []);
  console.log('PASS open reply streams preserve editing, focus, next-send isolation, and accepted delivery');
} finally {
  await browser.close();
  for (const socket of sockets) socket.destroy();
  await server.close();
}
