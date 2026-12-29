import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({
  ...(process.env.CHROME_EXECUTABLE ? { executablePath: process.env.CHROME_EXECUTABLE }
    : process.platform === 'darwin' ? { executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' } : {}),
  headless: true,
});
const page = await browser.newPage({ viewport: { width: 1024, height: 800 } });
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));

try {
  await page.goto(`${server.resolvedUrls.local[0]}tests/markdown-spacing.html`);
  await page.locator('.chat-message-assistant .markdown-view pre code').waitFor();

  const metrics = await page.evaluate(() => {
    const userBody = document.querySelector('.chat-message-outgoing .chat-message-body');
    const md = document.querySelector('.chat-message-assistant .markdown-view');
    const pre = md.querySelector('pre');
    const code = md.querySelector('pre code');
    const ps = [...md.querySelectorAll('p')];
    const lis = [...md.querySelectorAll('li')];
    const pGap = ps[1].getBoundingClientRect().top - ps[0].getBoundingClientRect().bottom;
    const liGap = lis[1].getBoundingClientRect().top - lis[0].getBoundingClientRect().bottom;
    const codeLineHeight = parseFloat(getComputedStyle(code).lineHeight);
    return {
      userWhiteSpace: getComputedStyle(userBody).whiteSpace,
      userHeight: userBody.getBoundingClientRect().height,
      mdWhiteSpace: getComputedStyle(md).whiteSpace,
      preWhiteSpace: getComputedStyle(pre).whiteSpace,
      codeWhiteSpace: getComputedStyle(code).whiteSpace,
      pGap,
      liGap,
      codeHeight: code.getBoundingClientRect().height,
      codeLineHeight,
    };
  });

  assert.equal(metrics.userWhiteSpace, 'pre-wrap', 'plain-text user bubbles keep whitespace-pre-wrap');
  assert.equal(metrics.mdWhiteSpace, 'normal', 'MarkdownView resets inherited whitespace-pre-wrap to normal');
  assert.equal(metrics.preWhiteSpace, 'pre', 'fenced code block <pre> preserves preformatted whitespace');
  assert.equal(metrics.codeWhiteSpace, 'pre', 'fenced code block <code> inherits preformatted whitespace');
  assert.ok(metrics.pGap <= 12, `expected compact paragraph gap <= 12px (no extra newline gap), got ${metrics.pGap}px`);
  assert.ok(metrics.liGap <= 4, `expected compact list-item gap <= 4px (no extra newline gap), got ${metrics.liGap}px`);
  assert.ok(metrics.codeHeight >= metrics.codeLineHeight * 2.5, `expected multi-line code block to preserve line breaks, got height ${metrics.codeHeight}px`);
  // A table wider than its column scrolls from the keyboard, with a ring to show it has focus.
  const table = page.getByRole('region', { name: Array.from({ length: 12 }, (_, i) => `environment-${i + 1}`).join(', '), exact: true });
  await page.keyboard.press('Tab');
  assert.equal(await table.evaluate(element => element === document.activeElement), true, 'Tab reaches a wide table');
  assert.notEqual(await table.evaluate(element => getComputedStyle(element).boxShadow), 'none', 'A focused table shows a ring');
  await page.keyboard.press('ArrowRight');
  await page.waitForFunction(element => element.scrollLeft > 0, await table.elementHandle());
  // A table that fits is no Tab stop and has no name; it becomes both when the window narrows, and stops when it widens.
  const after = page.getByRole('button', { name: 'After the tables' });
  const narrow = page.getByRole('region', { name: 'Table', exact: true });
  const focused = locator => locator.evaluate(element => element === document.activeElement);
  assert.equal(await page.getByRole('region').count(), 1, 'Only the wide table is a named region');
  await page.keyboard.press('Tab');
  assert.equal(await focused(after), true, 'Tab skips tables that fit');
  await page.setViewportSize({ width: 390, height: 800 });
  await narrow.waitFor();
  assert.equal(await page.getByRole('region').count(), 2, 'A small table still fits a phone');
  await page.keyboard.press('Shift+Tab');
  assert.equal(await focused(narrow), true, 'Tab reaches a table that no longer fits');
  await page.setViewportSize({ width: 1024, height: 800 });
  await narrow.waitFor({ state: 'detached' });
  assert.deepEqual(errors, []);
  console.log('MarkdownView resets white-space: normal inside MessageBubble while preserving <pre> and plain-text user bubbles.');
} finally {
  await browser.close();
  await server.close();
}
