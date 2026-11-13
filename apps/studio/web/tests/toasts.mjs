import assert from 'node:assert/strict';

/** The sonner toast (`li[data-sonner-toast]`, with its `data-type`) whose text contains `text`. */
export const toastWith = (page, text) => page.locator('li[data-sonner-toast]').filter({ hasText: text });

/** Asserts that no toast is live (one being removed does not count). Call it once the result the
 * person sees inline has appeared: a failure's toast would be created in that same handler, and
 * sonner renders it in the next frame, so two frames are enough to see it. */
export async function noToast(page, message = 'No toast') {
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  const live = page.locator('li[data-sonner-toast]:not([data-removed="true"])');
  assert.equal(await live.count(), 0, `${message}; toasts shown: ${JSON.stringify(await live.allInnerTexts())}`);
}

/** The texts of the `role="alert"` elements that `field` names in its `aria-describedby`. */
export const linkedAlertText = field => field.evaluate(element => (element.getAttribute('aria-describedby') || '').split(/\s+/).filter(Boolean)
  .map(id => document.getElementById(id)).filter(node => node?.getAttribute('role') === 'alert').map(node => node.textContent).join('\n'));
