// Outgoing authors align with message text; timeline events leave visible time to group separators.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceThemes, settle, threadId, threadSnapshot } from './thread-activity-fixture.mjs';

const fixture = await createActivityFixture();
let browser;
const errors = [];
const at = '2026-11-24T15:37:00.000Z';
const snapshot = {
  ...threadSnapshot({ delegated: false }), title: 'Chat metadata',
  messages: [
    { id: 'own', authorId: 'owner', author: 'Local founder', text: 'Keep the author aligned with this message.', at },
    { id: 'other', authorId: 'other', author: 'Teammate', text: 'The grouped timestamp already tells us when.', at: '2026-11-24T15:38:00.000Z' },
    { id: 'long', authorId: 'owner', author: 'Local founder with a considerably longer display name for narrow screens', text: 'Long author names still fit at phone width without moving when actions appear.', at: '2026-11-24T15:39:00.000Z' },
  ],
  origin: { conversationId: null, at, by: 'Local founder' },
  localSessions: [{ memberId: 'other', name: 'Teammate', repository: 'gethamster/oss-system', branch: 'chat-layout', at: '2026-11-24T15:37:30.000Z' }],
};
fixture.set(snapshot);
fixture.setList([snapshot, { ...threadSnapshot({ delegated: false }), id: 'another-thread', title: 'Another thread' }]);
try {
  browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
  const page = await (await browser.newContext()).newPage();
  page.setDefaultTimeout(10000);
  page.on('pageerror', error => errors.push(error.message));
  await page.goto(`${fixture.base}#thread=${threadId}`);
  const conversation = page.getByRole('region', { name: 'Conversation', exact: true });
  await conversation.getByText(snapshot.messages[0].text, { exact: true }).waitFor();
  const outgoing = conversation.locator('.chat-message-outgoing');
  assert.equal(await outgoing.count(), 2);
  assert.ok(await conversation.locator('.chat-timestamp time').count() > 0, 'Grouped timestamps remain');
  assert.ok(await conversation.locator('.timeline-event-line time').count() > 0, 'Exact event times remain accessible');
  assert.ok(await conversation.locator('.timeline-event-line time').evaluateAll(times => times.every(time => time.classList.contains('sr-only') && time.dateTime && time.closest('[title]')?.title)), 'Event times are hidden with exact-time tooltips');
  for (const width of [1440, 390]) {
    await page.setViewportSize({ width, height: width === 390 ? 844 : 1000 });
    if (width === 390) await page.getByRole('button', { name: 'Close page', exact: true }).click();
    await settle(page);
    const incoming = conversation.locator('.chat-message').filter({ hasText: snapshot.messages[1].text });
    assert.equal(await incoming.locator('.chat-message-author').innerText(), 'Teammate', 'The author label contains only the name, even after a local session joined');
    for (const bubble of await outgoing.all()) {
      const geometry = async () => bubble.evaluate(article => {
        const label = article.querySelector('.chat-message-author').lastElementChild;
        const body = article.querySelector('.chat-message-body');
        return { labelRight: label.getBoundingClientRect().right, textRight: body.getBoundingClientRect().right - parseFloat(getComputedStyle(body).paddingRight) };
      });
      const before = await geometry();
      assert.ok(Math.abs(before.labelRight - before.textRight) < 1, `${width}px: author aligns with text inset`);
      await bubble.hover();
      assert.deepEqual(await geometry(), before, 'Hover does not move the label');
      const action = bubble.getByRole('button', { name: 'Send to thread', exact: true });
      await action.focus();
      assert.deepEqual(await geometry(), before, 'Keyboard focus does not move the label');
      await action.click();
      await page.getByRole('option', { name: /Another thread/ }).waitFor();
      await page.keyboard.press('Escape');
    }
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, `${width}px: no horizontal overflow`);
    await evidenceThemes(page, `chat-metadata-${width}`, { fullPage: true });
  }
  assert.deepEqual(errors, []);
  console.log('Chat metadata passed at 1440px and 390px: author alignment, stable hover/focus, forwarding menu, grouped times and hidden event times.');
} finally {
  await browser?.close();
  await fixture.close();
}
