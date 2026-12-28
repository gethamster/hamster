import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceThemes, settle as settleFrames, threadId, threadSnapshot, title, until } from './thread-activity-fixture.mjs';
import { linkedAlertText, noToast, toastWith } from './toasts.mjs';
import { AGENT_TAKES_TEXT_ONLY } from '../src/work-summary-text.mjs';

// A discussion's composer sends optimistically: the message joins the list and the field empties at
// the click, and the server's answer alone decides what happens next. The thread's own field posts
// comments instead: the text stays in the field until the answer, and only there does the button
// turn into Stop while the field is empty.
const fixture = await createActivityFixture();
let browser;
let version = 0;
const errors = [];
const waiting = { kind: 'waiting', reason: 'ready', state: 'waiting', stage: 'Waiting for a message', progress: '' };
const runningWork = { kind: 'active', reason: 'running', state: 'running', stage: 'Execution in progress', progress: 'Editing files' };
const discussionId = 'send-discussion';
const discussionTitle = 'Side discussion';
/** `thread` with one discussion, which holds `messages`; `extra` replaces the discussion's other fields. */
const withDiscussion = (thread, messages, extra = {}) => ({
  ...thread,
  discussions: [{
    id: discussionId, ownerId: threadId, parentId: null, title: discussionTitle, handoff: '', pinned: false,
    object: null, recordIds: [], conversationId: null, messages, ...extra,
  }],
});
/** `thread` with `more` messages at the end of its discussion. */
const adding = (thread, ...more) => withDiscussion(thread, [...thread.discussions[0].messages, ...more]);
/** A thread read whose discussion shows the thread's own messages plus `extra`: work waiting for a
 * message unless `options` say otherwise. */
