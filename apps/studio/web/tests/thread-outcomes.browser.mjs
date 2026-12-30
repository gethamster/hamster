// How the real App answers its thread reads and no-form actions (apps/studio/AGENTS.md): a failed
// read the person did not start says nothing over data; with nothing shown, or refused, its reason
// takes the content's place; a no-form action's failure toasts under its own id, which its next
// success dismisses; an uncertain one shows one inline line until a good read issued after it.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceThemes, settle, threadId, threadSnapshot, title, until } from './thread-activity-fixture.mjs';
import { dismissedByAction, liveToastWith, noToast } from './toasts.mjs';

const fixture = await createActivityFixture();
let browser;
const errors = [];
let version = 0;
const snapshot = (fields = {}) => ({ ...threadSnapshot({ version: ++version }), ...fields });

/** Light and dark viewport screenshots of `state`, only when evidence was asked for. */
const capture = (page, state) => evidenceThemes(page, state, { fullPage: false });

try {
  browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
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
    await page.goto(`${fixture.base}#threads`);
    await until(() => fixture.reads.list > before, 'The real App issues its first list read');
    const reason = page.locator('.thread-list').getByRole('alert').filter({ hasText: 'List refresh failed (500)' });
    await reason.waitFor();
    assert.equal(await page.getByText('Loading threads…').count(), 0, 'The reason replaces Loading threads…');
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
    assert.equal(await page.getByRole('combobox', { name: 'Comment on the thread' }).count(), 0, 'The refusal replaces the thread');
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
    await liveToastWith(page, 'Fixture pin refused.');
    const shownAt = Date.now();
    assert.equal(await line.count(), 0, 'A refused pin is not uncertain');
    fixture.command(snapshot({ pinned: true }));
    await pinButton.click();
    await dismissedByAction(page, 'Fixture pin refused.', { since: shownAt, message: 'Refused pin' });
    await page.waitForFunction(() => document.querySelector('.detail-pane button[aria-label="Pin to menu"]')?.getAttribute('aria-pressed') === 'true');
    console.log('PASS A1d refused: a pin failure toasts threads:pin and the next good pin dismisses it.');

    // An uncertain unpin from the header shows the line under the header, no toast; the next good read issued after it clears it.
    const uncertain = 'Studio didn’t answer in time (504). Refresh to check whether the change went through.';
    fixture.hold();
    fixture.command(snapshot({ pinned: true }), { status: 504, error: { error: uncertain } });
    await pinButton.click();
    await line.filter({ hasText: uncertain }).waitFor();
    await noToast(page, 'Uncertain header unpin');
    await capture(page, 'pin-uncertain');
    const beforeRelease = fixture.reads.detail;
    fixture.release();
    await until(() => fixture.reads.detail > beforeRelease, 'A detail read is issued after the report');
    await line.waitFor({ state: 'detached' });
    console.log('PASS A1d uncertain (header): the line shows with no toast; the next good read clears it.');

    // An uncertain unpin from the sidebar shows its line in the Pinned section, no toast. The list is not polled while a
    // thread is open, so the page reads it once for the line, and that read clears it.
    const pinned = page.getByRole('navigation', { name: 'Pinned' });
    await pinned.getByRole('button', { name: title, exact: true }).hover();
    fixture.holdList();
    const listReads = fixture.reads.list;
    fixture.command(snapshot({ pinned: true }), { status: 503, error: { error: 'Studio is temporarily unavailable (503). Try again in a few minutes.' } });
    await pinned.getByRole('button', { name: `Unpin ${title}` }).click();
    const pinsLine = pinned.getByRole('alert').filter({ hasText: 'Studio is temporarily unavailable (503).' });
    await pinsLine.waitFor();
    assert.equal(await line.count(), 0, 'The sidebar unpin says nothing under the thread header');
    await noToast(page, 'Uncertain sidebar unpin');
    await page.mouse.move(800, 600);
    await capture(page, 'pins-uncertain');
    fixture.releaseList();
    // Two more reads of the open thread are several seconds: time enough for a list poll, had one started.
    const detailReads = fixture.reads.detail;
    await until(() => fixture.reads.detail >= detailReads + 2, 'The open thread keeps being read', 15000);
    await settle(page);
    await capture(page, 'pins-answered');
    assert.equal(await pinsLine.count(), 0, 'A good list read after the uncertain unpin clears the Pinned line');
    assert.equal(fixture.reads.list, listReads + 1, 'The line gets one list read; the list is not polled beside an open thread');
    console.log('PASS A1d uncertain (sidebar): the Pinned line shows with no toast; one list read clears it.');

    // Two unpins overlap: the first one's line asks for a read, and the second one's line replaces it while that read is
    // still out. The newer line gets a read of its own, and only one.
    const answers = [];
    await page.route(url => url.pathname === `/api/v1/threads/${threadId}/commands`, route => { answers.push(route); });
    const unpin = pinned.getByRole('button', { name: `Unpin ${title}` });
    await pinned.getByRole('button', { name: title, exact: true }).hover();
    await unpin.click();
    await until(() => answers.length === 1, 'The first unpin is sent');
    await unpin.click();
    await until(() => answers.length === 2, 'The second unpin is sent before the first is answered');
    fixture.holdList();
    const overlapReads = fixture.reads.list;
    await answers[0].fulfill({ status: 503, json: { error: 'Studio is temporarily unavailable (503). Try again in a few minutes.' } });
    await pinsLine.waitFor();
    await until(() => fixture.reads.list === overlapReads + 1, 'The first line gets its read');
    await answers[1].fulfill({ status: 504, json: { error: uncertain } });
    const newerLine = pinned.getByRole('alert').filter({ hasText: uncertain });
    await newerLine.waitFor();
    await settle(page);
    fixture.releaseList();
    await newerLine.waitFor({ state: 'detached' });
    const readsAfter = fixture.reads.detail;
    await until(() => fixture.reads.detail >= readsAfter + 2, 'The open thread keeps being read', 15000);
    assert.equal(fixture.reads.list, overlapReads + 2, 'Each line gets one list read, and no poll starts');
    console.log('PASS A1d uncertain (overlap): a second unpin’s line does not stay when it replaces the first one’s during its read.');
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
    // The work panel opens with the thread; its Release tab opens the release's own conversation.
    await page.getByRole('tab', { name: 'Release', exact: true }).click();
    await liveToastWith(page, 'This object is not available.');
    const shownAt = Date.now();
    await page.evaluate(() => { window.location.hash = '#threads'; });
    await page.locator('.thread-list').getByRole('button', { name: new RegExp(`^${title}`) }).click();
    await dismissedByAction(page, 'This object is not available.', { since: shownAt, message: 'Missing record' });
    console.log('PASS A1c: a missing record toasts threads:open; the next open dismisses it.');
    await page.context().close();
  }

  // A2: goals, initiatives and measures are knowledge records, not threads: the threads page never lists them.
  {
    const page = await newPage();
    fixture.setList(null);
    await page.route(url => url.pathname === '/api/v1/intelligence/presentation', route =>
      route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ inputs: [], records: [{ id: 'goal-kept', kind: 'goal', title: 'Kept goal', version: 1, data: { state: 'active' } }] }) }));
    await page.goto(`${fixture.base}#threads`);
    await page.locator('.thread-list').getByRole('button', { name: new RegExp(`^${title}`) }).waitFor();
    await settle(page);
    assert.equal(await page.getByText('Kept goal').count(), 0, 'A goal record is not a thread row');
    console.log('PASS A2: the threads page lists threads only, never goal, initiative or measure records.');
    await page.context().close();
  }

  // A1g: a refused list poll over the tab's cached rows replaces them with its reason and Try again, in place.
  {
    const page = await newPage();
    fixture.setList(null);
    await page.goto(`${fixture.base}#threads`);
    const row = page.locator('.thread-list').getByRole('button', { name: new RegExp(`^${title}`) });
    await row.waitFor();
    fixture.failList(403);
    await page.reload();
    const refusal = page.locator('.thread-list').getByRole('alert').filter({ hasText: 'List refresh failed (403)' });
    await refusal.waitFor();
    assert.equal(await row.count(), 0, 'The refusal replaces the cached rows');
    await noToast(page, 'Refused list poll');
    await capture(page, 'list-refused');
    fixture.setList(null);
    await page.locator('.thread-list').getByRole('button', { name: 'Try again' }).click();
    await row.waitFor();
    assert.equal(await refusal.count(), 0, 'A good poll replaces the reason');
    console.log('PASS A1g: a 403 list poll over cached rows shows its reason and Try again in their place; Try again restores the list.');
    await page.context().close();
  }

  // N5: the read made on opening a thread is the person's: over its cached detail a failure toasts once, and the polls after it say nothing.
  {
    const page = await newPage();
    fixture.setList(null);
    fixture.set(snapshot());
    await page.goto(`${fixture.base}#thread=${threadId}`);
    await loaded(page).waitFor();
    await page.evaluate(() => { window.location.hash = '#threads'; });
    const row = page.locator('.thread-list').getByRole('button', { name: new RegExp(`^${title}`) });
    await row.waitFor();
    fixture.fail(500);
    await row.click();
    await loaded(page).waitFor();
    await liveToastWith(page, 'Activity refresh failed (500)');
    const seenAt = Date.now(), seenReads = fixture.reads.detail;
    await until(() => fixture.reads.detail > seenReads + 2 && Date.now() - seenAt > 7000, 'Polls keep failing past the toast’s lifetime', 20000);
    assert.equal(await page.locator('li[data-sonner-toast]:not([data-removed="true"])').filter({ hasText: 'Activity refresh failed (500)' }).count(), 0, 'The polls after the opening read do not toast again');
    assert.equal(await detailPane(page).getByRole('alert').filter({ hasText: 'Activity refresh failed' }).count(), 0, 'The failure does not replace the shown thread');
    await loaded(page).waitFor();
    fixture.fail(null);
    console.log('PASS N5: an opening read failing over a cached detail toasted once; the failing polls after it said nothing.');
    await page.context().close();
  }

  // Q5: a read sent while the action was in flight, answered after its uncertain outcome, does not settle it; the next read
  // sent after the outcome does. For the thread's line (a detail read) and the pins' line (a list poll).
  {
    const page = await newPage();
    fixture.setList(null);
    fixture.set(snapshot({ pinned: true }));
    await page.goto(`${fixture.base}#thread=${threadId}`);
    await loaded(page).waitFor();
    const unavailable = 'Studio is temporarily unavailable (503). Try again in a few minutes.';
    const flush = () => settle(page).then(() => new Promise(resolve => setTimeout(resolve, 300))).then(() => settle(page));

    // The header unpin is held; a detail read is sent and held meanwhile; the unpin answers 503.
    const line = detailPane(page).locator('p.thread-uncertain').filter({ hasText: unavailable });
    const commands = fixture.reads.commands;
    fixture.command(snapshot({ pinned: true }), { status: 503, error: { error: unavailable }, hold: true });
    await detailPane(page).getByRole('button', { name: 'Pin to menu' }).click();
    await until(() => fixture.reads.commands > commands, 'The unpin is sent');
    fixture.hold();
    const reads = fixture.reads.detail;
    await until(() => fixture.reads.detail > reads, 'A detail read is sent while the unpin is in flight');
    fixture.releaseCommands();
    await line.waitFor();
    // Answer only the read sent before the outcome; later reads stay held.
    fixture.release();
    fixture.hold();
    await flush();
    assert.equal(await line.count(), 1, 'A detail read sent before the outcome does not clear its line');
    const later = fixture.reads.detail;
    fixture.release();
    await until(() => fixture.reads.detail > later, 'A detail read is sent after the outcome');
    await line.waitFor({ state: 'detached' });

    // The same for the sidebar unpin and a list poll, on the list page: only there is the list polled.
    await page.evaluate(() => { window.location.hash = '#threads'; });
    await page.locator('.thread-list').getByRole('button', { name: new RegExp(`^${title}`) }).waitFor();
    const pinned = page.getByRole('navigation', { name: 'Pinned' });
    const pinsLine = pinned.locator('p.nav-uncertain').filter({ hasText: unavailable });
    const listCommands = fixture.reads.commands;
    fixture.command(snapshot({ pinned: true }), { status: 503, error: { error: unavailable }, hold: true });
    await pinned.getByRole('button', { name: title, exact: true }).hover();
    await pinned.getByRole('button', { name: `Unpin ${title}` }).click();
    await until(() => fixture.reads.commands > listCommands, 'The sidebar unpin is sent');
    fixture.holdList();
    const polls = fixture.reads.list;
    await until(() => fixture.reads.list > polls, 'A list poll is sent while the unpin is in flight');
    fixture.releaseCommands();
    await pinsLine.waitFor();
    fixture.releaseList({ keepHeld: true });
    await flush();
    assert.equal(await pinsLine.count(), 1, 'A list poll sent before the outcome does not clear its line');
    fixture.releaseList();
    await pinsLine.waitFor({ state: 'detached' });
    console.log('PASS Q5: reads sent before an uncertain outcome leave its line; the next read sent after it clears it (thread and pins).');
    await page.context().close();
  }

  // Q4: an uncertain sidebar unpin and an uncertain header pin at once, each in its own place, each settled by its own read.
  {
    const page = await newPage();
    fixture.setList(null);
    fixture.set(snapshot({ pinned: true }));
    await page.goto(`${fixture.base}#thread=${threadId}`);
    await loaded(page).waitFor();
    const pinButton = detailPane(page).getByRole('button', { name: 'Pin to menu' });
    const line = detailPane(page).locator('p.thread-uncertain');
    const pinned = page.getByRole('navigation', { name: 'Pinned' });
    const pinsLine = pinned.locator('p.nav-uncertain');
    const late = 'Studio didn’t answer in time (504). Refresh to check whether the change went through.';
    fixture.holdList();
    fixture.command(snapshot({ pinned: true }), { status: 503, error: { error: 'Studio is temporarily unavailable (503). Try again in a few minutes.' } });
    await pinned.getByRole('button', { name: title, exact: true }).hover();
    await pinned.getByRole('button', { name: `Unpin ${title}` }).click();
    await pinsLine.waitFor();
    fixture.hold();
    fixture.command(snapshot({ pinned: true }), { status: 504, error: { error: late } });
    await pinButton.click();
    await line.filter({ hasText: late }).waitFor();
    assert.equal(await pinsLine.count(), 1, 'The header pin leaves the pins line');
    await page.mouse.move(800, 600);
    await capture(page, 'two-uncertain-lines');

    // A thread read issued after the header pin settles it, and leaves the pins line.
    const beforeRead = fixture.reads.detail;
    fixture.release();
    await until(() => fixture.reads.detail > beforeRead, 'A detail read is issued after the header pin');
    await line.waitFor({ state: 'detached' });
    assert.equal(await pinsLine.count(), 1, 'A thread read leaves the pins line');

    // Leaving the thread drops its line; coming back does not bring it back. The pins line stays throughout.
    fixture.hold();
    fixture.command(snapshot({ pinned: true }), { status: 504, error: { error: late } });
    await pinButton.click();
    await line.waitFor();
    await page.evaluate(() => { window.location.hash = '#threads'; });
    await page.locator('.thread-list').getByRole('button', { name: new RegExp(`^${title}`) }).click();
    await loaded(page).waitFor();
    assert.equal(await line.count(), 0, 'Leaving the thread drops its line');
    assert.equal(await pinsLine.count(), 1, 'Leaving the thread keeps the pins line');
    fixture.release();

    // A list poll issued after the unpin settles the pins line.
    fixture.releaseList();
    await pinsLine.waitFor({ state: 'detached' });
    console.log('PASS Q4: the pins line and the thread line showed at once, each settled by its own read; leaving the thread dropped only its line.');
    await page.context().close();
  }

  assert.deepEqual(errors, [], 'No App page errors');
  console.log('PASS thread outcomes: in-place reasons, refusal, pin/open toasts and uncertain lines');
} finally {
  try { await browser?.close(); } finally { await fixture.close(); }
}
