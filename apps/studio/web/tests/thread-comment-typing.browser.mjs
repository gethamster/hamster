import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { expiredDraftKey } from '../src/session-expiry.mjs';
import { createActivityFixture, evidenceThemes, settle, threadId, threadSnapshot, until } from './thread-activity-fixture.mjs';
import { linkedAlertText, noToast } from './toasts.mjs';

// The thread's own field stays open while a comment is posted. What the person types or adds in that
// time is their next comment: the answer takes away only what was posted, and a refusal keeps both.
//
// With `--evidence-dir=<dir>` the first check writes `comment-answered-light.png` and `-dark.png` before
// it asserts anything. The picture from before the repair is the same run with `STUDIO_WEB_ROOT` set to
// the web folder of a checkout without it: that run writes the pictures and then fails.
const fixture = await createActivityFixture();
let browser;
let version = 0;
const errors = [];
const posted = [];
const waiting = { kind: 'waiting', reason: 'ready', state: 'waiting', stage: 'Waiting for a message', progress: '' };
/** A thread read that shows every comment posted so far. */
const snapshot = () => {
  const next = threadSnapshot({ ...waiting, version: ++version });
  return { ...next, messages: [...next.messages, ...posted] };
};
/** The answer to a posted comment: the thread with that comment in it. */
const accepted = sent => {
  posted.push({
    id: `stored-${sent.operationId}`, authorId: 'owner', author: 'Owner', text: sent.payload.text,
    at: '2026-11-12T12:00:30.000Z', operationId: sent.operationId,
  });
  return snapshot();
};