const snapshot = (options = {}, extra = []) => {
  const next = threadSnapshot({ ...waiting, version: ++version, ...options });
  return withDiscussion(next, [...next.messages, ...extra]);
};
// The list names the discussion without its messages, as the server's does.
const listRow = withDiscussion(threadSnapshot({ ...waiting, version: 0 }), undefined, { lastMessage: null });
fixture.setList([listRow]);
/** The stored copy of a sent message, as the server projects it. */
const copy = (sent, extra = {}) => ({
  id: `stored-${sent.operationId}`, authorId: 'owner', author: 'Owner', text: sent.payload.text,
  at: '2026-11-12T12:00:30.000Z', operationId: sent.operationId, ...extra,
});
try {
  browser = await chromium.launch({
    ...(process.env.CHROME_EXECUTABLE ? { executablePath: process.env.CHROME_EXECUTABLE }
      : process.platform === 'darwin' ? { executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' } : {}),
    headless: true,
  });
  const page = await browser.newPage({ viewport: { width: 1440, height: 1100 } });
  page.setDefaultTimeout(12000);
  page.on('pageerror', error => errors.push(error.message));
  // Counts thread commands as the page issues them: a send calls fetch within its own event, so
  // after two frames the count is final and "nothing was sent" needs no waiting.
  await page.addInitScript(() => {
    const fetch = window.fetch;
    window.__commands = 0;
    window.fetch = (input, init) => {
      if (String(input).endsWith('/commands')) window.__commands += 1;
      return fetch(input, init);
    };
  });
  const issued = () => page.evaluate(() => window.__commands);
  // The conversation's reservation is released once the server answered the message.
  const answered = () => page.waitForFunction(() => !Object.keys(sessionStorage).some(key => key.includes(':operation:thread-message:')));
  const pane = page.locator('.detail-pane');
  const form = pane.locator('form.chat-composer');
  const input = page.getByRole('combobox', { name: 'Message the thread' });
  const sendButton = form.getByRole('button', { name: 'Send message', exact: true });
  const sending = form.getByRole('button', { name: 'Sending…', exact: true });
  // The thread's own field, which posts comments.
  const comment = page.getByRole('combobox', { name: 'Comment on the thread' });
  const postButton = form.getByRole('button', { name: 'Post comment', exact: true });
  const posting = form.getByRole('button', { name: 'Posting…', exact: true });
  const stop = form.getByRole('button', { name: 'Stop work', exact: true });
  const confirmation = page.getByRole('dialog', { name: 'Stop work', exact: true });
  const rows =text => pane.locator('.chat-message').filter({ hasText: text });
  const unconfirmed = pane.getByRole('status').filter({ hasText: 'Hamster has not confirmed this message.' });
  const undelivered = pane.getByRole('status').filter({ hasText: 'Chief has not received this message.' });
  // The composer's error slot.
  const composerError = form.locator('p.chat-composer-error[role="alert"]');
  const settle = () => settleFrames(page);
  const wake = () => page.evaluate(() => window.dispatchEvent(new Event('focus')));
  /** Opens the discussion, or with `own` the thread itself. */
  async function mount(next, { own = false } = {}) {
    fixture.set(next);
    await page.goto('about:blank');
    await page.goto(`${fixture.base}#thread=${own ? threadId : discussionId}`);
    await pane.getByText('Thread detail loaded', { exact: true }).first().waitFor();
    await (own ? comment : input).waitFor();
  }
  /** Serves `next` from now on and waits until a new read of it is shown. */
  async function read(next) {
    fixture.set(next);
    const before = fixture.reads.detail;
    await wake();
    await until(() => fixture.reads.detail > before, 'A new thread read was made');
    await pane.getByText(next.messages.find(message => message.id.startsWith('response-')).text, { exact: true }).waitFor();
  }
  /** Light and dark viewport screenshots of `target` (the main page or an ordered tab), only when evidence was asked for. */
  const capture = (state, target = page) => evidenceThemes(target, state, { fullPage: false });
  /** Counts the rows with `text` on every DOM change and frame, from now until `stop`. */
  async function watchRows(text) {
    await page.evaluate(text => {
      const count = () => [...document.querySelectorAll('.detail-pane .chat-message')].filter(row => row.textContent.includes(text)).length;
      const seen = window.__rows = { min: count(), max: count() };
      const record = () => { const rows = count(); seen.min = Math.min(seen.min, rows); seen.max = Math.max(seen.max, rows); };
      window.__rowsObserver = new MutationObserver(record);
      window.__rowsObserver.observe(document.body, { subtree: true, childList: true, characterData: true });
      const frame = () => { record(); window.__rowsFrame = requestAnimationFrame(frame); };
      frame();
    }, text);
    return async () => page.evaluate(() => {
      window.__rowsObserver.disconnect();
      cancelAnimationFrame(window.__rowsFrame);
      return window.__rows;
    });
  }
  async function noCommandsDuring(action, message) {
    const before = await issued();
    await action();
    await settle();
    assert.equal(await issued(), before, message);
  }

  // Slow server: the message is in the list and the field is empty in the frame of the click,
  // while the command is still held; the list shows the new message.
  const mounted = snapshot();
  await mount(mounted);
  const first = 'Add a CSV export to the report page';
  fixture.command(sent => snapshot({}, [copy(sent)]), { hold: true });
  await input.fill(first);
  const frame = await page.evaluate(text => new Promise(resolve => {
    const field = document.querySelector('.detail-pane form.chat-composer textarea');
    document.querySelector('.detail-pane form.chat-composer button[aria-label="Send message"]').click();
    requestAnimationFrame(() => resolve({
      field: field.value,
      rows: [...document.querySelectorAll('.detail-pane .chat-message')].filter(row => row.textContent.includes(text)).length,
    }));
  }), first);
  assert.deepEqual(frame, { field: '', rows: 1 }, 'The message and the empty field paint in the frame of the click');
  await until(() => fixture.commands.length === 1, 'The message command was sent');
  const firstSent = fixture.commands[0];
  assert.equal(firstSent.action, 'message');
  assert.deepEqual(firstSent.payload, { text: first, resourceId: discussionId }, 'The message names its discussion');
  assert.equal(firstSent.expectedVersion, mounted.version, 'The command expects the version the page holds');
  const visible = await rows(first).evaluate(row => {
    const scroller = row.closest('.messages').getBoundingClientRect();
    const box = row.getBoundingClientRect();
    return box.top >= scroller.top && box.bottom <= scroller.bottom;
  });
  assert.equal(visible, true, 'The list shows the new message');
  await sending.waitFor();
  assert.equal(await sending.isDisabled(), true, 'Send waits while the message is on its way');
  await capture('accepted-sending');

  // Two fast sends: a second message waits; it can be typed but not sent until the first is answered.
  const second = 'Also add a PDF export';
  await input.fill(second);
  await noCommandsDuring(() => input.press('Enter'), 'A second send while the first is on its way sends nothing');
  assert.equal(await input.inputValue(), second, 'The second message stays in the field');

  // Accepted: a read with the stored copy takes over the bubble, then the answer arrives; the
  // message is shown exactly once at every DOM change and frame.
  const stopWatching = await watchRows(first);
  await read(snapshot({}, [copy(firstSent)]));
  assert.equal(await rows(first).count(), 1);
  fixture.releaseCommands();
  await sendButton.waitFor();
  await settle();
  assert.deepEqual(await stopWatching(), { min: 1, max: 1 }, 'No flicker and no duplicate during the handover');

  // The second message sends now, as its own operation.
  fixture.command(sent => snapshot({}, [copy(firstSent), copy(sent)]));
  await input.press('Enter');
  await until(() => fixture.commands.length === 2, 'The second message was sent');
  assert.notEqual(fixture.commands[1].operationId, firstSent.operationId);
  assert.deepEqual(fixture.commands[1].payload, { text: second, resourceId: discussionId });
  await rows(second).first().waitFor();
  await answered();
  assert.equal(await rows(second).count(), 1);
  const settled = [copy(firstSent), copy(fixture.commands[1])];

  // A poll read issued before the commit answers after the command: its stale detail lacks the
  // copy, so the message stays shown until a later read holds it; it is never lost or doubled.
  const third = 'Use the account’s time zone';
  fixture.hold();
  const heldReads = fixture.reads.detail;
  await wake();
  await until(() => fixture.reads.detail > heldReads, 'A poll read is in flight');
  const beforeSend = snapshot({}, settled);
  fixture.set(beforeSend);
  fixture.command(sent => adding(beforeSend, copy(sent)));
  await input.fill(third);
  await input.press('Enter');
  await until(() => fixture.commands.length === 3, 'The third message was sent');
  const thirdSent = fixture.commands[2];
  await sendButton.waitFor();
  const stopWatchingStale = await watchRows(third);
  // The stale read, issued before the commit, holds a teammate's earlier message and not the copy.
  const teammate = { id: 'teammate-message', authorId: 'teammate', author: 'Teammate', text: 'Sent before your message', at: '2026-11-12T12:00:20.000Z', operationId: 'teammate-operation' };
  fixture.set(adding(beforeSend, teammate));
  fixture.release();
  await pane.getByText(teammate.text, { exact: true }).waitFor();
  await settle();
  assert.equal(await rows(third).count(), 1, 'A stale read does not hide the sent message');
  settled.push(teammate, copy(thirdSent));
  await read(snapshot({}, settled));
  assert.deepEqual(await stopWatchingStale(), { min: 1, max: 1 }, 'The message is never lost or doubled');

  // A poll read that shows the copy before the command answers takes over the bubble.
  const fourth = 'Name the file after the report';
  fixture.command(sent => snapshot({}, [...settled, copy(sent)]), { hold: true });
  await input.fill(fourth);
  await input.press('Enter');
  await until(() => fixture.commands.length === 4, 'The fourth message was sent');
  await rows(fourth).first().waitFor();
  const stopWatchingEarly = await watchRows(fourth);
  settled.push(copy(fixture.commands[3]));
  await read(snapshot({}, settled));
  fixture.releaseCommands();
  await sendButton.waitFor();
  await settle();
  assert.deepEqual(await stopWatchingEarly(), { min: 1, max: 1 }, 'The early copy takes over without a second row');

  // A discussion's message goes to Chief, who takes files, also while the thread's work takes messages.
  await form.getByRole('button', { name: 'Add to thread' }).click();
  await page.getByRole('menuitem').first().waitFor();
  assert.deepEqual(await page.getByRole('menuitem').allTextContents(), ['Upload files', 'Add people', 'Add link'], 'The add menu offers the upload');
  await page.keyboard.press('Escape');
  await page.getByRole('menuitem').first().waitFor({ state: 'detached' });

  // Leaving the conversation keeps the draft's finished files with its text, as it keeps the text; an upload still going is not kept.
  await form.locator('input[type="file"]').setInputFiles({ name: 'kept.txt', mimeType: 'text/plain', buffer: Buffer.from('Kept') });
  await form.locator('.composer-attachment[data-status="ready"]').filter({ hasText: 'kept.txt' }).waitFor();
  fixture.holdUploads();
  await form.locator('input[type="file"]').setInputFiles({ name: 'going.txt', mimeType: 'text/plain', buffer: Buffer.from('Going') });
  await form.locator('.composer-attachment[data-status="uploading"]').waitFor();
  await input.fill('Draft with a file');
  await page.evaluate(() => { window.location.hash = '#threads'; });
  await page.getByRole('button', { name: new RegExp(`^${title}`) }).waitFor();
  fixture.releaseUploads();
  await page.evaluate(id => { window.location.hash = `thread=${id}`; }, discussionId);
  await pane.getByText('Thread detail loaded', { exact: true }).first().waitFor();
  await input.waitFor();
  await page.waitForFunction(text => document.querySelector('.detail-pane form.chat-composer textarea')?.value === text, 'Draft with a file');
  await form.locator('.composer-attachment[data-status="ready"]').filter({ hasText: 'kept.txt' }).waitFor();
  assert.equal(await form.locator('.composer-attachment').count(), 1, 'Only the finished file came back');
  await form.getByRole('button', { name: /Remove kept\.txt/ }).click();
  await input.fill('');

  // An attachment still uploading: Send is not offered until the upload finishes.
  const file = { name: 'notes.txt', mimeType: 'text/plain', buffer: Buffer.from('Export columns') };
  fixture.holdUploads();
  await form.locator('input[type="file"]').setInputFiles(file);
  await form.locator('.composer-attachment[data-status="uploading"]').waitFor();
  const refused = 'Add a chart to the export';
  await input.fill(refused);
  assert.equal(await sendButton.isDisabled(), true, 'Send waits for the upload');
  await noCommandsDuring(() => input.press('Enter'), 'Enter does not send while a file uploads');
  fixture.releaseUploads();
  await form.locator('.composer-attachment[data-status="ready"]').waitFor();
  assert.equal(await sendButton.isEnabled(), true, 'Send is offered once the upload finished');

  // Refused (below 500, no `stored`): the bubble goes, the text and the file come back, and the
  // server's sentence shows in the composer's error slot, linked to the field, with no toast.
  const refusal = 'The message is longer than this thread accepts. Shorten it.';
  fixture.command(snapshot({}, settled), { status: 400, error: { error: refusal } });
  await input.press('Enter');
  await until(() => fixture.commands.length === 5, 'The refused message was sent');
  assert.deepEqual(fixture.commands[4].payload, { text: refused, resourceId: discussionId, attachmentIds: ['upload-notes.txt'] });
  await composerError.filter({ hasText: refusal }).waitFor();
  assert.equal(await linkedAlertText(input), refusal, 'The field is described by the refusal');
  await noToast(page, 'A refusal shows no toast');
  await page.waitForFunction(text => document.querySelector('.detail-pane form.chat-composer textarea')?.value === text, refused);
  await form.locator('.composer-attachment[data-status="ready"]').filter({ hasText: 'notes.txt' }).waitFor();
  assert.equal(await rows(refused).count(), 0, 'The refused message leaves the list');
  await capture('refused');
  await form.getByRole('button', { name: /Remove notes\.txt/ }).click();
  await read(snapshot({}, settled));

  // A version conflict is a refusal too: the thread is read again and the next send expects its version.
  const conflicted = snapshot({}, settled);
  fixture.set(conflicted);
  fixture.command(conflicted, { status: 409, error: { error: 'This thread changed. Refresh it before applying your change.' } });
  const readsBeforeConflict = fixture.reads.detail;
  await input.press('Enter');
  await until(() => fixture.commands.length === 6, 'The conflicting message was sent');
  await until(() => fixture.reads.detail > readsBeforeConflict, 'A 409 reads the thread again');
  await page.waitForFunction(text => document.querySelector('.detail-pane form.chat-composer textarea')?.value === text, refused);
  fixture.command(sent => snapshot({}, [...settled, copy(sent)]));
  await pane.getByText(conflicted.messages.find(message => message.id.startsWith('response-')).text, { exact: true }).waitFor();
  await input.press('Enter');
  await until(() => fixture.commands.length === 7, 'The message was sent again');
  assert.equal(fixture.commands[6].expectedVersion, conflicted.version, 'The next send expects the version read after the conflict');
  assert.notEqual(fixture.commands[6].operationId, fixture.commands[5].operationId, 'A refused message is sent as a new operation');
  await rows(refused).first().waitFor();
  await answered();
  settled.push(copy(fixture.commands[6]));

  // Stored but not delivered: the bubble stays until a read brings the stored copy, which shows
  // the existing "not received" state and its Retry; the field stays empty.
  await noToast(page);
  const undeliveredText = 'Ship the export behind a flag';
  const notReceived = 'Chief’s workspace is starting. This can take a few minutes.';
  fixture.command(snapshot({}, settled), { hold: true, status: 503, error: { error: notReceived, stored: true } });
  await input.fill(undeliveredText);
  await input.press('Enter');
  await until(() => fixture.commands.length === 8, 'The undelivered message was sent');
  const undeliveredSent = fixture.commands[7];
  const stopWatchingUndelivered = await watchRows(undeliveredText);
  fixture.releaseCommands();
  const notice = pane.locator('.message-undelivered').filter({ hasText: notReceived });
  await notice.waitFor();
  assert.equal(await notice.getAttribute('role'), 'status');
  await noToast(page, 'A stored message shows no toast');
  assert.equal(await input.inputValue(), '', 'A stored message does not come back to the field');
  assert.equal(await rows(undeliveredText).count(), 1, 'The message stays shown');
  await capture('stored-notice');
  const retryBody = { operationId: undeliveredSent.operationId, expectedVersion: undeliveredSent.expectedVersion, action: 'message', payload: undeliveredSent.payload };
  await read(snapshot({}, [...settled, copy(undeliveredSent, { undelivered: retryBody })]));
  await undelivered.waitFor();
  assert.equal(await notice.count(), 0, 'The read’s Retry row takes over from the notice');
  assert.deepEqual(await stopWatchingUndelivered(), { min: 1, max: 1 }, 'The stored copy takes over without a second row');
  await capture('stored-undelivered');
  fixture.command(snapshot({}, [...settled, copy(undeliveredSent)]));
  await undelivered.getByRole('button', { name: 'Retry', exact: true }).click();
  await until(() => fixture.commands.length === 9, 'The undelivered message was resent');
  assert.deepEqual(fixture.commands[8], retryBody, 'Retry resends the stored message’s own operation');
  await undelivered.waitFor({ state: 'detached' });
  settled.push(copy(undeliveredSent));

  // Not confirmed (500 or more, no `stored`): the bubble stays with Retry, and says so once,
  // inline, with no toast; a reload in the same tab keeps it; Retry resends the same operation.
  await noToast(page);
  const unconfirmedText = 'Keep the old export for a week';
  fixture.command(snapshot({}, settled), { status: 500, error: { error: 'Studio hit an unexpected error (500). Refresh the page.' } });
  await input.fill(unconfirmedText);
  await input.press('Enter');
  await until(() => fixture.commands.length === 10, 'The unconfirmed message was sent');
  const unconfirmedSent = fixture.commands[9];
  await unconfirmed.waitFor();
  await noToast(page, 'A message that is not confirmed shows no toast');
  assert.equal(await rows(unconfirmedText).count(), 1);
  assert.equal(await input.inputValue(), '', 'An unconfirmed message does not come back to the field');
  await capture('unconfirmed');
  await input.fill('A later message');
  await noCommandsDuring(() => input.press('Enter'), 'Nothing else sends while a message is unconfirmed');
  await input.fill('');
  await page.reload();
  await pane.getByText('Thread detail loaded', { exact: true }).first().waitFor();
  await unconfirmed.waitFor();
  assert.equal(await rows(unconfirmedText).count(), 1, 'After a reload the unconfirmed message is still shown');
  fixture.command(sent => snapshot({}, [...settled, copy(sent)]));
  await unconfirmed.getByRole('button', { name: 'Retry', exact: true }).click();
  await until(() => fixture.commands.length === 11, 'Retry resent the message');
  assert.deepEqual(fixture.commands[10], unconfirmedSent, 'Retry resends the same operation ID and body');
  await unconfirmed.waitFor({ state: 'detached' });
  assert.equal(await rows(unconfirmedText).count(), 1);
  settled.push(copy(unconfirmedSent));

  // Stop, in the thread's own field: with work moving, a posted comment leaves the field empty and
  // shows Stop. The text stays until the answer, so a second click meant as Post does nothing, and
  // Enter after it never stops.
  const moving = snapshot(runningWork, settled);
  await mount(moving, { own: true });
  await stop.waitFor();
  const steer = 'Use blue for the chart';
  fixture.command(moving, { hold: true });
  await comment.fill(steer);
  const beforeClicks = await issued();
  await postButton.dblclick();
  await until(() => fixture.commands.length === 12, 'The first click posted the comment');
  assert.equal(fixture.commands[11].action, 'comment');
  assert.deepEqual(fixture.commands[11].payload, { text: steer, mediaIds: [] });
  await posting.waitFor();
  await settle();
  assert.equal(await posting.isDisabled(), true, 'The button waits while the comment is on its way');
  assert.equal(await comment.inputValue(), steer, 'The text stays in the field until the answer');
  assert.equal(await stop.count(), 0, 'No Stop while the field holds the comment');
  assert.equal(await issued(), beforeClicks + 1, 'A second click meant as Post posts nothing more');
  assert.equal(await confirmation.count(), 0, 'A second click meant as Post opens no stop confirmation');
  fixture.releaseCommands();
  await stop.waitFor();
  assert.equal(await comment.inputValue(), '', 'The posted comment leaves the field empty');
  await noCommandsDuring(async () => {
    await comment.press('Enter');
    await comment.press('Enter');
  }, 'Enter after a comment never stops work');
  assert.equal(await confirmation.count(), 0, 'Enter opens no stop confirmation');
  // A refused comment keeps its text in the field, with the reason in the composer's error slot.
  fixture.command(moving, { status: 400, error: { error: refusal } });
  await comment.fill(steer);
  await comment.press('Enter');
  await until(() => fixture.commands.length === 13, 'The refused comment was sent');
  await composerError.filter({ hasText: refusal }).waitFor();
  assert.ok((await linkedAlertText(comment)).includes(refusal), 'The field is described by the refusal');
  assert.equal(await comment.inputValue(), steer, 'The refused text stays in the field');
  await noToast(page, 'A refused comment shows no toast');
  await comment.fill('');
  assert.equal(fixture.commands.filter(sent => sent.action === 'stop').length, 0, 'No stop was sent');
  await mount(snapshot({}, settled));

  // An answer that is not a poll read (here, pinning the thread) can carry an unconfirmed
  // message's stored copy: it settles the message at once, and Send is offered again without
  // waiting for a poll. Poll reads are held, so none answers during this step.
  const settledByAnswer = 'Keep the CSV header row';
  fixture.command(snapshot({}, settled), { status: 502, error: { error: 'Studio didn’t answer in time (502).' } });
  await input.fill(settledByAnswer);
  await input.press('Enter');
  await unconfirmed.waitFor();
  fixture.hold();
  settled.push(copy(fixture.commands.at(-1)));
  fixture.command(snapshot({}, settled));
  await page.getByRole('button', { name: 'Pin to menu' }).click();
  await until(() => fixture.commands.at(-1).action === 'pin', 'The pin command was sent');
  assert.deepEqual(fixture.commands.at(-1).payload, { resourceId: discussionId }, 'The pin names the discussion');
  await unconfirmed.waitFor({ state: 'detached' });
  assert.equal(await rows(settledByAnswer).count(), 1, 'The stored copy shows once');
  await input.fill('Send is offered again');
  assert.equal(await sendButton.isEnabled(), true, 'Send is offered without waiting for a poll');
  await input.fill('');
  fixture.release();

  // Files that come back with a refused message pass the limits an attached file passes: past
  // eight files, a returned file comes back as a failed chip that says why, and Send is not offered.
  const filesNamed = names => names.map(name => ({ name, mimeType: 'text/plain', buffer: Buffer.from(name) }));
  const chips = status => page.evaluate(status => document.querySelectorAll(`.detail-pane .composer-attachment[data-status="${status}"]`).length, status);
  await form.locator('input[type="file"]').setInputFiles(filesNamed(['a.txt', 'b.txt']));
  await page.waitForFunction(() => document.querySelectorAll('.detail-pane .composer-attachment[data-status="ready"]').length === 2);
  const withFiles = 'Use these two files';
  await input.fill(withFiles);
  await noToast(page);
  const beforeFiles = fixture.commands.length;
  fixture.command(snapshot({}, settled), { hold: true, status: 400, error: { error: 'The thread does not take this message. Change it and send it again.' } });
  await input.press('Enter');
  await until(() => fixture.commands.length === beforeFiles + 1, 'The message with two files was sent');
  await form.locator('input[type="file"]').setInputFiles(filesNamed(['c.txt', 'd.txt', 'e.txt', 'f.txt', 'g.txt', 'h.txt', 'i.txt']));
  await page.waitForFunction(() => document.querySelectorAll('.detail-pane .composer-attachment[data-status="ready"]').length === 7);
  fixture.releaseCommands();
  await page.waitForFunction(() => document.querySelectorAll('.detail-pane .composer-attachment[data-status="error"]').length === 1);
  assert.equal(await chips('ready'), 8, 'Eight files fit; the ninth does not');
  await form.getByText('Attach up to 8 files per message.').first().waitFor();
  assert.equal(await sendButton.isDisabled(), true, 'Send is not offered past the limit');
  await noCommandsDuring(() => input.press('Enter'), 'Enter sends nothing past the limit');
  await form.locator('.composer-attachment[data-status="error"]').getByRole('button', { name: /^Remove / }).click();
  assert.equal(await sendButton.isEnabled(), true, 'Send is offered once the extra file is removed');
  await read(snapshot({}, settled));

  // A release's conversation is about the thread itself, so its messages reach the delivery agent
  // while that agent takes messages. It takes text only: the composer offers no files then.
  const released = (options = {}) => ({ ...snapshot(options, settled), revision: 1 });
  fixture.setList([{ ...listRow, version: ++version, revision: 1 }]);
  // The list names the release's conversation, so its tab opens it only once the page has read the list.
  const listRead = page.waitForResponse(response => new URL(response.url()).pathname === '/api/v1/threads');
  await mount(released(), { own: true });
  await listRead;
  await settle();
  await page.getByRole('tab', { name: 'Release', exact: true }).click();
  await input.waitFor();
  assert.equal(await form.locator('input[type="file"]').count(), 0, 'No file input while the delivery agent takes the message');
  // Files attached while the message went to Chief (here, with no work) stay when the work takes
  // messages again: nothing is sent, the reason shows, and the person can remove them.
  await read(released({ delegated: false }));
  await form.locator('input[type="file"]').setInputFiles({ name: 'screenshot.txt', mimeType: 'text/plain', buffer: Buffer.from('Screenshot') });
  const screenshot = form.locator('.composer-attachment[data-status="ready"]').filter({ hasText: 'screenshot.txt' });
  await screenshot.waitFor();
  const withScreenshot = 'See the screenshot';
  await input.fill(withScreenshot);
  await read(released());
  await noCommandsDuring(() => input.press('Enter'), 'A message with files is not sent to the delivery agent');
  await composerError.filter({ hasText: AGENT_TAKES_TEXT_ONLY }).waitFor();
  assert.equal(await input.inputValue(), withScreenshot, 'The text stays in the field');
  assert.equal(await screenshot.count(), 1, 'The file stays in the field');
  assert.equal(await rows(withScreenshot).count(), 0, 'Nothing was posted');
  await form.getByRole('button', { name: /Remove screenshot\.txt/ }).click();
  // Without the files the same message goes, about the thread itself.
  fixture.command(released());
  const beforeText = fixture.commands.length;
  await input.press('Enter');
  await until(() => fixture.commands.length === beforeText + 1, 'The message goes once the files are removed');
  assert.equal(fixture.commands.at(-1).action, 'message');
  assert.equal(fixture.commands.at(-1).payload.text, withScreenshot);
  assert.equal(fixture.commands.at(-1).payload.attachmentIds, undefined, 'No file goes with it');
  await answered();
  fixture.setList([listRow]);

  // Orderings. Each case opens its own tab (so its own sessionStorage), where every read of the
  // thread and every command is held until the case answers it, in the order and with the body the
  // case chooses. A copy is the server's: the same author and operation ID as the sent message.
  const at = 50;
  const detailAt = (version, extra = [], options = {}, discussion = {}) => {
    const next = threadSnapshot({ ...waiting, version, ...options });
    return withDiscussion(next, [...next.messages, ...extra], discussion);
  };
  /** Opens the discussion in its own tab, or with `own` the thread itself, whose field posts comments. */
  async function orderedTab(opening, { viewport = { width: 1440, height: 1100 }, own = false } = {}) {
    const openedId = own ? threadId : discussionId;
    const tab = await browser.newPage({ viewport });
    tab.setDefaultTimeout(12000);
    tab.on('pageerror', error => errors.push(error.message));
    await tab.addInitScript(() => {
      const fetch = window.fetch;
      window.__commands = 0;
      window.fetch = (input, init) => {
        if (String(input).endsWith('/commands')) window.__commands += 1;
        return fetch(input, init);
      };
    });
    const reads = [];
    const commands = [];
    let first = opening;
    await tab.route(url => url.pathname === `/api/v1/threads/${threadId}`, route => first ? route.fulfill({ json: first }) : reads.push(route));
    await tab.route(url => url.pathname === `/api/v1/threads/${threadId}/commands`, route => commands.push(route));
    await tab.goto(`${fixture.base}#thread=${openedId}`);
    const tabPane = tab.locator('.detail-pane');
    await tabPane.getByText('Thread detail loaded', { exact: true }).first().waitFor();
    first = null;
    const tabForm = tabPane.locator('form.chat-composer');
    return {
      tab, commands, form: tabForm,
      input: tab.getByRole('combobox', { name: own ? 'Comment on the thread' : 'Message the thread' }),
      send: tabForm.getByRole('button', { name: own ? 'Post comment' : 'Send message', exact: true }),
      stop: tabForm.getByRole('button', { name: 'Stop work', exact: true }),
      threadActions: tab.getByRole('button', { name: 'Thread actions', exact: true }),
      confirmation: tab.getByRole('dialog', { name: 'Stop work', exact: true }),
      pin: tab.getByRole('button', { name: 'Pin to menu' }),
      unconfirmed: tabPane.getByRole('status').filter({ hasText: 'Hamster has not confirmed this message.' }),
      undelivered: tabPane.getByRole('status').filter({ hasText: 'Chief has not received this message.' }),
      onItsWay: tabPane.getByRole('status').filter({ hasText: 'Your message goes out by itself.' }),
      rows: text => tabPane.locator('.chat-message').filter({ hasText: text }),
      shown: text => tabPane.getByText(text, { exact: true }).first().waitFor(),
      settle: () => settleFrames(tab),
      /** Commands the page issued so far (counted at `fetch`, so a press's command counts at once). */
      issued: () => tab.evaluate(() => window.__commands),
      /** A new read: a focus starts a new poll generation, which aborts any read in flight. */
      async issueRead() {
        reads.length = 0;
        await tab.evaluate(() => window.dispatchEvent(new Event('focus')));
        await until(() => reads.length > 0, 'A read was issued');
        return reads.splice(0).at(-1);
      },
      /** Opens the conversation again (a hash change, as a link does); returns the read it
       * makes on opening, held. */
      async reopen() {
        reads.length = 0;
        await tab.evaluate(id => { window.location.hash = `#thread=${id}`; }, openedId);
        await until(() => reads.length > 0, 'The thread was read on opening');
        return reads.splice(0).at(-1);
      },
      /** Leaves for the thread list and waits until it shows. */
      async leaveForList() {
        await tab.evaluate(() => { window.location.hash = '#threads'; });
        await tab.getByRole('button', { name: new RegExp(`^${title}`) }).waitFor();
      },
      /** The next command the page sent, held, with its body. */
      async command() {
        await until(() => commands.length > 0, 'A command was sent');
        const route = commands.shift();
        return { route, body: route.request().postDataJSON() };
      },
      /** Counts the rows with `text` at every DOM change and frame, from the first that shows it. */
      async watch(text) {
        await tab.evaluate(text => {
          const count = () => [...document.querySelectorAll('.detail-pane .chat-message')].filter(row => row.textContent.includes(text)).length;
          const seen = window.__order = { started: false, min: Infinity, max: 0 };
          const record = () => {
            const rows = count();
            if (rows) seen.started = true;
            if (seen.started) { seen.min = Math.min(seen.min, rows); seen.max = Math.max(seen.max, rows); }
          };
          window.__orderObserver = new MutationObserver(record);
          window.__orderObserver.observe(document.body, { subtree: true, childList: true, characterData: true });
          const frame = () => { record(); window.__orderFrame = requestAnimationFrame(frame); };
          frame();
        }, text);
        return () => tab.evaluate(() => {
          window.__orderObserver.disconnect();
          cancelAnimationFrame(window.__orderFrame);
          return window.__order;
        });
      },
    };
  }
  const once = { started: true, min: 1, max: 1 };
  const stored = { error: 'Chief’s workspace is starting. This can take a few minutes.', stored: true };
  const undeliveredCopy = sent => copy(sent, { undelivered: { operationId: sent.operationId, expectedVersion: sent.expectedVersion, action: 'message', payload: sent.payload } });
  /** A pin sent before the message; the case answers it. */
  async function pinFirst(t) {
    await t.pin.click();
    const pin = await t.command();
    assert.equal(pin.body.action, 'pin');
    return pin;
  }
  async function sendText(t, text) {
    await t.input.fill(text);
    const stopWatching = await t.watch(text);
    await t.input.press('Enter');
    const message = await t.command();
    assert.equal(message.body.action, 'message');
    return { message, stopWatching };
  }
  /** `body` with its discussion pinned. */
  const pinnedBody = body => withDiscussion(body, body.discussions[0].messages, { pinned: true });
  /** Answers the pin with `body`, pinned, and waits until the page shows the discussion pinned. */
  const pinnedAnswer = (t, route, body) => Promise.all([
    route.fulfill({ json: pinnedBody(body) }),
    t.tab.waitForFunction(() => document.querySelector('.detail-pane button[aria-label="Pin to menu"]')?.getAttribute('aria-pressed') === 'true'),
  ]);

  // O6: stored but not delivered; a pin sent before it answers last, at the same version and
  // without the copy, after a poll read already showed the copy. The message stays shown.
  {
    const t = await orderedTab(detailAt(at));
    const pin = await pinFirst(t);
    const text = 'Stored while the pin was on its way';
    const { message, stopWatching } = await sendText(t, text);
    await message.route.fulfill({ status: 503, json: stored });
    await (await t.issueRead()).fulfill({ json: detailAt(at, [undeliveredCopy(message.body)]) });
    await t.undelivered.waitFor();
    await pinnedAnswer(t, pin.route, detailAt(at));
    await t.settle();
    assert.equal(await t.rows(text).count(), 1, 'O6: an answer at the same version without the copy does not hide the message');
    await (await t.issueRead()).fulfill({ json: detailAt(at, [undeliveredCopy(message.body)]) });
    await t.undelivered.waitFor();
    assert.deepEqual(await stopWatching(), once, 'O6: the message is shown once from the click on');
    await t.tab.close();
  }
  // O6, mirrored: the copy arrives with the pin's answer, and a poll issued before the message
  // answers last without it.
  {
    const t = await orderedTab(detailAt(at));
    const poll = await t.issueRead();
    const text = 'Stored while a poll was on its way';
    const { message, stopWatching } = await sendText(t, text);
    await message.route.fulfill({ status: 503, json: stored });
    const pin = await pinFirst(t);
    await pinnedAnswer(t, pin.route, detailAt(at, [undeliveredCopy(message.body)]));
    await t.undelivered.waitFor();
    await poll.fulfill({ json: detailAt(at) });
    await t.settle();
    assert.equal(await t.rows(text).count(), 1, 'O6 mirrored: a poll issued before the commit does not hide the message');
    await (await t.issueRead()).fulfill({ json: detailAt(at, [undeliveredCopy(message.body)]) });
    await t.undelivered.waitFor();
    assert.deepEqual(await stopWatching(), once, 'O6 mirrored: the message is shown once from the click on');
    await t.tab.close();
  }
  // O6 with the copy shown while the message is still on its way, then the stored answer and the
  // pin's stale answer, in both orders. Retry is offered only once the send has ended.
  for (const pinBeforeAnswer of [false, true]) {
    const t = await orderedTab(detailAt(at));
    const pin = await pinFirst(t);
    const text = `Copy shown in flight, pin ${pinBeforeAnswer ? 'before' : 'after'} the answer`;
    const { message, stopWatching } = await sendText(t, text);
    await (await t.issueRead()).fulfill({ json: detailAt(at, [undeliveredCopy(message.body)]) });
    await t.onItsWay.waitFor();
    assert.equal(await t.undelivered.count(), 0, 'O6 in flight: no Retry while the message is on its way');
    if (pinBeforeAnswer) await pinnedAnswer(t, pin.route, detailAt(at));
    await message.route.fulfill({ status: 503, json: stored });
    if (!pinBeforeAnswer) await pinnedAnswer(t, pin.route, detailAt(at));
    await t.settle();
    assert.equal(await t.rows(text).count(), 1, 'O6 in flight: the message stays shown');
    await (await t.issueRead()).fulfill({ json: detailAt(at, [undeliveredCopy(message.body)]) });
    await t.undelivered.waitFor();
    assert.equal(await t.onItsWay.count(), 0, 'O6 in flight: the ended send is not shown as on its way');
    assert.deepEqual(await stopWatching(), once, 'O6 in flight: the message is shown once from the click on');
    await t.tab.close();
  }
  // O6 accepted: the version moves, so the pin's older answer loses to the copy.
  {
    const t = await orderedTab(detailAt(at));
    const pin = await pinFirst(t);
    const text = 'Accepted while the pin was on its way';
    const { message, stopWatching } = await sendText(t, text);
    await message.route.fulfill({ json: detailAt(at + 1, [copy(message.body)]) });
    await t.shown(`Detail response version ${at + 1}`);
    await (await t.issueRead()).fulfill({ json: detailAt(at + 1, [copy(message.body)]) });
    await pin.route.fulfill({ json: pinnedBody(detailAt(at)) });
    await t.settle();
    await (await t.issueRead()).fulfill({ json: detailAt(at + 2, [copy(message.body)]) });
    await t.shown(`Detail response version ${at + 2}`);
    assert.deepEqual(await stopWatching(), once, 'O6 accepted: the message is shown once from the click on');
    await t.tab.close();
  }

  // O10: a read shows the copy while the message is on its way, and the send then gets no usable
  // answer (none, or a 504 without `stored`). The copy proves the message is stored: Send is
  // offered at once, with no Retry. Reads stay held, so no later read can release it.
  for (const answer of ['none', 504]) {
    const t = await orderedTab(detailAt(at));
    const text = `Copy shown, then ${answer === 'none' ? 'no answer' : 'a 504'}`;
    const { message, stopWatching } = await sendText(t, text);
    await (await t.issueRead()).fulfill({ json: detailAt(at + 1, [copy(message.body)]) });
    await t.shown(`Detail response version ${at + 1}`);
    if (answer === 'none') await message.route.abort('failed');
    else await message.route.fulfill({ status: 504, json: { error: 'Studio didn’t answer in time (504). Refresh to check whether the change went through.' } });
    await t.input.fill('The next message');
    await t.send.waitFor();
    await t.tab.waitForFunction(() => document.querySelector('.detail-pane form.chat-composer button[aria-label="Send message"]')?.disabled === false);
    assert.equal(await t.unconfirmed.count(), 0, `O10 (${answer}): no Retry for a message whose copy is shown`);
    assert.equal(await t.rows(text).count(), 1);
    assert.deepEqual(await stopWatching(), once, `O10 (${answer}): the message is shown once from the click on`);
    await t.tab.close();
  }
  // O10, the other order: no usable answer first (the message shows Retry), then the copy.
  {
    const t = await orderedTab(detailAt(at));
    const text = 'No answer first, then the copy';
    const { message, stopWatching } = await sendText(t, text);
    await message.route.abort('failed');
    await t.unconfirmed.waitFor();
    await (await t.issueRead()).fulfill({ json: detailAt(at + 1, [copy(message.body)]) });
    await t.unconfirmed.waitFor({ state: 'detached' });
    await t.input.fill('The next message');
    await t.tab.waitForFunction(() => document.querySelector('.detail-pane form.chat-composer button[aria-label="Send message"]')?.disabled === false);
    assert.deepEqual(await stopWatching(), once, 'O10 reversed: the message is shown once from the click on');
    await t.tab.close();
  }

  // O12: send, leave the discussion (for the list or for another thread), the send answers while
  // away, then come back. The detail shown on return is the one cached before the send; the read
  // made on return is held, so the gap until it answers is visible. The message shows once from
  // the moment the discussion is back on screen, through that read and after it.
  const other = { ...threadSnapshot({ ...waiting, version: at }), id: 'other-thread', title: 'Other thread' };
  fixture.setList([listRow, other]);
  for (const away of ['list', 'other thread']) {
    for (const answer of [200, 503]) {
      const t = await orderedTab(detailAt(at));
      await t.tab.route(url => url.pathname === `/api/v1/threads/${other.id}`, route => route.fulfill({ json: other }));
      const text = `Answered ${answer} while on the ${away}`;
      await t.input.fill(text);
      await t.input.press('Enter');
      const message = await t.command();
      if (away === 'list') {
        await t.leaveForList();
      } else {
        await t.tab.evaluate(id => { window.location.hash = `#thread=${id}`; }, other.id);
        await t.tab.waitForFunction(name => [...document.querySelectorAll('.detail-pane h1, .detail-pane h2')].some(heading => heading.textContent.trim() === name), other.title);
      }
      const storedCopy = answer === 200 ? copy(message.body) : undeliveredCopy(message.body);
      if (answer === 200) await message.route.fulfill({ json: detailAt(at + 1, [storedCopy]) });
      else await message.route.fulfill({ status: 503, json: stored });
      await t.tab.waitForFunction(() => !Object.keys(sessionStorage).some(key => key.includes(':operation:thread-message:')));
      await t.settle();
      // Counts the message's rows at every DOM change and frame while this discussion is on screen.
      await t.tab.evaluate(({ text, title }) => {
        const onScreen = () => [...document.querySelectorAll('.detail-pane h1, .detail-pane h2')].some(heading => heading.textContent.trim() === title);
        const count = () => [...document.querySelectorAll('.detail-pane .chat-message')].filter(row => row.textContent.includes(text)).length;
        const seen = window.__return = { frames: 0, min: Infinity, max: 0 };
        const record = () => {
          if (!onScreen()) return;
          seen.frames += 1;
          seen.min = Math.min(seen.min, count());
          seen.max = Math.max(seen.max, count());
        };
        window.__returnObserver = new MutationObserver(record);
        window.__returnObserver.observe(document.body, { subtree: true, childList: true, characterData: true });
        const frame = () => { record(); window.__returnFrame = requestAnimationFrame(frame); };
        frame();
      }, { text, title: discussionTitle });
      const opening = await t.reopen();
      await t.tab.waitForTimeout(300); // the read on return stays held: the cached detail is on screen
      const whileHeld = await t.tab.evaluate(() => ({ ...window.__return }));
      assert.ok(whileHeld.frames > 0, `O12 (${away}, ${answer}): the discussion is back on screen before its read answers`);
      assert.deepEqual([whileHeld.min, whileHeld.max], [1, 1], `O12 (${away}, ${answer}): the message shows once while the read on return is held`);
      await opening.fulfill({ json: detailAt(at + 2, [storedCopy]) });
      await t.shown(`Detail response version ${at + 2}`);
      await t.settle();
      const after = await t.tab.evaluate(() => {
        window.__returnObserver.disconnect();
        cancelAnimationFrame(window.__returnFrame);
        return window.__return;
      });
      assert.deepEqual([after.min, after.max], [1, 1], `O12 (${away}, ${answer}): the message shows once from the return on`);
      await t.tab.close();
    }
  }

  // A refusal shows in the composer's error slot, never as a toast. The slot is cleared at the next
  // Send click and set again by the next refusal (a new alert node, so it is announced again).
  const refusedWith = route => route.fulfill({ status: 400, json: { error: refusal } });
  const slot = t => t.form.locator('p.chat-composer-error[role="alert"]');
  {
    const t = await orderedTab(detailAt(at));
    const text = 'Refused twice in a row';
    await t.input.fill(text);
    for (const attempt of [1, 2]) {
      if (attempt === 2) await slot(t).evaluate(node => { node.dataset.earlier = 'true'; });
      await t.input.press('Enter');
      const message = await t.command();
      assert.equal(await slot(t).count(), 0, `Refusal ${attempt}: the slot is cleared at the click`);
      assert.equal(await t.rows(text).count(), 1, `Refusal ${attempt}: the bubble shows while the message is on its way`);
      await refusedWith(message.route);
      await slot(t).filter({ hasText: refusal }).waitFor();
      assert.equal(await linkedAlertText(t.input), refusal, `Refusal ${attempt}: the field is described by it`);
      assert.equal(await slot(t).getAttribute('data-earlier'), null, `Refusal ${attempt}: a new alert node`);
      assert.equal(await t.input.inputValue(), text, `Refusal ${attempt}: the text is back in the field`);
      assert.equal(await t.rows(text).count(), 0);
      await noToast(t.tab);
    }
    await t.input.press('End');
    await t.input.pressSequentially('!');
    assert.equal(await slot(t).count(), 1, 'Editing keeps the refusal readable');
    await t.tab.close();
  }
  // Refused while the person is on the thread list: on return the text is in the field and the
  // reason in the slot, before the read made on return answers; leaving and returning again keeps
  // both, until the next Send.
  {
    const t = await orderedTab(detailAt(at));
    const text = 'Refused while on the list';
    await t.input.fill(text);
    await t.input.press('Enter');
    const message = await t.command();
    await t.leaveForList();
    await refusedWith(message.route);
    await t.tab.waitForFunction(() => !Object.keys(sessionStorage).some(key => key.includes(':operation:thread-message:')));
    const opening = await t.reopen();
    await slot(t).filter({ hasText: refusal }).waitFor();
    assert.equal(await t.input.inputValue(), text, 'The refused text is back in the field on return');
    assert.equal(await linkedAlertText(t.input), refusal);
    await noToast(t.tab);
    await opening.fulfill({ json: detailAt(at) });
    await t.leaveForList();
    const again = await t.reopen();
    await again.fulfill({ json: detailAt(at) });
    await slot(t).filter({ hasText: refusal }).waitFor();
    assert.equal(await t.input.inputValue(), text, 'The refused text is still in the field on the second return');
    assert.equal(await linkedAlertText(t.input), refusal, 'The reason is still in the slot on the second return');
    await t.tab.close();
  }
  // With the Stop confirmation open, which a discussion opens from the thread header's menu: a
  // refusal puts the text and its reason back while the confirmation stays open (its menu button
  // stays with it); a stored answer shows its notice under the bubble. Neither toasts.
  for (const answer of ['refused', 'stored']) {
    const t = await orderedTab(detailAt(at, [], runningWork));
    const text = `Answered ${answer} while Stop was being confirmed`;
    await t.input.fill(text);
    await t.input.press('Enter');
    const message = await t.command();
    await t.threadActions.click();
    await t.tab.getByRole('menuitem', { name: 'Stop work', exact: true }).click();
    await t.confirmation.waitFor();
    assert.equal(await t.rows(text).count(), 1, 'The bubble shows under the open confirmation');
    if (answer === 'refused') {
      await refusedWith(message.route);
      await slot(t).filter({ hasText: refusal }).waitFor();
      assert.equal(await t.input.inputValue(), text);
      assert.equal(await linkedAlertText(t.input), refusal);
    } else {
      await message.route.fulfill({ status: 503, json: stored });
      await t.tab.locator('.detail-pane .message-undelivered[role="status"]').filter({ hasText: stored.error }).waitFor();
      assert.equal(await t.rows(text).count(), 1);
      assert.equal(await slot(t).count(), 0, 'A stored message puts nothing in the slot');
    }
    assert.equal(await t.confirmation.count(), 1, 'The confirmation stays open');
    // A refused message's text under the open confirmation: not the person's edit, so it stays open.
    if (answer === 'refused') await capture('stop-confirmation-open-typed', t.tab);
    assert.equal(await t.threadActions.count(), 1, 'The menu button stays while its confirmation is open');
    assert.equal(await t.stop.count(), 0, 'A discussion composer never turns into Stop');
    await noToast(t.tab);
    await t.tab.close();
  }
  // A mention that would pass 4,000 characters: the sentence shows in the slot, linked to the
  // field, and the next edit clears it.
  {
    const t = await orderedTab({ ...detailAt(at), members: [{ id: 'owner', name: 'Owner' }, { id: 'teammate', name: 'Teammate' }] });
    await t.input.fill(`${'a'.repeat(3995)} @Te`);
    await t.tab.getByRole('listbox', { name: 'Mention a person' }).waitFor();
    await t.input.press('Enter');
    const mentionError = 'The message is too long to add this mention. Shorten the message.';
    await slot(t).filter({ hasText: mentionError }).waitFor();
    assert.equal(await linkedAlertText(t.input), mentionError);
    await noToast(t.tab);
    await t.input.press('Backspace');
    await slot(t).waitFor({ state: 'detached' });
    await t.tab.close();
  }
  fixture.setList([listRow]);

  // Retry of a stored message Chief did not receive: an uncertain failure (503) says so at its
  // Retry row, with no toast, and the row and its Retry stay; the next Retry clears that sentence;
  // a definite failure (400) toasts under `thread:retry-delivery`; the next good Retry dismisses
  // that toast.
  {
    const waitingMessage = { operationId: 'stored-earlier', expectedVersion: at, payload: { text: 'Stored before Chief could take it' } };
    const t = await orderedTab(detailAt(at, [undeliveredCopy(waitingMessage)]));
    await t.undelivered.waitFor();
    const retryButton = t.undelivered.getByRole('button', { name: 'Retry', exact: true });
    const unavailable = 'Studio is temporarily unavailable (503). Try again in a few minutes.';
    await retryButton.click();
    await (await t.command()).route.fulfill({ status: 503, json: { error: unavailable } });
    await t.undelivered.filter({ hasText: unavailable }).waitFor();
    await noToast(t.tab, 'An uncertain Retry failure adds no toast');
    await t.tab.waitForFunction(() => !document.querySelector('.detail-pane .message-undelivered button')?.disabled); // Retry stays, usable, beside the sentence
    await capture('retry-uncertain', t.tab);
    const refusedRetry = 'The thread does not take this message. Change it and send it again.';
    await retryButton.click();
    assert.equal(await t.undelivered.filter({ hasText: unavailable }).count(), 0, 'The next Retry clears the uncertain sentence');
    await (await t.command()).route.fulfill({ status: 400, json: { error: refusedRetry } });
    const failedRetry = toastWith(t.tab, refusedRetry);
    await failedRetry.waitFor();
    assert.equal(await failedRetry.getAttribute('data-type'), 'error');
    await failedRetry.hover();
    await retryButton.click();
    await (await t.command()).route.fulfill({ json: detailAt(at + 1, [copy(waitingMessage)]) });
    await t.undelivered.waitFor({ state: 'detached' });
    await t.tab.waitForFunction(text => ![...document.querySelectorAll('li[data-sonner-toast][data-removed="false"]')].some(toast => toast.textContent.includes(text)), refusedRetry);
    await t.tab.close();
  }

  // A turn of the discussion's agent conversation that failed after it was accepted: one muted row in
  // the conversation, with a message on its way, never above the composer; the next turn clears
  // it. A failed read of that conversation shows nothing.
  {
    let streamed = [];
    let conversationStatus = 200;
    const t = await orderedTab(detailAt(at, [], {}, { conversationId: 'thread-agent' }));
    await t.tab.route(url => url.pathname.startsWith('/api/v1/conversations/thread-agent'), route => {
      if (route.request().url().includes('/stream')) return route.fulfill({ contentType: 'application/x-ndjson', body: streamed.map(event => JSON.stringify(event)).join('\n') + '\n' });
      return conversationStatus === 200
        ? route.fulfill({ json: { id: 'thread-agent', events: [], agentSessionId: 'thread-agent-session' } })
        : route.fulfill({ status: conversationStatus, json: { error: 'Studio is temporarily unavailable (503). Try again in a few minutes.' } });
    });
    const text = 'Sent while the turn fails';
    await t.input.fill(text);
    await t.input.press('Enter');
    const message = await t.command();
    const { coded: codedEvent, upstream } = JSON.parse(await readFile(new URL('./fixtures/failed-turns.json', import.meta.url), 'utf8'));
    const { sentences, earlierSentences } = JSON.parse(await readFile(new URL('../src/model-refusals.json', import.meta.url), 'utf8'));
    streamed = [
      { type: 'turn.started', meta: { id: 'turn-1-start' }, data: { turnId: 'turn-1' } },
      { type: 'turn.failed', meta: { id: 'turn-1-failed' }, data: { turnId: 'turn-1', code: 'MODEL_CALL_FAILED', message: upstream } },
    ];
    // No typed failure: a failed model call with its error id, and the agent's message (a
    // provider's upstream text) nowhere.
    const failedRows = t.tab.locator('.detail-pane .messages p.failed-turn[role="alert"]');
    const row = failedRows.filter({ hasText: 'A model call failed. The work before it stands. Send a message to continue. (Error turn-1-failed)' });
    await row.waitFor();
    assert.equal(await failedRows.count(), 1, 'One failed-turn row');
    assert.equal((await t.tab.locator('body').innerText()).includes('org-7f3a'), false, 'The upstream text is nowhere on the page');
    assert.equal(await t.rows(text).count(), 1, 'The bubble is on screen with the failed turn');
    assert.equal(await t.tab.locator('.detail-pane .conversation-composer [role="alert"]').count(), 0, 'Nothing above or in the composer');
    await capture('failed-turn', t.tab);
    conversationStatus = 503;
    await t.tab.waitForTimeout(3500); // one 3 s read of the conversation fails
    assert.equal(await t.tab.locator('.detail-pane [role="alert"]').filter({ hasText: 'temporarily unavailable' }).count(), 0, 'A failed read shows nothing');
    conversationStatus = 200;
    // A refusal Studio coded for the person: its sentence, from the same map Chief reads.
    const coded = sentences[codedEvent.data.details.personFacingReason];
    streamed = [...streamed,
      { type: 'turn.started', meta: { id: 'turn-2-start' }, data: { turnId: 'turn-2' } },
      { type: codedEvent.type, meta: { id: 'turn-2-failed' }, data: { turnId: 'turn-2', ...codedEvent.data, message: upstream } },
    ];
    await failedRows.filter({ hasText: coded }).waitFor();
    assert.equal(await failedRows.count(), 1, 'Still one failed-turn row');
    assert.equal((await t.tab.locator('body').innerText()).includes('org-7f3a'), false, 'The upstream text is nowhere on the page');
    await capture('failed-turn-coded', t.tab);
    // An agent from before agent-harness level 2 sends Studio's sentence as the message.
    streamed = [...streamed,
      { type: 'turn.started', meta: { id: 'turn-3-start' }, data: { turnId: 'turn-3' } },
      { type: 'turn.failed', meta: { id: 'turn-3-failed' }, data: { turnId: 'turn-3', code: 'MODEL_CALL_FAILED', message: earlierSentences[0] } },
    ];
    await failedRows.filter({ hasText: earlierSentences[0] }).waitFor();
    assert.equal(await failedRows.count(), 1, 'Still one failed-turn row');
    streamed = [...streamed, { type: 'turn.started', meta: { id: 'turn-4-start' }, data: { turnId: 'turn-4' } }];
    await failedRows.first().waitFor({ state: 'detached' });
    await message.route.fulfill({ json: detailAt(at + 1, [copy(message.body)]) });
    await t.tab.close();
  }

  // A refusal of the discussion's agent conversation (403, the thread itself still readable) replaces
  // that conversation's messages with the reason, outside the composer, and stops reading it.
  {
    const refusalText = 'You no longer have access to this conversation.';
    const reply = 'Agent reply before the refusal';
    let status = 200;
    let reads = 0;
    const t = await orderedTab(detailAt(at, [], {}, { conversationId: 'thread-agent' }));
    await t.tab.route(url => url.pathname.startsWith('/api/v1/conversations/thread-agent'), route => {
      reads++;
      if (status !== 200) return route.fulfill({ status, json: { error: refusalText } });
      if (route.request().url().includes('/stream')) return route.fulfill({ contentType: 'application/x-ndjson', body: JSON.stringify({ type: 'message.completed', meta: { id: 'agent-reply' }, data: { turnId: 'turn-1', message: reply } }) + '\n' });
      return route.fulfill({ json: { id: 'thread-agent', events: [], agentSessionId: 'thread-agent-session' } });
    });
    await t.tab.locator('.detail-pane .messages').getByText(reply, { exact: true }).waitFor();
    status = 403;
    await t.tab.locator('.detail-pane .messages [role="alert"]').filter({ hasText: refusalText }).waitFor();
    assert.equal(await t.tab.locator('.detail-pane .messages').getByText(reply, { exact: true }).count(), 0, 'The refused conversation’s messages are gone');
    assert.equal(await t.tab.locator('.detail-pane .conversation-composer [role="alert"]').count(), 0, 'Nothing in the composer');
    const readsAtRefusal = reads;
    await t.tab.waitForTimeout(3500); // longer than one 3 s read
    assert.equal(reads, readsAtRefusal, 'A refused conversation is not read again');
    await t.tab.close();
  }

  // Toasts over the docked composer sit above it by its measured height. At five widths, with a
  // one-line draft, a six-line draft, the error line from a real refusal, the attachment row, and
  // the Stop confirmation open, the gap from the lowest toast to the composer's form (or to the
  // open confirmation, the higher of the two) is never negative. A toast already showing moves with
  // the composer as it grows and shrinks, as the same element. A page with no docked composer
  // keeps sonner's own offsets: 24 px from the bottom, 16 px under 600 px.
  const longToast = 'The thread does not take this message. Change it and send it again before Chief starts the next step.';
  // The app's own `toast`, kept open so each state is measured under it.
  const showToast = t => t.tab.evaluate(async text => (await import('/src/components/ui/sonner.tsx')).toast.error(text, { id: 'geometry', duration: Infinity }), longToast);
  async function expectClear(t, state) {
    await t.settle();
    await t.tab.waitForFunction(() => !document.getAnimations().some(animation => animation.playState === 'running' && animation.effect?.target?.closest?.('[data-sonner-toaster], .confirm-popover')));
    await t.settle();
    const gap = await t.tab.evaluate(() => {
      const toasts = [...document.querySelectorAll('li[data-sonner-toast]:not([data-removed="true"])')].map(toast => toast.getBoundingClientRect().bottom);
      const covered = [document.querySelector('.detail-pane form.chat-composer'), document.querySelector('.confirm-popover')].filter(Boolean).map(element => element.getBoundingClientRect().top);
      return Math.min(...covered) - Math.max(...toasts);
    });
    // Toasts sit 8 px (sonner's gap) above the composer, or above the open confirmation once it has slid into place.
    assert.ok(gap >= 7.5, `${state}: the toast sits 8 px clear of the composer (gap ${gap} px)`);
  }
  for (const viewport of [{ width: 1440, height: 900 }, { width: 900, height: 900 }, { width: 600, height: 900 }, { width: 599, height: 900 }, { width: 390, height: 844 }]) {
    const at = `At ${viewport.width} px`;
    const t = await orderedTab(detailAt(50, [], { delegated: false }), { viewport });
    await showToast(t);
    const shown = toastWith(t.tab, longToast);
    await shown.evaluate(toast => { toast.dataset.geometry = 'first'; });
    await expectClear(t, `${at}, a one-line draft`);
    if (viewport.width === 1440 || viewport.width === 390) await capture(`toast-over-composer-${viewport.width}`, t.tab);
    await t.input.fill(['One', 'two', 'three', 'four', 'five', 'six'].join('\n'));
    await expectClear(t, `${at}, a six-line draft typed under the toast`);
    if (viewport.width === 390) await capture('toast-over-six-line-draft-390', t.tab);
    await t.input.fill('');
    await expectClear(t, `${at}, the draft emptied again`);
    assert.equal(await t.tab.locator('li[data-sonner-toast][data-geometry="first"]').count(), 1, `${at} the toast that moved is the same element`);
    await t.input.fill('Refused under the toast');
    await t.input.press('Enter');
    await refusedWith((await t.command()).route);
    await t.form.locator('p.chat-composer-error').waitFor();
    await expectClear(t, `${at}, the error line`);
    if (viewport.width === 1440 || viewport.width === 390) await capture(`toast-over-error-line-${viewport.width}`, t.tab);
    await t.form.locator('input[type="file"]').setInputFiles(filesNamed(['a.txt', 'b.txt', 'c.txt', 'd.txt']));
    await t.form.locator('.composer-attachment[data-status="ready"]').nth(3).waitFor();
    await expectClear(t, `${at}, the attachment row with the error line`);
    if (viewport.width === 390) await capture('toast-over-attachments-390', t.tab);
    if (viewport.width === 1440 || viewport.width === 390) {
      await t.leaveForList();
      await t.settle();
      const fromBottom = await t.tab.evaluate(() => Math.max(...[...document.querySelectorAll('li[data-sonner-toast]:not([data-removed="true"])')].map(toast => window.innerHeight - toast.getBoundingClientRect().bottom)));
      assert.equal(Math.round(fromBottom), viewport.width < 600 ? 16 : 24, `${at} the thread list keeps sonner’s own offset`);
    }
    await t.tab.close();
    // The composer's own Stop, and so its confirmation above the composer, is in the thread's own field.
    const s = await orderedTab(detailAt(50, [], runningWork), { viewport, own: true });
    await s.stop.click();
    await s.confirmation.waitFor();
    await showToast(s);
    await toastWith(s.tab, longToast).waitFor();
    await expectClear(s, `${at}, the Stop confirmation open`);
    if (viewport.width === 1440 || viewport.width === 390) await capture(`toast-over-stop-confirmation-${viewport.width}`, s.tab);
    await s.tab.close();
  }

  // A press does what the button was when it began, in the thread's own field, where the button
  // turns between Post and Stop. Down on Post, the field empties and the button becomes Stop, up:
  // no confirmation opens. The keyboard is unaffected. The other direction, a press that began on
  // Stop, is in `thread-composer-stop.browser.mjs`.
  {
    const t = await orderedTab(detailAt(at, [], runningWork), { own: true });
    await t.input.fill('Typed, then cleared while Post was held');
    const sendBox = await t.send.boundingBox();
    await t.tab.mouse.move(sendBox.x + sendBox.width / 2, sendBox.y + sendBox.height / 2);
    await t.tab.mouse.down();
    await t.input.fill('');
    await t.stop.waitFor();
    const before = await t.issued();
    await t.tab.mouse.up();
    await t.settle();
    assert.equal(await t.confirmation.count(), 0, 'A press that began on Post opens no stop confirmation');
    assert.equal(await t.issued(), before, 'A press that began on Post posts nothing once the field is empty');

    await t.stop.focus();
    await t.tab.keyboard.press('Enter');
    await t.confirmation.waitFor();
    await t.confirmation.getByRole('button', { name: 'Cancel', exact: true }).click();
    await t.confirmation.waitFor({ state: 'detached' });
    await t.input.fill('Posted from the keyboard');
    await t.send.focus();
    await t.tab.keyboard.press('Enter');
    assert.equal((await t.command()).body.action, 'comment', 'Enter on Post posts');
    await t.tab.close();
  }

  assert.deepEqual(errors, [], 'No page errors');
} finally {
  await browser?.close();
  await fixture.close();
}
