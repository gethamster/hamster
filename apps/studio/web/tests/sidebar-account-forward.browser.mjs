import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { resolve } from 'node:path';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceDirectory, settle, threadId, threadSnapshot } from './thread-activity-fixture.mjs';
import { noToast, toastWith } from './toasts.mjs';

// No-form actions of the sidebar, the account menu and a message's Send to thread, through the real
// app: a failure toasts under its action's id and its next success dismisses it; a forward whose
// outcome is uncertain says so under the thread's header instead; the Pinned section says an unpin's.
const fixture = await createActivityFixture();
const discussion = { id: 'forward-discussion', ownerId: threadId, parentId: null, title: 'Side discussion', handoff: '', pinned: false, object: null, recordIds: [], messages: [], conversationId: null };
let version = 0;
const snapshot = () => threadSnapshot({ version: ++version, discussions: [discussion] });
const errors = [];
let browser;

try {
  browser = await chromium.launch({
    ...(process.env.CHROME_EXECUTABLE ? { executablePath: process.env.CHROME_EXECUTABLE }
      : process.platform === 'darwin' ? { executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' } : {}),
    headless: true,
  });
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
  const transitionsDone = () => page.evaluate(() => Promise.all(document.getAnimations()
    .filter(animation => animation.effect?.getComputedTiming().iterations !== Infinity)
    .map(animation => animation.finished.catch(() => {}))));
  async function capture(state) {
    if (!evidenceDirectory) return;
    await mkdir(evidenceDirectory, { recursive: true });
    for (const theme of ['light', 'dark']) {
      await page.evaluate(async theme => (await import('/src/appearance.mjs')).setAppearance(theme, window, document), theme);
      await settle(page);
      await transitionsDone();
      await page.screenshot({ path: resolve(evidenceDirectory, `${state}-${theme}.png`), fullPage: true });
    }
    await page.evaluate(async () => (await import('/src/appearance.mjs')).setAppearance('light', window, document));
    await settle(page);
    await transitionsDone();
  }
  const dismissToasts = async () => {
    await page.evaluate(async () => (await import('/src/components/ui/sonner.tsx')).toast.dismiss());
    await page.locator('li[data-sonner-toast]').first().waitFor({ state: 'detached' }).catch(() => {});
  };
  // A failure's error toast; resolves when it was first seen.
  async function failureToast(text) {
    await toastWith(page, text).and(page.locator('[data-type="error"]:not([data-removed="true"])')).waitFor();
    return Date.now();
  }
  // The toast is gone well before its own 4 s ran out, so its action's success dismissed it.
  async function dismissedSince(text, shownAt, message) {
    await page.waitForFunction(text => ![...document.querySelectorAll('li[data-sonner-toast]:not([data-removed="true"])')]
      .some(node => node.textContent.includes(text)), text, { timeout: 4000 });
    assert.ok(Date.now() - shownAt < 3500, `${message}: it was dismissed, not timed out`);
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
  await dismissedSince(sidebarSentence, sidebarShown, 'A stored sidebar preference dismisses the failure toast');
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
  const refusal = 'This thread no longer takes forwarded messages.';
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
  await dismissedSince(refusal, refusalShown, 'A good forward dismisses the refusal toast');
  await page.waitForTimeout(100);
  const live = page.locator('li[data-sonner-toast]:not([data-removed="true"])');
  assert.deepEqual(await live.allInnerTexts(), ['Sent to “Side discussion”.'], 'The success toast stays in the refusal’s place');

  // A43: a forward that may have gone through says so under the thread's header, never as a toast.
  await dismissToasts();
  await openForward();
  const uncertain = 'Studio could not confirm the forward. Check the thread before sending again.';
  fixture.command(snapshot(), { status: 503, error: { error: uncertain } });
  await target.click();
  await page.locator('.detail-pane p.thread-uncertain', { hasText: uncertain }).waitFor();
  await noToast(page, 'An uncertain forward is not a toast');
  assert.ok(await popover.isVisible(), 'The popover stays open after an uncertain forward');
  await capture('forward-uncertain');
  await page.keyboard.press('Escape');
  await popover.waitFor({ state: 'detached' });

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
  await dismissedSince(signOutFailure, signOutShown, 'A good sign-out dismisses the failure toast');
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
