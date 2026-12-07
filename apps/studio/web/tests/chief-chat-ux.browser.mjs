// End-to-end browser test for Chief chat working indicator across real Adam events
// (session.started/turn.started without data.sessionId, input.requested parking) and
// the unified single bottom Answer Chief composer.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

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
let failNextInput = false;
const submittedInputs = [];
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
    name: 'chief-chat-ux-fixture',
    configureServer(server) {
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
          return json(res, { id: 'conv-1', orgId: 'org', projectId: 'project', scope: 'personal', title: 'test', agentSessionId: 'wrun_chief_1', events: [], pendingMessages: [] });
        }
        if (path === '/api/v1/conversations/conv-1/messages' && req.method === 'POST') {
          let body = ''; for await (const chunk of req) body += chunk;
          const post = JSON.parse(body);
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
          submittedInputs.push(payload);
          pendingInputs = [];
          return json(res, { ok: true });
        }
        if (path.endsWith('/outbound-connections')) return json(res, { requests: [] });
        if (path.endsWith('/ended-questions')) return json(res, { questions: [] });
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
  assert.equal(await page.getByRole('button', { name: 'Waiting for Chief', exact: true }).isDisabled(), true, 'Send stays disabled while response text is streaming');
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

  // 5. >1 simultaneous freeform inputs fall back to inline inputs.
  pendingInputs = [
    { id: 'q1', inputRequestId: 'req-m1', kind: 'question', prompt: 'First question?', question: 'First question?', options: [], display: 'text', allowFreeform: true, state: 'pending', canReply: true },
    { id: 'q2', inputRequestId: 'req-m2', kind: 'question', prompt: 'Second question?', question: 'Second question?', options: [], display: 'text', allowFreeform: true, state: 'pending', canReply: true },
  ];
  emit({ type: 'input.requested', meta: { id: 'e12', at: now }, data: { sequence: 2, turnId: 'turn_2', requests: [{ requestId: 'req-m1' }, { requestId: 'req-m2' }] } });
  await page.getByText('Second question?', { exact: true }).waitFor();
  assert.equal(await page.getByPlaceholder('Your answer…').count(), 2, 'Multiple freeform questions fall back to inline composers');
  assert.equal(await page.getByRole('textbox', { name: 'Message Chief', exact: true }).count(), 1, 'Bottom composer stays Message Chief when multiple freeform questions are open');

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

  assert.deepEqual(errors, []);
  console.log('PASS Chief working indicator persists across unnamed session.started/turn.started, pauses on input.requested, and unifies single freeform answers into the bottom composer');
} finally {
  if (streamRes) streamRes.end();
  await browser.close();
  for (const s of sockets) s.destroy();
  await server.close();
}
