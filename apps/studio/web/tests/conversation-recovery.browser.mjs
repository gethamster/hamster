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
const draftKey = id => `foundry:draft:${JSON.stringify(['recovery-user','org','chief',id,'composer'])}`;
const operationKey = 'foundry:recovery-user:operation:chief-message:old';
const selectedKey = 'foundry:recovery-user:org:chief';

async function fixture({ scope = 'organization', status = 410, code = 'agent_session_ended', failCreate = false } = {}) {
  const context = await browser.newContext();
  const page = await context.newPage();
  page.setDefaultTimeout(8000);
  const errors = [];
  page.on('pageerror', error => { errors.push(error.message); console.error(error.message); });
  const old = { id: 'old', orgId: 'org', scope, title: 'Old conversation', agentSessionId: 'old-session', messages: [{ role: 'assistant', text: 'Existing conversation history' }] };
  const created = [];
  const sent = [];
  await page.addInitScript(({ selectedKey }) => {
    if (!sessionStorage.getItem(selectedKey)) sessionStorage.setItem(selectedKey, 'old');
  }, { selectedKey });
  await page.route('**/api/v1/**', async route => {
    const request = route.request();
    const url = new URL(request.url());
    const path = url.pathname;
    const json = (body, status = 200) => route.fulfill({ status, json: body });
    if (path === '/api/v1/intelligence/presentation') return json({});
    if (path.endsWith('/outbound-connections')) return json({ requests: [] });
    if (path === '/api/v1/conversations' && request.method() === 'GET') return json([old]);
    if (path === '/api/v1/conversations/old') return json(old);
    if (path === '/api/v1/conversations/new') return json({ id: 'new', orgId: 'org', scope, messages: [] });
    if (path === '/api/v1/conversations' && request.method() === 'POST') {
      created.push(request.postDataJSON());
      if (failCreate && created.length === 1) return json({ error: 'Creation temporarily unavailable' }, 503);
      return json({ id: 'new', orgId: 'org', scope, title: 'New conversation' });
    }
    if (path.endsWith('/messages')) {
      sent.push({ path, body: request.postDataJSON() });
      if (sent.length === 1 || path.includes('/old/') && status === 410) return json({ error: status === 410 ? 'This conversation has ended. Start a new conversation to continue.' : 'Delivery unavailable', ...(code ? { code } : {}) }, status);
      return json({});
    }
    if (path.endsWith('/stream')) return route.fulfill({ status: 200, contentType: 'application/x-ndjson', body: '' });
    return json({ error: `Unexpected test request: ${path}` }, 404);
  });
  await page.goto(`${origin}tests/conversation-recovery.html`);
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
        if (body.scope === 'personal' && created.filter(item => item.scope === 'personal').length === 1)
          return json({ error: 'Creation temporarily unavailable' }, 503);
        return body.scope === 'organization'
          ? json({ error: 'Forbidden' }, 403)
          : json({ id: 'personal', orgId: 'org', scope: 'personal' });
      }
      if (path === '/api/v1/conversations/personal') return json({ id: 'personal', orgId: 'org', scope: 'personal', messages: [] });
      if (path.endsWith('/messages')) { sent.push(request.postDataJSON()); return json({}); }
      return json({ error: `Unexpected test request: ${path}` }, 404);
    });
    await page.goto(`${origin}tests/conversation-recovery.html`);
    const recovery = page.getByRole('button', { name: 'Start personal conversation', exact: true });
    await recovery.waitFor();
    assert.deepEqual(created.map(item => item.scope), ['organization'], 'Denied shared creation never silently changes visibility.');
    const composer = page.getByRole('textbox', { name: 'Message Chief', exact: true });
    await composer.fill('Keep this personal draft');
    await composer.press('Enter');
    assert.equal(created.length, 1, 'Enter does not consent to a different conversation scope.');
    assert.equal(sent.length, 0);
    await recovery.click();
    await page.getByText('Creation temporarily unavailable', { exact: true }).waitFor();
    assert.equal(await composer.inputValue(), 'Keep this personal draft');
    await recovery.click();
    await page.waitForFunction(key => sessionStorage.getItem(key) === 'personal', selectedKey);
    assert.deepEqual(created.map(item => item.scope), ['organization', 'personal', 'personal']);
    assert.deepEqual(created[1], created[2], 'Recovery retries the same uncertain personal creation.');
    assert.equal(await composer.inputValue(), 'Keep this personal draft');
    assert.equal(sent.length, 0, 'Choosing personal scope does not send the draft.');
    await page.getByText('Personal', { exact: true }).waitFor();
    assert.equal(await recovery.count(), 0);
    console.log('PASS denied shared creation offers explicit personal recovery without sending or changing scope silently');
  } finally { await context.close(); }
  for (const scope of ['organization', 'personal']) {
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
      await f.page.getByText('Creation temporarily unavailable', { exact: true }).waitFor();
      assert.equal(await f.composer.inputValue(), 'Keep my unsent thought');
      assert.equal(await f.page.evaluate(key => sessionStorage.getItem(key), selectedKey), 'old');
      await recovery.click();
      await f.page.waitForFunction(key => sessionStorage.getItem(key) === 'new', selectedKey);
      await f.page.getByRole('button', { name: 'Send message', exact: true }).waitFor();
      assert.equal(await f.composer.inputValue(), 'Keep my unsent thought', 'Successful creation copies the draft into the new composer.');
      assert.equal(f.sent.length, 1, 'Recovery does not automatically send the copied draft.');
      assert.equal(f.created[0].scope, scope, 'Recovery preserves conversation visibility.');
      assert.equal(f.created[0].orgId, 'org');
      assert.deepEqual(f.created[1], f.created[0], 'An uncertain create retries its existing operation.');
      assert.equal(await f.page.getByText('Existing conversation history', { exact: true }).count(), 0, 'Old history is not copied.');
      for (const id of ['old', 'new']) assert.equal(await f.page.evaluate(key => localStorage.getItem(key), draftKey(id)), 'Keep my unsent thought');
      await f.page.reload();
      await f.page.getByRole('button', { name: 'Send message', exact: true }).waitFor();
      assert.equal(await f.composer.inputValue(), 'Keep my unsent thought', 'Transferred draft survives remount.');
      await f.page.getByRole('button', { name: 'Conversation history', exact: true }).click();
      await f.page.getByText('Old conversation', { exact: true }).click();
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
    assert.equal(await unknown.page.getByRole('button', { name: 'Start new conversation', exact: true }).count(), 0);
    assert.equal(await unknown.page.getByRole('button', { name: 'Send message', exact: true }).isDisabled(), true, 'Unknown scope cannot default a personal draft into an organization conversation.');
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
