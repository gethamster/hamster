import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const root = fileURLToPath(new URL('..', import.meta.url));
const server = await createServer({ root, server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const origin = server.resolvedUrls.local[0];
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const errors = [];

async function open({ reducedMotion = 'no-preference', appearance } = {}) {
  const context = await browser.newContext({ colorScheme: 'light', reducedMotion });
  const page = await context.newPage();
  page.setDefaultTimeout(8000);
  page.on('pageerror', error => { errors.push(error.message); console.error(error.message); });
  if (appearance) await page.addInitScript(mode => localStorage.setItem('studio.appearance', mode), appearance);
  await page.goto(`${origin}tests/toasts.html`);
  await page.getByRole('button', { name: 'Show error', exact: true }).waitFor();
  return { context, page };
}

const toastWith = (page, text) => page.locator('li[data-sonner-toast]').filter({ hasText: text });
const cardColor = page => page.evaluate(() => {
  const probe = document.createElement('div');
  probe.style.background = 'var(--card)';
  document.body.append(probe);
  const color = getComputedStyle(probe).backgroundColor;
  probe.remove();
  return color;
});
const backgroundOf = locator => locator.evaluate(element => getComputedStyle(element).backgroundColor);
const waitForBackground = (page, selector, color) => page.waitForFunction(({ selector, color }) => {
  const element = document.querySelector(selector);
  return element && getComputedStyle(element).backgroundColor === color;
}, { selector, color });
const successSelector = 'li[data-sonner-toast][data-type="success"]';

try {
  const { context, page } = await open();
  try {
    assert.equal(await page.locator('section[aria-label^="Notifications"][aria-live="polite"]').count(), 1, 'One polite notifications region is rendered.');

    const showError = page.getByRole('button', { name: 'Show error', exact: true });
    const errorToast = page.locator('li[data-sonner-toast][data-type="error"]');
    for (let click = 0; click < 3; click++) {
      await showError.click();
      await errorToast.first().waitFor();
    }
    assert.equal(await page.locator('[data-sonner-toaster] [role="alert"], [role="alert"] [data-sonner-toast]').count(), 0, 'Toasts announce politely, never through role="alert".');
    assert.equal(await errorToast.count(), 1, 'Repeating a toast id replaces the toast instead of stacking copies.');
    assert.match(await errorToast.innerText(), /The update request could not be saved\. Refresh the page\./, 'The error toast shows its message.');

    const showSuccess = page.getByRole('button', { name: 'Show success', exact: true });
    await showSuccess.focus();
    await page.keyboard.press('Enter');
    await page.locator(successSelector).waitFor();
    assert.equal(await showSuccess.evaluate(button => button === document.activeElement), true, 'Showing a toast leaves focus on its trigger.');
    const lightToastBackground = await backgroundOf(page.locator(successSelector));

    await page.mouse.move(0, 0);
    await page.getByRole('button', { name: 'Show error with retry', exact: true }).click();
    await page.mouse.move(0, 0);
    const retryToast = toastWith(page, 'Studio is temporarily unavailable (503).');
    await retryToast.waitFor();
    await page.waitForTimeout(6000);
    assert.equal(await retryToast.count(), 1, 'A toast with an infinite duration stays until dismissed.');
    assert.equal(await toastWith(page, 'The update request could not be saved.').count(), 0, 'A default toast closes after its lifetime.');
    await retryToast.getByRole('button', { name: 'Close toast', exact: true }).click();
    await retryToast.waitFor({ state: 'detached' });
    assert.equal(await retryToast.count(), 0, 'The close button dismisses the persistent toast.');

    await showSuccess.focus();
    await page.keyboard.press('Enter');
    await page.locator(successSelector).waitFor();
    await page.keyboard.press('Alt+KeyT');
    assert.equal(await page.evaluate(() => Boolean(document.activeElement?.closest('[data-sonner-toaster]'))), true, 'Alt+T moves focus into the toast region.');

    const lightCard = await cardColor(page);
    assert.equal(lightToastBackground, lightCard, 'A light toast uses the card surface.');
    await page.evaluate(() => import('/src/appearance.mjs').then(appearance => appearance.setAppearance('dark', window, document)));
    await page.locator('ol[data-sonner-toaster][data-sonner-theme="dark"]').waitFor({ state: 'attached' });
    assert.equal(await page.evaluate(() => document.documentElement.classList.contains('dark')), true, 'Selecting dark marks the document dark.');
    const darkCard = await cardColor(page);
    assert.notEqual(darkCard, lightCard, 'The card surface changes in dark mode.');
    await page.getByRole('button', { name: 'Show success', exact: true }).click();
    await waitForBackground(page, successSelector, darkCard);
    assert.equal(await backgroundOf(page.locator(successSelector)), darkCard, 'Toasts follow an appearance change to the dark card surface.');
  } finally { await context.close(); }

  const dark = await open({ appearance: 'dark' });
  try {
    await dark.page.getByRole('button', { name: 'Show success', exact: true }).click();
    await dark.page.locator(successSelector).waitFor();
    assert.equal(await dark.page.locator('ol[data-sonner-toaster]').getAttribute('data-sonner-theme'), 'dark', 'A stored dark appearance themes the toaster on load.');
    assert.equal(await dark.page.evaluate(() => document.documentElement.classList.contains('dark')), true, 'A stored dark appearance marks the document dark.');
    const darkCard = await cardColor(dark.page);
    await waitForBackground(dark.page, successSelector, darkCard);
    assert.equal(await backgroundOf(dark.page.locator(successSelector)), darkCard, 'A stored dark appearance renders toasts on the dark card surface.');
  } finally { await dark.context.close(); }

  const reduced = await open({ reducedMotion: 'reduce' });
  try {
    await reduced.page.getByRole('button', { name: 'Show success', exact: true }).click();
    const durations = await reduced.page.locator(successSelector).evaluate(element => getComputedStyle(element).transitionDuration);
    for (const duration of durations.split(',').map(value => value.trim())) {
      const milliseconds = duration.endsWith('ms') ? parseFloat(duration) : parseFloat(duration) * 1000;
      assert.ok(milliseconds <= 0.0100001, `Reduced motion removes toast transitions (got ${durations}).`);
    }
  } finally { await reduced.context.close(); }

  assert.deepEqual(errors, []);
  console.log('Toast region, ids, persistence, focus, keyboard, reduced motion and dark mode passed.');
} finally {
  await browser.close();
  await server.close();
}
