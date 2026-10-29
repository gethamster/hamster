// Requires an actual pending native question; creates no organization resources.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
const base = (process.env.STUDIO_PUBLIC_ORIGIN ?? process.env.FOUNDRY_PUBLIC_ORIGIN);
const identity = (process.env.STUDIO_SMOKE_IDENTITY ?? process.env.FOUNDRY_SMOKE_IDENTITY);
const token = (process.env.STUDIO_SMOKE_TOKEN ?? process.env.FOUNDRY_SMOKE_TOKEN);
const conversationId = (process.env.STUDIO_SMOKE_INPUT_CONVERSATION_ID ?? process.env.FOUNDRY_SMOKE_INPUT_CONVERSATION_ID);
assert.ok(base && identity?.startsWith('intelligence-') && token && conversationId,
  'Use an isolated synthetic candidate and an actual pending native question.');
assert.equal(new URL(base).hostname, 'localhost');
const browser = await chromium.launch({
  executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true,
});
const context = await browser.newContext({ baseURL: base });
try {
  const login = await context.request.post('/auth/smoke', {
    headers: { Origin: base, 'X-Foundry-Smoke-Token': token },
    data: { identity, name: 'Synthetic Alice (qualification)' },
  });
  assert.equal(login.status(), 200);
  const session = await (await context.request.get('/auth/session')).json();
  const response = await context.request.get(`/api/v1/conversations/${conversationId}/inputs`);
  assert.equal(response.status(), 200);
  const original = await response.json();
  const input = original.inputs.find(item => item.kind === 'question' && item.canReply);
  assert.ok(input, 'The original assigned native question must remain replyable after restart.');
  const orgId = (process.env.STUDIO_SMOKE_ORGANIZATION_ID ?? process.env.FOUNDRY_SMOKE_ORGANIZATION_ID) || session.organizations[0].id;
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.goto('/#system');
  await page.evaluate(({ conversationId, userId, orgId }) => {
    sessionStorage.setItem(`foundry:${userId}:${orgId}:chief`, conversationId);
  }, { conversationId, userId: session.user.id, orgId });
  await page.reload();
  const row = page.getByRole('listitem').filter({ hasText: input.prompt });
  await row.getByRole('textbox', { name: 'Answer Chief', exact: true }).fill(
    'Investigate permission changes during a suspended operation first.');
  const posted = page.waitForRequest(request => request.method() === 'POST'
    && new URL(request.url()).pathname === `/api/v1/conversations/${conversationId}/inputs`);
  await row.getByRole('button', { name: 'Answer', exact: true }).click();
  const request = await posted;
  const sent = request.postDataJSON();
  assert.equal(sent.inputRequestId, input.inputRequestId);
  assert.ok(sent.operationId, 'Browser retries must retain a durable reply operation identity.');
  await page.getByText(input.prompt, { exact: true }).waitFor({ state: 'hidden' });
  const latest = await (await context.request.get(`/api/v1/conversations/${conversationId}/inputs`)).json();
  assert.ok(!latest.inputs.some(item => item.inputRequestId === input.inputRequestId && item.canReply));
  await page.reload();
  await page.getByRole('textbox', { name: 'Message Chief', exact: true }).waitFor();
  assert.equal(await page.getByRole('textbox', { name: 'Answer Chief', exact: true }).count(), 0);
  assert.deepEqual(errors, []);
  console.log(JSON.stringify({ ok: true, conversationId, inputRequestId: input.inputRequestId,
    operationId: sent.operationId, checks: ['assigned-native-question-after-restart',
      'browser-durable-answer-identity', 'answered-state-after-reload'] }));
} finally {
  await context.close();
  await browser.close();
}
