// Real local browser/database/CRDT smoke. This isolated identity is not Google-login evidence.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';

const base = process.env.FOUNDRY_PUBLIC_ORIGIN || 'http://127.0.0.1:17310';
const token = process.env.FOUNDRY_SMOKE_TOKEN;
if (!token) throw new Error('Set the isolated candidate FOUNDRY_SMOKE_TOKEN in your environment.');
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const context = await browser.newContext({ baseURL: base, viewport: { width: 1440, height: 1000 } });
const failures = [];
try {
  const login = await context.request.post('/auth/smoke', { headers: { 'X-Foundry-Smoke-Token': token, Origin: base }, data: { identity: process.env.FOUNDRY_SMOKE_IDENTITY || 'browser-owner', name: 'Browser owner' } });
  assert.equal(login.status(), 200, await login.text());
  const session = await (await context.request.get('/auth/session')).json();
  assert.ok(session.organizations.length, 'The smoke identity must have an invited organization.');
  const page = await context.newPage();
  page.on('pageerror', error => failures.push(error.message));
  await page.goto('/');
  await page.getByRole('button', { name: 'New thread', exact: true }).first().click();
  const title = `Browser persistence ${Date.now()}`;
  await page.getByRole('combobox', { name: 'What do you want to work on?' }).fill(title);
  await page.getByRole('button', { name: 'Start thread', exact: true }).click();
  await page.getByRole('heading', { name: title, exact: true }).waitFor();
  const threadId = new URLSearchParams(new URL(page.url()).hash.slice(1)).get('thread');
  assert.ok(threadId);
  const editor = page.locator('.tiptap[contenteditable=true]').first();
  await editor.waitFor();
  await page.locator('[data-save-state="synced"]').first().waitFor();
  const edited = `${title}\nSaved through the collaborative editor.`;
  await editor.fill(edited);
  await page.locator('[data-save-state="synced"]').first().waitFor();
  await page.reload();
  await page.locator('.tiptap').first().waitFor();
  await page.locator('[data-save-state="synced"]').first().waitFor();
  assert.ok((await page.locator('.tiptap').first().innerText()).includes('Saved through the collaborative editor.'));
  await page.getByRole('button', { name: 'Links', exact: true }).click();
  await page.getByRole('button', { name: 'Add link', exact: true }).click();
  await page.getByRole('textbox', { name: 'Link URL' }).fill('https://example.com/browser-smoke');
  await page.getByRole('button', { name: 'Add link', exact: true }).last().click();
  await page.locator('a[href="https://example.com/browser-smoke"]').waitFor();
  await page.reload();
  await page.locator('a[href="https://example.com/browser-smoke"]').waitFor();
  const persisted = await (await context.request.get(`/api/v1/threads/${threadId}`)).json();
  assert.equal(persisted.title, title);
  assert.ok(persisted.jobs.context.some(link => link.url === 'https://example.com/browser-smoke'));
  assert.equal(failures.length, 0, failures.join('\n'));
  console.log(JSON.stringify({ ok: true, origin: base, threadId, checks: ['authenticated workspace', 'thread creation', 'document CRDT durable reload', 'link command durable reload', 'no browser exceptions'], identityEvidence: 'isolated smoke, not Google sign-in' }));
} finally { await context.close(); await browser.close(); }
