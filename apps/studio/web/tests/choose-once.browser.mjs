// One choice acts once. A menu that closes after a choice fades out with the keyboard still in it, and a
// decision can be on its way for a moment: a second quick Enter then shares with nobody else and decides
// nothing again. Every check prints its own line, and the run fails if any did.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { settle } from './thread-activity-fixture.mjs';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage();
page.setDefaultTimeout(5000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const json = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

await page.route('**/api/v1/organizations/org/users', route => json(route, [
  { id: 'owner', name: 'Owner' }, { id: 'ada', name: 'Ada Lovelace' }, { id: 'grace', name: 'Grace Hopper' }, { id: 'mary', name: 'Mary Jackson' }]));
/** Who each document was shared with, in the order asked. */
const shares = { accepted: [], proposed: [] };
await page.route('**/api/v1/projects/project/knowledge/documents/*/shares', route => {
  const standing = new URL(route.request().url()).pathname.split('/').at(-2);
  shares[standing].push(route.request().postDataJSON().memberId);
  return json(route, { sharedWith: shares[standing].map(memberId => ({ memberId, review: standing === 'proposed' })) });
});
/** The release decisions sent, and what holds or refuses the next answer. */
let decisions = [];
let held = null;
let refusal = null;
await page.route('**/api/v1/threads/thread-release/commands', async route => {
  const { action, payload } = route.request().postDataJSON();
  decisions.push(`${action}:${payload.decision}`);
  const refused = refusal;
  refusal = null;
  if (held) await held;
  return refused ? json(route, { error: refused }, 422) : json(route, {});
});

const failures = [];
async function check(label, run) {
  try { await run(); console.log(`ok - ${label}`); }
  catch (error) { failures.push(label); console.log(`not ok - ${label}\n    ${String(error.message).split('\n').filter(Boolean).slice(0, 8).join('\n    ')}`); }
}
/** Gives the focused control a second Enter as soon as `popup` starts to close; resolves the control's name. */
const enterWhileClosing = popup => popup.evaluate(element => {
  window.__whileClosing = new Promise(resolve => new MutationObserver((_, observer) => {
    if (!element.hasAttribute('data-closed')) return;
    observer.disconnect();
    const focused = document.activeElement;
    // An untrusted Enter does not press a button by itself, as a person's does.
    if (focused.matches('button')) focused.click();
    else focused.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    resolve(focused.getAttribute('aria-label') || focused.textContent);
  }).observe(element, { attributes: true }));
});

try {
  await page.goto(`${server.resolvedUrls.local[0]}tests/choose-once.html`);

  for (const [standing, popupLabel, title] of [['accepted', 'Share with someone', 'an accepted document'], ['proposed', 'Ask someone to review', 'a proposal']]) {
    await page.locator(`[data-case="${standing}"]`).getByRole('button', { name: 'Share', exact: true }).click();
    const popup = page.getByRole('dialog', { name: popupLabel });
    await popup.getByRole('option', { name: 'Ada Lovelace' }).waitFor();
    await popup.getByRole('combobox', { name: 'Search people…' }).focus();
    await enterWhileClosing(popup);
    await page.keyboard.press('Enter');
    await popup.waitFor({ state: 'detached' });
    await settle(page);
    await check(`Share ${title}: the second Enter came while the menu closed`, async () => assert.equal(await page.evaluate(() => window.__whileClosing), 'Search people…'));
    await check(`Share ${title}: two quick presses of Enter share with one person`, () => assert.deepEqual(shares[standing], ['ada']));
  }

  const pill = page.locator('[data-case="release"]').getByRole('button', { name: 'Ada Lovelace: Awaiting review', exact: true });
  const popup = page.locator('.artifact-review-details');
  const approve = popup.getByRole('button', { name: 'Approve', exact: true });

  await pill.click();
  await approve.focus();
  let release;
  held = new Promise(resolve => { release = resolve; });
  await page.keyboard.press('Enter');
  await page.keyboard.press('Enter');
  await settle(page);
  release();
  held = null;
  await popup.waitFor({ state: 'detached' });
  await check('Release approval: two quick presses of Enter approve once', () => assert.deepEqual(decisions, ['review:approved']));

  decisions = [];
  await pill.click();
  await approve.focus();
  await enterWhileClosing(popup);
  await page.keyboard.press('Enter');
  await popup.waitFor({ state: 'detached' });
  await settle(page);
  await check('Release approval: the second Enter came while the popover closed', async () => assert.equal(await page.evaluate(() => window.__whileClosing), 'Approve'));
  await check('Release approval: a second Enter while the popover closes decides nothing', () => assert.deepEqual(decisions, ['review:approved']));

  decisions = [];
  const sentence = 'Only an approver can review this version.';
  refusal = sentence;
  await pill.click();
  await approve.press('Enter');
  await popup.getByRole('alert').getByText(sentence).waitFor();
  await approve.press('Enter');
  await popup.waitFor({ state: 'detached' });
  await check('Release approval: after a refusal the same decision can be sent again', () => assert.deepEqual(decisions, ['review:approved', 'review:approved']));

  await check('no page errors', () => assert.deepEqual(errors, []));
} finally {
  await browser.close();
  await server.close();
}
if (failures.length) {
  console.log(`\n${failures.length} check(s) failed:\n${failures.map(label => `- ${label}`).join('\n')}`);
  process.exit(1);
}
console.log('One choice acts once.');
