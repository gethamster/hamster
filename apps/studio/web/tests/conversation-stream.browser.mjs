// Real HTTP response bodies stay open after a reply, as the live agent stream does.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium, webkit } from 'playwright';
import { createServer } from 'vite';

const requests = [];
const streams = [];
const streamQueries = [];
const reads = { threads: 0, snapshot: 0, presentation: 0, connections: 0, organization: 0 };
const session = { user: { id: 'recovery-user', name: 'Fixture' }, csrfToken: 'test', organizations: [{ id: 'org', name: 'Fixture' }], projects: [{ id: 'project', orgId: 'org', name: 'Project' }] };
let inputs = [], connections = [], replyOnOpen = true;
let startingStreams = 5;
let retainedStreams = 0;
let interruptedStreams = 0;
let presentationFailures = 3;
const retainedQueries = [];
const sockets = new Set();
const root = fileURLToPath(new URL('..', import.meta.url));
const json = (response, body) => { response.setHeader('Content-Type', 'application/json'); response.end(JSON.stringify(body)); };
const server = await createServer({ root, server: { host: '127.0.0.1', port: 0 }, plugins: [{
  name: 'open-conversation-stream-fixture',
  configureServer(server) {
    server.middlewares.use(async (request, response, next) => {
      const path = new URL(request.url, 'http://fixture').pathname;
      if (path === '/auth/session') return json(response, session);
      if (!path.startsWith('/api/v1/')) return next();
      if (path === '/api/v1/refused-stream') {
        response.statusCode = 403;
        return json(response, { code: 'access_revoked', error: 'You no longer have access to this conversation.' });
      }
      if (path === '/api/v1/threads') { reads.threads++; return json(response, []); }
      if (path === '/api/v1/intelligence/presentation') {
        if (!new URL(request.url, 'http://fixture').searchParams.has('conversationId')) { reads.organization++; return json(response, {}); }
        reads.presentation++;
        if (presentationFailures > 0) {
          presentationFailures--;
          response.statusCode = 503;
          return json(response, { code: 'agent_session_starting', retryable: true, error: 'The agent session is starting. Retry with the same operation ID.' });
        }
        return json(response, { inputs });
      }
      if (path.endsWith('/outbound-connections')) { reads.connections++; return json(response, { requests: connections }); }
      const conversation = { id: 'old', orgId: 'org', projectId: 'project', scope: 'personal', title: 'Conversation', messages: [], agentSessionId: 'active-session', streamCursor: { sessionId: 'active-session', nextIndex: 7 } };
      if (path === '/api/v1/conversations') return json(response, [conversation]);
      if (path === '/api/v1/conversations/old') { reads.snapshot++; return json(response, conversation); }
      if (path.endsWith('/messages')) {
        let body = ''; for await (const chunk of request) body += chunk;
        requests.push({ body: JSON.parse(body), acknowledge: () => json(response, { agentSessionId: 'active-session' }) });
        return; // The test controls delivery acknowledgement independently of streaming.
      }
      if (path.endsWith('/stream')) {
        if (retainedStreams > 0) {
          retainedStreams--;
          retainedQueries.push(new URL(request.url, 'http://fixture').searchParams);
          response.statusCode = 503;
          return json(response, { code: 'agent_session_starting', retryable: true, error: 'The agent session is starting. Retry with the same operation ID.' });
        }
        if (interruptedStreams > 0) {
          interruptedStreams--;
          response.statusCode = 503;
          return json(response, { error: 'The connection was interrupted.' });
        }
        if (startingStreams > 0) {
          startingStreams--;
          response.statusCode = 503;
          return json(response, { code: 'workspace_starting', error: "Chief's workspace is starting." });
        }
        response.setHeader('Content-Type', 'application/x-ndjson');
        response.flushHeaders();
        streamQueries.push(new URL(request.url, 'http://fixture').searchParams);
        if (replyOnOpen) {
          if (requests.length) response.write(JSON.stringify({ type: 'message.received', meta: { id: `received-${requests.length}` }, data: { turnId: `turn-${streams.length}`, message: requests.at(-1).body.text } }) + '\n');
          response.write(JSON.stringify({ type: 'message.completed', meta: { id: `reply-${streams.length}` }, data: { turnId: `turn-${streams.length}`, message: streams.length ? 'Reply received' : 'Live history' } }) + '\n');
        }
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
async function waitFor(predicate, attempts = 100) { for (let i = 0; i < attempts; i++) { if (predicate()) return; await new Promise(resolve => setTimeout(resolve, 20)); } assert.ok(predicate(), 'Expected fixture request'); }

try {
  await page.addInitScript(() => sessionStorage.setItem('studio:recovery-user:org:project:chief', 'old'));
  await page.goto(`${server.resolvedUrls.local[0]}#system`);
  await page.getByText('Live history', { exact: true }).waitFor();
  await waitFor(() => presentationFailures === 0 && reads.presentation === 4, 500);
  assert.equal(await page.getByRole('alert').count(), 0, 'An ancillary readiness read recovers without a technical error.');
  assert.equal(startingStreams, 0, 'Chief reconnects automatically through repeated workspace startup responses.');
  assert.equal(await page.getByRole('alert').count(), 0, 'Workspace startup does not ask the member to retry a saved message.');
  assert.equal(streamQueries[0].get('sessionId'), 'active-session');
  assert.equal(streamQueries[0].get('startIndex'), '7', 'Opening Chief resumes live events from the stored snapshot.');
  await waitFor(() => reads.threads && reads.presentation && reads.connections);
  const idleReads = { ...reads };
  assert.equal(idleReads.organization, 0, 'Chief does not load the organization-wide presentation.');
  await page.waitForTimeout(3200);
  assert.deepEqual(reads, idleReads, 'Idle Chief issues no repeated snapshot, thread, presentation or connection reads.');
  await input.fill('First message');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  await waitFor(() => requests.length === 1);
  assert.equal(await input.isDisabled(), true, 'Delivery acknowledgement is still pending.');
  assert.equal(await page.getByRole('log', { name: 'Conversation', exact: true }).getByText('First message', { exact: true }).count(), 1, 'The outgoing message appears before acknowledgement.');
  await waitFor(() => streams[0].destroyed);
  retainedStreams = 5;
  interruptedStreams = 1;
  const snapshotsBeforeRecovery = reads.snapshot;
  requests[0].acknowledge();
  await page.getByText('Reply received', { exact: true }).waitFor();
  assert.equal(retainedStreams, 0, 'Retained session recovery continues beyond three stream attempts.');
  assert.equal(interruptedStreams, 0, 'An ordinary transient failure after readiness recovery is retried.');
  assert.equal(reads.snapshot, snapshotsBeforeRecovery + 1, 'Only the ordinary transient failure reconciles the snapshot.');
  assert.equal(requests.length, 1, 'Recovery never resubmits the accepted message.');
  assert.equal(await page.getByRole('alert').count(), 0, 'Retained session recovery does not display a transient technical error.');
  for (const query of retainedQueries) {
    assert.equal(query.get('sessionId'), 'active-session');
    assert.equal(query.get('startIndex'), streamQueries[1].get('startIndex'), 'Recovery preserves its stream cursor.');
  }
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
  await waitFor(() => streams.length === 4);
  const current = streams.at(-1);
  const startIndex = Number(streamQueries.at(-1).get('startIndex'));
  inputs = [{ id: 'question', inputRequestId: 'question', state: 'pending', title: 'Live question', kind: 'question' }];
  connections = [{ id: 'live', label: 'Fixture', credentialOwnerId: 'recovery-user', state: 'pending', verified: false, challengeUrl: '/api/v1/outbound-connections/live/challenge' }];
  current.write(JSON.stringify({ type: 'input.requested', meta: { id: 'input-event' }, data: {} }) + '\n');
  current.write(JSON.stringify({ type: 'authorization.required', meta: { id: 'auth-event' }, data: {} }) + '\n');
  await page.getByText('Live question', { exact: true }).waitFor();
  const connect = page.getByText('Connect Fixture', { exact: true });
  await connect.waitFor();
  assert.equal(await connect.getAttribute('href'), `${server.resolvedUrls.local[0]}api/v1/outbound-connections/live/challenge`);
  const beforeRenewal = { ...reads };
  replyOnOpen = false;
  current.end('{"$eve":"stream.lease-ended","version":1}\n');
  await waitFor(() => streams.length === 5);
  assert.equal(Number(streamQueries.at(-1).get('startIndex')), startIndex + 4, 'Renewal resumes after the last event, excluding the lease marker.');
  assert.deepEqual(reads, beforeRenewal, 'A normal lease renewal only reconnects the stream.');

  const interrupted = streams.at(-1);
  interrupted.end(JSON.stringify({ type: 'turn.started', meta: { id: 'interrupted-turn' }, data: { turnId: 'recover' } }) + '\n');
  await waitFor(() => streams.length === 6);
  assert.equal(reads.snapshot, beforeRenewal.snapshot + 1, 'An interrupted active turn reconciles its snapshot once.');
  const recovered = streams.at(-1);
  recovered.write(JSON.stringify({ type: 'message.completed', meta: { id: 'recovered-reply' }, data: { turnId: 'recover', message: 'Recovered reply' } }) + '\n');
  recovered.write(JSON.stringify({ type: 'turn.completed', meta: { id: 'recovered-turn' }, data: { turnId: 'recover' } }) + '\n');
  await page.getByText('Recovered reply', { exact: true }).waitFor();
  await page.getByRole('button', { name: 'Send message', exact: true }).waitFor();

  await page.getByRole('button', { name: 'Threads', exact: true }).click();
  await waitFor(() => reads.threads > beforeRenewal.threads && reads.organization > 0 && streams.at(-1).destroyed);
  const refusal = await page.evaluate(async () => {
    const { consumeNdjson } = await import('/src/api.ts');
    try {
      await consumeNdjson('/api/v1/refused-stream', () => {}, new AbortController().signal);
    } catch (error) {
      return { message: error.message, status: error.status, code: error.code };
    }
  });
  assert.deepEqual(refusal, { message: 'You no longer have access to this conversation.', status: 403, code: 'access_revoked' });
  assert.deepEqual(errors, []);
  console.log('PASS idle Chief does not poll, stream leases resume by cursor, live requests appear, and sends preserve focus and delivery');
} finally {
  await browser.close();
  for (const socket of sockets) socket.destroy();
  await server.close();
}
