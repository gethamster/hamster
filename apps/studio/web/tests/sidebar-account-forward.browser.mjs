// No-form actions of the sidebar, the account menu and a message's Send to thread, through the real
// app: a failure toasts under its action's id and its next success dismisses it; a forward whose
// outcome is uncertain says so under the thread's header instead; the Pinned section says an unpin's.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceDirectory, evidenceThemes, settle, threadId, threadSnapshot } from './thread-activity-fixture.mjs';
import { dismissedByAction, liveToastWith, noToast, toastWith } from './toasts.mjs';

const fixture = await createActivityFixture();
const discussion = { id: 'forward-discussion', ownerId: threadId, parentId: null, title: 'Side discussion', handoff: '', pinned: false, object: null, recordIds: [], messages: [], conversationId: null };
const earlier = Array.from({ length: 60 }, (_, index) => ({ ...discussion, id: `earlier-${index + 1}`, title: `Earlier work ${index + 1}` }));
let version = 0;
const snapshot = () => threadSnapshot({ version: ++version, discussions: [discussion, ...earlier] });
const errors = [];
let browser;

try {
  browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
  const page = await browser.newPage({ viewport: { width: 1440, height: 1000 } });
  page.setDefaultTimeout(12000);
  page.on('pageerror', error => errors.push(error.message));
  // This browser refuses to store the sidebar preference while `__refuseSidebarWrites` is set.
  await page.addInitScript(() => {
    window.__refuseSidebarWrites = false;
    const setItem = Storage.prototype.setItem;
    Storage.prototype.setItem = function (key, value) {
      if (key === 'studio-sidebar' && window.__refuseSidebarWrites) throw new DOMException('Storage is full', 'QuotaExceededError');
      return setItem.call(this, key, value);
    };
  });
  const capture = state => evidenceThemes(page, state);
  const dismissToasts = async () => {
    await page.evaluate(async () => (await import('/src/components/ui/sonner.tsx')).toast.dismiss());
    await page.locator('li[data-sonner-toast]').first().waitFor({ state: 'detached' }).catch(() => {});
  };
  // A failure's error toast; resolves when it was first seen.
  async function failureToast(text) {
    const toasts = await liveToastWith(page, text);
    assert.equal(await toasts.first().getAttribute('data-type'), 'error', `${text}: an error toast`);
    return Date.now();
  }

  fixture.set(snapshot());
  await page.goto(`${fixture.base}#thread=${threadId}`);
  await page.getByText('Thread detail loaded', { exact: true }).first().waitFor();

  // A45: the sidebar collapse preference this browser cannot store toasts; the next stored one dismisses it.
  const handle = page.getByRole('separator', { name: 'Resize menu' });
  const sidebarSentence = 'Menu preference could not be saved in this browser.';
  await page.evaluate(() => { window.__refuseSidebarWrites = true; });
  await handle.press('Enter');
  await page.locator('.workspace-nav[data-collapsed="true"]').waitFor();
  const sidebarShown = await failureToast(sidebarSentence);
  assert.equal(await page.locator('.workspace-nav [role="status"]', { hasText: sidebarSentence }).count(), 0, 'The sidebar failure is not also a hidden status');
  await page.evaluate(() => { window.__refuseSidebarWrites = false; });
  await handle.press('Enter');
  await page.locator('.workspace-nav[data-collapsed="false"]').waitFor();
  await dismissedByAction(page, sidebarSentence, { since: sidebarShown, message: 'A stored sidebar preference dismisses the failure toast' });
  assert.equal(await page.evaluate(() => localStorage.getItem('studio-sidebar')), 'expanded', 'The second write was stored');

  // A43: a refused forward toasts under `thread:forward` with the popover still open; a good one replaces it.
  const message = page.locator('.detail-pane .chat-message', { hasText: 'Thread detail loaded' }).first();
  const popover = page.getByRole('dialog', { name: 'Send to thread' });
  const target = popover.getByRole('option', { name: /Side discussion/ });
  async function openForward() {
    await message.hover();
    await message.getByRole('button', { name: 'Send to thread' }).click();
    await target.waitFor();
  }
  await openForward();
  await popover.getByRole('combobox', { name: 'Search threads' }).focus();
  const refusal = 'This thread no longer takes forwarded messages.';
  // Every title has an "e", so typing one keeps the whole list while the choice goes back to the first thread.
  for (const [key, title] of [['ArrowUp', 'Earlier work 60'], ['ArrowDown', 'Side discussion'], ['ArrowUp', 'Earlier work 60'], ['e', 'Side discussion']]) {
    await page.keyboard.press(key);
    const chosen = popover.getByRole('option', { selected: true });
    assert.match(await chosen.innerText(), new RegExp(title));
    assert.equal(await chosen.evaluate(row => { const box = row.getBoundingClientRect(), list = row.parentElement.getBoundingClientRect(); return box.top >= list.top - 1 && box.bottom <= list.bottom + 1; }), true, `${key} keeps the chosen thread in sight`);
  }
  fixture.command(snapshot(), { status: 400, error: { error: refusal } });
  await page.keyboard.press('Enter');
  await failureToast(refusal);
  assert.match(JSON.stringify(fixture.commands.at(-1)), /forward-discussion/, 'Enter sends to the thread in sight');
  await dismissToasts();
  fixture.command(snapshot(), { status: 400, error: { error: refusal } });
  await target.click();
  await failureToast(refusal);
  assert.ok(await popover.isVisible(), 'The popover stays open after a refused forward');
  assert.equal(await popover.getByRole('alert').count(), 0, 'The refusal is not also said in the popover');
  await capture('forward-refused');
  // Again without the captures' delay, so the dismissal is timed from a fresh toast.
  await dismissToasts();
  fixture.command(snapshot(), { status: 400, error: { error: refusal } });
  await target.click();
  const refusalShown = await failureToast(refusal);
  fixture.command(snapshot());
  await target.click();
  await toastWith(page, 'Sent to “Side discussion”.').and(page.locator('[data-type="success"]')).waitFor();
  await popover.waitFor({ state: 'detached' });
  await dismissedByAction(page, refusal, { since: refusalShown, message: 'A good forward dismisses the refusal toast' });
  await page.waitForTimeout(100);
  const live = page.locator('li[data-sonner-toast]:not([data-removed="true"])');
  assert.deepEqual(await live.allInnerTexts(), ['Sent to “Side discussion”.'], 'The success toast stays in the refusal’s place');

  // A good forward closes the popover, which fades out with the keyboard still in its search. A second Enter,
  // or a click on an entry, in that moment sends nothing. The page gives both as soon as the fade starts.
  await dismissToasts();
  await openForward();
  await popover.getByRole('combobox', { name: 'Search threads' }).focus();
  const forwards = [];
  const commands = `**/api/v1/threads/${threadId}/commands`;
  await page.route(commands, route => {
    forwards.push(route.request().postDataJSON().action);
    return route.fulfill({ json: snapshot() });
  });
  await page.evaluate(() => {
    const popup = document.querySelector('.thread-send-menu');
    new MutationObserver((_, observer) => {
      if (!popup.hasAttribute('data-closed')) return;
      observer.disconnect();
      window.__whileClosing = document.activeElement.getAttribute('aria-label');
      document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      popup.querySelector('[role="option"]').click();
    }).observe(popup, { attributes: true });
  });
  await page.keyboard.press('Enter');
  await popover.waitFor({ state: 'detached' });
  await settle(page);
  await page.unroute(commands);
  assert.equal(await page.evaluate(() => window.__whileClosing), 'Search threads', 'The second Enter came while the popover closed');
  assert.deepEqual(forwards, ['forward_message'], 'A second choice while the popover closes sends nothing');

  // A43: a forward that may have gone through closes its popover and says so under the thread's header,
  // never as a toast; no read of the thread clears the line, its Dismiss does.
  await dismissToasts();
  await openForward();
  const uncertain = 'Studio could not confirm the forward. Check the thread before sending again.';
  fixture.command(snapshot(), { status: 503, error: { error: uncertain } });
  await target.click();
  const uncertainLine = page.locator('.detail-pane p.thread-uncertain', { hasText: uncertain });
  await uncertainLine.waitFor();
  await popover.waitFor({ state: 'detached' });
  await noToast(page, 'An uncertain forward is not a toast');
  await capture('forward-uncertain');
  await page.waitForResponse(response => new URL(response.url()).pathname === `/api/v1/threads/${threadId}`);
  await settle(page);
  assert.equal(await uncertainLine.count(), 1, 'A read of the thread does not clear the uncertain forward');
  await uncertainLine.getByRole('button', { name: 'Dismiss' }).click();
  await uncertainLine.waitFor({ state: 'detached' });

  // A46: a failed sign-out toasts `auth:sign-out` with the menu still open; the next good one dismisses it.
  let signOutStatus = 500;
  await page.route('**/auth/session/end', route => route.fulfill({ status: signOutStatus, contentType: 'application/json', body: '{}' }));
  const menu = page.getByRole('menu', { name: 'Account' });
  const signOut = menu.getByRole('menuitem', { name: 'Sign out' });
  const signOutFailure = 'Could not sign out. Try again.';
  await page.locator('.desktop-navigation').getByRole('button', { name: 'Account menu for Owner' }).click();
  await signOut.click();
  await failureToast(signOutFailure);
  assert.ok(await menu.isVisible(), 'The account menu stays open after a failed sign-out');
  assert.equal(await menu.getByRole('alert').count(), 0, 'The failure is not also said in the menu');
  await signOut.waitFor();
  assert.ok(await signOut.isEnabled(), 'Sign out can be tried again');
  await capture('sign-out-failed');
  await dismissToasts();
  await signOut.click();
  const signOutShown = await failureToast(signOutFailure);
  signOutStatus = 204;
  await signOut.click();
  await menu.waitFor({ state: 'detached' });
  await dismissedByAction(page, signOutFailure, { since: signOutShown, message: 'A good sign-out dismisses the failure toast' });
  await page.unroute('**/auth/session/end');

  // The Pinned section says an unpin's uncertain outcome under the pins (`pinsUncertain`).
  const unpinUncertain = 'Studio could not confirm the unpin. Check your pins in a moment.';
  await page.goto('about:blank');
  await page.goto(`${fixture.base}tests/pinned-navigation.html`);
  const pinned = page.locator('.desktop-navigation').getByRole('navigation', { name: 'Pinned' });
  await pinned.getByText('Pricing review').waitFor();
  assert.equal(await pinned.getByRole('alert').count(), 0, 'Without an uncertain unpin the Pinned section has no line');
  await page.goto('about:blank');
  await page.goto(`${fixture.base}tests/pinned-navigation.html#uncertain=${encodeURIComponent(unpinUncertain)}`);
  await pinned.getByText('Pricing review').waitFor();
  const line = pinned.getByRole('alert');
  await line.waitFor();
  assert.equal(await line.textContent(), unpinUncertain, 'The Pinned section says the uncertain unpin');
  assert.ok(await line.evaluate(node => node === node.parentElement.lastElementChild), 'The line sits under the pins');
  await capture('pinned-uncertain');

  assert.deepEqual(errors, [], 'No page errors');
  console.log(`PASS sidebar, account menu and forward no-form actions${evidenceDirectory ? `; captures: ${evidenceDirectory}` : ''}`);
} finally {
  try { await browser?.close(); } finally { await fixture.close(); }
}
