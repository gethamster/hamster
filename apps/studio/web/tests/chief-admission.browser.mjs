// The browser acknowledges durable input before the workspace can accept a turn.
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
let admitted, complete = false, rejection = "", snapshots = 0, observers = 0, streams = 0;
let loseAcceptance = false, historyReady = false, retries = 0;
let startFailure = "";
const waiting = [];
let holdAcknowledgement = false;
const acknowledgements = [];
const ownActivity = "[data-thread-activity='chief-response']";
async function assertNoOwnActivity(reason) {
  assert.equal(await page.locator(ownActivity).count(), 0, reason);
}
async function assertOwnWorking(reason) {
  const indicator = page.locator(ownActivity);
  await indicator.getByText('Working on it…', { exact: true }).waitFor();
  assert.equal(await indicator.locator('[data-thread-activity-mark]').count(), 1, reason);
}
// A message on its way to Chief can be stopped: Stop takes the place of Send, so no second message goes.
const conversationLog = page.getByRole('log', { name: 'Conversation', exact: true });
async function assertWaiting() {
  await page.getByRole('button', { name: 'Stop work', exact: true }).waitFor();
  assert.equal(await conversationLog.getAttribute('aria-busy'), 'true');
  assert.equal(await page.getByRole('button', { name: 'Send message', exact: true }).count(), 0);
}
async function assertNotWaiting() {
  for (const name of ['Stop work', 'Waiting for Chief']) assert.equal(await page.getByRole('button', { name, exact: true }).count(), 0);
  assert.equal(await conversationLog.getAttribute('aria-busy'), 'false');
}
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const json = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
const transcript = () => [
  { type: 'message.received', meta: { id: 'received', deliveryIds: [`runtime:${admitted.operationId}`] }, data: { message: admitted.text, turnId: 'turn' } },
  { type: 'message.completed', meta: { id: 'reply' }, data: { message: 'Reply after restart', turnId: 'turn' } },
  { type: 'turn.completed', meta: { id: 'finished' }, data: { turnId: 'turn' } },
];
const conversation = () => ({ id: 'old', orgId: 'org', projectId: 'project', scope: 'personal', title: 'Chief', events: historyReady ? transcript() : [],
  pendingMessages: admitted && !historyReady ? [admitted] : [], ...(complete || startFailure ? { agentSessionId: 'ready' } : {}) });
