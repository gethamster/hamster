import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
let popups = 0;
page.on('popup', () => { popups += 1; });
try {
  const url = `${server.resolvedUrls.local[0]}tests/markdown-links.html`;
  await page.goto(url);
  const reference = message => page.locator(`[data-message="${message}"] a[href^="#user-content-fn-"]`).first();
  const footnote = message => page.locator(`[data-message="${message}"] #user-content-fn-1`);
  const inView = message => footnote(message).evaluate(element => { const { top } = element.getBoundingClientRect(); return top >= 0 && top < innerHeight; });
  await reference(1).waitFor();
  assert.equal(await reference(1).getAttribute('target'), null, 'a same-page link opens in place');
  assert.equal(await inView(1), false, 'the footnote starts below the fold');
  await reference(1).click();
  await page.waitForFunction(() => document.querySelector('[data-message="1"] #user-content-fn-1').getBoundingClientRect().top < innerHeight);
  // Both messages share footnote ids; the second message's link must land in the second message.
  await reference(2).scrollIntoViewIfNeeded();
  assert.equal(await inView(2), false, "the second message's footnote starts below the fold");
  await reference(2).click();
  await page.waitForFunction(() => { const { top } = document.querySelector('[data-message="2"] #user-content-fn-1').getBoundingClientRect(); return top >= 0 && top < innerHeight; });
  assert.equal(await inView(2), true, 'a footnote link scrolls within its own message');
  assert.equal(page.url(), url, 'a footnote link leaves the route alone');
  assert.equal(await page.evaluate(() => window.hashChanges), 0, 'a footnote link does not fire the router');
  assert.equal(popups, 0, 'a footnote link opens no tab');
  const outside = page.getByRole('link', { name: 'outside link', exact: true }).first();
  assert.equal(await outside.getAttribute('target'), '_blank');
  assert.equal(await outside.getAttribute('rel'), 'noreferrer noopener');
  assert.deepEqual(errors, []);
  console.log('Markdown footnote links scroll in place without changing the route; outside links still open a new tab.');
} finally {
  await browser.close();
  await server.close();
}
