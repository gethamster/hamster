// How the real App answers its thread reads and no-form actions (apps/studio/AGENTS.md): a failed
// read the person did not start says nothing over data; with nothing shown, or refused, its reason
// takes the content's place; a no-form action's failure toasts under its own id, which its next
// success dismisses; an uncertain one shows one inline line until a good read issued after it.
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { resolve } from 'node:path';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceDirectory, threadId, threadSnapshot, title } from './thread-activity-fixture.mjs';
import { noToast, toastWith } from './toasts.mjs';

const fixture = await createActivityFixture();
let browser;
const errors = [];
let version = 0;
const snapshot = (fields = {}) => ({ ...threadSnapshot({ version: ++version }), ...fields });

async function until(predicate, message, timeout = 12000) {
  const deadline = Date.now() + timeout;
  while (!predicate() && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve, 20));
  assert.ok(predicate(), message);
}

/** Light and dark screenshots of `state`, only when evidence was asked for. */
async function capture(page, state) {
  if (!evidenceDirectory) return;
  await mkdir(evidenceDirectory, { recursive: true });
  const appearance = async theme => {
    await page.evaluate(async theme => (await import('/src/appearance.mjs')).setAppearance(theme, window, document), theme);
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    await page.waitForFunction(() => !document.getAnimations().some(animation => animation instanceof CSSTransition && animation.playState === 'running'));
  };
  for (const theme of ['light', 'dark']) {
    await appearance(theme);
    await page.screenshot({ path: resolve(evidenceDirectory, `${state}-${theme}.png`) });
  }
  await appearance('light');
}

const noBanner = async (page, message) =>
  assert.equal(await page.getByRole('button', { name: 'Dismiss', exact: true }).count(), 0, `${message}: no banner`);

/** Waits until the live toast with `text` is dismissed (`data-removed`), soon enough that its own 4 s timer did not do it. */
async function dismissedSoon(page, text, shownAt, message) {
  await toastWith(page, text).and(page.locator('[data-removed="true"]')).waitFor({ state: 'attached' });
  assert.ok(Date.now() - shownAt < 3500, `${message}: dismissed by the action, not by the toast's timer`);
}

