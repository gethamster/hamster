// The thread page reads like a chat: a long conversation opens at its latest, a reader who scrolls
// up gets a "Jump to latest" button, activity arriving while they read further up does not move
// them (the button says "New activity"), and activity arriving while they are at the bottom keeps
// them there. Light, dark and phone-width screenshots with `--evidence-dir=<dir>`.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceThemes, settle, threadId, threadSnapshot } from './thread-activity-fixture.mjs';

const fixture = await createActivityFixture();
let browser;
const errors = [];
let version = 0;
const members = [{ id: 'owner', name: 'Owner', role: 'owner' }, { id: 'grace', name: 'Grace Hopper', role: 'member' }];
const message = index => ({
  id: `message-${index}`, authorId: index % 2 ? 'grace' : 'owner', author: index % 2 ? 'Grace Hopper' : 'Owner',
  text: `Message ${index}: ${'the checkout retries once before it tells the person. '.repeat(1 + (index % 3))}`,
  at: new Date(Date.UTC(2026, 10, 20, 9, index)).toISOString(),
});
const thread = count => ({
  ...threadSnapshot({ version: ++version, delegated: false }),
  title: 'Retry checkout payments once', members,
  messages: Array.from({ length: count }, (_, index) => message(index + 1)),
});

try {
  browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
  const page = await (await browser.newContext({ viewport: { width: 1440, height: 1000 } })).newPage();
  page.setDefaultTimeout(10000);
  page.on('pageerror', error => errors.push(error.message));
  const chat = page.locator('.detail-pane [data-panel-id="chat"]');
  const scroller = chat.locator('.messages');
  const jump = chat.locator('.jump-to-latest');
  const distance = () => scroller.evaluate(element => element.scrollHeight - element.scrollTop - element.clientHeight);
  const visible = () => jump.evaluate(element => element.getAttribute('aria-hidden') !== 'true' && getComputedStyle(element).opacity === '1');
  const capture = state => evidenceThemes(page, `thread-follow-latest-${state}`, { fullPage: false });

  fixture.set(thread(40));
  await page.goto(`${fixture.base}#thread=${threadId}`);
  await chat.getByText('Message 40:').waitFor();
  await settle(page);
  assert.ok(await distance() <= 1, `A long conversation opens at its latest: ${await distance()}px from the bottom`);
  assert.equal(await visible(), false, 'No jump button at the latest');
  await capture('opens-at-latest');

  // Reading further up shows the way back.
  const box = await scroller.boundingBox();
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.wheel(0, -1500);
  await page.waitForFunction(element => element.scrollHeight - element.scrollTop - element.clientHeight > 1000, await scroller.elementHandle());
  await page.waitForFunction(element => getComputedStyle(element).opacity === '1', await jump.elementHandle());
  assert.equal(await jump.getAttribute('aria-label'), 'Jump to latest');
  const readingAt = await scroller.evaluate(element => element.scrollTop);

  // New activity while reading further up does not move the reader; the button says so.
  fixture.set(thread(41));
  await chat.getByText('Message 41:').waitFor({ state: 'attached' });
  await settle(page);
  assert.equal(await scroller.evaluate(element => element.scrollTop), readingAt, 'Activity arriving while scrolled up keeps the reader in place');
  await chat.getByRole('button', { name: 'New activity. Jump to latest', exact: true }).waitFor();
  await capture('new-activity');

  // The button takes them back down and they follow the latest again.
  await jump.click();
  await page.waitForFunction(element => element.scrollHeight - element.scrollTop - element.clientHeight <= 1, await scroller.elementHandle());
  await page.waitForFunction(element => element.getAttribute('aria-hidden') === 'true', await jump.elementHandle());

  // New activity while at the bottom keeps the reader pinned there.
  fixture.set(thread(43));
  await chat.getByText('Message 43:').waitFor();
  await settle(page);
  assert.ok(await distance() <= 1, `Activity arriving at the bottom keeps the reader there: ${await distance()}px`);
  assert.equal(await visible(), false, 'Still no jump button at the latest');

  // Phone width: opens at the latest, and the button sits clear of the composer.
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto('about:blank');
  await page.goto(`${fixture.base}#thread=${threadId}`);
  await chat.getByText('Message 43:').waitFor();
  await settle(page);
  assert.ok(await distance() <= 1, 'Phone width opens at the latest');
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true, 'No sideways scroll at phone width');
  await capture('phone-opens-at-latest');
  const phoneBox = await scroller.boundingBox();
  await page.mouse.move(phoneBox.x + phoneBox.width / 2, phoneBox.y + phoneBox.height / 2);
  await page.mouse.wheel(0, -1200);
  await page.waitForFunction(element => getComputedStyle(element).opacity === '1', await jump.elementHandle());
  const button = await jump.boundingBox();
  const composer = await chat.locator('.chat-composer').first().boundingBox();
  assert.ok(button.y + button.height <= composer.y, `The jump button sits above the composer: ${JSON.stringify({ button, composer })}`);
  await capture('phone-jump-to-latest');
  assert.deepEqual(errors, []);
} finally {
  await browser?.close();
  await fixture.close();
}