try {
  browser = await chromium.launch({
    ...(process.env.CHROME_EXECUTABLE ? { executablePath: process.env.CHROME_EXECUTABLE }
      : process.platform === 'darwin' ? { executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' } : {}),
    headless: true,
  });
  const page = await browser.newPage({ viewport: { width: 1440, height: 1000 } });
  page.setDefaultTimeout(12000);
  page.on('pageerror', error => errors.push(error.message));

  // Images go up as thread media: the item is made first, then its bytes go to its upload link.
  const made = new Map();
  let uploadsHeld = null;
  await page.route(url => url.pathname.startsWith('/api/v1/media'), async route => {
    const request = route.request();
    const [, , , , id, step] = new URL(request.url()).pathname.split('/');
    if (request.method() === 'POST') {
      const { mediaType, size, caption } = request.postDataJSON();
      const media = { id: `media-${caption}`, mediaType, size, caption };
      made.set(media.id, media);
      return route.fulfill({ json: { media, uploadUrl: `/api/v1/media/${media.id}/upload`, expiresAt: '2030-01-01T00:00:00.000Z' } });
    }
    if (step === 'upload') {
      await uploadsHeld?.promise;
      return route.fulfill({ json: { media: made.get(id) } });
    }
    const colour = id.includes('next') ? 'seagreen' : 'steelblue';
    return route.fulfill({
      contentType: 'image/svg+xml',
      body: `<svg xmlns="http://www.w3.org/2000/svg" width="160" height="120"><rect width="160" height="120" fill="${colour}"/></svg>`,
    });
  });

  const form = page.locator('.detail-pane form.chat-composer');
  const field = page.getByRole('combobox', { name: 'Comment on the thread' });
  const postButton = form.getByRole('button', { name: 'Post comment', exact: true });
  const posting = form.getByRole('button', { name: 'Posting…', exact: true });
  const composerError = form.locator('p.chat-composer-error[role="alert"]');
  const chip = (name, status = 'ready') => form.locator(`.composer-attachment[data-status="${status}"][title="${name}"]`);
  const chips = () => form.locator('.composer-attachment').evaluateAll(items => items.map(item => item.title));
  const choose = name => form.locator('input[type="file"]').setInputFiles({ name, mimeType: 'image/png', buffer: Buffer.from(name) });
  async function addImage(name) {
    await choose(name);
    await chip(name).waitFor();
  }
  /** Types on a new line under what the field already holds, as a person does. */
  async function typeBelow(text) {
    await field.press('Shift+Enter');
    await field.pressSequentially(text);
  }
  /** Presses Enter and resolves to the payload of the one comment that posts. */
  async function post(message) {
    const before = fixture.commands.length;
    await field.press('Enter');
    await until(() => fixture.commands.length === before + 1, message);
    assert.equal(fixture.commands[before].action, 'comment', message);
    return fixture.commands[before].payload;
  }
  /** Posts what the field holds and leaves the comment on its way. */
  async function postHeld(message, options = {}) {
    fixture.command(options.status ? snapshot() : accepted, { hold: true, ...options });
    const payload = await post(message);
    await posting.waitFor();
    return payload;
  }
  /** Answers the comment on its way and waits until the field can post again. */
  async function answer() {
    fixture.releaseCommands();
    await postButton.waitFor();
    await settle(page);
  }

  fixture.set(snapshot());
  await page.goto(`${fixture.base}#thread=${threadId}`);
  await field.waitFor();

  // A second comment and an image, added under the first while that is on its way.
  await addImage('posted.png');
  await field.fill('Use blue for the chart');
  assert.deepEqual(await postHeld('The first comment is posted'), { text: 'Use blue for the chart', mediaIds: ['media-posted.png'] });
  await typeBelow('Make the totals bold');
  await addImage('next.png');
  await field.press('Enter');
  await settle(page);
  assert.equal(fixture.commands.length, 1, 'Enter posts nothing more while the first comment is on its way');
  await answer();
  await evidenceThemes(page, 'comment-answered', { fullPage: false });
  assert.equal(await field.inputValue(), 'Make the totals bold', 'Only the posted text leaves the field');
  assert.deepEqual(await chips(), ['next.png'], 'Only the posted image leaves the composer');
  fixture.command(accepted);
  assert.deepEqual(await post('The second comment is posted after the answer'), { text: 'Make the totals bold', mediaIds: ['media-next.png'] });
  await page.waitForFunction(() => document.querySelector('.detail-pane form.chat-composer textarea')?.value === '');
  await postButton.waitFor();
  assert.deepEqual(await chips(), [], 'The second comment takes its image with it');

  // The person clears the posted text and types another, and an image is still uploading at the answer.
  await field.fill('Round the totals');
  await postHeld('The comment is posted');
  await field.fill('');
  await field.pressSequentially('Show the currency');
  uploadsHeld = Promise.withResolvers();
  await choose('slow-next.png');
  await chip('slow-next.png', 'uploading').waitFor();
  await answer();
  assert.equal(await field.inputValue(), 'Show the currency', 'Text typed in place of the posted one stays');
  assert.deepEqual(await chips(), ['slow-next.png'], 'An image still uploading stays');
  uploadsHeld.resolve();
  uploadsHeld = null;
  await chip('slow-next.png').waitFor();
  fixture.command(accepted);
  assert.deepEqual(await post('The typed comment is posted with its image'), { text: 'Show the currency', mediaIds: ['media-slow-next.png'] });
  await page.waitForFunction(() => document.querySelector('.detail-pane form.chat-composer textarea')?.value === '');
  await postButton.waitFor();

  // Refused with more typed below it: both texts and the image stay as they are, once.
  const refusal = 'The comment is longer than this thread accepts. Shorten it.';
  await addImage('kept.png');
  await field.fill('Sort by date');
  await postHeld('The comment is posted', { status: 400, error: { error: refusal } });
  await typeBelow('Then by name');
  await answer();
  await composerError.filter({ hasText: refusal }).waitFor();
  assert.ok((await linkedAlertText(field)).includes(refusal), 'The field is described by the refusal');
  assert.equal(await field.inputValue(), 'Sort by date\nThen by name', 'The refused text and the text typed after it both stay');
  assert.deepEqual(await chips(), ['kept.png'], 'The refused image stays, once');
  await noToast(page, 'A refused comment shows no toast');
  await form.getByRole('button', { name: 'Remove kept.png', exact: true }).click();

  // Refused after the person cleared it and began another: the refused comment comes back above it.
  await addImage('rows.png');
  await field.fill('Hide empty rows');
  await postHeld('The comment is posted', { status: 400, error: { error: refusal } });
  await form.getByRole('button', { name: 'Remove rows.png', exact: true }).click();
  await field.fill('');
  await field.pressSequentially('Keep the header row');
  await addImage('header.png');
  await answer();
  await composerError.filter({ hasText: refusal }).waitFor();
  assert.equal(await field.inputValue(), 'Hide empty rows\n\nKeep the header row', 'The refused text comes back, apart from the new one');
  assert.deepEqual((await chips()).toSorted(), ['header.png', 'rows.png'], 'The refused image comes back next to the new one');
  await form.getByRole('button', { name: 'Remove rows.png', exact: true }).click();
  await form.getByRole('button', { name: 'Remove header.png', exact: true }).click();

  // The session ended while the comment was on its way: the sign-in keeps both texts, each once.
  await field.fill('Freeze the first column');
  await postHeld('The comment is posted', { status: 401, error: { error: 'Sign in again.' } });
  await typeBelow('And the first row');
  fixture.releaseCommands();
  const kept = await page.waitForFunction(key => sessionStorage.getItem(key), expiredDraftKey('owner', threadId));
  assert.equal(await kept.jsonValue(), 'Freeze the first column\nAnd the first row', 'Both texts wait for the sign-in, each once');

  assert.deepEqual(errors, [], 'No page errors');
  console.log('PASS what is typed or added while a comment is posted stays, whether the comment is accepted or refused.');
} finally {
  await browser?.close();
  await fixture.close();
}
