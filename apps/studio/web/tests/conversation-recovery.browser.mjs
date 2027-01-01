// Isolated component regressions for delivery errors, with an explicit mocked API.
// Live agent/browser qualification is a separate smoke test.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const root = fileURLToPath(new URL('..', import.meta.url));
const server = await createServer({ root, server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const origin = server.resolvedUrls.local[0];
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const draftKey = id => `studio:draft:${JSON.stringify(['recovery-user','org','chief',id,'composer'])}`;
const operationKey = 'studio:recovery-user:operation:chief-message:old';
const session = { user: { id: 'recovery-user', name: 'Recovery test', email: null }, csrfToken: 'test', organizations: [{ id: 'org', name: 'Org' }], projects: [] };
const signIn = page => page.route('**/auth/session', route => route.fulfill({ json: session }));
// The address names the open conversation; a new, empty chat has none.
const conversationOpened = (page, id) => page.waitForFunction(hash => location.hash === hash, id ? `#system&conversation=${id}` : '#system');
const replyEvents = text => text ? [
  { type: 'turn.started', meta: { id: 'test-turn' }, data: { turnId: 'turn-1' } },
  { type: 'message.received', meta: { id: 'test-user' }, data: { turnId: 'turn-1', message: text } },
  { type: 'message.completed', meta: { id: 'test-reply' }, data: { turnId: 'turn-1', message: 'Reply received' } },
  { type: 'turn.completed', meta: { id: 'test-finished' }, data: { turnId: 'turn-1' } },
] : [];

async function fixture({ scope = 'personal', status = 410, code = 'agent_session_ended', failCreate = false } = {}) {
  const context = await browser.newContext();
  const page = await context.newPage();
  page.setDefaultTimeout(8000);
  const errors = [];
  page.on('pageerror', error => { errors.push(error.message); console.error(error.message); });
  const old = { id: 'old', orgId: 'org', projectId: 'project', scope, title: 'Old conversation', produced: [], waiting: 0, agentSessionId: 'old-session', events: [{ type: 'message.completed', meta: { id: 'old-reply' }, data: { message: 'Existing conversation history' } }] };
  const created = [];
  const sent = [];
  await signIn(page);
  await page.route('**/api/v1/**', async route => {
    const request = route.request();
    const url = new URL(request.url());
    const path = url.pathname;
    const json = (body, status = 200) => route.fulfill({ status, json: body });
    if (path === '/api/v1/intelligence/presentation') return json({});
    if (path.endsWith('/outbound-connections')) return json({ requests: [] });
    if (path === '/api/v1/conversations' && request.method() === 'GET') return json([old]);
    if (path === '/api/v1/conversations/old') return json(old);
    if (path === '/api/v1/conversations/new') return json({ id: 'new', orgId: 'org', projectId: 'project', scope, events: replyEvents(sent.find(item => item.path.includes('/new/'))?.body.text) });
    if (path === '/api/v1/conversations' && request.method() === 'POST') {
      created.push(request.postDataJSON());
      if (failCreate && created.length === 1) return json({ error: 'Creation temporarily unavailable' }, 503);
      return json({ id: 'new', orgId: 'org', projectId: 'project', scope, title: 'New conversation' });
    }
    if (path.endsWith('/messages')) {
      sent.push({ path, body: request.postDataJSON() });
      if (sent.length === 1 || path.includes('/old/') && status === 410) return json({ error: status === 410 ? 'This conversation has ended. Start a new conversation to continue.' : 'Delivery unavailable', ...(code ? { code } : {}) }, status);
      return json({});
    }
    if (path.endsWith('/stream')) return route.fulfill({ status: 200, contentType: 'application/x-ndjson', body: replyEvents(sent.at(-1)?.body.text).map(event => JSON.stringify(event) + '\n').join('') });
    return json({ error: `Unexpected test request: ${path}` }, 404);
  });
  await page.goto(`${origin}tests/conversation-recovery.html#system&conversation=old`);
  await page.getByText('Existing conversation history', { exact: true }).waitFor().catch(async error => { console.error(await page.locator('body').innerText()); throw error; });
  const composer = page.getByRole('textbox', { name: 'Message Chief', exact: true });
  await composer.fill('Keep my unsent thought');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  return { context, page, composer, old, created, sent, errors };
}

try {
  const context = await browser.newContext();
  try {
    const page = await context.newPage();
    const created = [];
    const sent = [];
    await signIn(page);
    await page.route('**/api/v1/**', async route => {
      const request = route.request();
      const path = new URL(request.url()).pathname;
      const json = (body, status = 200) => route.fulfill({ status, json: body });
      if (path === '/api/v1/intelligence/presentation') return json({});
      if (path.endsWith('/outbound-connections')) return json({ requests: [] });
      if (path === '/api/v1/conversations' && request.method() === 'GET') return json([]);
      if (path === '/api/v1/conversations' && request.method() === 'POST') {
        const body = request.postDataJSON();
        created.push(body);
        if (body.scope === 'personal' && created.filter(item => item.scope === 'personal').length <= 2)
          return json({ error: 'Creation temporarily unavailable' }, 503);
        return json({ id: 'personal', orgId: 'org', projectId: 'project', scope: 'personal' });
      }
      if (path === '/api/v1/conversations/personal') return json({ id: 'personal', orgId: 'org', projectId: 'project', scope: 'personal', events: replyEvents(sent.at(-1)?.text) });
      if (path.endsWith('/messages')) { sent.push(request.postDataJSON()); return json({}); }
      if (path.endsWith('/stream')) return route.fulfill({ status: 200, contentType: 'application/x-ndjson', body: replyEvents(sent.at(-1)?.text).map(event => JSON.stringify(event) + '\n').join('') });
      return json({ error: `Unexpected test request: ${path}` }, 404);
    });
    await page.goto(`${origin}tests/conversation-recovery.html#system`);
    const composer = page.getByRole('textbox', { name: 'Message Chief', exact: true });
    await composer.waitFor();
    await page.getByRole('button', { name: 'New chat', exact: true }).click();
    await page.getByRole('button', { name: 'Search', exact: true }).click();
    await page.getByRole('dialog').waitFor();
    await page.keyboard.press('Escape');
    await page.getByRole('dialog').waitFor({ state: 'detached' });
    await page.reload();
    await composer.waitFor();
    assert.equal(created.length, 0, 'An empty conversation is local, including after navigation and reload.');
    assert.equal(sent.length, 0);
    await composer.fill('Keep this personal draft');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    await page.getByText('Creation temporarily unavailable', { exact: true }).waitFor();
    assert.equal(created.length, 1);
    assert.equal(await composer.inputValue(), 'Keep this personal draft');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    await page.getByRole('button', { name: 'Send message', exact: true }).waitFor({ state: 'visible' });
    await page.waitForFunction(() => !document.querySelector('#system-message')?.disabled);
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    await conversationOpened(page, 'personal');
    assert.deepEqual(created.map(item => item.scope), ['personal', 'personal', 'personal']);
    assert.deepEqual(created[1], created[2], 'Creation retries keep their operation identity.');
    assert.equal(sent.length, 1);
    assert.equal(sent[0].text, 'Keep this personal draft');
    assert.equal(await composer.inputValue(), '');
    assert.equal(await page.getByText('Personal', { exact: true }).count(), 0);
    console.log('PASS private creation recovery preserves its unsent draft and operation identity');
  } finally { await context.close(); }
  for (const scope of ['personal']) {
    const f = await fixture({ scope, failCreate: true });
    try {
      const recovery = f.page.getByRole('button', { name: 'Start new conversation', exact: true });
      await recovery.waitFor();
      assert.equal(await recovery.innerText(), 'Start new conversation', 'Recovery is a visibly labeled action.');
      await f.composer.press('Enter');
      await f.page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
      assert.equal(f.created.length, 0, 'Enter must never start a new conversation.');
      assert.equal(f.sent.length, 1, 'Enter must not resend to an ended session.');
      assert.equal(await f.page.getByRole('button', { name: 'Send message', exact: true }).isDisabled(), true);
      assert.equal(await f.composer.isEditable(), true, 'The unsent draft remains editable.');
      assert.equal(await f.page.evaluate(key => sessionStorage.getItem(key), operationKey), null, 'Terminal rejection clears the old send operation.');
      assert.equal(f.created.length, 0, 'A terminal error does not create a conversation automatically.');
      await recovery.click();
      await conversationOpened(f.page, null);
      assert.equal(f.created.length, 0, 'Opening recovery does not persist an empty conversation.');
      assert.equal(await f.composer.inputValue(), 'Keep my unsent thought');
      assert.equal(f.sent.length, 1);
      await f.page.getByRole('button', { name: 'Send message', exact: true }).click();
      await f.page.getByText('Creation temporarily unavailable', { exact: true }).waitFor();
      assert.equal(await f.composer.inputValue(), 'Keep my unsent thought');
      await f.page.getByRole('button', { name: 'Send message', exact: true }).click();
      await conversationOpened(f.page, 'new');
      assert.equal(await f.composer.inputValue(), '', 'The accepted first message clears the provisional draft.');
      assert.equal(f.sent.length, 2);
      assert.equal(f.created[0].scope, 'personal');
      assert.deepEqual(f.created[1], f.created[0], 'Creation retries keep their operation identity.');
      assert.equal(await f.page.getByText('Existing conversation history', { exact: true }).count(), 0);
      assert.equal(await f.page.evaluate(key => localStorage.getItem(key), draftKey('old')), 'Keep my unsent thought');
      await f.page.reload();
      await f.composer.waitFor();
      assert.equal(await f.composer.inputValue(), '');
      await f.page.getByRole('button', { name: 'Search', exact: true }).click();
      await f.page.getByRole('option', { name: /Old conversation/ }).click();
      await f.page.getByText('Existing conversation history', { exact: true }).waitFor();
      assert.equal(await f.composer.inputValue(), 'Keep my unsent thought');
      assert.equal(await f.page.getByRole('button', { name: 'Start new conversation', exact: true }).count(), 0, 'Selecting a conversation resets terminal error state.');
      assert.equal(f.old.agentSessionId, 'old-session');
      assert.deepEqual(f.errors, []);
      console.log(`PASS terminal recovery preserves ${scope} scope, draft, history, and create identity`);
    } finally { await f.context.close(); }
  }
  for (const status of [409, 503]) {
    const f = await fixture({ status });
    try {
      await f.page.getByRole('button', { name: 'Retry message', exact: true }).waitFor();
      assert.equal(await f.composer.getAttribute('readonly'), '');
      assert.equal(await f.page.getByRole('button', { name: 'Start new conversation', exact: true }).count(), 0);
      const pending = JSON.parse(await f.page.evaluate(key => sessionStorage.getItem(key), operationKey));
      assert.equal(pending.operationId, f.sent[0].body.operationId);
      await f.page.getByRole('button', { name: 'Retry message', exact: true }).click();
      await f.page.waitForFunction(key => sessionStorage.getItem(key) === null, operationKey);
      assert.deepEqual(f.sent[1], f.sent[0], 'Uncertain delivery retries identical content and operation.');
      assert.equal(f.created.length, 0);
      assert.deepEqual(f.errors, []);
      console.log(`PASS ${status} retains and retries the same message operation`);
    } finally { await f.context.close(); }
  }
  const unknown = await fixture({ scope: null });
  try {
    await unknown.page.getByRole('alert').waitFor();
    assert.equal(await unknown.page.getByRole('button', { name: 'Start new conversation', exact: true }).count(), 1);
    assert.equal(await unknown.page.getByRole('button', { name: 'Start new conversation', exact: true }).isEnabled(), true, 'Recovery starts a private chat without inheriting an unknown scope.');
    assert.equal(unknown.created.length, 0);
  } finally { await unknown.context.close(); }
  const f = await fixture({ code: '' });
  try {
    await f.page.getByRole('alert').waitFor();
    assert.equal(await f.page.getByRole('button', { name: 'Start new conversation', exact: true }).count(), 0, 'Untyped410 must not be assumed to mean an ended session.');
  } finally { await f.context.close(); }
} finally {
  await browser.close();
  await server.close();
}
