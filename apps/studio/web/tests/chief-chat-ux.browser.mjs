// End-to-end browser test for Chief chat working indicator across real Adam events
// (session.started/turn.started without data.sessionId, input.requested parking) and
// the unified single bottom Answer Chief composer.
// CHIEF_CHAT_BUILT=1 runs it against the built app in dist (npm run build first).
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer, preview } from 'vite';

const root = fileURLToPath(new URL('..', import.meta.url));
const session = {
  user: { id: 'edwin', name: 'Edwin Chow', email: 'edwin@tryhamster.com' },
  csrfToken: 'test',
  organizations: [{ id: 'org', name: 'Hamster' }],
  projects: [{ id: 'project', orgId: 'org', name: 'oss-system' }],
};

let deliveryId = '';
let streamRes = null;
let pendingInputs = [];
let endedQuestions = [];
let savedEvents = [];
let access = 'owner';
let failNextInput = false;
let refuseNextInput = null;
let saveNextInput = false;
let cancellations = 0;
let nextMessageError = null;
const sentMessages = [];
const submittedInputs = [];
const sockets = new Set();

const json = (res, body, status = 200) => {
  res.statusCode = status;
  res.setHeader('Content-Type', 'application/json');
  res.end(JSON.stringify(body));
};

const built = process.env.CHIEF_CHAT_BUILT === '1';
const listen = { host: '127.0.0.1', port: 0 };
const server = await (built ? preview : createServer)({
  root,
  server: listen,
  preview: listen,
  plugins: [{
    name: 'chief-chat-ux-fixture',
    [built ? 'configurePreviewServer' : 'configureServer'](server) {
      server.middlewares.use(async (req, res, next) => {
        const path = new URL(req.url, 'http://fixture').pathname;
        if (path === '/auth/session') return json(res, session);
        if (!path.startsWith('/api/v1/')) return next();
        if (path === '/api/v1/threads') return json(res, []);
        if (path === '/api/v1/conversations' && req.method === 'GET') return json(res, []);
        if (path === '/api/v1/conversations' && req.method === 'POST') {
          return json(res, { id: 'conv-1', orgId: 'org', projectId: 'project', scope: 'personal', title: 'New conversation', agentSessionId: null });
        }
        if (path === '/api/v1/conversations/conv-1' && req.method === 'GET') {
          return json(res, { id: 'conv-1', orgId: 'org', projectId: 'project', scope: 'personal', access, postsToSlackThread: access !== 'owner', title: 'test', agentSessionId: 'wrun_chief_1', events: savedEvents, pendingMessages: [] });
        }
        if (path === '/api/v1/conversations/conv-1/messages' && req.method === 'POST') {
          let body = ''; for await (const chunk of req) body += chunk;
          const post = JSON.parse(body);
          sentMessages.push(post);
          if (nextMessageError) {
            const failure = nextMessageError;
            nextMessageError = null;
            return json(res, failure.body, failure.status);
          }
          deliveryId = `edwin:${post.operationId}`;
          return json(res, { conversationId: 'conv-1', operationId: post.operationId, deliveryId, state: 'complete', result: { agentSessionId: 'wrun_chief_1' } });
        }
        if (path === '/api/v1/conversations/conv-1/stream') {
          res.setHeader('Content-Type', 'application/x-ndjson');
          res.flushHeaders();
          streamRes = res;
          res.write('\n');
          return;
        }
        if (path === '/api/v1/conversations/conv-1/cancellation' && req.method === 'POST') {
          cancellations++;
          return json(res, { ok: true });
        }
        if (path === '/api/v1/intelligence/presentation') {
          return json(res, { inputs: pendingInputs, records: [] });
        }
        if (path === '/api/v1/conversations/conv-1/inputs' && req.method === 'POST') {
          let body = ''; for await (const chunk of req) body += chunk;
          const payload = JSON.parse(body);
          if (failNextInput) {
            failNextInput = false;
            return json(res, { error: 'Temporary failure.' }, 503);
          }
          if (refuseNextInput) {
            const refusal = refuseNextInput;
            refuseNextInput = null;
            if (refusal.answered || refusal.ended) pendingInputs = [];
            if (refusal.ended) endedQuestions = refusal.ended;
            return json(res, { error: refusal.error }, 409);
          }
          // Recorded, and Chief cannot be reached: the question stays, with the answer's operation.
          if (saveNextInput) {
            saveNextInput = false;
            pendingInputs = pendingInputs.map(input => ({ ...input, operationId: payload.operationId }));
            return json(res, { error: 'Your answer is saved. Chief gets it as soon as it can be reached.', code: 'answer_saved' }, 503);
          }
          submittedInputs.push(payload);
          pendingInputs = [];
          return json(res, { ok: true });
        }
        if (path.endsWith('/outbound-connections')) return json(res, { requests: [] });
        if (path.endsWith('/ended-questions')) return json(res, { endedQuestions });
        return json(res, {});
      });
    },
  }],
});