try {
  await page.route('**/auth/session', route => json(route, { user: { id: 'recovery-user', name: 'Recovery test', email: null }, csrfToken: 'test', organizations: [{ id: 'org', name: 'Org' }], projects: [] }));
  await page.route('**/api/v1/**', async route => {
    const path = new URL(route.request().url()).pathname;
    if (path.endsWith('/outbound-connections')) return json(route, { requests: [] });
    if (path === '/api/v1/intelligence/presentation') return json(route, { inputs: [], records: [] });
    if (path === '/api/v1/conversations') return json(route, [conversation()]);
    if (path === '/api/v1/conversations/old') { snapshots++; return json(route, conversation()); }
    if (path === '/api/v1/conversations/old/messages') {
      assert.equal(route.request().headers().prefer, 'respond-async');
      const request = route.request().postDataJSON();
      if (admitted) {
        assert.equal(loseAcceptance, true);
        assert.equal(request.operationId, admitted.operationId);
        assert.equal(request.text, admitted.text);
        retries++;
        return json(route, { conversationId: 'old', operationId: admitted.operationId, deliveryId: admitted.deliveryId, state: 'complete', result: { agentSessionId: 'ready' } });
      }
      admitted = { ...request, deliveryId: `recovery-user:${request.operationId}`, state: 'pending' };
      if (loseAcceptance) {
        complete = true; historyReady = true;
        admitted = { ...admitted, state: 'complete', deliveryId: `runtime:${admitted.operationId}` };
        return route.abort('failed');
      }
      const acknowledge = () => json(route, { conversationId: 'old', operationId: request.operationId, state: 'pending' }, 202);
      if (holdAcknowledgement) { acknowledgements.push(acknowledge); return; }
      return acknowledge();
    }
    if (path.startsWith('/api/v1/conversations/old/messages/')) {
      observers++;
      const status = () => startFailure ? { state: 'pending', result: { code: 'workspace_start_failed', error: startFailure } } : rejection ? { state: 'rejected', result: { error: rejection } } : { state: 'complete', deliveryId: `runtime:${admitted.operationId}`, result: { agentSessionId: 'ready' } };
      if (complete || rejection || startFailure) return json(route, status());
      waiting.push(() => json(route, status()).catch(() => {}));
      return;
    }
    if (path.endsWith('/stream')) {
      streams++;
      assert.equal(complete, true, 'No runtime stream is opened before the durable operation delivers.');
      const events = transcript();
      return route.fulfill({ status: 200, contentType: 'application/x-ndjson', body: events.map(event => JSON.stringify(event)).join('\n') + '\n' });
    }
    return json(route, {});
  });
  await page.goto(`${server.resolvedUrls.local[0]}tests/conversation-recovery.html#system&conversation=old`);
  const composer = page.getByRole('textbox', { name: 'Message Chief', exact: true });
  await composer.fill('Survive a workspace restart');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  await page.waitForFunction(() => document.querySelector('#system-message')?.value === '');
  await assertWaiting();
  await assertOwnWorking('Admission waiting shows the working indicator immediately.');
  const before = snapshots;
  await page.waitForTimeout(3200);
  assert.equal(snapshots, before, 'Pending delivery observes its operation without history polling.');
  assert.equal(streams, 0);
  assert.equal(observers, 1);
  await page.reload();
  await page.getByRole('log', { name: 'Conversation', exact: true }).getByText(admitted.text, { exact: true }).waitFor();
  await assertOwnWorking('Reloaded durable input keeps showing the working indicator.');
  const reloaded = snapshots;
  await page.waitForTimeout(3200);
  assert.equal(snapshots, reloaded, 'Reload resumes only the pending operation.');
  assert.equal(observers, 2);
  complete = true;
  admitted = { ...admitted, state: 'complete', deliveryId: `runtime:${admitted.operationId}` };
  await Promise.all(waiting.map(deliver => deliver()));
  await page.getByText('Reply after restart', { exact: true }).waitFor();
  assert.equal(await page.getByRole('log', { name: 'Conversation', exact: true }).getByText(admitted.text, { exact: true }).count(), 1);
  assert.equal(await composer.inputValue(), '');
  assert.equal(await composer.isEditable(), true);
  assert.equal(await page.getByRole('button', { name: 'Send message', exact: true }).count(), 1);
  await assertNoOwnActivity('A completed delivered transcript has no own activity.');
  admitted = undefined;
  complete = false;
  waiting.length = 0;
  await page.reload();
  await composer.fill('A message whose authority was revoked');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  await assertWaiting();
  while (!waiting.length) await new Promise(resolve => setTimeout(resolve, 20));
  rejection = 'You no longer have access to deliver this message.';
  await Promise.all(waiting.map(deliver => deliver()));
  await page.getByRole('alert').filter({ hasText: rejection }).waitFor();
  await assertNoOwnActivity('Rejected admission preserves its error without a working promise.');
  assert.equal(await page.getByRole('log', { name: 'Conversation', exact: true }).getByText(admitted.text, { exact: true }).count(), 1);
  await assertNotWaiting();
  admitted = undefined; complete = false; rejection = "";
  waiting.length = 0;
  for (const reloadFailure of [false, true]) {
    await page.reload();
    await composer.fill('Keep this message when the workspace cannot start');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    await assertWaiting();
    while (!waiting.length) await new Promise(resolve => setTimeout(resolve, 20));
    startFailure = 'Workspace capacity is unavailable. Ask an organization admin to check the workspace.';
    admitted = { ...admitted, result: { code: 'workspace_start_failed', error: startFailure } };
    await Promise.all(waiting.map(deliver => deliver()));
    const savedFailure = `Your message is saved but was not delivered. ${startFailure}`;
    await page.getByRole('alert').filter({ hasText: savedFailure }).waitFor();
    await assertNoOwnActivity('Saved but undelivered input is not confirmed Chief work.');
    assert.equal(await composer.inputValue(), '');
    await assertNotWaiting();
    assert.equal(await page.getByRole('log', { name: 'Conversation', exact: true }).getByText(admitted.text, { exact: true }).count(), 1);
    const failedObservers = observers;
    const failedStreams = streams;
    await page.waitForTimeout(1200);
    assert.equal(observers, failedObservers, 'A failed start does not immediately repeat operation polling.');
    if (reloadFailure) {
      await page.reload();
      await page.getByRole('alert').filter({ hasText: savedFailure }).waitFor();
      await assertNoOwnActivity('Reloaded saved refusal remains separate from runtime activity.');
      await assertNotWaiting();
      assert.equal(observers, failedObservers, 'Reload paces observation of the saved failure.');
      assert.equal(streams, failedStreams, 'A failed replacement workspace does not reopen the stale runtime session.');
      assert.equal(await page.getByRole('log', { name: 'Conversation', exact: true }).getByText(admitted.text, { exact: true }).count(), 1);
    }
    const recoverySnapshots = snapshots;
    await page.waitForTimeout(1200);
    assert.equal(observers, failedObservers, 'Saved failure recovery stays paced without a focus event.');
    assert.equal(streams, failedStreams, 'Recovery observation never reconnects the stale session.');
    await assertNotWaiting();
    startFailure = ""; complete = true;
    admitted = { ...admitted, state: 'complete', result: { agentSessionId: 'ready' }, deliveryId: `runtime:${admitted.operationId}` };
    await page.getByText('Reply after restart', { exact: true }).waitFor();
    assert.equal(observers, failedObservers + 1, 'Saved delivery resumes without focus, reload, or resubmission.');
    assert.ok(snapshots <= recoverySnapshots + 1, 'Recovery does not poll history before resuming its runtime stream.');
    assert.equal(await page.getByRole('alert').filter({ hasText: savedFailure }).count(), 0);
    assert.equal(await page.getByRole('log', { name: 'Conversation', exact: true }).getByText(admitted.text, { exact: true }).count(), 1);
    assert.equal(await composer.inputValue(), '');
    await assertNotWaiting();
    admitted = undefined; complete = false; startFailure = ""; waiting.length = 0;
  }
  loseAcceptance = true;
  await page.reload();
  await composer.fill('The acceptance response was lost');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  await page.getByRole('button', { name: 'Retry message', exact: true }).waitFor();
  await assertNoOwnActivity('An unreceived operation awaiting retry never displays Chief work.');
  // The transcript arrives before the person retries the unacknowledged operation.
  await page.evaluate(() => window.dispatchEvent(new Event('focus')));
  await page.getByRole('log', { name: 'Conversation', exact: true }).getByText(admitted.text, { exact: true }).waitFor();
  await page.getByRole('button', { name: 'Retry message', exact: true }).click();
  await page.waitForFunction(() => !sessionStorage.getItem('studio:recovery-user:operation:chief-message:old'));
  await page.getByRole('button', { name: 'Send message', exact: true }).waitFor();
  assert.equal(retries, 1);
  assert.equal(await page.getByRole('log', { name: 'Conversation', exact: true }).getByText(admitted.text, { exact: true }).count(), 1);
  await assertNotWaiting();
  await assertNoOwnActivity('Retry reconciliation of completed history does not invent work.');

  // Independent document: an outstanding POST is delivery pending, not runtime work.
  await page.goto('about:blank');
  admitted = undefined; complete = false; historyReady = false; loseAcceptance = false; rejection = ''; startFailure = ''; waiting.length = 0;
  holdAcknowledgement = true;
  await page.goto(`${server.resolvedUrls.local[0]}tests/conversation-recovery.html#system&conversation=old`);
  await composer.fill('Awaiting the durable acknowledgement');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  for (let attempt = 0; !acknowledgements.length && attempt < 400; attempt++) await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(acknowledgements.length, 1, 'The fixture received the held acknowledgement request.');
  await page.getByRole('log', { name: 'Conversation', exact: true }).getByText(admitted.text, { exact: true }).waitFor();
  assert.equal(await composer.isDisabled(), true);
  await assertOwnWorking('A held POST acknowledgement immediately shows the working indicator.');
  const heldOperationId = admitted.operationId;
  assert.ok(heldOperationId);
  await acknowledgements.shift()();
  await assertWaiting();
  await assertOwnWorking('An acknowledged input keeps showing the working indicator.');
  assert.equal(admitted.operationId, heldOperationId);
  assert.equal(await page.getByRole('log', { name: 'Conversation', exact: true }).getByText(admitted.text, { exact: true }).count(), 1);
  await page.goto('about:blank');
  await page.goto(`${server.resolvedUrls.local[0]}tests/conversation-recovery.html#system&conversation=old`);
  await assertWaiting();
  await assertOwnWorking('A freshly loaded saved input shows the working indicator.');
  assert.equal(admitted.operationId, heldOperationId);
  assert.equal(await page.getByRole('log', { name: 'Conversation', exact: true }).getByText(admitted.text, { exact: true }).count(), 1);
  assert.deepEqual(errors, []);
  console.log('PASS accepted Chief input survives reload, observes its operation, then resumes its runtime stream without duplicate bubbles or history polling');
} finally {
  try { await browser.close(); } finally {
    for (const socket of sockets) socket.destroy();
    await server.close();
  }
}
