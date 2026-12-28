import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceThemes, threadSnapshot } from './thread-activity-fixture.mjs';

const fixture = await createActivityFixture();
const question = 'Which delivery should we review? '.repeat(6).trim();
const people = ['Max Tuzzolino', 'Edwin Chow', 'Jeremiah Harvey', 'Eyal Toledano'];
const unreviewed = 'Commits on this thread’s branch were not sent for review';
const row = (id, key, detail, action = null) => {
  const snapshot = threadSnapshot({ delegated: false });
  return { ...snapshot, id, title: `${id} thread`, creator: 'Edwin Chow', creatorId: 'owner', updatedAt: '2026-11-26T12:00:00Z',
    closure: { canClose: true }, teamWork: { ...snapshot.teamWork, attention: {
      stage: 'Working', state: key === 'done' ? 'Done' : 'Working', waitingFor: key === 'waiting' ? { message: question } : null,
      status: { key, label: key === 'waiting' ? 'Waiting on Max Tuzzolino, Edwin Chow and 2 others' : key === 'closed' ? 'Closed' : 'Done',
        detail, action, waitingOn: key === 'waiting' ? { id: 'max', members: people.map((name, id) => ({ id: String(id), name })) } : null, ...(key === 'closed' ? { closed: { reason: 'finished', note: null } } : {}) },
    } } };
};
const nudge = { kind: 'nudge', recipientId: 'max', recipientName: 'Max Tuzzolino' };
fixture.setList([row('Waiting', 'waiting', 'Question: Which delivery…', nudge), row('Warning', 'done', unreviewed, nudge),
  row('Ordinary', 'done', 'Work completed'), row('Closed', 'closed', 'Finished')]);
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1440, height: 1000 } });
const errors = [];
page.on('pageerror', error => errors.push(error.message));
page.setDefaultTimeout(10000);
try {
  await page.goto(`${fixture.base}#threads`);
  const waiting = page.getByRole('row').filter({ has: page.getByRole('button', { name: 'Waiting thread', exact: true }) });
  await waiting.waitFor();
  // The server takes one nudge in 24 hours: a second one, after a reload, answers that it was already sent.
  const nudges = [];
  await page.route('**/api/v1/threads/Waiting/nudge', async route => {
    nudges.push(route.request().postDataJSON());
    await route.fulfill({ json: { alreadySent: nudges.length > 1, recipientId: 'max' } });
  });
  const nudgeDialog = page.getByRole('dialog', { name: 'Nudge Max Tuzzolino' });
  const sendNudge = async note => {
    await waiting.getByRole('button', { name: 'Nudge', exact: true }).click();
    await nudgeDialog.getByText('Your message goes on the thread, and to them in Slack if they get updates there.', { exact: true }).waitFor();
    await nudgeDialog.getByLabel('Message').fill(note);
    await nudgeDialog.getByRole('button', { name: 'Send nudge', exact: true }).click();
  };
  const nudgeDone = waiting.getByText('Nudged · just now', { exact: true });
  await sendNudge('First note');
  await nudgeDialog.waitFor({ state: 'hidden' });
  await nudgeDone.waitFor();
  await page.reload();
  await sendNudge('Second note');
  assert.equal(await nudgeDialog.getByRole('alert').innerText(), 'You nudged them in the last 24 hours, so this wasn’t sent.');
  assert.equal(await nudgeDialog.getByLabel('Message').inputValue(), 'Second note', 'The message that was not sent stays');
  await nudgeDialog.getByRole('button', { name: 'Cancel', exact: true }).click();
  await nudgeDialog.waitFor({ state: 'hidden' });
  await waiting.getByRole('button', { name: 'Nudge', exact: true }).waitFor();
  assert.equal(await nudgeDone.count(), 0, 'A nudge that was not sent does not mark the row');
  assert.deepEqual(nudges.map(sent => sent.note), ['First note', 'Second note']);
  await page.reload();
  await waiting.waitFor();
  assert.equal(await waiting.locator('.list-row-trailing').innerText(), 'Waiting');
  const owner = waiting.getByRole('img', { name: 'Owner: Edwin Chow' });
  assert.equal(await owner.innerText(), 'EC', 'The Owner cell shows only the initials avatar');
  await owner.hover();
  await page.getByRole('tooltip', { name: 'Edwin Chow', exact: true }).waitFor();
  await page.mouse.move(0, 0);
  await page.keyboard.press('Escape');
  await owner.focus();
  await page.keyboard.press('Shift+Tab');
  await page.keyboard.press('Tab');
  await page.getByRole('tooltip', { name: 'Edwin Chow', exact: true }).waitFor();
  await page.keyboard.press('Escape');
  const context = `Waiting on ${people.join(', ')} · ${question}`;
  const status = waiting.locator('[data-slot="tooltip-trigger"]').filter({ hasText: 'Waiting' });
  assert.equal(await status.getAttribute('aria-label'), context);
  await status.hover();
  await page.getByRole('tooltip', { name: context, exact: true }).waitFor();
  await page.mouse.move(0, 0);
  await page.keyboard.press('Escape');
  await status.focus();
  await page.keyboard.press('Tab');
  await page.keyboard.press('Shift+Tab');
  await page.getByRole('tooltip', { name: context, exact: true }).waitFor();
  await page.keyboard.press('Escape');
  assert.equal(await page.getByRole('button', { name: 'Thread actions', exact: true }).count(), 0);
  const close = waiting.getByRole('button', { name: 'Thread status: Open', exact: true });
  await close.focus();
  await page.keyboard.press('Enter');
  await page.getByRole('menuitem', { name: 'Mark as finished', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: 'Close this thread' });
  await dialog.waitFor();
  for (const reason of ['Finished', 'Replaced by another thread', 'Dropped']) await dialog.getByRole('radio', { name: reason, exact: true }).waitFor();
  await dialog.getByRole('button', { name: 'Cancel', exact: true }).click();
  await dialog.waitFor({ state: 'hidden' });
  assert.equal(await close.evaluate(element => element === document.activeElement), true, 'Cancel returns focus to the row action');
  // The page opens on open threads; the status filter's All statuses brings the finished ones back.
  assert.equal(await page.getByRole('button', { name: 'Closed thread', exact: true }).count(), 0, 'A closed thread is not listed by default');
  await page.getByRole('combobox', { name: 'Filter thread status', exact: true }).click();
  await page.getByRole('option', { name: 'All statuses', exact: true }).click();
  await page.keyboard.press('Escape');
  const reopen = page.getByRole('row').filter({ has: page.getByRole('button', { name: 'Closed thread', exact: true }) }).getByRole('button', { name: 'Thread status: Closed', exact: true });
  await reopen.click();
  await page.getByRole('menuitem', { name: 'Reopen thread', exact: true }).click();
  const reopenDialog = page.getByRole('dialog', { name: 'Reopen this thread' });
  await reopenDialog.waitFor();
  assert.equal(await reopenDialog.getByRole('button', { name: 'Reopen', exact: true }).isDisabled(), true, 'Reopening still requires a reason');
  await page.keyboard.press('Escape');
  assert.equal(fixture.commands.length, 0, 'Opening, cancelling and dismissing lifecycle dialogs sends no commands');
  for (const dark of [false, true]) {
    await page.locator('html').evaluate((element, dark) => element.classList.toggle('dark', dark), dark);
    const color = text => page.getByText(text, { exact: true }).evaluate(element => getComputedStyle(element).color);
    assert.equal(await color('Question: Which delivery…'), await color('Work completed'), 'Ordinary details have consistent emphasis');
    assert.notEqual(await color(unreviewed), await color('Work completed'), 'Only the unreviewed-commit warning is emphasized');
  }
  await evidenceThemes(page, 'thread-table-desktop');
  await page.setViewportSize({ width: 390, height: 844 });
  await waiting.waitFor();
  await status.focus();
  await page.keyboard.press('Tab');
  await page.keyboard.press('Shift+Tab');
  await page.getByRole('tooltip', { name: context, exact: true }).waitFor();
  await page.keyboard.press('Escape');
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false, 'The mobile list has no horizontal overflow');
  await evidenceThemes(page, 'thread-table-mobile');
  fixture.setList([]);
  await page.getByText('No threads yet. Threads start when you ask Chief.', { exact: true }).waitFor();
  await evidenceThemes(page, 'thread-table-empty');
  assert.deepEqual(errors, []);
  console.log('PASS thread table: a nudge closes its dialog and a second one within 24 hours says it was not sent; avatar and complete waiting context on hover and keyboard focus; direct lifecycle dialogs cancel without commands; detail emphasis; desktop/mobile light/dark and empty states.');
} catch (error) {
  console.error('TOOLTIPS', await page.locator('[role="tooltip"], [data-slot="tooltip-trigger"]').evaluateAll(elements => elements.map(element => ({ html: element.outerHTML, rect: element.getBoundingClientRect().toJSON() }))));
  await page.screenshot({ path: '/tmp/studio-thread-table-failure.png' });
  throw error;
} finally {
  await browser.close();
  await fixture.close();
}
