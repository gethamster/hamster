// Real HTTP response bodies stay open after a reply, as the live agent stream does.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { chromium, webkit } from 'playwright';
import { createServer } from 'vite';
import { evidence } from './thread-activity-fixture.mjs';
import { noToast } from './toasts.mjs';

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
let ownScenario;
const ownActivity = "[data-thread-activity='chief-response']";
const ownMark = `${ownActivity} [data-thread-activity-mark]`;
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
      const conversation = { id: 'old', orgId: 'org', projectId: 'project', scope: 'personal', title: 'Conversation', produced: [], waiting: 0, messages: [], agentSessionId: 'active-session', streamCursor: { sessionId: 'active-session', nextIndex: 7 } };
      if (ownScenario && (path === '/api/v1/conversations' || path === '/api/v1/conversations/old' || path.endsWith('/stream') || path === '/api/v1/conversations/old/messages')) {
        const fixture = ownScenario;
        if (path === '/api/v1/conversations/old/messages') {
          let body = ''; for await (const chunk of request) body += chunk;
          const post = JSON.parse(body);
          fixture.posts.push(post);
          fixture.agentSessionId = fixture.postSessionId;
          return json(response, { conversationId: 'old', operationId: post.operationId, state: 'complete', deliveryId: `runtime:${post.operationId}`, result: { agentSessionId: fixture.postSessionId } });
        }
        const snapshot = { ...conversation, agentSessionId: fixture.agentSessionId, streamCursor: fixture.agentSessionId ? conversation.streamCursor : null, events: fixture.events, pendingMessages: fixture.pendingMessages };
        if (path === '/api/v1/conversations') return json(response, [snapshot]);
        const kind = path.endsWith('/stream') ? 'stream' : 'snapshot';
        fixture.contacts[kind]++;
        if (fixture.hold[kind]) { fixture.held.push({ kind, response }); return; }
        if (fixture.status[kind]) {
          response.statusCode = fixture.status[kind];
          return json(response, { code: 'access_revoked', error: fixture.error });
        }
        if (kind === 'snapshot') return json(response, snapshot);
        response.setHeader('Content-Type', 'application/x-ndjson');
        response.flushHeaders();
        fixture.streams.push(response);
        return;
      }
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
// A refusal of the conversation shows in the conversation, never in the composer's error slot.
const conversationAlert = text => page.getByRole('log', { name: 'Conversation', exact: true }).getByRole('alert').filter({ hasText: text });
// The page says its own sentence for a 403, and Studio's for every other refusal.
const NO_ACCESS = "You don't have access to this conversation.";
const composerAlerts = () => page.locator('form.chat-composer p.chat-composer-error').count();
// Chief opens as a new, empty chat; a member opens an earlier conversation from search.
async function openConversation() {
  await page.getByRole('button', { name: 'Search', exact: true }).click();
  await page.getByRole('option', { name: /Conversation/ }).first().click();
}
/** While Chief has a message or works on one, Stop takes the place of Send and Enter sends nothing. */
async function assertSendHeld(fixture, message) {
  const posts = fixture.posts.length;
  assert.equal(await page.getByRole('button', { name: 'Stop work', exact: true }).isEnabled(), true, message);
  assert.equal(await page.getByRole('button', { name: 'Send message', exact: true }).count(), 0, message);
  assert.equal(await page.getByRole('log', { name: 'Conversation', exact: true }).getAttribute('aria-busy'), 'true', message);
  await input.fill('A second message too early');
  await input.press('Enter');
  await settle();
  assert.equal(fixture.posts.length, posts, message);
  await input.fill('');
}
async function waitFor(predicate, attempts = 100) { for (let i = 0; i < attempts; i++) { if (predicate()) return; await new Promise(resolve => setTimeout(resolve, 20)); } assert.ok(predicate(), 'Expected fixture request'); }

