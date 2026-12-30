// The thread page reads like a chat: a long conversation opens at its latest, a reader who scrolls
// up gets a "Jump to latest" button, activity arriving while they read further up does not move
// them (the button says "New activity"), and activity arriving while they are at the bottom keeps
// them there. Answer on the Overview shows the message it is about. Its scroller reaches the pane's edge, so the scrollbar runs along it, while the
// content keeps the composer's column. Light, dark and phone-width screenshots with `--evidence-dir=<dir>`.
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
  // The scroller's end edge is the pane's (beside a docked side panel) or the page card's; the
  // content column inside it is the composer's, whatever width the scrollbar takes.
  const assertEdges = async label => {
    const edges = await chat.evaluate(pane => {
      const scroller = pane.querySelector('.messages').getBoundingClientRect();
      const content = pane.querySelector('.messages > .page-content').getBoundingClientRect();
      const composer = pane.querySelector('.conversation-composer').getBoundingClientRect();
      const split = pane.closest('.reorderable-panels').classList.contains('is-split');
      const edge = split ? pane.getBoundingClientRect().right : pane.closest('.page-shell').getBoundingClientRect().right - 1;
      return { scrollerEnd: scroller.right, edge, content: [content.left, content.right], composer: [composer.left, composer.right] };
    });
    assert.ok(Math.abs(edges.scrollerEnd - edges.edge) <= 1, `${label}: the scroller reaches the pane's edge ${JSON.stringify(edges)}`);
    assert.ok(edges.content.every((x, i) => Math.abs(x - edges.composer[i]) <= 1), `${label}: the content keeps the composer's column ${JSON.stringify(edges)}`);
  };
  const capture = state => evidenceThemes(page, `thread-follow-latest-${state}`, { fullPage: false });

  fixture.set(thread(40));
  await page.goto(`${fixture.base}#thread=${threadId}`);
  await chat.getByText('Message 40:').waitFor();
  await settle(page);
  assert.ok(await distance() <= 1, `A long conversation opens at its latest: ${await distance()}px from the bottom`);
  assert.equal(await visible(), false, 'No jump button at the latest');
  await assertEdges('Desktop');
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
  await assertEdges('Phone width');
  await capture('phone-opens-at-latest');
  const phoneBox = await scroller.boundingBox();
  await page.mouse.move(phoneBox.x + phoneBox.width / 2, phoneBox.y + phoneBox.height / 2);
  await page.mouse.wheel(0, -1200);
  await page.waitForFunction(element => getComputedStyle(element).opacity === '1', await jump.elementHandle());
  const button = await jump.boundingBox();
  const composer = await chat.locator('.chat-composer').first().boundingBox();
  assert.ok(button.y + button.height <= composer.y, `The jump button sits above the composer: ${JSON.stringify({ button, composer })}`);
  await capture('phone-jump-to-latest');

  // Answer on the Overview lands on the message that waits.
  const asked = 'Can someone confirm the retry limit before this ships?';
  const desktop = { width: 1440, height: 1000 };
  const phone = { width: 390, height: 844 };
  for (const [viewport, count, waiting, fromKeyEvents] of [
    [desktop, 40, 12], [phone, 40, 12],
    // Over 50 messages, only the rows near the reader are on the page, and their heights are guessed until they show.
    [phone, 60, 55], [phone, 120, 110], [desktop, 200, 175], [phone, 200, 175],
    // The filter was on Key events, so Answer changes it back to All on the way to the message.
    [desktop, 60, 5, true], [phone, 200, 12, true], [desktop, 40, 12, true], [phone, 40, 12, true],
  ]) {
    const { messages, ...rest } = thread(count);
    fixture.set({ ...rest, messages: [], conversation: messages.map((item, index) => ({
      kind: 'comment', entryId: item.id, at: item.at, by: { memberId: item.authorId, name: item.author },
      body: index + 1 === waiting ? asked : item.text,
      ...(index + 1 === waiting ? { help: { state: 'waiting' } } : {}),
    })) });
    await page.setViewportSize(viewport);
    await page.goto('about:blank');
    await page.goto(`${fixture.base}#thread=${threadId}`);
    const answer = chat.locator(`[data-overview-milestone-key="help:message-${waiting}"]`).filter({ hasText: 'Answer' }).last();
    if (fromKeyEvents) {
      await answer.waitFor();
      await page.locator('[data-thread-view-tab="timeline"]').first().click();
      await chat.locator('[data-filter-mode="key"]').click();
      await chat.locator('[data-filter-mode="key"][aria-pressed="true"], [data-filter-mode="key"][aria-checked="true"], [data-filter-mode="key"][data-state="on"]').first().waitFor();
      await chat.locator('[data-back-to-overview]').click();
    }
    await answer.click();
    await page.waitForFunction(element => element.clientHeight, await scroller.elementHandle());
    // Past the scroll and the row measurements that follow it.
    await page.waitForTimeout(1200);
    const landed = await scroller.evaluate((pane, id) => {
      const bubble = document.getElementById(id)?.getBoundingClientRect();
      const box = pane.getBoundingClientRect();
      return { bubble: bubble ? [Math.round(bubble.top), Math.round(bubble.bottom)] : null, pane: [Math.round(box.top), Math.round(box.bottom)] };
    }, `entry:message-${waiting}`);
    assert.ok(landed.bubble && landed.bubble[0] >= landed.pane[0] && landed.bubble[1] <= landed.pane[1],
      `Answer shows message ${waiting} of ${count} at ${viewport.width}px${fromKeyEvents ? ' after Key events' : ''}: ${JSON.stringify(landed)}`);
    assert.equal(await page.evaluate(() => document.activeElement?.id), `entry:message-${waiting}`, `Focus is on message ${waiting} of ${count} at ${viewport.width}px`);
    await capture(`answer-${waiting}-of-${count}-${viewport.width}${fromKeyEvents ? '-after-key-events' : ''}`);
  }
  // Answer, back to the Overview and Answer again, while the message is still marked from the first time.
  await page.setViewportSize(desktop);
  await page.goto('about:blank');
  await page.goto(`${fixture.base}#thread=${threadId}`);
  const again = chat.locator('[data-overview-milestone-key^="help:message-"]').filter({ hasText: 'Answer' }).last();
  await again.click();
  const target = await chat.locator('.chat-message[data-highlighted]').getAttribute('id');
  const focused = id => document.activeElement?.id === id;
  await page.waitForFunction(focused, target);
  await chat.locator('[data-back-to-overview]').click();
  await again.waitFor();
  assert.notEqual(await page.evaluate(() => document.activeElement?.id), target, 'The Overview does not keep the message in focus');
  await again.click();
  await page.waitForFunction(focused, target, { timeout: 5000 });
  // A person who is typing when the message shows keeps their field.
  await page.setViewportSize(desktop);
  await page.goto('about:blank');
  await page.goto(`${fixture.base}#thread=${threadId}`);
  const answer = chat.locator('[data-overview-milestone-key^="help:message-"]').filter({ hasText: 'Answer' }).last();
  await answer.waitFor();
  const field = chat.locator('.chat-composer textarea');
  await field.focus();
  await answer.evaluate(button => button.click());
  await chat.locator('.chat-message[data-highlighted]').waitFor();
  await page.keyboard.type('One retry');
  assert.equal(await field.inputValue(), 'One retry', 'A jump does not take the field from a person who is typing');
  // The timeline is on the page, hidden, while the Overview shows. A change's long description still opens there.
  const { messages: said, ...open } = thread(3);
  fixture.set({ ...open, messages: [], conversation: [
    ...said.map((item, index) => ({ kind: 'comment', entryId: item.id, at: item.at, by: { memberId: item.authorId, name: item.author }, body: item.text, ...(index === 0 ? { help: { state: 'waiting' } } : {}) })),
    { kind: 'change', entryId: 'change-1', at: said[2].at, by: { memberId: 'grace', name: 'Grace Hopper' }, about: { kind: 'change', id: 'submission:1', title: 'Retry once' }, data: { state: 'merged', title: 'Retry once', description: 'Checkout retries once.\nThen it tells the person.' } },
  ] });
  await page.goto('about:blank');
  await page.goto(`${fixture.base}#thread=${threadId}`);
  await chat.locator('[data-overview-milestone-key="help:message-1"]').first().waitFor();
  await page.locator('[data-thread-view-tab="timeline"]').first().click();
  const description = chat.locator('.change-description');
  await description.getByRole('button', { name: 'Show more', exact: true }).click();
  await description.getByRole('button', { name: 'Show less', exact: true }).waitFor();
  assert.ok(await description.locator('.message-clamp').evaluate(element => element.scrollHeight <= element.clientHeight + 1), 'the whole description shows');
  assert.deepEqual(errors, []);
} finally {
  await browser?.close();
  await fixture.close();
}
