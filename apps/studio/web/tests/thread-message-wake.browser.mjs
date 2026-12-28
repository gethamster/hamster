import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createActivityFixture, settle as settleFrames, threadId, threadSnapshot, until } from './thread-activity-fixture.mjs';

// Chief's workspace sleeps. Opening and reading a page leave it asleep; a person who begins to
// write to Chief wakes it once; and a message sent before it is awake goes out by itself.
const fixture = await createActivityFixture();
let browser;
let version = 0;
const errors = [];
const discussionId = 'wake-discussion';
/** A thread without delivery work whose discussion holds `messages`. */
const snapshot = (messages = []) => threadSnapshot({
  version: ++version, delegated: false,
  discussions: [{ id: discussionId, ownerId: threadId, parentId: null, title: 'Side discussion', handoff: '', pinned: false, object: null, recordIds: [], messages, conversationId: null }],
});
/** The stored copy of a sent message, as the server projects it; `waiting` when Chief lacks it. */
const copy = (sent, waiting) => ({
  id: `stored-${sent.operationId}`, authorId: 'owner', author: 'Owner', text: sent.payload.text,
  at: '2026-11-12T12:00:30.000Z', operationId: sent.operationId, ...(waiting ? { undelivered: sent } : {}),
});
const starting = { error: 'Chief’s workspace is starting. This can take a few minutes.', code: 'workspace_starting', stored: true };
try {
  browser = await chromium.launch({
    ...(process.env.CHROME_EXECUTABLE ? { executablePath: process.env.CHROME_EXECUTABLE }
      : process.platform === 'darwin' ? { executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' } : {}),
    headless: true,
  });
  const page = await browser.newPage({ viewport: { width: 1440, height: 1100 } });
  page.setDefaultTimeout(12000);
  page.on('pageerror', error => errors.push(error.message));
  await page.clock.install();
  const wakes = [];
  page.on('request', request => {
    const path = new URL(request.url()).pathname;
    if (path.endsWith('/wake')) wakes.push(`${request.method()} ${path}`);
  });
  const wake = `POST /api/v1/threads/${threadId}/wake`;
  const pane = page.locator('.detail-pane');
  const input = page.getByRole('combobox', { name: 'Message the thread' });
  const rows = text => pane.locator('.chat-message').filter({ hasText: text });
  const waiting = pane.getByRole('status').filter({ hasText: 'Your message goes out by itself.' });
  const undelivered = pane.getByRole('status').filter({ hasText: 'Chief has not received this message.' });
  const retry = pane.getByRole('button', { name: 'Retry', exact: true });
  const settle = () => settleFrames(page);
  /** The page reads the thread again when its window comes back. */
  const readAgain = () => page.evaluate(() => window.dispatchEvent(new Event('focus')));
  async function open(id, next) {
    fixture.set(next);
    await page.goto('about:blank');
    await page.goto(`${fixture.base}#thread=${id}`);
    await pane.locator('form.chat-composer').waitFor();
    await settle();
  }
  /** Lets the page's time pass until `predicate` holds: the clock runs only here. */
  async function passUntil(predicate, message) {
    for (let step = 0; step < 100 && !predicate(); step++) {
      await page.clock.runFor(500);
      await settle();
    }
    assert.ok(predicate(), message);
  }

  // The thread's own field posts comments, which do not go to Chief: it wakes nothing.
  await open(threadId, snapshot());
  const comment = page.getByRole('combobox', { name: 'Comment on the thread' });
  await comment.focus();
  await comment.pressSequentially('For the team');
  await settle();
  assert.deepEqual(wakes, [], 'A comment does not go to Chief');

  // Opening and reading a discussion wakes nothing; the first focus does, once.
  await open(discussionId, snapshot());
  await page.clock.runFor(20_000);
  await settle();
  assert.deepEqual(wakes, [], 'Opening and reading wake nothing');
  await input.focus();
  await until(() => wakes.length === 1, 'The first focus wakes the workspace');
  assert.deepEqual(wakes, [wake]);
  const text = 'Add a CSV export to the report page';
  await input.pressSequentially(text);
  await settle();
  assert.deepEqual(wakes, [wake], 'Typing asks for nothing more');

  // The workspace is still asleep at Send: the page repeats the same message until Chief has it.
  let sent;
  fixture.command(command => { sent = command; return snapshot(); }, { status: 503, error: starting });
  await input.press('Enter');
  await until(() => fixture.commands.length === 1, 'The message was sent');
  assert.equal(await input.inputValue(), '', 'The field is empty at once');
  fixture.set(snapshot([copy(sent, true)]));
  fixture.command(snapshot([copy(sent, true)]), { status: 503, error: starting });
  await passUntil(() => fixture.commands.length === 2, 'The message was sent again by itself');
  fixture.command(snapshot([copy(sent)]), { hold: true });
  await passUntil(() => fixture.commands.length === 3, 'The message was sent a third time');
  await readAgain();
  await waiting.waitFor();
  assert.equal(await retry.count(), 0, 'Nothing asks the person to press Retry');
  assert.equal(await rows(text).count(), 1, 'The message is shown once');
  fixture.releaseCommands();
  await waiting.waitFor({ state: 'detached' });
  assert.deepEqual(fixture.commands, [sent, sent, sent], 'Each repeat is the same message, with the same ID');
  await page.clock.runFor(30_000);
  await settle();
  assert.equal(fixture.commands.length, 3, 'A delivered message is not sent again');
  assert.equal(await rows(text).count(), 1);
  assert.equal(await retry.count(), 0);

  // The workspace does not come back: the repeats end, the text stays, and Retry shows.
  const lost = 'Keep the old export for a week';
  let second;
  const asleep = command => { second = command; return snapshot(); };
  fixture.command(asleep, { status: 503, error: starting });
  await input.fill(lost);
  await input.press('Enter');
  await until(() => fixture.commands.length === 4, 'The second message was sent');
  fixture.set(snapshot([copy(sent), copy(second, true)]));
  let answered = 4;
  for (let waited = 0; waited < 100_000; waited += 500) {
    // The fixture answers one command at a time.
    if (fixture.commands.length >= answered) {
      fixture.command(asleep, { status: 503, error: starting });
      answered = fixture.commands.length + 1;
    }
    await page.clock.runFor(500);
    await settle();
  }
  await readAgain();
  await undelivered.waitFor();
  assert.equal(await waiting.count(), 0, 'The page no longer says that it goes out by itself');
  assert.equal(await retry.count(), 1);
  assert.equal(await rows(lost).count(), 1, 'The text is kept');
  const repeats = fixture.commands.slice(3);
  assert.ok(repeats.length > 5 && repeats.length < 40, `${repeats.length} sends`);
  for (const repeat of repeats) assert.deepEqual(repeat, repeats[0]);
  const ended = fixture.commands.length;
  await page.clock.runFor(30_000);
  await settle();
  assert.equal(fixture.commands.length, ended, 'The repeats have ended');

  // Retry still works by hand.
  fixture.command(snapshot([copy(sent), copy(second)]));
  await retry.click();
  await undelivered.waitFor({ state: 'detached' });
  assert.deepEqual(fixture.commands.at(-1), second);
  assert.deepEqual(errors, []);
  console.log('Writing wakes the workspace once, and a message sent while it sleeps goes out by itself.');
} finally {
  await browser?.close();
  await fixture.close();
}