if (!built) await server.listen();
server.httpServer.on('connection', s => { sockets.add(s); s.on('close', () => sockets.delete(s)); });

const browser = await chromium.launch({
  ...(process.env.CHROME_EXECUTABLE ? { executablePath: process.env.CHROME_EXECUTABLE }
    : process.platform === 'darwin' ? { executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' } : {}),
  headless: true,
});
const errors = [];
const ownActivity = "[data-thread-activity='chief-response']";
const ownMark = `${ownActivity} [data-thread-activity-mark]`;

async function waitFor(predicate, attempts = 150) {
  for (let i = 0; i < attempts; i++) {
    if (await predicate()) return;
    await new Promise(r => setTimeout(r, 20));
  }
  assert.ok(await predicate(), 'Timed out waiting for condition');
}

try {
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  page.on('pageerror', error => errors.push(error.message));
  await page.goto(`${server.resolvedUrls.local[0]}#system`);

  // 1. Send a message from a fresh Chief chat.
  const startComposer = page.getByRole('textbox', { name: 'Message Chief', exact: true });
  await startComposer.waitFor();
  await startComposer.fill('test');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  await waitFor(() => !!streamRes);

  const now = new Date().toISOString();
  const emit = ev => streamRes.write(JSON.stringify(ev) + '\n');

  // 2. Real Adam events: session.started and turn.started omit data.sessionId.
  emit({ type: 'session.started', meta: { id: 'e1', at: now }, data: { runtime: { name: 'system-agent' } } });
  emit({ type: 'turn.started', meta: { id: 'e2', at: now }, data: { sequence: 1, turnId: 'turn_1' } });
  emit({ type: 'message.received', meta: { id: 'e3', at: now, deliveryIds: [deliveryId] }, data: { sequence: 1, turnId: 'turn_1', message: 'test' } });
  await page.locator(ownActivity).getByText('Working on it…', { exact: true }).waitFor();
  assert.equal(await page.locator(ownMark).count(), 1, 'Working on it… stays visible after message.received');

  emit({ type: 'step.started', meta: { id: 'e4', at: now }, data: { sequence: 1, stepIndex: 0, turnId: 'turn_1', modelId: 'anthropic/claude-sonnet' } });
  emit({ type: 'reasoning.appended', meta: { id: 'e5', at: now }, data: { sequence: 1, stepIndex: 0, turnId: 'turn_1', reasoningDelta: 'Checking' } });
  await page.locator(ownActivity).getByText('Thinking…', { exact: true }).waitFor();
  assert.equal(await page.locator(ownMark).count(), 1, 'Thinking… stays visible during reasoning');
  // Typing a follow-up draft while Chief is working keeps the Stop button visible and enabled.
  const chatComposer = page.getByRole('textbox', { name: 'Message Chief', exact: true });
  await chatComposer.fill('Follow-up draft while Chief thinks');
  const stopBtn = page.getByRole('button', { name: 'Stop work', exact: true });
  await stopBtn.waitFor();
  assert.equal(await stopBtn.isEnabled(), true, 'Stop work stays visible and enabled even when draft is non-empty');
  await chatComposer.fill('');

  // 3. Chief asks a clarifying question (input.requested + session.waiting):
  //    working indicator pauses, inline Your answer… is hidden, bottom composer becomes AskQuestionsFlow.
  pendingInputs = [{
    id: 'input-row-1',
    inputRequestId: 'req-clarify-1',
    kind: 'question',
    prompt: 'I got "test" with no request — what should I do?',
    question: 'I got "test" with no request — what should I do?',
    options: [
      { id: 'check', label: 'Run a check' },
      { id: 'ignore', label: 'Never mind — just testing' },
    ],
    allowFreeform: true,
    state: 'pending',
    canReply: true,
  }];
  emit({ type: 'input.requested', meta: { id: 'e6', at: now }, data: { sequence: 1, turnId: 'turn_1', requests: [{ requestId: 'req-clarify-1', kind: 'question', prompt: 'I got "test" with no request — what should I do?', allowFreeform: true }] } });
  emit({ type: 'session.waiting', meta: { id: 'e7', at: now }, data: {} });

  await page.getByText('I got "test" with no request — what should I do?', { exact: true }).waitFor();
  await waitFor(async () => (await page.locator(ownMark).count()) === 0);
  assert.equal(await page.locator(ownMark).count(), 0, 'Working indicator clears when parked on input.requested');
  assert.equal(await page.getByRole('radio', { name: /Run a check/ }).count(), 1, 'Option radio renders in AskQuestionsFlow');
  assert.equal(await page.getByPlaceholder('Your answer…').count(), 0, 'Inline Your answer… box is hidden while AskQuestionsFlow owns the question');
  assert.equal(await page.getByRole('textbox', { name: 'Message Chief', exact: true }).count(), 0, 'Bottom Message Chief box is replaced by AskQuestionsFlow');
  const otherBox = page.getByRole('textbox', { name: 'Something else', exact: true });
  await otherBox.waitFor();
  assert.equal(await otherBox.getAttribute('placeholder'), 'Something else…');

  // 4. Submitting free text via the inline Something else… row holds retry state and disables options,
  //    then posts to /inputs on retry and restores working state.
  failNextInput = true;
  await otherBox.fill('Check today’s threads');
  await page.getByRole('button', { name: 'Submit', exact: true }).click();
  await page.getByRole('button', { name: 'Retry answer', exact: true }).waitFor();
  assert.equal(await page.getByRole('radio', { name: /Run a check/ }).isDisabled(), true, 'Option radios disable immediately when a pending text retry is held');
  await page.getByRole('button', { name: 'Retry answer', exact: true }).click();
  await waitFor(() => submittedInputs.length === 1);
  assert.equal(submittedInputs[0].inputRequestId, 'req-clarify-1');
  assert.deepEqual(submittedInputs[0].value, { text: 'Check today’s threads' });
  await page.getByRole('textbox', { name: 'Message Chief', exact: true }).waitFor();

  emit({ type: 'input.resolved', meta: { id: 'e8', at: now }, data: { resolutions: [{ requestId: 'req-clarify-1', outcome: 'answered' }] } });
  await page.locator(ownActivity).getByText('Working on it…', { exact: true }).waitFor();
  emit({ type: 'message.appended', meta: { id: 'e9', at: now }, data: { sequence: 1, stepIndex: 1, turnId: 'turn_1', messageDelta: 'Checking ' } });
  await page.getByText('Checking', { exact: false }).waitFor();
  await waitFor(async () => (await page.locator(ownMark).count()) === 0);
  assert.equal(await page.locator(ownMark).count(), 0, 'Working indicator hides once response text starts streaming');
  assert.equal(await stopBtn.isEnabled({ timeout: 5000 }), true, 'Stop work stays while response text is streaming');
  emit({ type: 'action.started', meta: { id: 'e9b', at: now }, data: { sequence: 1, stepIndex: 1, turnId: 'turn_1' } });
  await page.locator(ownActivity).getByText('Working on it…', { exact: true }).waitFor();
  assert.equal(await page.locator(ownMark).count(), 1, 'Working indicator resumes if Chief runs a tool call after streaming text');
  emit({ type: 'message.appended', meta: { id: 'e9c', at: now }, data: { sequence: 1, stepIndex: 2, turnId: 'turn_1', messageDelta: 'All clear.' } });
  await page.getByText('All clear.', { exact: false }).waitFor();
  await waitFor(async () => (await page.locator(ownMark).count()) === 0);
  assert.equal(await page.locator(ownMark).count(), 0, 'Working indicator hides again when next step streams text');
  emit({ type: 'message.completed', meta: { id: 'e10', at: now }, data: { sequence: 1, stepIndex: 2, turnId: 'turn_1', message: 'All clear.' } });
  emit({ type: 'turn.completed', meta: { id: 'e11', at: now }, data: { sequence: 1, turnId: 'turn_1' } });
  await page.getByText('All clear.', { exact: true }).waitFor();
  await waitFor(async () => (await page.locator(ownMark).count()) === 0);
  assert.equal(await page.locator(ownMark).count(), 0, 'Working indicator clears after turn.completed');
  assert.equal(await stopBtn.count(), 0, 'Stop work goes once the turn has ended');

  // 4b. A long answer is stopped in the middle: Stop is there while its text streams, the text
  //     written so far stays, and the conversation says that it was stopped.
  emit({ type: 'turn.started', meta: { id: 's1', at: now }, data: { sequence: 2, turnId: 'turn_long' } });
  emit({ type: 'message.appended', meta: { id: 's2', at: now }, data: { sequence: 2, stepIndex: 0, turnId: 'turn_long', messageDelta: 'The first part of a long answer' } });
  await page.getByText('The first part of a long answer', { exact: true }).waitFor();
  assert.equal(await page.locator(ownMark).count(), 0, 'Working indicator stays hidden while the long answer streams');
  if (process.env.CHIEF_CHAT_SCREENSHOT_DIR) await page.screenshot({ path: `${process.env.CHIEF_CHAT_SCREENSHOT_DIR}/chief-writing.png` });
  await stopBtn.click({ timeout: 5000 });
  await waitFor(() => cancellations === 1);
  await page.waitForTimeout(300);
  assert.equal(await stopBtn.count(), 1, 'Stop work stays until the turn has ended');
  assert.equal(await stopBtn.isDisabled(), true, 'One Stop is enough: it stays pressed after its request returned, until the turn has ended');
  emit({ type: 'turn.cancelled', meta: { id: 's3', at: now }, data: { sequence: 2, turnId: 'turn_long' } });
  await page.getByText('Stopped', { exact: true }).waitFor();
  assert.equal(await page.getByText('The first part of a long answer', { exact: true }).count(), 1, 'The text written before Stop stays');
  await waitFor(async () => (await stopBtn.count()) === 0);
  await page.getByRole('button', { name: 'Send message', exact: true }).waitFor();
  if (process.env.CHIEF_CHAT_SCREENSHOT_DIR) await page.screenshot({ path: `${process.env.CHIEF_CHAT_SCREENSHOT_DIR}/chief-stopped.png` });
  emit({ type: 'turn.started', meta: { id: 's4', at: now }, data: { sequence: 3, turnId: 'turn_next' } });
  await stopBtn.waitFor();
  assert.equal(await stopBtn.isEnabled(), true, 'The next turn can be stopped again');
  emit({ type: 'turn.completed', meta: { id: 's5', at: now }, data: { sequence: 3, turnId: 'turn_next' } });
  await waitFor(async () => (await stopBtn.count()) === 0);

  // 5. >1 simultaneous freeform inputs fall back to inline inputs.
  pendingInputs = [
    { id: 'q1', inputRequestId: 'req-m1', kind: 'question', prompt: 'First question?', question: 'First question?', options: [], display: 'text', allowFreeform: true, state: 'pending', canReply: true },
    { id: 'q2', inputRequestId: 'req-m2', kind: 'question', prompt: 'Second question?', question: 'Second question?', options: [], display: 'text', allowFreeform: true, state: 'pending', canReply: true },
  ];
  emit({ type: 'input.requested', meta: { id: 'e12', at: now }, data: { sequence: 2, turnId: 'turn_2', requests: [{ requestId: 'req-m1' }, { requestId: 'req-m2' }] } });
  await page.getByText('Second question?', { exact: true }).waitFor();
  assert.equal(await page.getByPlaceholder('Your answer…').count(), 2, 'Multiple freeform questions fall back to inline composers');
  assert.equal(await page.getByRole('textbox', { name: 'Message Chief', exact: true }).count(), 1, 'Bottom composer stays Message Chief when multiple freeform questions are open');

  // 5b. A refused answer: while the question stays open the page says why and nothing is ticked.
  //     Once somebody answered elsewhere, the question goes and no reason stays.
  const refusable = id => ({ id, inputEventId: `evt-${id}`, inputRequestId: `req-${id}`, kind: 'question', prompt: `Which season, ${id}?`, question: `Which season, ${id}?`, options: [{ id: 'summer', label: 'Summer' }, { id: 'winter', label: 'Winter' }], state: 'pending', canReply: true });
  for (const answered of [false, true]) {
    const question = refusable(answered ? 'elsewhere' : 'refused');
    pendingInputs = [question];
    emit({ type: 'input.requested', meta: { id: `e-${question.id}`, at: now }, data: { sequence: 2, turnId: 'turn_2', requests: [{ requestId: question.inputRequestId }] } });
    await page.getByText(question.prompt, { exact: true }).waitFor();
    refuseNextInput = { answered, error: 'Access changed. Answer again.' };
    await page.getByRole('radio', { name: 'Summer' }).click();
    await waitFor(() => refuseNextInput === null);
    if (answered) {
      await page.getByText(question.prompt, { exact: true }).waitFor({ state: 'detached' });
      assert.equal(await page.getByText('Access changed. Answer again.').count(), 0, 'No reason stays for a question answered elsewhere');
      continue;
    }
    await page.getByRole('alert').getByText('Access changed. Answer again.', { exact: true }).waitFor();
    assert.equal(await page.getByRole('radio', { name: 'Summer' }).getAttribute('aria-checked'), 'false', 'A refused answer is not shown as chosen');
    assert.equal(await page.getByRole('radio', { name: 'Winter' }).isEnabled(), true, 'The question can be answered again');
    if (process.env.CHIEF_CHAT_SCREENSHOT_DIR) await page.screenshot({ path: `${process.env.CHIEF_CHAT_SCREENSHOT_DIR}/chief-refused.png` });
    const before = submittedInputs.length;
    await page.getByRole('radio', { name: 'Winter' }).click();
    await waitFor(() => submittedInputs.length === before + 1);
    assert.deepEqual(submittedInputs.at(-1).value, { optionId: 'winter' });
    submittedInputs.pop();
  }

  // 6. Multi-question AskQuestionsFlow: Enter on Back / Close activates the button instead of advancing/submitting,
  //    and returning via Back to an "other" step focuses the Something else textarea.
  const beforeNavSubmissions = submittedInputs.length;
  pendingInputs = [
    {
      id: 'nav-2',
      inputEventId: 'evt-nav',
      inputRequestId: 'req-nav-2',
      kind: 'question',
      prompt: 'Which rollout stage?',
      question: 'Which rollout stage?',
      options: [
        { id: 'canary', label: 'Canary first' },
        { id: 'all', label: 'All tenants' },
      ],
      allowFreeform: true,
      state: 'pending',
      canReply: true,
    },
    {
      id: 'nav-1',
      inputEventId: 'evt-nav',
      inputRequestId: 'req-nav-1',
      kind: 'question',
      prompt: 'Which region?',
      question: 'Which region?',
      options: [
        { id: 'us', label: 'US' },
        { id: 'eu', label: 'EU' },
      ],
      allowFreeform: true,
      state: 'pending',
      canReply: true,
    },
  ];
  emit({ type: 'input.requested', meta: { id: 'e13', at: now }, data: { sequence: 3, turnId: 'turn_3', requests: [{ requestId: 'req-nav-1' }, { requestId: 'req-nav-2' }] } });
  await page.getByText('Which region?', { exact: true }).waitFor();
  const navOtherBox = page.getByRole('textbox', { name: 'Something else', exact: true });
  await navOtherBox.fill('APAC');
  await navOtherBox.press('Enter');
  await page.getByText('Which rollout stage?', { exact: true }).waitFor();
  assert.equal(await page.getByText('2 of 2', { exact: true }).count(), 1, 'Advanced to step 2 of 2');

  const backButton = page.getByRole('button', { name: 'Back', exact: true });
  await backButton.focus();
  await page.keyboard.press('Enter');
  await page.getByText('Which region?', { exact: true }).waitFor();
  assert.equal(submittedInputs.length, beforeNavSubmissions, 'Enter on Back did not submit answers');
  await waitFor(async () => await navOtherBox.evaluate(el => document.activeElement === el));

  const closeButton = page.getByRole('button', { name: 'Close question dialog', exact: true });
  await closeButton.focus();
  await page.keyboard.press('Enter');
  await waitFor(async () => (await page.locator('[data-slot="ask-questions-flow"]').count()) === 0);
  await page.getByRole('textbox', { name: 'Message Chief', exact: true }).waitFor();
  assert.equal(submittedInputs.length, beforeNavSubmissions, 'Enter on Close dismissed dialog without submitting');

  // 7. Cancelled and empty turns surface explicit status lines; model_request_too_large offers Start new conversation.
  emit({ type: 'turn.started', meta: { id: 'e14', at: now }, data: { sequence: 4, turnId: 'turn_4' } });
  emit({ type: 'message.received', meta: { id: 'e15', at: now }, data: { sequence: 4, turnId: 'turn_4', message: 'Long task' } });
  emit({ type: 'turn.cancelled', meta: { id: 'e16', at: now }, data: { sequence: 4, turnId: 'turn_4' } });
  await waitFor(async () => (await page.getByRole('status').filter({ hasText: 'Stopped' }).count()) === 2);

  emit({ type: 'turn.started', meta: { id: 'e17', at: now }, data: { sequence: 5, turnId: 'turn_5' } });
  emit({ type: 'message.received', meta: { id: 'e18', at: now }, data: { sequence: 5, turnId: 'turn_5', message: 'Empty reply task' } });
  emit({ type: 'message.completed', meta: { id: 'e19', at: now }, data: { sequence: 5, turnId: 'turn_5', message: '' } });
  emit({ type: 'turn.completed', meta: { id: 'e20', at: now }, data: { sequence: 5, turnId: 'turn_5' } });
  await page.getByRole('status').filter({ hasText: 'Chief didn’t return a reply. Send a message to try again.' }).waitFor();

  emit({ type: 'turn.started', meta: { id: 'e21', at: now }, data: { sequence: 6, turnId: 'turn_6' } });
  emit({ type: 'turn.failed', meta: { id: 'e22', at: now }, data: { sequence: 6, turnId: 'turn_6', code: 'MODEL_CALL_FAILED', details: { personFacingReason: 'model_request_too_large' } } });
  await page.getByRole('button', { name: 'Start new conversation', exact: true }).waitFor();

  // 8. Failed pending send (503) locks textarea with Retry + Discard; Discard works across reload and unlocks the composer.
  pendingInputs = [];
  const page2 = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  page2.on('pageerror', error => errors.push(error.message));
  await page2.goto(`${server.resolvedUrls.local[0]}#system&conversation=conv-1`);
  const composer2 = page2.getByRole('textbox', { name: 'Message Chief', exact: true });
  await composer2.waitFor();
  nextMessageError = { status: 503, body: { error: 'Chief is temporarily unavailable. Try again.' } };
  await composer2.fill('Unsent durable message');
  await page2.getByRole('button', { name: 'Send message', exact: true }).click();
  await page2.getByRole('button', { name: 'Discard', exact: true }).waitFor();
  await page2.getByRole('button', { name: 'Retry', exact: true }).waitFor();
  assert.equal(await composer2.getAttribute('readonly'), '', 'Failed 503 send locks textarea read-only.');
  const opKey = 'studio:edwin:operation:chief-message:conv-1';
  const failedOpId = JSON.parse(await page2.evaluate(k => sessionStorage.getItem(k), opKey)).operationId;
  await page2.reload();
  await composer2.waitFor();
  assert.equal(await composer2.getAttribute('readonly'), '', 'Pending send stays locked after reload until retried or discarded.');
  await page2.getByRole('button', { name: 'Discard', exact: true }).click();
  await waitFor(async () => (await page2.evaluate(k => sessionStorage.getItem(k), opKey)) === null);
  assert.equal(await composer2.getAttribute('readonly'), null, 'Discard unlocks the textarea.');
  assert.equal(await page2.getByRole('button', { name: 'Discard', exact: true }).count(), 0);
  await composer2.fill('Fresh message after discard');
  await page2.getByRole('button', { name: 'Send message', exact: true }).click();
  await waitFor(() => sentMessages.some(m => m.text === 'Fresh message after discard'));
  const freshMsg = sentMessages.find(m => m.text === 'Fresh message after discard');
  assert.notEqual(freshMsg.operationId, failedOpId, 'Discarded send is replaced with a fresh operationId.');

  // Wait for the client to receive the send receipt before reloading the page.
  await waitFor(async () => (await page2.evaluate(k => sessionStorage.getItem(k), opKey)) === null);

  // 9. HTTP model_request_too_large clears any pending operation and renders Start new conversation.
  nextMessageError = { status: 409, body: { code: 'model_request_too_large', error: 'This conversation is too large for the model. Start a new one to continue.' } };
  await page2.reload();
  await composer2.waitFor();
  await composer2.fill('Oversized follow-up');
  await page2.getByRole('button', { name: 'Send message', exact: true }).click();
  await page2.getByRole('button', { name: 'Start new conversation', exact: true }).waitFor();
  assert.equal(await page2.evaluate(k => sessionStorage.getItem(k), opKey), null, 'model_request_too_large clears pending operation.');
  assert.equal(await composer2.getAttribute('readonly'), null, 'model_request_too_large leaves draft editable.');
  await page2.close();

  // Anyone who can message a shared conversation can answer its question. A read-only member
  // has no controls, and only the person who asked is offered Stop.
  const shared = await browser.newPage();
  shared.on('pageerror', error => errors.push(error.message));
  const prompt = 'Which color should I use?';
  pendingInputs = [{ id: 'color', inputRequestId: 'color', kind: 'question', question: prompt, prompt,
    options: [{ id: 'green', label: 'Green' }, { id: 'blue', label: 'Blue' }], allowFreeform: true, state: 'pending', canReply: true, respondentId: 'someone-else' }];
  access = 'reader';
  await shared.goto(`${server.resolvedUrls.local[0]}#system&conversation=conv-1`);
  await shared.getByText(/You can read this conversation because/).waitFor();
  const green = shared.getByRole('radio', { name: /Green/ });
  const stop = shared.getByRole('button', { name: 'Stop Chief' });
  assert.equal(await green.count(), 0);
  assert.equal(await stop.count(), 0);
  access = 'participant';
  await shared.reload();
  await green.waitFor();
  assert.equal(await stop.count(), 0);
  pendingInputs = pendingInputs.map(input => ({ ...input, respondentId: 'edwin' }));
  await shared.reload();
  await green.waitFor();
  assert.equal(await stop.count(), 1);
  pendingInputs = pendingInputs.map(input => ({ ...input, respondentId: 'someone-else' }));
  await shared.reload();
  await green.waitFor();
  const prior = submittedInputs.length;
  await green.click();
  await waitFor(() => submittedInputs.length === prior + 1);
  assert.equal(submittedInputs.at(-1).inputRequestId, 'color');
  assert.equal(submittedInputs.at(-1).value.optionId, 'green');
  await shared.close();

  // An answer that is saved while Chief cannot be reached is no failure: the page says so in
  // plain text, offers to send it now, and still says so after a reload.
  for (const typed of [false, true]) {
    const question = { ...refusable(typed ? 'saved-text' : 'saved'), ...(typed ? { options: [], allowFreeform: true } : {}) };
    pendingInputs = [question];
    const asked = await browser.newPage();
    asked.on('pageerror', error => errors.push(error.message));
    await asked.goto(`${server.resolvedUrls.local[0]}#system&conversation=conv-1`);
    const answer = asked.getByRole('textbox', { name: 'Answer Chief', exact: true });
    saveNextInput = true;
    if (typed) {
      await answer.fill('Autumn');
      await asked.getByRole('button', { name: 'Answer', exact: true }).click();
    } else {
      await asked.getByRole('radio', { name: 'Summer' }).click();
    }
    await waitFor(() => !saveNextInput);
    const sendNow = asked.getByRole('button', { name: 'Send now', exact: true });
    for (const reloaded of [false, true]) {
      if (reloaded) await asked.reload();
      await sendNow.waitFor({ timeout: 5000 });
      assert.equal(await asked.getByRole('status').filter({ hasText: 'Your answer is saved. Chief gets it as soon as it can be reached.' }).count(), 1, 'The saved answer is said once');
      assert.equal(await asked.getByRole('alert').count(), 0, 'A saved answer is not shown as a failure');
      assert.equal(await asked.getByRole('button', { name: 'Retry answer', exact: true }).count(), 0, 'A saved answer is not asked for again');
      if (process.env.CHIEF_CHAT_SCREENSHOT_DIR) await asked.screenshot({ animations: 'disabled', path: `${process.env.CHIEF_CHAT_SCREENSHOT_DIR}/chief-${question.id}${reloaded ? '-reloaded' : ''}.png` });
    }
    const prior = submittedInputs.length;
    await sendNow.click();
    await waitFor(() => submittedInputs.length === prior + 1);
    assert.deepEqual(submittedInputs.at(-1).value, typed ? { text: 'Autumn' } : { optionId: 'summer' });
    await asked.close();
  }

  // A question that ended leaves the page, and the page says so at once, not only after a reload:
  // when the person's own answer finds it ended, and when the news comes by itself.
  access = 'owner';
  for (const pressed of [true, false]) {
    const question = refusable(pressed ? 'pressed' : 'news');
    const ended = [{ requestId: question.inputRequestId, prompt: question.prompt, question: question.prompt, reason: 'This conversation ended, so this question can no longer be answered.', step: 'Reply below to carry on, or dismiss it.' }];
    pendingInputs = [question];
    endedQuestions = [];
    const asked = await browser.newPage();
    asked.on('pageerror', error => errors.push(error.message));
    await asked.goto(`${server.resolvedUrls.local[0]}#system&conversation=conv-1`);
    const summer = asked.getByRole('radio', { name: 'Summer' });
    await summer.waitFor();
    if (pressed) {
      refuseNextInput = { ended, error: 'Access rules changed since Chief asked. Send a new message to ask again.' };
      await summer.click();
    } else {
      pendingInputs = [];
      endedQuestions = ended;
      emit({ type: 'input.resolved', meta: { id: 'news', at: now }, data: { sequence: 2, turnId: 'turn_9', resolutions: [{ requestId: question.inputRequestId, reason: 'cancelled' }] } });
    }
    await asked.getByRole('status').filter({ hasText: `Chief asked: ${question.prompt}` }).getByText('Reply below to carry on').waitFor({ timeout: 5000 });
    assert.equal(await summer.count(), 0, 'An ended question takes no answer');
    if (process.env.CHIEF_CHAT_SCREENSHOT_DIR) await asked.screenshot({ path: `${process.env.CHIEF_CHAT_SCREENSHOT_DIR}/chief-ended-${question.id}.png` });
    await asked.close();
  }

  // The Threads card marks each thread as the Threads page does. "Closed" is finished work; a replaced or dropped thread reads so.
  pendingInputs = [];
  endedQuestions = [];
  const states = { 'Needs you': 'waiting', 'Waiting on Bo': 'waiting', 'In progress': null, Done: 'done', Failed: 'attention', Idle: 'attention', Closed: 'done', Replaced: 'ended', Dropped: 'ended' };
  const card = { kind: 'threads', title: 'Threads', summary: '9 threads in this project.', data: { total: 9, truncated: false, items: Object.keys(states).map((state, id) => ({ id: `${id}`, title: `Thread ${id}`, state })) } };
  savedEvents = [
    ['session.started', { runtime: { name: 'system-agent' } }], ['turn.started', {}], ['message.received', { message: 'Show my threads' }], ['action.result', { stepIndex: 0, result: { toolName: 'context', output: { card } } }],
    ['message.completed', { stepIndex: 0, message: 'Here they are.' }], ['turn.completed', {}],
  ].map(([type, data]) => ({ type, meta: { id: `threads-${type}`, at: now }, data: { sequence: 1, turnId: 'turn_1', ...data } }));
  const listed = await browser.newPage();
  listed.on('pageerror', error => errors.push(error.message));
  await listed.goto(`${server.resolvedUrls.local[0]}#system&conversation=conv-1`);
  const pills = listed.locator('[data-chief-inline-card="threads"] .status-pill');
  await pills.first().waitFor({ timeout: 5000 });
  assert.deepEqual(Object.fromEntries(await pills.evaluateAll(all => all.map(pill => [pill.textContent, pill.dataset.tone ?? null]))), states);
  await listed.close();

  assert.deepEqual(errors, []);
  console.log('PASS Chief working indicator persists across unnamed session.started/turn.started, pauses on input.requested, and unifies single freeform answers into the bottom composer');
} finally {
  if (streamRes) streamRes.end();
  await browser.close();
  for (const s of sockets) s.destroy();
  await server.close();
}
