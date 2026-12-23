// A thread card keeps one date format, its frame's, when the host names another language: the separators a person sees
// and the exact times a screen reader hears. A decision card follows the host's language. Needs `npm run build` first.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
let browser;
try {
  browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
  const page = await (await browser.newContext({ viewport: { width: 1280, height: 900 }, locale: 'en-US', timezoneId: 'America/New_York' })).newPage();
  page.setDefaultTimeout(20000);
  await page.clock.setFixedTime('2026-12-22T20:00:00Z');
  // The index hands its own language to the card as the host's; the frame's dates still default to en-US.
  await page.addInitScript(() => Object.defineProperty(navigator, 'language', { value: 'de-DE' }));
  const reply = (route, body) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(body) });
  await page.route('**/api/**', route => reply(route, []));
  await page.route('**/auth/session', route => reply(route, {
    user: { id: 'user-1', name: 'Local test' }, csrfToken: 'fixture',
    organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: false }], projects: [], canManageInstance: false,
  }));
  await page.goto(`${server.resolvedUrls.local[0]}#dev/components?view=mcp`);

  const plain = texts => texts.map(text => text.replace(/\s+/g, ' ').trim());
  const receipt = page.frameLocator('iframe[title="Decision: Receipt"]').locator('time').first();
  await receipt.waitFor();
  assert.match(await receipt.innerText(), /^\d+\. Nov\.$/, 'a decision card follows the language its host names');

  const conversation = page.frameLocator('iframe[title="Thread: Conversation"]').getByRole('region', { name: 'Conversation' });
  const separators = conversation.getByRole('separator');
  await separators.first().waitFor();
  assert.deepEqual(plain(await separators.allInnerTexts()), ['Wed, Dec 2, 4:05 AM', '4:24 AM', '5:05 AM', '5:45 AM']);
  assert.deepEqual(plain(await conversation.locator('.timeline-event-line time').allTextContents()),
    ['· 12/2/2026, 4:02:00 AM', '· 12/2/2026, 4:20:00 AM', '· 12/2/2026, 5:30:00 AM']);
  console.log('PASS: a thread card writes every time one way when its host names another language.');
} finally {
  await browser?.close();
  await server.close();
}
