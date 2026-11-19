import assert from 'node:assert/strict';

/** A toast that is live: shown, and not being removed (sonner marks a leaving one `data-removed="true"`). */
const live = 'li[data-sonner-toast]:not([data-removed="true"])';

/** The sonner toast (`li[data-sonner-toast]`, with its `data-type`) whose text contains `text`. */
export const toastWith = (page, text) => page.locator('li[data-sonner-toast]').filter({ hasText: text });

/** Waits until a live toast contains `text`; resolves to the live toasts that do. */
export async function liveToastWith(page, text) {
  const toasts = page.locator(live).filter({ hasText: text });
  await toasts.first().waitFor();
  return toasts;
}

/** Waits until no live toast contains `text` (one being removed counts as gone). `options` are
 * `page.waitForFunction`'s, e.g. `{ timeout }`. */
export const toastGone = (page, text, options) => page.waitForFunction(({ live, text }) =>
  ![...document.querySelectorAll(live)].some(node => node.textContent.includes(text)), { live, text }, options);

/** Waits until no live toast contains `text`, and asserts it went within 3.5 s of `since` (by default,
 * this call): sonner's own 4 s expiry cannot pass for a dismissal by the action. Pass the time the toast
 * was first seen as `since` when the call comes later than that. */
export async function dismissedByAction(page, text, { since = Date.now(), message = text } = {}) {
  await toastGone(page, text, { timeout: 4000 });
  assert.ok(Date.now() - since < 3500, `${message}: dismissed by the action, not by the toast's timer`);
}

/** Asserts that no toast is live (one being removed does not count). Call it once the result the
 * person sees inline has appeared: a failure's toast would be created in that same handler, and
 * sonner renders it in the next frame, so two frames are enough to see it. */
export async function noToast(page, message = 'No toast') {
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  const toasts = page.locator(live);
  assert.equal(await toasts.count(), 0, `${message}; toasts shown: ${JSON.stringify(await toasts.allInnerTexts())}`);
}

/** The texts of the `role="alert"` elements that `field` names in its `aria-describedby`. */
export const linkedAlertText = field => field.evaluate(element => (element.getAttribute('aria-describedby') || '').split(/\s+/).filter(Boolean)
  .map(id => document.getElementById(id)).filter(node => node?.getAttribute('role') === 'alert').map(node => node.textContent).join('\n'));
