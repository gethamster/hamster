import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { activeLabel, createActivityFixture, evidenceDirectory, evidenceThemes, settle as settleFrames, staleSuffix, threadId, threadSnapshot, until } from './thread-activity-fixture.mjs';
import { toastGone, toastWith } from './toasts.mjs';
import { THREAD_WORDS } from '../src/mcp-apps-cards.mjs';

const warning = 'Stop this work? Its delivery sandbox takes no more messages and is deleted, and unpushed changes are lost.';
const fixture = await createActivityFixture();
let browser;
let version = 0;
const errors = [];
const snapshot = options => threadSnapshot({ version: ++version, ...options });

try {
  browser = await chromium.launch({
    ...(process.env.CHROME_EXECUTABLE ? { executablePath: process.env.CHROME_EXECUTABLE }
      : process.platform === 'darwin' ? { executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' } : {}),
    headless: true,
  });
  const page = await browser.newPage({ viewport: { width: 1440, height: 1100 } });
  // Counts thread commands the page sends, in the page, so a test can assert none left without waiting.
  await page.addInitScript(() => {
    window.__threadCommands = 0;
    const send = window.fetch;
    window.fetch = function (input, init) {
      const url = typeof input === 'string' ? input : input.url;
      if (/\/api\/v1\/threads\/[^/]+\/commands$/.test(new URL(url, location.href).pathname) && (init?.method || 'GET').toUpperCase() === 'POST') window.__threadCommands += 1;
      return send.apply(this, arguments);
    };
  });
  const sentCommands = () => page.evaluate(() => window.__threadCommands);
  page.setDefaultTimeout(12000);
  page.on('pageerror', error => errors.push(error.message));
  const form = page.locator('.detail-pane form.chat-composer');
  // The thread's own field posts comments; a discussion's or a document's sends to Chief.
  const input = page.getByRole('combobox', { name: 'Comment on the thread' });
  const chiefInput = page.getByRole('combobox', { name: 'Message the thread' });
  const stop = form.getByRole('button', { name: 'Stop work', exact: true });
  const send = form.getByRole('button', { name: 'Post comment', exact: true });
  const posting = form.getByRole('button', { name: 'Posting…', exact: true });
  const chiefSend = form.getByRole('button', { name: 'Send message', exact: true });
  const confirmation = page.getByRole('dialog', { name: 'Stop work', exact: true });
  const cancel = confirmation.getByRole('button', { name: 'Cancel', exact: true });
  // The thread's own field: a comment guides a running or queued build of a member who may steer it.
  const toBuild = { placeholder: 'Comment to guide the build', description: 'Comments guide the running build. Mention a teammate to speak to them only.' };
  const toTeam = { placeholder: 'Leave a comment', description: '' };
  // A discussion's field: it names Chief while the work is blocked or ended; other work keeps the field's own text.
  const toChief = { placeholder: 'Message Chief…', description: THREAD_WORDS.askHelp };
  const toThread = { placeholder: 'Message the thread…', description: '' };
  const composerGuide = (composer = input) => composer.evaluate(field => ({
    placeholder: field.placeholder,
    description: (field.getAttribute('aria-describedby') ?? '').split(' ').filter(Boolean)
      .map(id => document.getElementById(id)?.textContent.trim()).join(' '),
  }));
  const settle = () => settleFrames(page);
  async function mount(options = {}) {
    fixture.set(snapshot(options));
    await page.goto('about:blank');
    await page.goto(`${fixture.base}#thread=${threadId}`);
    await page.getByText('Thread detail loaded', { exact: true }).first().waitFor();
    await input.waitFor();
  }
  async function refresh(options) {
    const next = snapshot(options);
    fixture.set(next);
    await page.locator('.detail-pane').getByText(next.messages.at(-1).text, { exact: true }).waitFor();
    return next;
  }
  /** Light and dark full-page screenshots of `state`, only when evidence was asked for. */
  const capture = state => evidenceThemes(page, state);
  async function noCommandsDuring(action) {
    const before = await sentCommands();
    await action();
    await settle();
    assert.equal(await sentCommands(), before, 'Editing/cancelling dispatches neither message nor stop');
  }
  async function expectStop() {
    await stop.waitFor();
    assert.equal(await stop.getAttribute('type'), 'button');
    assert.equal(await stop.getAttribute('title'), 'Stop work');
    assert.equal(await stop.isEnabled(), true);
    assert.equal(await send.count(), 0);
    assert.equal(await page.getByRole('button', { name: 'Stop work…', exact: true }).count(), 0);
    assert.equal(await stop.getAttribute('aria-haspopup'), 'dialog');
  }
  async function expectConfirmationAboveComposer() {
    await confirmation.waitFor();
    assert.ok((await confirmation.textContent()).includes(warning), 'Confirmation warning is verbatim');
    assert.equal(await stop.getAttribute('aria-expanded'), 'true');
    assert.equal(await cancel.evaluate(button => button === document.activeElement), true, 'Cancel takes focus, so a stray Enter never stops');
    assert.equal(await confirmation.evaluate(popup => popup.closest('.detail-pane, form')), null, 'The confirmation is a popover, not content under or inside the composer');
    assert.equal(await confirmation.evaluate(popup => popup.classList.contains('overlay-surface')), true, 'The confirmation uses the shared overlay surface');
    const [popup, field, button] = await Promise.all([confirmation.boundingBox(), input.boundingBox(), stop.boundingBox()]);
    assert.ok(popup.y + popup.height <= button.y, 'The confirmation opens upward from the stop button');
    assert.ok(popup.y + popup.height <= field.y, 'The confirmation never covers the draft');
    assert.ok(popup.width <= 320, 'The confirmation is no wider than the other popovers');
  }
  async function expectConfirmationClosed(message) {
    await confirmation.waitFor({ state: 'detached' });
    assert.equal(await stop.getAttribute('aria-expanded'), 'false', message);
  }
  async function expectFocusReturned(message) {
    // The popover returns focus once its popup has unmounted.
    await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Stop work', null, { timeout: 2000 })
      .catch(async () => assert.fail(`${message}; focus is on ${await page.evaluate(() => document.activeElement?.outerHTML.slice(0, 120))}`));
  }

  await mount();
  assert.equal(await stop.count(), 1, 'Composer exposes Stop work on running work');
  assert.equal(await page.getByRole('button', { name: 'Stop work…', exact: true }).count(), 0, 'Summary has no separate Stop work… pill');
  await expectStop();
  assert.deepEqual(await composerGuide(), toBuild, 'Running work: a comment guides the build');
  assert.equal(await page.locator('.detail-pane [data-thread-activity]').count(), 1, 'The work status line is shown once');
  assert.equal(await page.locator('.detail-pane .conversation-composer > [data-thread-activity="conversation"]').count(), 1, 'The status line sits above the composer');
  assert.equal(await page.locator('[data-thread-activity="summary"]').count(), 0, 'The artifacts list does not repeat the status line');
  assert.deepEqual(await stop.evaluate(button => {
    const style = getComputedStyle(button);
    return {
      property: style.transitionProperty.split(',')[0].trim(),
      duration: style.transitionDuration.split(',')[0].trim(),
      easing: style.transitionTimingFunction.split(',')[0].trim(),
    };
  }), { property: 'transform', duration: '0.1s', easing: 'ease-out' }, 'Pointer feedback matches Studio Motion defaults');
  await capture('running');
  const originalButton = await stop.elementHandle();
  const originalGeometry = await stop.boundingBox();
  assert.equal(originalGeometry.width, 32, 'The submit button is 32px');
  assert.equal(originalGeometry.height, 32);
  assert.equal(await stop.locator('svg').count(), 1, 'Immediate single-icon swap, not a layered crossfade');
  assert.deepEqual(await stop.locator('svg').evaluate(icon => {
    const style = getComputedStyle(icon);
    return [style.width, style.height];
  }), ['14px', '14px'], 'Stop glyph is computed 14px, not overridden by generic submit SVG CSS');
  assert.equal(await stop.getAttribute('aria-pressed'), null);
  assert.equal(await stop.getAttribute('aria-busy'), null);

  const menuTrigger = page.getByRole('button', { name: 'Thread actions', exact: true });
  const menuStop = page.getByRole('menuitem', { name: 'Stop work', exact: true });
  async function openHeaderStop() {
    await menuTrigger.click();
    await menuStop.click();
    await confirmation.waitFor();
  }
  const sendPath = async (text, message, response = {}) => {
    fixture.command(snapshot(response));
    const before = fixture.commands.length;
    await input.fill(text);
    await send.waitFor();
    assert.equal(await stop.count(), 0, `${message}: a typed draft shows Post`);
    await input.press('Enter');
    await until(() => fixture.commands.length === before + 1, `${message}: Enter with text posts`);
    assert.equal(fixture.commands.at(-1).action, 'comment', `${message}: the thread's own field posts a comment`);
    assert.deepEqual(fixture.commands.at(-1).payload, { text, mediaIds: [] });
    await page.waitForFunction(() => document.querySelector('.detail-pane form.chat-composer textarea')?.value === '');
  };

  // Moving with a typed draft: the same button is Post, and the text is posted as a comment.
  const barHeight = () => form.locator('.chat-composer-bar').evaluate(bar => bar.getBoundingClientRect().height);
  const emptyHeight = await barHeight();
  await input.fill('Steer the agent');
  await send.waitFor();
  assert.equal(await stop.count(), 0, 'Moving work with a typed draft shows Post');
  assert.equal(await originalButton.evaluate(button => button === document.querySelector('.detail-pane form.chat-composer button[aria-label="Post comment"]')), true, 'The same button turns into Post');
  assert.equal(await barHeight(), emptyHeight, 'An empty composer is as tall as one with one line of text');
  await capture('moving-draft');
  await input.fill('');
  await expectStop();
  assert.equal(await barHeight(), emptyHeight, 'Emptying the draft returns the one-line height');
  await sendPath('Steer the agent', 'Moving work');
  await expectStop();

  // Enter with an empty draft does nothing and never stops; a blank line keeps Stop.
  await noCommandsDuring(async () => {
    await input.press('Enter');
    assert.equal(await input.inputValue(), '');
    assert.equal(await confirmation.count(), 0, 'Enter does not open destructive confirmation');
    await input.press('Shift+Enter');
    assert.equal(await input.inputValue(), '\n', 'Shift+Enter remains a newline');
    await form.evaluate(element => element.requestSubmit());
  });
  // Back to a truly empty, one-line field: the captures below show the empty composer.
  await input.fill('');
  await expectStop();
  await stop.hover();
  await capture('interaction-transition');
  await page.mouse.move(0, 0);
  await stop.click();
  await expectConfirmationAboveComposer();
  await capture('confirmation');
  // Pressing the stop button again, the anchor, keeps the confirmation open.
  await stop.click();
  await settle();
  assert.equal(await confirmation.count(), 1, 'Pressing stop again does not close and reopen the confirmation');
  await noCommandsDuring(() => cancel.click());
  await expectConfirmationClosed('Cancel closes the confirmation');
  await expectFocusReturned('Cancel returns focus to the stop button');
  assert.equal(await input.inputValue(), '', 'Cancel preserves draft');
  await noCommandsDuring(async () => {
    await stop.click();
    await expectConfirmationAboveComposer();
    await page.keyboard.press('Escape');
    await expectConfirmationClosed('Escape closes the confirmation');
    await expectFocusReturned('Escape returns focus to the stop button');
    await stop.click();
    await confirmation.waitFor();
    await page.locator('.detail-pane .messages').click({ position: { x: 40, y: 4 } });
    await expectConfirmationClosed('An outside click closes the confirmation');
  });
  assert.equal(await input.inputValue(), '', 'Escape and outside click preserve draft');

  // A person's edit closes an open confirmation: from the first typed character the button is Post,
  // focus stays in the draft, and nothing is posted or stopped by the closing. Enter then posts once.
  async function intoDraftFromConfirmation() {
    await stop.click();
    await expectConfirmationAboveComposer();
    for (let presses = 0; presses < 6 && !await input.evaluate(field => field === document.activeElement); presses += 1) await page.keyboard.press('Shift+Tab');
    assert.equal(await input.evaluate(field => field === document.activeElement), true, 'Shift+Tab from the confirmation reaches the draft');
  }
  await intoDraftFromConfirmation();
  await noCommandsDuring(() => page.keyboard.type('K'));
  await confirmation.waitFor({ state: 'detached' }); // The first typed character closes the confirmation
  await send.waitFor();
  assert.equal(await stop.count(), 0, 'With the confirmation closed by typing, the button is Post');
  assert.equal(await input.evaluate(field => field === document.activeElement), true, 'Focus stays in the draft');
  await capture('confirmation-closed-by-typing');
  await page.keyboard.type('eep this draft');
  assert.equal(await input.inputValue(), 'Keep this draft');
  fixture.command(snapshot());
  const beforeTypedSend = fixture.commands.length;
  await input.press('Enter');
  await until(() => fixture.commands.length === beforeTypedSend + 1, 'Enter posts the typed draft');
  assert.equal(fixture.commands.at(-1).action, 'comment');
  assert.deepEqual(fixture.commands.at(-1).payload, { text: 'Keep this draft', mediaIds: [] });
  await settle();
  assert.equal(fixture.commands.length, beforeTypedSend + 1, 'The text is posted once');
  assert.equal(fixture.commands.filter(command => command.action === 'stop').length, 0, 'No stop was sent');
  await page.waitForFunction(() => document.querySelector('.detail-pane form.chat-composer textarea')?.value === '');
  await expectStop();

  // Emptying the draft again does not reopen the confirmation: Stop is simply offered, as for any empty draft.
  await intoDraftFromConfirmation();
  await page.keyboard.type('x');
  await confirmation.waitFor({ state: 'detached' }); // Typing closes it
  await noCommandsDuring(() => page.keyboard.press('Backspace'));
  await expectStop();
  assert.equal(await confirmation.count(), 0, 'Emptying the draft does not reopen the confirmation');

  // With a comment already in flight: its text stays in the field and the button reads Posting…,
  // not Stop. Once the person empties the field Stop is offered; typing closes its confirmation,
  // the button reads Posting… again, and Enter does nothing until the comment is answered.
  fixture.command(snapshot(), { hold: true });
  const beforeHeld = fixture.commands.length;
  await input.fill('Already on its way');
  await input.press('Enter');
  await until(() => fixture.commands.length === beforeHeld + 1, 'The comment is on its way');
  await posting.waitFor();
  assert.equal(await posting.isDisabled(), true, 'The button waits while the comment is on its way');
  assert.equal(await stop.count(), 0, 'No Stop while the field holds the comment');
  assert.equal(await input.inputValue(), 'Already on its way', 'The text stays until the answer');
  await noCommandsDuring(() => input.press('Enter'));
  await input.fill('');
  await expectStop();
  await intoDraftFromConfirmation();
  await page.keyboard.type('A second thought');
  await confirmation.waitFor({ state: 'detached' }); // Typing closes the confirmation while a comment is in flight
  await posting.waitFor();
  await noCommandsDuring(() => input.press('Enter'));
  assert.equal(await input.inputValue(), 'A second thought', 'Enter waits while the comment is on its way');
  fixture.releaseCommands();
  await posting.waitFor({ state: 'detached' });
  await input.fill('');
  await expectStop();
  await sendPath('A second comment', 'Once the first is answered');
  assert.equal(fixture.commands.filter(command => command.action === 'stop').length, 0, 'No stop was sent');

  // The confirmation closes between pointer down and pointer up: a press that began on Stop sends
  // nothing, and the closing itself stops nothing.
  await intoDraftFromConfirmation();
  const stopBox = await stop.boundingBox();
  await page.mouse.move(stopBox.x + stopBox.width / 2, stopBox.y + stopBox.height / 2);
  await page.mouse.down();
  await page.keyboard.type('Typed while Stop was held');
  await confirmation.waitFor({ state: 'detached' }); // Typing closes it while the pointer is down
  await send.waitFor();
  await noCommandsDuring(() => page.mouse.up());
  assert.equal(await input.inputValue(), 'Typed while Stop was held', 'The press that began on Stop sent nothing');
  assert.equal(await confirmation.count(), 0);
  await input.fill('');
  await expectStop();

  // Stale activity is not moving: Post returns, and the still-stoppable work keeps its stop in the header menu.
  fixture.fail(503);
  await page.getByText(new RegExp(staleSuffix.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'))).first().waitFor();
  await send.waitFor();
  assert.equal(await stop.count(), 0, 'Work that is not moving has no composer stop');
  await menuTrigger.waitFor();
  fixture.set(snapshot());
  await expectStop();
  assert.equal(await menuTrigger.count(), 0, 'Moving work shows no header menu: its stop is the composer button');

  // An image is a comment too: it shows Post; removing it brings Stop back.
  let uploadRoute;
  await page.route('**/api/v1/media', route => { uploadRoute = route; });
  await input.fill('');
  await form.locator('input[type="file"]').setInputFiles({ name: 'pending.png', mimeType: 'image/png', buffer: Buffer.from('pending upload') });
  await until(() => Boolean(uploadRoute), 'The real image upload is held');
  await page.locator('.composer-attachment[data-status="uploading"]').waitFor();
  await send.waitFor();
  assert.equal(await stop.count(), 0, 'An uploading image shows Post');
  assert.equal(await send.isDisabled(), true, 'Post waits for the upload');
  await uploadRoute.fulfill({ status: 400, contentType: 'application/json', body: JSON.stringify({ error: 'Fixture upload rejected' }) });
  await page.locator('.composer-attachment[data-status="error"]').waitFor();
  await form.getByRole('button', { name: /Remove pending.png/ }).click();
  await expectStop();
  await page.unroute('**/api/v1/media');

  // Another kind of file (dropped or pasted, past the picker's types) is not posted: the field says why and keeps it.
  await form.locator('input[type="file"]').setInputFiles({ name: 'notes.md', mimeType: 'text/markdown', buffer: Buffer.from('notes') });
  await page.locator('.composer-attachment[data-status="ready"]').filter({ hasText: 'notes.md' }).waitFor();
  await input.fill('See the notes');
  await noCommandsDuring(() => input.press('Enter'));
  await form.locator('p.chat-composer-error[role="alert"]').filter({ hasText: 'A comment shows images and short videos. Remove the other files.' }).waitFor();
  assert.equal(await input.inputValue(), 'See the notes', 'The text stays in the field');
  await form.getByRole('button', { name: /Remove notes.md/ }).click();
  await sendPath('See the notes', 'Without the file');
  assert.equal(await form.locator('p.chat-composer-error').count(), 0, 'The posted comment clears the reason');
  await expectStop();

  await page.emulateMedia({ reducedMotion: 'reduce' });
  await stop.hover();
  await settle();
  const motion = await stop.evaluate(button => [button, ...button.querySelectorAll('*')].map(element => {
    const style = getComputedStyle(element);
    return { animation: style.animationName, animationDuration: style.animationDuration, transitionDuration: style.transitionDuration, transform: style.transform, scale: style.scale };
  }));
  for (const style of motion) {
    assert.ok(style.animation === 'none' || style.animationDuration.split(',').every(value => parseFloat(value) === 0), 'Reduced motion removes animation');
    assert.ok(style.transitionDuration.split(',').every(value => parseFloat(value) === 0), 'Reduced motion removes transitions');
  }
  assert.ok(['none', 'matrix(1, 0, 0, 1, 0, 0)'].includes(motion[0].transform), 'Reduced motion removes hover transform');
  assert.ok(['none', '1'].includes(motion[0].scale), 'Reduced motion removes hover scale');
  await page.mouse.move(0, 0);
  await page.emulateMedia({ reducedMotion: 'no-preference' });

  // The composer stop reaches the real durable command.
  await stop.click();
  const stopped = snapshot({ kind: 'terminal', reason: 'stopped', state: 'stopped', stage: 'Execution stopped', progress: '' });
  fixture.command(stopped, { hold: true });
  const beforeComposerStop = fixture.commands.length;
  await confirmation.getByRole('button', { name: 'Stop work', exact: true }).click();
  await until(() => fixture.commands.length === beforeComposerStop + 1, 'The composer stop reaches the actual API');
  assert.equal(fixture.commands.at(-1).action, 'stop');
  fixture.releaseCommands();
  await send.waitFor();
  await confirmation.waitFor({ state: 'detached' });
  assert.equal(await menuTrigger.count(), 0, 'Stopped work has no header menu');
  assert.deepEqual(await composerGuide(), toTeam, 'Stopped work: a comment guides no build');
  assert.deepEqual(await send.evaluate(button => {
    const style = getComputedStyle(button);
    return [style.transitionProperty.split(',')[0].trim(), style.transitionDuration.split(',')[0].trim()];
  }), ['transform', '0.1s'], 'Send shares the stop state pointer feedback, as in Studio');
  await page.mouse.move(0, 0);
  // Let the 100ms pointer scale end before measuring.
  await settle();
  await send.evaluate(button => Promise.all(button.getAnimations().map(animation => animation.finished.catch(() => {}))));
  const sendGeometry = await send.boundingBox();
  assert.equal(sendGeometry.width, originalGeometry.width, 'Send retains the same 32px width');
  assert.equal(sendGeometry.height, originalGeometry.height, 'Send retains the same 32px height');
  assert.deepEqual(await send.locator('svg').evaluate(icon => {
    const style = getComputedStyle(icon);
    return [style.width, style.height];
  }), ['16px', '16px'], 'Send retains the computed 16px ArrowUp');
  assert.equal(await input.inputValue(), '', 'Stopping leaves the (empty) draft untouched');
  await capture('stopped');
  await sendPath('Message after stop', 'Stopped work');

  // Only moving work offers the composer stop; failed, waiting and queued work take a comment
  // and keep their stop in the header menu. A new execution: the stopped one stays terminal whatever a later response says.
  const cases = [
    ['running', 'active'], ['queued', 'queued'], ['waiting', 'waiting'], ['failed', 'terminal'],
    ['completed', 'terminal'], ['stopped', 'terminal'], ['', 'active'],
  ];
  for (const [state, kind] of cases) {
    await refresh({ generation: 2, state, kind, reason: state || 'running' });
    if (state === 'running') {
      await expectStop();
      assert.equal(await menuTrigger.count(), 0, 'Moving work shows no header menu');
      assert.deepEqual(await composerGuide(), toBuild, 'Running work again: a comment guides the build');
      continue;
    }
    await send.waitFor();
    assert.equal(await stop.count(), 0, `${state || 'empty'} work has no composer stop`);
    assert.equal(await send.isEnabled(), false, 'Empty send draft remains disabled');
    assert.deepEqual(await composerGuide(), state === 'queued' ? toBuild : toTeam, `${state || 'empty'} work: the field says whether a comment guides a build`);
    const stoppable = ['queued', 'waiting', 'failed'].includes(state);
    assert.equal(await menuTrigger.count(), stoppable ? 1 : 0, `${state || 'empty'}: header menu only for stoppable work that is not moving`);
    if (state === 'completed') await capture('idle');
    if (state === 'waiting' || state === 'failed') {
      await capture(state);
      await sendPath(`Comment on ${state} work`, `${state} work`, { generation: 2, state, kind, reason: state });
    }
    if (!stoppable) continue;
    await menuTrigger.click();
    await menuStop.waitFor();
    // The same `text-destructive` token as ConfirmInline's destructive confirm button.
    const [itemColor, destructiveColor] = await menuStop.evaluate(item => {
      const probe = document.createElement('span'); probe.className = 'text-destructive'; document.body.append(probe);
      const color = getComputedStyle(probe).color; probe.remove();
      return [getComputedStyle(item).color, color];
    });
    assert.equal(itemColor, destructiveColor, `Stop work is in the destructive text color (${itemColor})`);
    if (state === 'failed') await capture('header-menu-open');
    await page.keyboard.press('Escape');
    await menuStop.waitFor({ state: 'detached' });
    await openHeaderStop();
    assert.ok((await confirmation.textContent()).includes(warning), 'The header stop opens the same confirmation');
    assert.equal(await confirmation.evaluate(popup => popup.classList.contains('overlay-surface')), true);
    assert.equal(await cancel.evaluate(button => button === document.activeElement), true, 'Cancel takes focus');
    const [popup, trigger] = await Promise.all([confirmation.boundingBox(), menuTrigger.boundingBox()]);
    assert.ok(popup.y >= trigger.y + trigger.height, 'The confirmation opens below its trigger');
    if (state !== 'failed') {
      // The header confirmation returns focus to its trigger on Cancel, Escape and an outside click, as on main.
      const triggerFocused = () => page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Thread actions', null, { timeout: 2000 });
      await noCommandsDuring(() => cancel.click());
      await confirmation.waitFor({ state: 'detached' });
      await triggerFocused();
      await openHeaderStop();
      await page.keyboard.press('Escape');
      await confirmation.waitFor({ state: 'detached' });
      await triggerFocused();
      await openHeaderStop();
      await page.locator('.detail-pane .messages').click({ position: { x: 40, y: 4 } });
      await confirmation.waitFor({ state: 'detached' });
      await triggerFocused();
      continue;
    }
    await capture('header-confirmation');
    // A failed stop (500) toasts under its own id, nothing in the confirmation, which stays open so
    // its Stop work is the retry; the retry keeps the durable operation.
    const stopFailure = 'The work could not be stopped. Refresh the page.';
    fixture.command(snapshot({ generation: 2, state, kind, reason: state }), { status: 500 });
    const beforeFailure = fixture.commands.length;
    await confirmation.getByRole('button', { name: 'Stop work', exact: true }).click();
    await until(() => fixture.commands.length === beforeFailure + 1, 'One failed stop request recorded');
    await toastWith(page, stopFailure).waitFor();
    assert.equal(await confirmation.getByRole('alert').count(), 0, 'The failure is not repeated in the confirmation');
    assert.equal(await confirmation.count(), 1, 'The confirmation stays open after a failed stop');
    await capture('header-stop-failed-toast');
    const failedCommand = fixture.commands.at(-1);
    assert.equal(failedCommand.action, 'stop');
    assert.deepEqual(failedCommand.payload, {});
    assert.match(failedCommand.operationId, /^[0-9a-f-]{36}$/i);
    // An outcome not known (503): one line under the thread's header says so, with no new toast; the
    // confirmation closes, since it would cover that line.
    const unavailable = 'Studio is temporarily unavailable (503). Try again in a few minutes.';
    fixture.command(snapshot({ generation: 2, state, kind, reason: state }), { status: 503, error: { error: unavailable } });
    await confirmation.getByRole('button', { name: 'Stop work', exact: true }).click();
    const uncertainLine = page.locator('.detail-pane p.thread-uncertain[role="alert"]').filter({ hasText: unavailable });
    await uncertainLine.waitFor();
    await confirmation.waitFor({ state: 'detached' });
    assert.equal(await toastWith(page, unavailable).count(), 0, 'An uncertain stop does not toast');
    await capture('header-stop-uncertain-line');
    await openHeaderStop();
    fixture.command(snapshot({ generation: 2, kind: 'terminal', reason: 'stopped', state: 'stopped', stage: 'Execution stopped', progress: '' }), { hold: true });
    const beforeStop = fixture.commands.length;
    const sentBeforeStop = await sentCommands();
    // Same-task clicks exercise the synchronous guard, before rerender.
    await confirmation.getByRole('button', { name: 'Stop work', exact: true }).evaluate(button => { button.click(); button.click(); button.click(); });
    await until(() => fixture.commands.length > beforeStop, 'The confirmed retry reaches the actual API');
    await settle();
    assert.equal(await uncertainLine.count(), 0, 'The retry clears the uncertain line when it starts');
    assert.equal(await sentCommands(), sentBeforeStop + 1, 'Repeated confirmation cannot duplicate the stop request');
    assert.equal(fixture.commands.length, beforeStop + 1, 'Repeated confirmation cannot duplicate the stop request');
    assert.deepEqual(fixture.commands.at(-1), failedCommand, 'The retry reuses the first attempt\'s operation id, payload and version');
    fixture.releaseCommands();
    await toastGone(page, stopFailure, { timeout: 2000 });
    await confirmation.waitFor({ state: 'detached' });
    await menuTrigger.waitFor({ state: 'detached' });
    // After a confirmed stop the trigger is gone, so focus falls back to the page.
    await page.waitForFunction(() => document.activeElement === document.body, null, { timeout: 2000 });
  }
  await refresh({ generation: 3, state: 'blocked', kind: 'waiting', reason: 'blocked' });
  assert.deepEqual(await composerGuide(), toTeam, 'Blocked work: a comment guides no build');

  const indicator = page.locator('.detail-pane [data-thread-activity="conversation"]');
  const wakeWindow = () => page.evaluate(() => {
    document.dispatchEvent(new Event('visibilitychange'));
    window.dispatchEvent(new Event('focus'));
  });
  const controls = async () => ({
    label: (await indicator.getByRole('status').innerText()).trim(),
    mark: await indicator.locator('[data-thread-activity-mark]').count(),
    stop: await stop.count(),
    send: await send.count(),
    menu: await menuTrigger.count(),
  });

  // A wake while work moves and the observation is fresh changes no control, and starts one read.
  await mount();
  await expectStop();
  const settled = await controls();
  assert.deepEqual(settled, { label: activeLabel, mark: 1, stop: 1, send: 0, menu: 0 });
  // Measured against the composer bar: a failed read's notice bar can move the whole page.
  // The visible label: a card's title (status-card.mjs), else the live region itself.
  const labelBox = () => indicator.locator('.thread-status-title, [role="status"]:not(.sr-only)').first().evaluate(element => {
    const box = element.getBoundingClientRect();
    const bar = element.closest('.conversation-composer').querySelector('.chat-composer-bar').getBoundingClientRect();
    return { x: box.x - bar.x, y: box.y - bar.y, height: box.height };
  });
  const movingLabel = await labelBox();
  fixture.hold();
  const beforeFocus = fixture.reads.detail;
  await wakeWindow();
  await until(() => fixture.reads.detail === beforeFocus + 1, 'A wake starts one detail read');
  await settle();
  assert.deepEqual(await controls(), settled, 'A wake changes neither the status line, its mark, the composer button nor the header menu');
  assert.equal(fixture.reads.detail, beforeFocus + 1, 'One read for one wake');
  fixture.release();
  await expectStop();

  // An open confirmation survives a wake, and a real change to out of date, and still works.
  await stop.click();
  await expectConfirmationAboveComposer();
  await wakeWindow();
  await settle();
  assert.equal(await confirmation.count(), 1, 'A wake keeps the confirmation open');
  fixture.fail(503);
  await indicator.getByText(activeLabel + staleSuffix, { exact: true }).waitFor();
  assert.equal(await indicator.locator('[data-thread-activity-mark]').count(), 0, 'The status is really out of date');
  const stillLabel = await labelBox();
  assert.deepEqual(stillLabel, movingLabel, `The label keeps exactly its position when the mark goes: ${JSON.stringify({ movingLabel, stillLabel })}`);
  assert.equal(await confirmation.count(), 1, 'Going out of date keeps the confirmation open');
  assert.equal(await stop.count(), 1, 'Its stop stays mounted as its anchor while it is open');
  assert.equal(await menuTrigger.count(), 0, 'No second stop appears while it is open');
  await noCommandsDuring(() => cancel.click());
  await confirmation.waitFor({ state: 'detached' });
  await menuTrigger.waitFor();
  assert.equal(await stop.count(), 0, 'Once closed, the controls settle on the current state: not moving, so the header menu');
  await capture('out-of-date');
  await openHeaderStop();
  fixture.set(snapshot());
  await indicator.locator('[data-thread-activity-mark]').waitFor();
  assert.equal(await confirmation.count(), 1, 'Work moving again keeps the header confirmation open');
  assert.equal(await menuTrigger.count(), 1, 'Its header trigger stays mounted as its anchor');
  fixture.command(snapshot({ kind: 'terminal', reason: 'stopped', state: 'stopped', stage: 'Execution stopped', progress: '' }));
  const beforeSurvivingStop = fixture.commands.length;
  await confirmation.getByRole('button', { name: 'Stop work', exact: true }).click();
  await until(() => fixture.commands.length === beforeSurvivingStop + 1, 'Stop work in a surviving confirmation stops');
  assert.equal(fixture.commands.at(-1).action, 'stop');
  await confirmation.waitFor({ state: 'detached' });
  await send.waitFor();
  assert.equal(await menuTrigger.count(), 0, 'Stopped work has no stop');
  const noStopAnywhere = async message => {
    await send.waitFor();
    assert.equal(await stop.count(), 0, `${message}: no composer stop`);
    assert.equal(await menuTrigger.count(), 0, `${message}: no header menu`);
    await input.fill('A comment');
    assert.equal(await send.isEnabled(), true, `${message}: Post posts`);
    await input.fill('');
  };

  // A thread without delegated work has no activity: nothing above the composer, nothing out of date.
  await mount({ delegated: false, stage: 'Shape the idea', state: '' });
  await settle();
  assert.equal(await indicator.count(), 0, 'No delegated work: no status line');
  assert.equal(await page.getByText('Status may be out of date').count(), 0, 'No delegated work is never out of date');
  await noStopAnywhere('No delegated work');
  await capture('no-delegated-work');

  // A viewer without source access is told nothing about the execution, and may not stop it.
  await mount({ kind: 'restricted', reason: 'source_access', permissions: { comment: true, execute: false } });
  await settle();
  assert.equal(await indicator.count(), 0, 'Restricted viewer: no status line');
  assert.equal(await page.getByText('Status may be out of date').count(), 0, 'Restricted viewer is never told it is out of date');
  await noStopAnywhere('Restricted viewer');

  // A comment-only member watching moving work keeps Post: stopping and guiding the build need execute.
  await mount({ permissions: { comment: true } });
  await indicator.locator('[data-thread-activity-mark]').waitFor();
  await noStopAnywhere('Comment-only member');
  assert.deepEqual(await composerGuide(), toTeam, 'Comment-only member: a comment guides no build');
  await capture('no-execute');
  for (const state of ['failed', 'waiting']) {
    await refresh({ state, kind: state === 'failed' ? 'terminal' : 'waiting', reason: state, permissions: { comment: true } });
    await noStopAnywhere(`Comment-only member, ${state} work`);
  }

  // In a discussion messages go to Chief, not the delivery agent: its composer keeps Send while
  // work moves, and the header menu holds the stop.
  const discussion = { id: 'activity-discussion', ownerId: threadId, parentId: null, title: 'Side discussion', handoff: '', pinned: false, object: null, recordIds: [], messages: [], conversationId: null };
  fixture.set(snapshot({ discussions: [discussion] }));
  await page.goto('about:blank');
  await page.goto(`${fixture.base}#thread=${discussion.id}`);
  await page.locator('.detail-pane form.chat-composer').waitFor();
  await indicator.locator('[data-thread-activity-mark]').waitFor();
  await chiefSend.waitFor();
  assert.equal(await stop.count(), 0, 'A discussion composer never turns into Stop');
  assert.deepEqual(await composerGuide(chiefInput), toThread, "Running work: a discussion keeps the field's own text");
  await capture('discussion-moving');
  await openHeaderStop();
  assert.ok((await confirmation.textContent()).includes(warning), 'The header menu stops work from a discussion');
  await noCommandsDuring(() => cancel.click());
  await confirmation.waitFor({ state: 'detached' });

  // Blocked or ended work: the discussion's field names Chief. An open question keeps the field's own text.
  async function refreshDiscussion(options, questions = []) {
    const next = snapshot(options);
    next.teamWork.questions = questions;
    next.discussions = [{ ...discussion, messages: [next.messages.at(-1)] }];
    fixture.set(next);
    await page.locator('.detail-pane').getByText(next.messages.at(-1).text, { exact: true }).waitFor();
  }
  for (const [state, kind] of [['blocked', 'waiting'], ['failed', 'terminal'], ['completed', 'terminal'], ['stopped', 'terminal']]) {
    await refreshDiscussion({ state, kind, reason: state });
    assert.deepEqual(await composerGuide(chiefInput), toChief, `${state} work: a discussion says the message goes to Chief`);
  }
  await refreshDiscussion({ state: 'blocked', kind: 'waiting', reason: 'blocked' },
    [{ id: 'open-question', question: 'Which branch?', respondentId: 'owner', answer: null, answeredBy: null, answeredAt: null }]);
  assert.deepEqual(await composerGuide(chiefInput), toThread, "An open question keeps the field's own text");

  // A document's conversation also sends to Chief: Send stays, and the header menu stops the work.
  const artifactSummary = { id: 'activity-document', documentId: 'activity-document-file', threadId, kind: 'spec', title: 'Spec document', path: null, status: 'draft', reviews: [], pinned: false, revision: 1, version: 1 };
  const artifact = { ...artifactSummary, knowledgeRevision: 'k1', sequence: 1, body: 'Spec body', content: 'Spec body', permissions: { comment: true }, at: '2026-11-12T12:00:00.000Z', messages: [], producer: 'Owner', versions: [], reviewEvents: [], conversationId: null };
  const withDocument = snapshot();
  withDocument.records = { ...withDocument.records, artifacts: [artifact] };
  fixture.set(withDocument);
  const documentNode = await page.evaluate(async summary => {
    const { reconcileConversations } = await import('/src/conversations.mjs');
    return reconcileConversations([], [summary]).find(node => node.object?.kind === 'artifact')?.id;
  }, { ...withDocument, records: { ...withDocument.records, artifacts: [artifactSummary] } });
  assert.ok(documentNode, 'The document has its own conversation');
  // The document itself opens beside its conversation, from the project's knowledge.
  await page.route('**/api/v1/projects/*/knowledge/documents/*', route => route.fulfill({ json: {
    revision: 'k1', head: 'k1', canDecide: false, canEdit: false, thread: { id: threadId, title: withDocument.title },
    document: { id: artifact.documentId, path: 'specs/spec-document.md', revision: 'k1', title: artifact.title, type: artifact.kind, standing: 'reference', content: '# Spec document\n\nSpec body' },
    history: [], receipts: [], links: { outgoing: [], backlinks: [], unresolved: [] }, sharedWith: [],
  } }));
  await page.goto('about:blank');
  await page.goto(`${fixture.base}#thread=${encodeURIComponent(documentNode)}`);
  await page.locator('.detail-pane form.chat-composer').waitFor();
  await indicator.locator('[data-thread-activity-mark]').waitFor();
  await chiefSend.waitFor();
  assert.equal(await stop.count(), 0, 'A document composer never turns into Stop');
  await capture('document-moving');
  await openHeaderStop();
  assert.ok((await confirmation.textContent()).includes(warning), 'The header menu stops work from a document');
  await noCommandsDuring(() => cancel.click());
  await confirmation.waitFor({ state: 'detached' });

  // Live regions: only the open thread's status is announced; list rows are plain text.
  assert.equal(await indicator.locator('[role="status"][aria-live="polite"]').count(), 1, 'The open thread status is a polite live region');
  for (const row of await page.locator('[data-thread-activity="list"]').all()) {
    assert.equal(await row.locator('[role="status"], [aria-live]').count(), 0, 'List rows are not live regions');
  }
  assert.deepEqual(errors, [], 'No App page errors');
  console.log(`PASS composer stop App flow${evidenceDirectory ? `; captures: ${evidenceDirectory}` : ''}`);
} finally {
  try { await browser?.close(); } finally { await fixture.close(); }
}
