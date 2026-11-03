import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage();
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body, code = 200) => route.fulfill({ status: code, contentType: 'application/json', body: JSON.stringify(body) });
let users = route => reply(route, { error: "Studio can't reach the server right now." }, 503);
await page.route('**/api/v1/organizations/org-1/users', route => users(route));
const addPerson = page.getByRole('button', { name: 'Add person' });

try {
  await page.goto(`${server.resolvedUrls.local[0]}tests/people-panel.html`);
  await addPerson.click();
  await page.getByRole('alert').getByText("Studio can't reach the server right now.").waitFor();
  await page.keyboard.press('Escape');
  users = route => reply(route, [{ id: 'user-2', name: 'Ada Lovelace' }]);
  await addPerson.click();
  await page.getByRole('option', { name: /Ada Lovelace/ }).waitFor();
  assert.equal(await page.getByRole('alert').count(), 0, 'A directory load that succeeds clears the earlier error');

  assert.deepEqual(errors, []);
  console.log('people panel directory checks passed');
} finally {
  await browser.close();
  await server.close();
}