try {
  browser = await chromium.launch({
    ...(process.env.CHROME_EXECUTABLE ? { executablePath: process.env.CHROME_EXECUTABLE }
      : process.platform === 'darwin' ? { executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' } : {}),
    headless: true,
  });
  /** A fresh tab with no list cache. */
  async function newPage() {
    const page = await (await browser.newContext({ viewport: { width: 1440, height: 1000 } })).newPage();
    page.setDefaultTimeout(10000);
    page.on('pageerror', error => errors.push(error.message));
    return page;
  }
  const detailPane = page => page.locator('.detail-pane');
  const loaded = page => page.getByText('Thread detail loaded', { exact: true }).first();

  // A1f: the first list page fails with nothing listed or cached: its reason shows in the list area.
  {
    const page = await newPage();
    fixture.setList(null);
    fixture.failList(500);
    const before = fixture.reads.list;
    await page.goto(fixture.base);
    await until(() => fixture.reads.list > before, 'The real App issues its first list read');
    const reason = page.locator('.thread-list').getByRole('alert').filter({ hasText: 'List refresh failed (500)' });
    await reason.waitFor();
    assert.equal(await page.getByText('Loading threads…').count(), 0, 'The reason replaces Loading threads…');
    await noBanner(page, 'First list page failure');
    await noToast(page, 'First list page failure');
    await capture(page, 'list-first-page-failed');
    fixture.setList(null);
    await page.locator('.thread-list').getByRole('button', { name: new RegExp(`^${title}`) }).waitFor();
    assert.equal(await reason.count(), 0, 'A good poll replaces the reason');
    console.log('PASS A1f: the first list page failure shows its reason in the list area; the next good poll replaces it.');
    await page.context().close();
  }

  // N4: the first detail read fails with nothing cached: its reason shows in place of Loading thread….
  {
    const page = await newPage();
    fixture.set(snapshot());
    fixture.fail(500);
    await page.goto(`${fixture.base}#thread=${threadId}`);
    const reason = detailPane(page).getByRole('alert').filter({ hasText: 'Activity refresh failed (500)' });
    await reason.waitFor();
    assert.equal(await page.getByText('Loading thread…').count(), 0, 'The reason replaces Loading thread…');
    await detailPane(page).getByRole('button', { name: 'Back to threads' }).waitFor();
    await noBanner(page, 'First detail read failure');
    await noToast(page, 'First detail read failure');
    await capture(page, 'detail-first-read-failed');
    fixture.set(snapshot());
    await loaded(page).waitFor();
    assert.equal(await reason.count(), 0, 'A good read replaces the reason');
    console.log('PASS N4: the first detail read failure shows its reason in place of Loading thread…; the next good read replaces it.');

    // A1e: a refusal of the detail poll replaces the thread with its sentence and a way back.
    fixture.fail(403);
    const refusal = detailPane(page).getByRole('alert').filter({ hasText: 'Activity refresh failed (403)' });
    await refusal.waitFor();
    assert.equal(await page.getByRole('combobox', { name: 'Message the thread' }).count(), 0, 'The refusal replaces the thread');
    await noBanner(page, 'Detail poll refusal');
    await noToast(page, 'Detail poll refusal');
    await capture(page, 'detail-refused');
    await detailPane(page).getByRole('button', { name: 'Back to threads' }).click();
    await page.locator('.thread-list').getByRole('button', { name: new RegExp(`^${title}`) }).waitFor();
    console.log('PASS A1e: a 403 detail poll replaces the thread with its sentence; Back to threads returns to the list.');
    await page.context().close();
  }

  // A1d: pin and unpin.
  {
    const page = await newPage();
    fixture.setList(null);
    fixture.set(snapshot());
    await page.goto(`${fixture.base}#thread=${threadId}`);
    await loaded(page).waitFor();
    const pinButton = detailPane(page).getByRole('button', { name: 'Pin to menu' });
    const line = detailPane(page).locator('p.thread-uncertain');

    // A refused pin toasts; the next good pin dismisses it.
    fixture.command(snapshot(), { status: 403, error: { error: 'Fixture pin refused.' } });
    await pinButton.click();
    await toastWith(page, 'Fixture pin refused.').waitFor();
    const shownAt = Date.now();
    await noBanner(page, 'Refused pin');
    assert.equal(await line.count(), 0, 'A refused pin is not uncertain');
    fixture.command(snapshot({ pinned: true }));
    await pinButton.click();
    await dismissedSoon(page, 'Fixture pin refused.', shownAt, 'Refused pin');
    await page.waitForFunction(() => document.querySelector('.detail-pane button[aria-label="Pin to menu"]')?.getAttribute('aria-pressed') === 'true');
    console.log('PASS A1d refused: a pin failure toasts threads:pin and the next good pin dismisses it.');

    // An uncertain unpin from the header shows the line under the header, no toast; the next good read issued after it clears it.
    const uncertain = 'Studio didn’t answer in time (504). Refresh to check whether the change went through.';
    fixture.hold();
    fixture.command(snapshot({ pinned: true }), { status: 504, error: { error: uncertain } });
    await pinButton.click();
    await line.filter({ hasText: uncertain }).waitFor();
    await noToast(page, 'Uncertain header unpin');
    await noBanner(page, 'Uncertain header unpin');
    await capture(page, 'pin-uncertain');
    const beforeRelease = fixture.reads.detail;
    fixture.release();
    await until(() => fixture.reads.detail > beforeRelease, 'A detail read is issued after the report');
    await line.waitFor({ state: 'detached' });
    console.log('PASS A1d uncertain (header): the line shows with no toast; the next good read clears it.');

    // An uncertain unpin from the sidebar shows its line in the Pinned section, no toast; the next good list poll issued after it clears it.
    const pinned = page.getByRole('navigation', { name: 'Pinned' });
    await pinned.getByRole('button', { name: title, exact: true }).hover();
    fixture.holdList();
    fixture.command(snapshot({ pinned: true }), { status: 503, error: { error: 'Studio is temporarily unavailable (503). Try again in a few minutes.' } });
    await pinned.getByRole('button', { name: `Unpin ${title}` }).click();
    const pinsLine = pinned.getByRole('alert').filter({ hasText: 'Studio is temporarily unavailable (503).' });
    await pinsLine.waitFor();
    assert.equal(await line.count(), 0, 'The sidebar unpin says nothing under the thread header');
    await noToast(page, 'Uncertain sidebar unpin');
    await noBanner(page, 'Uncertain sidebar unpin');
    await page.mouse.move(800, 600);
    await capture(page, 'pins-uncertain');
    fixture.releaseList();
    await pinsLine.waitFor({ state: 'detached' });
    console.log('PASS A1d uncertain (sidebar): the Pinned line shows with no toast; the next good list poll clears it.');
    await page.context().close();
  }

  // A1c: opening a record that is gone toasts threads:open; the next successful open dismisses it.
  {
    const page = await newPage();
    // The detail has a release stage (revision 1) that the list's summary does not know yet.
    const detail = snapshot({ revision: 1 });
    fixture.set(detail);
    fixture.setList([{ ...detail, revision: 0 }]);
    await page.goto(`${fixture.base}#thread=${threadId}`);
    await loaded(page).waitFor();
    await detailPane(page).getByRole('button', { name: 'Open work panel' }).click();
    await detailPane(page).getByRole('button', { name: 'Release', exact: true }).click();
    await toastWith(page, 'This object is not available.').waitFor();
    const shownAt = Date.now();
    await noBanner(page, 'Missing record');
    await page.evaluate(() => { window.location.hash = ''; });
    await page.locator('.thread-list').getByRole('button', { name: new RegExp(`^${title}`) }).click();
    await dismissedSoon(page, 'This object is not available.', shownAt, 'Missing record');
    console.log('PASS A1c: a missing record toasts threads:open; the next open dismisses it.');
    await page.context().close();
  }

  // A2a: a failed intelligence read keeps the records it last showed and says nothing.
  {
    const page = await newPage();
    fixture.setList(null);
    let presentationReads = 0;
    let failing = false;
    await page.route(url => url.pathname === '/api/v1/intelligence/presentation', route => {
      presentationReads++;
      return failing
        ? route.fulfill({ status: 500, contentType: 'application/json', body: JSON.stringify({ error: 'Fixture intelligence failed.' }) })
        : route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ inputs: [], records: [{ id: 'goal-kept', kind: 'goal', title: 'Kept goal', version: 1, data: { state: 'active' } }] }) });
    });
    await page.goto(fixture.base);
    const record = page.locator('.thread-list').getByRole('button', { name: /^Kept goal/ });
    await record.waitFor();
    failing = true;
    const before = presentationReads;
    await until(() => presentationReads > before + 1, 'The intelligence poll fails twice');
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    assert.equal(await record.count(), 1, 'The records stay after a failed read');
    assert.equal(await page.getByText('Fixture intelligence failed.').count(), 0, 'A failed read over records says nothing');
    console.log('PASS A2a: a failed intelligence read keeps its records and shows no error.');
    await page.context().close();
  }

  assert.deepEqual(errors, [], 'No App page errors');
  console.log('PASS thread outcomes: in-place reasons, refusal, pin/open toasts and uncertain lines');
} finally {
  try { await browser?.close(); } finally { await fixture.close(); }
}