try {
  await page.goto(`${server.resolvedUrls.local[0]}#system`);
  await openConversation();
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
  assert.equal(await page.getByRole('button', { name: 'New chat', exact: true }).isEnabled(), true);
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
  const snapshotsBeforeInvalid = reads.snapshot;
  streams[2].write('invalid stream event\n');
  await waitFor(() => reads.snapshot > snapshotsBeforeInvalid);
  await settle();
  assert.equal(await page.getByRole('alert').count(), 0, 'A failed observation is silent: the snapshot read carries on.');
  assert.equal(await input.isEditable(), true, 'An observation error does not undo accepted delivery.');
  assert.equal(await input.inputValue(), 'Keep this next draft');
  assert.equal(await page.getByRole('button', { name: 'Retry message', exact: true }).count(), 0);
  assert.equal(await page.evaluate(() => sessionStorage.getItem('studio:recovery-user:operation:chief-message:old')), null);
  await input.press('Enter');
  await waitFor(() => requests.length === 3);
  // Leave Chief and come back to the same conversation while the send is pending.
  await page.getByRole('button', { name: 'Threads', exact: true }).click();
  await page.evaluate(() => { window.location.hash = '#system&conversation=old'; });
  assert.equal(await input.isDisabled(), true);
  requests[2].acknowledge();
  await page.waitForFunction(() => !document.querySelector('#system-message')?.disabled);
  assert.equal(await input.isEditable(), true, 'Navigation may cancel observation but cannot leave an acknowledged send pending.');
  assert.equal(await input.inputValue(), '', 'An accepted draft is cleared even when navigation cancelled observation.');
  await waitFor(() => streams.length === 4);
  const current = streams.at(-1);
  const startIndex = Number(streamQueries.at(-1).get('startIndex'));
  inputs = [{ id: 'question', inputRequestId: 'question', state: 'pending', title: 'Live question', question: 'Live question', kind: 'question' }];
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
  // The question is answered first: while one waits, Stop takes the place of Send.
  inputs = [];
  recovered.write(JSON.stringify({ type: 'input.resolved', meta: { id: 'input-resolved' }, data: {} }) + '\n');
  recovered.write(JSON.stringify({ type: 'message.completed', meta: { id: 'recovered-reply' }, data: { turnId: 'recover', message: 'Recovered reply' } }) + '\n');
  recovered.write(JSON.stringify({ type: 'turn.completed', meta: { id: 'recovered-turn' }, data: { turnId: 'recover' } }) + '\n');
  await page.getByText('Recovered reply', { exact: true }).waitFor();
  await page.getByRole('button', { name: 'Send message', exact: true }).waitFor();

  await page.getByRole('button', { name: 'Threads', exact: true }).click();
  await waitFor(() => reads.threads > beforeRenewal.threads && streams.at(-1).destroyed);
  assert.equal(reads.organization, 0, 'The threads page reads no goal, initiative or measure records.');
  const refusal = await page.evaluate(async () => {
    const { consumeNdjson } = await import('/src/api.ts');
    try {
      await consumeNdjson('/api/v1/refused-stream', () => {}, new AbortController().signal);
    } catch (error) {
      return { message: error.message, status: error.status, code: error.code };
    }
  });
  assert.deepEqual(refusal, { message: 'You no longer have access to this conversation.', status: 403, code: 'access_revoked' });

  // Each case below loads its own Chief document, after the exact read and cursor checks above.
  const event = (type, turnId, data = {}) => ({ type, meta: { id: `own-${++eventSequence}` }, data: { turnId, ...data } });
  let eventSequence = 0;
  async function freshOwnScenario(events = [], options = {}) {
    await page.goto('about:blank');
    inputs = [];
    connections = [];
    ownScenario = { events, agentSessionId: 'active-session', postSessionId: 'replacement-session', posts: [], pendingMessages: [], streams: [], held: [], contacts: { stream: 0, snapshot: 0 }, status: {}, hold: {}, error: '', ...options };
    await page.goto(`${server.resolvedUrls.local[0]}#system`);
    await openConversation();
    await waitFor(() => options.hold?.snapshot ? ownScenario.held.some(item => item.kind === 'snapshot') : ownScenario.streams.length > 0);
    await input.waitFor();
    await settle();
    return ownScenario;
  }
  async function consumed(fixture, ...events) {
    const marker = `Consumed ${++eventSequence}`;
    fixture.streams.at(-1).write([...events, event('message.completed', 'barrier', { message: marker })].map(value => JSON.stringify(value)).join('\n') + '\n');
    await page.getByText(marker, { exact: true }).waitFor();
    await settle();
  }
  async function assertOwnMark(present, message) {
    assert.equal(await page.locator(ownMark).count(), present ? 1 : 0, message);
  }
  for (const terminal of ['turn.completed', 'turn.failed', 'turn.cancelled', 'session.completed', 'session.failed', 'session.cancelled']) {
    const fixture = await freshOwnScenario();
    await consumed(fixture, event('session.started', undefined, { sessionId: 'active-session' }));
    await assertOwnMark(false, 'A session alone is not confirmed turn work.');
    fixture.streams.at(-1).write(JSON.stringify(event('turn.started', 'own-turn')) + '\n' + JSON.stringify(event('reasoning.appended', 'own-turn', { reasoningDelta: 'Private reasoning' })) + '\n');
    await page.locator(ownActivity).getByText('Thinking…', { exact: true }).waitFor();
    await assertOwnMark(true, 'Actual thinking is shown beside the shared mark.');
    await consumed(fixture, event('message.appended', 'own-turn', { messageDelta: 'The reply has begun.' }));
    await page.getByText('The reply has begun.', { exact: true }).waitFor();
    await assertOwnMark(false, 'Streaming assistant text hides the working indicator.');
    assert.equal(await page.getByRole('button', { name: 'Stop work', exact: true }).isEnabled({ timeout: 5000 }), true, 'First assistant text does not finish the confirmed turn: it can still be stopped.');
    await consumed(fixture, event('action.started', 'own-turn'));
    await assertOwnMark(true, 'A subsequent tool call resumes the working indicator.');
    const genericLabels = await page.locator(ownActivity).getByText('Working on it…', { exact: true }).evaluateAll(elements => elements.map(element => {
      const box = element.getBoundingClientRect();
      return { width: box.width, height: box.height };
    }));
    assert.equal(await page.locator(ownActivity).getByRole('status').filter({ hasText: 'Working on it…' }).count(), 1, 'The working label remains exposed to assistive technology.');
    assert.ok(genericLabels.length > 0 && genericLabels.every(box => box.width > 1 && box.height > 1), 'Working on it is visibly rendered beside the mark.');
    if (terminal === 'turn.completed') await evidence(page, 'chief-own-turn-active.png');
    await consumed(fixture, event(terminal, terminal.startsWith('session.') ? undefined : 'own-turn'));
    await assertOwnMark(false, `${terminal} ends only Chief's own activity.`);
    const failedTurn = page.getByRole('log', { name: 'Conversation', exact: true }).locator('p.failed-turn[role="alert"]');
    if (terminal.endsWith('.failed')) {
      assert.equal(await failedTurn.filter({ hasText: 'Hamster stopped before it finished. Send a message to continue.' }).count(), 1, `${terminal} shows one failed-turn row in the conversation`);
      assert.equal(await composerAlerts(), 0, `${terminal} puts nothing in the composer's error slot`);
    } else assert.equal(await failedTurn.count(), 0, `${terminal} shows no failed-turn row`);
    assert.equal(fixture.streams.at(-1).writableEnded, false, 'Terminal work is consumed before HTTP EOF.');
    if (terminal === 'turn.completed') await evidence(page, 'chief-own-turn-ended.png');
    if (terminal.startsWith('session.')) {
      // A new session has its own stream: Studio's snapshot names it, and Chief follows it there.
      fixture.agentSessionId = `replacement-${terminal}`;
      const opened = fixture.streams.length;
      fixture.streams.at(-1).end();
      await waitFor(() => fixture.streams.length > opened, 250);
      await consumed(fixture, event('session.started'));
    }
    await consumed(fixture, event('turn.started', 'new-valid-turn'));
    await assertOwnMark(true, 'A genuinely new turn may work after a terminal turn.');
    assert.equal(await failedTurn.count(), 0, 'The next turn clears the failed-turn row');
  }

  // A failed model call reads through the one map from Studio's code to its sentence. The coded
  // event is the one the agent emits for Studio's coded 409 (`fixtures/failed-turns.json`,
  // checked against the agent's real output in `model_broker`'s end-to-end test). An agent from
  // before agent-harness level 2 sends Studio's sentence as the message instead, which shows only
  // when it is exactly one of Studio's sentences. The harness's typed failure reads as Studio's
  // sentence for its code, and an untyped one as a failed model call; the agent's message (here
  // a provider's upstream text) is nowhere on the page.
  {
    const { coded, upstream } = JSON.parse(await readFile(new URL('./fixtures/failed-turns.json', import.meta.url), 'utf8'));
    const { sentences, earlierSentences } = JSON.parse(await readFile(new URL('../src/model-refusals.json', import.meta.url), 'utf8'));
    const failedTurn = page.getByRole('log', { name: 'Conversation', exact: true }).locator('p.failed-turn[role="alert"]');
    for (const [name, data, shown] of [
      ['chief-coded-refusal', { ...coded.data, message: upstream }, sentences[coded.data.details.personFacingReason]],
      ['chief-earlier-agent', { code: 'MODEL_CALL_FAILED', message: earlierSentences[0] }, earlierSentences[0]],
      ['chief-uncoded-failure', { code: 'MODEL_CALL_FAILED', message: upstream }, 'A model call failed. The work before it stands. Send a message to continue.'],
      // Foundry, 25 November 2026: Studio could not admit the call. The row says Studio failed,
      // not the model, and names the harness's error id.
      ['chief-call-not-started', { code: 'MODEL_CALL_FAILED', message: 'Hosted model broker is unavailable.', details: { errorId: 'err_7c1' },
        failure: { success: false, code: 'model_call_not_started', reason: 'The model call did not start.', effect: 'none', retryable: false, next: 'Send a message.' } },
        'Hamster could not start the model call, so the model was not asked. Ask the people who run this Hamster installation to check Hamster, then send your message again. (Error err_7c1)'],
    ]) {
      const fixture = await freshOwnScenario();
      await consumed(fixture, event('turn.started', `${name}-turn`));
      await consumed(fixture, event(coded.type, `${name}-turn`, data));
      assert.equal(await failedTurn.filter({ hasText: shown }).count(), 1, `${name}: the failed-turn row shows ${shown}`);
      assert.equal(await page.getByText(upstream).count(), 0, `${name}: the upstream text is nowhere on the page`);
      assert.equal((await page.locator('body').innerText()).includes('org-7f3a'), false, `${name}: no part of the upstream text shows`);
      assert.equal(await composerAlerts(), 0, `${name}: nothing in the composer's error slot`);
      await themed(name);
      await consumed(fixture, event('turn.started', `${name}-next`));
      assert.equal(await failedTurn.count(), 0, `${name}: the next turn clears the row`);
    }
  }

  // A key the model server refused: the row names the connection and links the page where the key
  // can be replaced, in Studio's words for this person. The installation's own key keeps the text
  // of the failure, and the server's answer is nowhere on the page.
  {
    const { failures, refusedKey } = JSON.parse(await readFile(new URL('../src/turn-failures.json', import.meta.url), 'utf8'));
    const failedTurn = page.getByRole('log', { name: 'Conversation', exact: true }).locator('p.failed-turn[role="alert"]');
    const today = failures.model_configuration_invalid;
    const named = refusedKey.named.replace('{name}', 'Lab server');
    const asked = [];
    let answer = null;
    const hint = url => new URL(url).pathname === '/api/v1/models/rate-limit-hint';
    await page.route(hint, route => {
      asked.push(new URL(route.request().url()).searchParams.get('refused'));
      return route.fulfill({ json: { name: null, settings: '#settings/personal-inference?tab=models', askAdministrator: true, refusedKey: answer } });
    });
    for (const [name, next, href] of [
      ['chief-refused-key-admin', refusedKey.replace, '#settings/instance-inference?tab=connections'],
      ['chief-refused-key-member', refusedKey.ask, '#settings/instance-inference?tab=connections'],
      ['chief-refused-key-installation', null, null],
    ]) {
      answer = next && { reason: named, next };
      const fixture = await freshOwnScenario();
      await consumed(fixture, event('turn.started', `${name}-turn`));
      await consumed(fixture, event('step.started', `${name}-turn`, { stepIndex: 0, modelId: 'openai/stand-in-1' }));
      await consumed(fixture, event('turn.failed', `${name}-turn`, { code: 'MODEL_CALL_FAILED', message: 'Invalid API key sk-made-up',
        details: { errorId: name, statusCode: 401, upstreamType: 'authentication_error', upstreamMessage: 'Invalid API key sk-made-up', keyRefused: true },
        failure: { success: false, code: 'model_configuration_invalid', effect: 'none', retryable: false } }));
      const shown = next ? `${named} ${next}` : `${today.reason} ${today.next}`;
      await failedTurn.filter({ hasText: `${shown} (Error ${name})` }).waitFor();
      assert.equal(await failedTurn.count(), 1, `${name}: one failed-turn row`);
      assert.equal(asked.at(-1), 'openai', `${name}: the page asks Studio for the connection`);
      assert.deepEqual(await failedTurn.getByRole('link').evaluateAll(links => links.map(link => link.getAttribute('href'))), href ? [href] : [], `${name}: links`);
      assert.equal((await page.locator('body').innerText()).includes('sk-made-up'), false, `${name}: no part of the server's answer shows`);
      await themed(name);
      await consumed(fixture, event('turn.started', `${name}-next`));
      assert.equal(await failedTurn.count(), 0, `${name}: the next turn clears the row`);
    }
    await page.unroute(hint);
  }

  for (const source of ['stream', 'snapshot']) for (const status of [401, 403, 404]) {
    const fixture = await freshOwnScenario();
    await consumed(fixture, event('turn.started', 'access-turn'));
    await assertOwnMark(true);
    fixture.error = 'You no longer have access to this conversation.';
    fixture.status[source] = status;
    if (source === 'snapshot') fixture.hold.stream = true;
    fixture.streams.at(-1).end();
    await conversationAlert(status === 403 ? NO_ACCESS : fixture.error).waitFor();
    assert.equal(await composerAlerts(), 0, 'The refusal is not in the composer’s error slot.');
    await settle();
    assert.ok(fixture.contacts[source] > 0, `The actual conversation observation hits ${source} ${status}.`);
    await assertOwnMark(false, 'Access refusal clears confirmed activity.');
    assert.equal(await page.getByRole('log', { name: 'Conversation', exact: true }).getAttribute('aria-busy'), 'false', 'Access refusal clears responding as well as its mark.');
    await page.getByRole('button', { name: 'Start new conversation', exact: true }).waitFor();
    assert.equal(await page.locator('form.chat-composer').count(), 0, 'A refused conversation takes no message and offers no Stop.');
  }

  const outage = await freshOwnScenario();
  await page.clock.install();
  await consumed(outage, event('turn.started', 'outage-turn'));
  await page.clock.fastForward(16001);
  await settle();
  await assertOwnMark(true, 'A healthy open quiet stream is not a disconnected stream.');
  assert.equal(await page.getByText('Reconnecting to Hamster…', { exact: true }).count(), 0);
  outage.streams.at(-1).write('\n\n');
  await consumed(outage, event('reasoning.appended', 'outage-turn', { reasoningDelta: 'Still working' }));
  outage.hold.stream = true;
  outage.hold.snapshot = true;
  const snapshotsBeforeOutage = outage.contacts.snapshot;
  outage.streams.at(-1).end();
  await waitFor(() => outage.contacts.snapshot > snapshotsBeforeOutage);
  await page.clock.fastForward(16001);
  await page.getByText('Reconnecting to Hamster…', { exact: true }).waitFor();
  await assertOwnMark(false, 'No mark promises work after all successful contact is stale.');
  outage.events = [
    event('turn.started', 'outage-turn'),
    { ...event('message.received', 'outage-turn', { message: 'Retained local pending' }), meta: { id: 'own-received-retained', deliveryIds: ['recovery-user:retained-local'] } },
    event('turn.completed', 'outage-turn'),
    event('message.completed', 'snapshot-barrier', { message: 'Terminal recovery snapshot consumed' }),
  ];
  outage.pendingMessages = [{ operationId: 'retained-local', deliveryId: 'recovery-user:retained-local', text: 'Retained local pending', state: 'pending' }];
  outage.hold = {};
  for (const { kind, response } of outage.held.splice(0)) {
    if (kind === 'snapshot') json(response, { id: 'old', agentSessionId: 'active-session', events: outage.events, pendingMessages: outage.pendingMessages });
    else {
      response.setHeader('Content-Type', 'application/x-ndjson');
      response.flushHeaders();
      outage.streams.push(response);
    }
  }
  await page.getByText('Terminal recovery snapshot consumed', { exact: true }).waitFor();
  // The history shows the message received and the turn complete, so nothing is awaited: an idle
  // conversation stops reading. Coming back to the window reads again and follows the session.
  await page.clock.fastForward(1001);
  await settle();
  assert.equal(outage.streams.length, 1, 'An idle conversation does not reopen its stream.');
  // By then Studio no longer lists the received message as pending.
  outage.pendingMessages = [];
  await page.evaluate(() => window.dispatchEvent(new Event('focus')));
  await waitFor(() => outage.streams.length > 1);
  await consumed(outage, event('turn.started', 'outage-turn'));
  await assertOwnMark(false, 'Authoritative terminal history beats retained local pending and late same-turn start.');
  await consumed(outage, event('turn.started', 'recovered-new-turn'));
  await assertOwnMark(true, 'Recovery permits a new valid turn.');

  const noSession = await freshOwnScenario();
  const oldActive = event('turn.started', 'removed-session-turn');
  await consumed(noSession, oldActive);
  await assertOwnMark(true, 'The removed session was visibly active before refusal.');
  noSession.status.stream = 404;
  noSession.error = 'You no longer have access to this conversation.';
  noSession.streams.at(-1).end('{"$eve":"stream.lease-ended","version":1}\n');
  await conversationAlert(noSession.error).waitFor();
  await assertOwnMark(false, 'The actual stream 404 clears its own activity.');
  noSession.agentSessionId = null;
  noSession.events = [oldActive, event('message.completed', 'removed-session-turn', { message: 'Authoritative no-session snapshot consumed' })];
  await page.evaluate(() => window.dispatchEvent(new Event('focus')));
  await page.getByText('Authoritative no-session snapshot consumed', { exact: true }).waitFor();
  await settle();
  await assertOwnMark(false, 'A successful snapshot with no session cannot revive retained active history.');
  assert.equal(await page.locator(ownActivity).count(), 0, 'No session means neither a work mark nor reconnecting status.');
  await page.clock.fastForward(16001);
  await settle();
  assert.equal(await page.locator(ownActivity).count(), 0, 'No-session authority remains idle beyond the freshness budget.');

  const boundedHistory = await freshOwnScenario([
    event('turn.started', 'historical-turn'),
    event('turn.completed', 'historical-turn'),
    event('session.failed', undefined),
    event('session.started', undefined, { sessionId: 'active-session' }),
    event('turn.started', 'current-session-turn'),
    event('message.completed', 'barrier', { message: 'Current session snapshot consumed' }),
  ]);
  await page.getByText('Current session snapshot consumed', { exact: true }).waitFor();
  await settle();
  await assertOwnMark(true, 'An unscoped terminal history prefix is bounded before the current explicit session start.');
  await consumed(boundedHistory, event('turn.completed', 'current-session-turn'));
  await assertOwnMark(false, 'The current session still respects its own terminal event.');

  for (const initialStatus of [200, 403]) {
    const fixture = await freshOwnScenario([], { hold: { snapshot: true }, agentSessionId: null, postSessionId: `new-send-session-${initialStatus}` });
    const text = `Send while initial snapshot is held ${initialStatus}`;
    await input.fill(text);
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    await waitFor(() => fixture.posts.length === 1 && fixture.streams.length === 1);
    const received = event('message.received', 'new-send-turn', { message: text });
    received.meta.deliveryIds = [`runtime:${fixture.posts[0].operationId}`];
    await consumed(fixture, received, event('turn.started', 'new-send-turn'));
    await assertOwnMark(true, 'A complete POST receipt and actual new turn establish current activity before the old read completes.');
    const held = fixture.held.find(item => item.kind === 'snapshot' && !item.response.destroyed && !item.response.writableEnded);
    assert.ok(held, 'The initial snapshot is still independently held.');
    const responseConsumed = page.waitForResponse(response => new URL(response.url()).pathname === '/api/v1/conversations/old' && response.status() === initialStatus);
    held.response.statusCode = initialStatus;
    json(held.response, initialStatus === 200
      ? { id: 'old', agentSessionId: null, events: [], pendingMessages: [] }
      : { code: 'access_revoked', error: 'Outdated initial snapshot refusal.' });
    await (await responseConsumed).finished();
    await consumed(fixture);
    fixture.streams.at(-1).write(JSON.stringify(event('reasoning.appended', 'new-send-turn', { reasoningDelta: 'Current unscoped reasoning after the older read.' })) + '\n');
    await page.locator(ownActivity).getByText('Thinking…', { exact: true }).waitFor();
    await assertOwnMark(true, 'A late initial no-session snapshot or access refusal cannot clear newer send activity.');
    for (const refusal of ['Outdated initial snapshot refusal.', NO_ACCESS]) assert.equal(await page.getByRole('alert').filter({ hasText: refusal }).count(), 0, 'A stale load catch cannot deny the newer stream.');
    await consumed(fixture, event('turn.completed', 'new-send-turn'));
    await assertOwnMark(false, 'Current unscoped terminal events still end the replacement turn.');
  }

  const restoredAccess = await freshOwnScenario();
  const revokedTurn = event('turn.started', 'revoked-access-turn');
  await consumed(restoredAccess, revokedTurn);
  restoredAccess.status.stream = 403;
  restoredAccess.error = 'You no longer have access to this conversation.';
  restoredAccess.streams.at(-1).end('{"$eve":"stream.lease-ended","version":1}\n');
  await conversationAlert(NO_ACCESS).waitFor();
  assert.equal(await composerAlerts(), 0);
  await assertOwnMark(false);
  assert.equal(await input.count(), 0, 'Nothing can be sent while access is refused.');
  // Access returns after that turn has ended: coming back to the window reads the conversation again.
  restoredAccess.events = [revokedTurn, event('turn.completed', 'revoked-access-turn')];
  restoredAccess.status.stream = 0;
  restoredAccess.hold.stream = true;
  restoredAccess.postSessionId = 'restored-access-session';
  await page.evaluate(() => window.dispatchEvent(new Event('focus')));
  await input.waitFor();
  assert.equal(await conversationAlert(NO_ACCESS).count(), 0, 'Returned access clears the refusal.');
  await assertOwnMark(false, 'Returned access does not revive the ended turn.');
  await waitFor(() => restoredAccess.held.some(item => item.kind === 'stream'));
  restoredAccess.held = [];
  await input.fill('A new authorized turn after access returns');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  await waitFor(() => restoredAccess.posts.length === 1 && restoredAccess.held.some(item => item.kind === 'stream'));
  await settle();
  await assertOwnMark(true, 'The new message shows the working indicator at once.');
  await assertSendHeld(restoredAccess, 'A complete POST receipt after refusal still blocks a second send until runtime delivery is received.');
  const restoredStream = restoredAccess.held.find(item => item.kind === 'stream');
  restoredAccess.hold.stream = false;
  restoredStream.response.setHeader('Content-Type', 'application/x-ndjson');
  restoredStream.response.flushHeaders();
  restoredAccess.streams.push(restoredStream.response);
  await settle();
  await assertSendHeld(restoredAccess, 'Opening the authorized stream alone does not acknowledge runtime delivery.');
  const authorizedReceived = event('message.received', 'authorized-turn', { message: restoredAccess.posts[0].text });
  authorizedReceived.meta.deliveryIds = [`runtime:${restoredAccess.posts[0].operationId}`];
  await consumed(restoredAccess, authorizedReceived, event('turn.started', 'authorized-turn'));
  await assertOwnMark(true, 'Current successful authorized stream contact clears the previous access-denied presentation.');
  await assertSendHeld(restoredAccess, 'Reconciled delivery keeps admission blocked while its confirmed turn is active.');
  await consumed(restoredAccess, event('turn.completed', 'authorized-turn'));
  await assertOwnMark(false);
  await page.getByRole('button', { name: 'Send message', exact: true }).waitFor();
  await input.fill('Next authorized message');
  assert.equal(await page.getByRole('button', { name: 'Send message', exact: true }).isEnabled(), true, 'Delivery and turn completion together release admission for the next draft.');

  const refusedWhileWaiting = await freshOwnScenario();
  await input.fill('Sent just before access ended');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  await waitFor(() => refusedWhileWaiting.posts.length === 1 && refusedWhileWaiting.streams.length > 1);
  await settle();
  await assertOwnMark(true, 'A sent message shows the working indicator until Chief receives it.');
  refusedWhileWaiting.status.stream = 403;
  refusedWhileWaiting.error = 'You no longer have access to this conversation.';
  refusedWhileWaiting.streams.at(-1).end('{"$eve":"stream.lease-ended","version":1}\n');
  await conversationAlert(NO_ACCESS).waitFor();
  await settle();
  await assertOwnMark(false, 'A message still on its way does not keep the working indicator once access is refused.');

  /** Light and dark full-page captures, when evidence was asked for; back to light after. */
  async function themed(name) {
    const appearance = async theme => {
      await page.evaluate(async theme => (await import('/src/appearance.mjs')).setAppearance(theme, window, document), theme);
      await settle();
      await page.waitForFunction(() => !document.getAnimations().some(animation => animation instanceof CSSTransition && animation.playState === 'running'));
    };
    for (const theme of ['light', 'dark']) {
      await appearance(theme);
      await evidence(page, `${name}-${theme}.png`);
    }
    await appearance('light');
  }
  const stopped = 'Hamster stopped checking for Chief’s reply.';
  const checkAgain = page.getByRole('button', { name: 'Check again', exact: true });
  const sendEnabled = async message => {
    await input.fill('A second message');
    assert.equal(await page.getByRole('button', { name: 'Send message', exact: true }).isEnabled(), true, message);
    await input.fill('');
  };

  // The reads after the person's own send stop on a failure that is neither transient nor a
  // refusal: the message-status read (500), or the snapshot read (500, 409, 400). The conversation
  // says so in place, beside "Check again", with no toast; Send is released; "Check again" runs the
  // focus recovery, whose good read clears the line.
  {
    const failure = 'Hamster hit an unexpected error (500). Refresh the page.';
    const fixture = await freshOwnScenario();
    await page.route(url => new URL(url).pathname === '/api/v1/conversations/old/messages', async route => {
      const { operationId } = route.request().postDataJSON();
      await route.fulfill({ json: { conversationId: 'old', operationId, state: 'accepted' } });
    });
    await page.route(url => new URL(url).pathname.startsWith('/api/v1/conversations/old/messages/'), route => route.fulfill({ status: 500, json: { error: failure } }));
    await input.fill('Is the export ready?');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    await conversationAlert(`${stopped} ${failure}`).waitFor();
    await noToast(page, 'A stopped read is said in place, not in a toast');
    assert.equal(await composerAlerts(), 0, 'A failed read after a send is not in the composer’s error slot');
    assert.equal(await page.getByRole('log', { name: 'Conversation', exact: true }).getByText('Is the export ready?', { exact: true }).count(), 1, 'The sent message stays on screen');
    await sendEnabled('The status read stopped: Send is released');
    await page.unrouteAll();
    const snapshots = fixture.contacts.snapshot;
    await checkAgain.click();
    await conversationAlert(stopped).waitFor({ state: 'detached' });
    assert.ok(fixture.contacts.snapshot > snapshots, '"Check again" reads the conversation again');
  }
  for (const status of [500, 409, 400]) {
    const fixture = await freshOwnScenario();
    await input.fill(`Snapshot ${status} after this message`);
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    await waitFor(() => fixture.posts.length === 1 && fixture.streams.length > 1);
    fixture.status.snapshot = status;
    fixture.error = `Studio answered ${status}. Refresh the page.`;
    fixture.streams.at(-1).end();
    await conversationAlert(`${stopped} ${fixture.error}`).waitFor();
    await noToast(page);
    await checkAgain.waitFor();
    await sendEnabled(`The snapshot read stopped (${status}): Send is released`);
    if (status === 500) {
      await themed('chief-stopped');
      // Chief with messages docks its composer: a toast sits above it at every width.
      for (const viewport of [{ width: 1440, height: 900 }, { width: 900, height: 900 }, { width: 600, height: 900 }, { width: 599, height: 900 }, { width: 390, height: 844 }]) {
        await page.setViewportSize(viewport);
        await page.evaluate(async () => (await import('/src/components/ui/sonner.tsx')).toast.error('A toast over Chief’s composer, two lines long at the narrowest width.', { id: 'geometry', duration: Infinity }));
        await settle();
        await page.waitForFunction(() => !document.getAnimations().some(animation => animation.playState === 'running' && animation.effect?.target?.closest?.('[data-sonner-toaster]')));
        await settle();
        const gap = await page.evaluate(() => document.querySelector('.conversation form.chat-composer').getBoundingClientRect().top
          - Math.max(...[...document.querySelectorAll('li[data-sonner-toast]:not([data-removed="true"])')].map(toast => toast.getBoundingClientRect().bottom)));
        assert.ok(gap >= 0, `Chief at ${viewport.width} px: the toast clears the composer (gap ${gap} px)`);
      }
      await page.evaluate(async () => (await import('/src/components/ui/sonner.tsx')).toast.dismiss('geometry'));
      await page.setViewportSize({ width: 1280, height: 720 });
    }
    fixture.status.snapshot = 0;
    await checkAgain.click();
    await conversationAlert(stopped).waitFor({ state: 'detached' });
  }
  // The session ended while the person's own message is still awaited: the snapshot names no
  // session, so nothing is left to follow. The conversation says the reads stopped and releases Send.
  {
    const fixture = await freshOwnScenario();
    await input.fill('Is the session still there?');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    await waitFor(() => fixture.posts.length === 1 && fixture.streams.length > 1);
    fixture.agentSessionId = null;
    fixture.streams.at(-1).end();
    await conversationAlert(`${stopped} Hamster couldn’t finish that. Refresh the page.`).waitFor();
    await checkAgain.waitFor();
    await sendEnabled('The session ended while a reply was awaited: Send is released');
  }
  // The stream stays healthy but Chief never picks up the person's message: each lease ends with
  // nothing in it. After two such leases the reads stop as on a give-up, and Send is released.
  const leaseEnd = '{"$eve":"stream.lease-ended","version":1}\n';
  const endLease = async (fixture, before = fixture.streams.length) => {
    fixture.streams.at(-1).end(leaseEnd);
    await waitFor(() => fixture.streams.length > before);
    await settle();
  };
  {
    const fixture = await freshOwnScenario();
    await input.fill('Are you there?');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    await waitFor(() => fixture.posts.length === 1 && fixture.streams.length > 1);
    await endLease(fixture);
    assert.equal(await conversationAlert(stopped).count(), 0, 'One quiet lease is not yet a give-up');
    fixture.streams.at(-1).end(leaseEnd);
    await conversationAlert(`${stopped} Hamster couldn’t finish that. Refresh the page.`).waitFor();
    await checkAgain.waitFor();
    await sendEnabled('Two quiet leases while the message is unreceived: Send is released');
  }
  // Quiet leases do not stop the reads while Chief visibly works, or once the message reached
  // Chief and it is replying.
  {
    const fixture = await freshOwnScenario();
    await input.fill('Please summarize the export.');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    await waitFor(() => fixture.posts.length === 1 && fixture.streams.length > 1);
    await endLease(fixture);
    await consumed(fixture, event('reasoning.appended', 'unseen-turn', { reasoningDelta: 'Still starting.' }));
    await endLease(fixture);
    await endLease(fixture);
    assert.equal(await conversationAlert(stopped).count(), 0, 'A lease with events in it is not quiet');
    const received = event('message.received', 'summary-turn', { message: fixture.posts[0].text });
    received.meta.deliveryIds = [`runtime:${fixture.posts[0].operationId}`];
    await consumed(fixture, received, event('turn.started', 'summary-turn'));
    await endLease(fixture);
    await endLease(fixture);
    await endLease(fixture);
    assert.equal(await conversationAlert(stopped).count(), 0, 'Quiet leases after the message arrived do not stop the reads');
    await assertSendHeld(fixture, 'Chief is replying: Send stays held');
  }

  // A failed conversation-list read with nothing on screen shows its reason in place of the empty
  // state; Send stays available (with no conversation it starts a new one).
  {
    const failure = 'Hamster hit an unexpected error (500). Refresh the page.';
    await page.route(url => new URL(url).pathname === '/api/v1/conversations', route => route.request().method() === 'GET' ? route.fulfill({ status: 500, json: { error: failure } }) : route.fallback());
    // Chief opens as a new chat, so there is no conversation to open here.
    await page.goto('about:blank');
    ownScenario = { events: [], agentSessionId: 'active-session', postSessionId: 'replacement-session', posts: [], pendingMessages: [], streams: [], held: [], contacts: { stream: 0, snapshot: 0 }, status: {}, hold: {}, error: '' };
    await page.goto(`${server.resolvedUrls.local[0]}#system`);
    await input.waitFor();
    await conversationAlert(failure).waitFor();
    assert.equal(await page.getByText('Start a thread', { exact: true }).count(), 0, 'The empty state does not hide the failure');
    await sendEnabled('A failed list read leaves Send available');
    await page.unrouteAll();
  }

  // A refused conversation with nothing in it: the refusal replaces the empty state.
  {
    const fixture = await freshOwnScenario([], { hold: { snapshot: true } });
    // Every snapshot read is refused, the ones held so far (development mode reads twice) and any later one.
    fixture.error = 'You no longer have access to this conversation.';
    fixture.status.snapshot = 403;
    fixture.hold = {};
    for (const { response } of fixture.held.splice(0)) {
      response.statusCode = 403;
      json(response, { code: 'access_revoked', error: fixture.error });
    }
    await conversationAlert(NO_ACCESS).waitFor();
    assert.equal(await page.getByText('Start a thread', { exact: true }).count(), 0, 'The refusal replaces the empty state');
    await themed('chief-refused-empty');
  }

  // A reply still awaited when the reads give up: the conversation says so in place of
  // "Reconnecting to Studio…", with the last failure's sentence; Send is released, nothing reads
  // until "Check again", which restarts the reads.
  {
    const stalledFixture = await freshOwnScenario();
    await consumed(stalledFixture, event('turn.started', 'stalled-turn'));
    stalledFixture.status.stream = 503;
    stalledFixture.error = 'The connection was interrupted.';
    stalledFixture.streams.at(-1).end();
    for (const wait of [1001, 2001, 3001]) {
      await settle();
      await page.clock.fastForward(wait);
    }
    await conversationAlert(`${stopped} ${stalledFixture.error}`).waitFor();
    await sendEnabled('After the give-up Send is released');
    const contacts = { ...stalledFixture.contacts };
    await page.clock.fastForward(16001);
    await settle();
    assert.equal(await page.getByText('Reconnecting to Hamster…', { exact: true }).count(), 0, 'The given-up wait does not say it is reconnecting');
    assert.deepEqual(stalledFixture.contacts, contacts, 'Nothing reads after the give-up until the person asks');
    stalledFixture.status.stream = 0;
    await checkAgain.click();
    await conversationAlert(stopped).waitFor({ state: 'detached' });
    assert.ok(stalledFixture.contacts.snapshot > contacts.snapshot, '"Check again" restarts the reads');
  }

  assert.deepEqual(errors, []);
  console.log('PASS idle Chief does not poll, stream leases resume by cursor, live requests appear, and sends preserve focus and delivery');
} finally {
  try { await browser.close(); } finally {
    for (const socket of sockets) socket.destroy();
    await server.close();
  }
}
