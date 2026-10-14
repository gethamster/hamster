import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium, webkit } from 'playwright';
import { createServer } from 'vite';

const root = fileURLToPath(new URL('..', import.meta.url));
const server = await createServer({ root, server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = process.env.BROWSER === 'webkit'
  ? await webkit.launch({ headless: true })
  : await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage();
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const input = page.getByRole('textbox', { name: 'Message', exact: true });
const other = page.getByRole('textbox', { name: 'Other field' });
const settle = () => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const load = async (query = '') => {
  await page.goto(`${server.resolvedUrls.local[0]}tests/composer-focus.html${query}`);
  await input.waitFor();
};
const finish = async () => { await page.evaluate(() => window.fixture.finish()); await settle(); };
const submit = async method => {
  if (method === 'Enter') await input.press('Enter');
  else await page.getByRole('button', { name: 'Send message' }).click();
};
const focused = () => input.evaluate(element => document.activeElement === element);

try {
  for (const method of ['click', 'Enter']) {
    await load();
    await submit(method);
    assert.equal(await input.isDisabled(), true);
    await finish();
    assert.equal(await focused(), true, `${method} submission returns focus after async completion`);
    await page.keyboard.type('Next message');
    assert.equal(await input.inputValue(), 'Next message');
  }
  await load('?sync');
  await submit('click');
  await settle();
  assert.equal(await focused(), true, 'Synchronous submission restores focus too');

  for (const navigation of ['click', 'keyboard']) {
    await load();
    await submit('click');
    if (navigation === 'click') await other.click();
    else { await page.keyboard.press('Tab'); await other.focus(); }
    await finish();
    assert.equal(await other.evaluate(element => document.activeElement === element), true, 'Never steal focus after navigation');
  }
  await load();
  await other.focus();
  await page.evaluate(() => window.fixture.disable());
  await settle();
  await finish();
  assert.equal(await focused(), false, 'Unrelated enable transitions do not focus the composer');

  for (const action of ['hide', 'unmount', 'fail']) {
    await load();
    await submit('click');
    await page.evaluate(action => window.fixture[action](), action);
    await settle();
    if (action !== 'fail') await finish();
    assert.equal(await page.evaluate(() => document.activeElement?.getAttribute('aria-label') === 'Message'), false, `${action} composer must not receive focus`);
  }
  assert.deepEqual(errors, []);
  console.log('PASS composer focus after click/Enter, sync/async completion, and navigation/visibility guards');
} finally {
  await browser.close();
  await server.close();
}
