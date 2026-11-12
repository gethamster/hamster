import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createActivityFixture, staleSuffix, threadId, threadSnapshot } from './thread-activity-fixture.mjs';

const baseline = process.argv.includes('--baseline');
const evidenceArgument = process.argv.find(argument => argument.startsWith('--evidence-dir='));
const evidenceDirectory = resolve(evidenceArgument?.slice('--evidence-dir='.length)
  || fileURLToPath(new URL('../../../../scratch/composer-stop', import.meta.url)));
const warning = 'Stop this work? Its environment is deleted, unpushed changes are lost, and its agent takes no more messages.';
const fixture = await createActivityFixture();
let browser;
let version = 0;
const errors = [];
const snapshot = options => threadSnapshot({ version: ++version, ...options });
const until = async (predicate, message) => {
  const deadline = Date.now() + 15000;
  while (!predicate() && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve, 20));
  assert.ok(predicate(), message);
};

try {
  browser = await chromium.launch({
    ...(process.env.CHROME_EXECUTABLE ? { executablePath: process.env.CHROME_EXECUTABLE }
      : process.platform === 'darwin' ? { executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' } : {}),
    headless: true,
  });
  const page = await browser.newPage({ viewport: { width: 1440, height: 1100 } });
  page.setDefaultTimeout(12000);
  page.on('pageerror', error => errors.push(error.message));
  const form = page.locator('.detail-pane form.chat-composer');
  const input = page.getByRole('combobox', { name: 'Message the thread' });
  const stop = form.getByRole('button', { name: 'Stop work', exact: true });
  const send = form.getByRole('button', { name: 'Send message', exact: true });
  const confirmation = page.getByRole('dialog', { name: 'Stop work', exact: true });
  const cancel = confirmation.getByRole('button', { name: 'Cancel', exact: true });
  const settle = () => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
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
  async function capture(state) {
    await mkdir(evidenceDirectory, { recursive: true });
    for (const theme of ['light', 'dark']) {
      await page.evaluate(async theme => (await import('/src/appearance.mjs')).setAppearance(theme, window, document), theme);
      await page.waitForTimeout(350);
      await settle();
      await page.screenshot({ path: resolve(evidenceDirectory, `${state}-${theme}.png`), fullPage: true });
    }
    await page.evaluate(async () => (await import('/src/appearance.mjs')).setAppearance('light', window, document));
    await page.waitForTimeout(350);
  }
  async function noCommandsDuring(action) {
    const before = fixture.commands.length;
    await action();
    await settle();
    // Give a mistakenly dispatched HTTP request time to reach the fixture.
    await page.waitForTimeout(150);
    assert.equal(fixture.commands.length, before, 'Editing/cancelling dispatches neither message nor stop');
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
  // Keep these two assertions independent: both baseline defects must be reported,
  // rather than the missing composer action hiding the leftover summary pill.
  const firstFailures = [];
  for (const [name, check] of [
    ['Composer exposes Stop work on running work', async () => assert.equal(await stop.count(), 1)],
    ['Summary has no separate Stop work… pill', async () => assert.equal(await page.getByRole('button', { name: 'Stop work…', exact: true }).count(), 0)],
  ]) {
    try { await check(); console.log(`PASS ${name}`); }
    catch (cause) { firstFailures.push(new Error(name, { cause })); console.error(`FAIL ${name}: ${cause.message}`); }
  }
  if (firstFailures.length) throw new AggregateError(firstFailures, baseline ? 'Baseline independently exposes both composer defects' : 'Composer stop contract failed');
  assert.equal(baseline, false, '--baseline must fail on the pre-composer baseline; do not use it against the implementation');
  await expectStop();
  assert.equal(await page.locator('.detail-pane [data-thread-activity]').count(), 1, 'The work status line is shown once');
  assert.equal(await page.locator('.detail-pane .conversation-composer > [data-thread-activity="conversation"]').count(), 1, 'The status line sits above the composer');
  assert.equal(await page.locator('[data-thread-activity="summary"]').count(), 0, 'Shared work does not repeat the status line');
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
  assert.equal(originalGeometry.width, 32, 'Existing submit geometry remains 32px');
  assert.equal(originalGeometry.height, 32);
  assert.equal(await stop.locator('svg').count(), 1, 'Immediate single-icon swap, not a layered crossfade');
  assert.deepEqual(await stop.locator('svg').evaluate(icon => {
    const style = getComputedStyle(icon);
    return [style.width, style.height];
  }), ['14px', '14px'], 'Stop glyph is computed 14px, not overridden by generic submit SVG CSS');
  assert.equal(await stop.getAttribute('aria-pressed'), null);
  assert.equal(await stop.getAttribute('aria-busy'), null);

  const pill = page.getByRole('region', { name: 'Shared team work' }).getByRole('button', { name: 'Stop work…', exact: true });
  const sendPath = async (text, message) => {
    fixture.command(snapshot());
    const before = fixture.commands.length;
    await input.fill(text);
    await send.waitFor();
    assert.equal(await stop.count(), 0, `${message}: a typed draft shows Send`);
    await input.press('Enter');
    await until(() => fixture.commands.length === before + 1, `${message}: Enter with text sends`);
    assert.equal(fixture.commands.at(-1).action, 'message', `${message}: the message takes the composer's message path`);
    assert.deepEqual(fixture.commands.at(-1).payload, { text });
    await page.waitForFunction(() => document.querySelector('.detail-pane form.chat-composer textarea')?.value === '');
  };

  // Moving with a typed draft: the same button is Send, and the message steers the agent as on main.
  await input.fill('Steer the agent');
  await send.waitFor();
  assert.equal(await stop.count(), 0, 'Moving work with a typed draft shows Send');
  assert.equal(await originalButton.evaluate(button => button === document.querySelector('.detail-pane form.chat-composer button[aria-label="Send message"]')), true, 'The same button turns into Send');
  await capture('moving-draft');
  await input.fill('');
  await expectStop();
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
  assert.equal(await input.inputValue(), '\n', 'Cancel preserves draft');
  await noCommandsDuring(async () => {
    await stop.click();
    await expectConfirmationAboveComposer();
    await page.keyboard.press('Escape');
    await expectConfirmationClosed('Escape closes the confirmation');
    await expectFocusReturned('Escape returns focus to the stop button');
    await stop.click();
    await confirmation.waitFor();
    await page.locator('.detail-pane .messages').click({ position: { x: 4, y: 4 } });
    await expectConfirmationClosed('An outside click closes the confirmation');
  });
  assert.equal(await input.inputValue(), '\n', 'Escape and outside click preserve draft');

  // Stale activity is not moving: Send returns, and the still-stoppable work keeps its stop in Shared work.
  fixture.fail(503);
  await page.getByText(new RegExp(staleSuffix.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'))).first().waitFor();
  await send.waitFor();
  assert.equal(await stop.count(), 0, 'Work that is not moving has no composer stop');
  await pill.click();
  await confirmation.waitFor();
  assert.ok((await confirmation.textContent()).includes(warning), 'The Shared work stop opens the same confirmation');
  assert.equal(await confirmation.evaluate(popup => popup.classList.contains('overlay-surface')), true);
  await capture('summary-stop-confirmation');
  await noCommandsDuring(() => page.keyboard.press('Escape'));
  await confirmation.waitFor({ state: 'detached' });
  fixture.set(snapshot());
  await expectStop();

  // An attachment is a message too: it shows Send; removing it brings Stop back.
  let uploadRoute;
  await page.route('**/api/v1/attachments?**', route => { uploadRoute = route; });
  await input.fill('');
  await form.locator('input[type="file"]').setInputFiles({ name: 'pending.md', mimeType: 'text/markdown', buffer: Buffer.from('pending upload') });
  await until(() => Boolean(uploadRoute), 'The real attachment upload is held');
  await page.locator('.composer-attachment[data-status="uploading"]').waitFor();
  await send.waitFor();
  assert.equal(await stop.count(), 0, 'An uploading attachment shows Send');
  await uploadRoute.fulfill({ status: 400, contentType: 'application/json', body: JSON.stringify({ error: 'Fixture upload rejected' }) });
  await page.locator('.composer-attachment[data-status="error"]').waitFor();
  await form.getByRole('button', { name: /Remove pending.md/ }).click();
  await expectStop();
  await page.unroute('**/api/v1/attachments?**');
  const dismissNotice = page.getByRole('button', { name: 'Dismiss', exact: true });
  if (await dismissNotice.count()) await dismissNotice.click();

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

  // Exercise failure and retry through the real durable command wrapper.
  await stop.click();
  fixture.command(snapshot(), { status: 503 });
  const beforeFailure = fixture.commands.length;
  await confirmation.getByRole('button', { name: 'Stop work', exact: true }).click();
  await until(() => fixture.commands.length === beforeFailure + 1, 'One failed stop request recorded');
  const failure = page.getByRole('alert').filter({ hasText: 'The work could not be stopped. Refresh the page.' });
  await failure.first().waitFor();
  assert.equal(await failure.count(), 1, 'The failure is reported once');
  // A failed command leaves the work unconfirmed, so it no longer counts as moving: the stop and
  // its error move to Shared work, and the retry starts from there.
  if (await confirmation.count() === 0) {
    await pill.click();
    await confirmation.waitFor();
  }
  assert.ok((await confirmation.textContent()).includes(warning), 'The retry uses the same confirmation');
  const failedCommand = fixture.commands.at(-1);
  assert.equal(failedCommand.action, 'stop');
  assert.deepEqual(failedCommand.payload, {});
  assert.match(failedCommand.operationId, /^[0-9a-f-]{36}$/i);
  assert.equal(typeof failedCommand.expectedVersion, 'number');

  const stopped = snapshot({ kind: 'terminal', reason: 'stopped', state: 'stopped', stage: 'Execution stopped', progress: '' });
  fixture.command(stopped, { hold: true });
  const confirmButton = confirmation.getByRole('button', { name: 'Stop work', exact: true });
  const beforeStop = fixture.commands.length;
  // Same-task clicks specifically exercise the synchronous guard, before rerender.
  await confirmButton.evaluate(button => { button.click(); button.click(); button.click(); });
  await until(() => fixture.commands.length > beforeStop, 'The confirmed stop reaches the actual API');
  await page.waitForTimeout(150);
  assert.equal(fixture.commands.length, beforeStop + 1, 'Repeated confirmation cannot duplicate the stop request');
  assert.deepEqual(fixture.commands.at(-1), failedCommand, 'Retry preserves durable operation identity and original payload/version');
  fixture.releaseCommands();
  await send.waitFor();
  await confirmation.waitFor({ state: 'detached' });
  assert.equal(await pill.count(), 0, 'Stopped work has no stop');
  assert.deepEqual(await send.evaluate(button => {
    const style = getComputedStyle(button);
    return [style.transitionProperty.split(',')[0].trim(), style.transitionDuration.split(',')[0].trim()];
  }), ['transform', '0.1s'], 'Send shares the stop state pointer feedback, as in Studio');
  await page.mouse.move(0, 0);
  await settle();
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

  // Only moving work offers the composer stop; failed and waiting work send (a retry, an answer) as on main.
  // A new execution: the stopped one stays terminal (and static) whatever a later response says.
  for (const state of ['running', 'queued', 'waiting', 'failed', 'completed', 'stopped', '']) {
    await refresh({ generation: 2, state, kind: ['completed', 'stopped', 'failed'].includes(state) ? 'terminal' : state === 'waiting' ? 'waiting' : 'active', reason: state || 'running' });
    if (['running', 'queued'].includes(state)) {
      await expectStop();
      continue;
    }
    await send.waitFor();
    assert.equal(await stop.count(), 0, `${state || 'empty'} work has no composer stop`);
    assert.equal(await send.isEnabled(), false, 'Empty send draft remains disabled');
    assert.equal(await pill.count(), ['waiting', 'failed'].includes(state) ? 1 : 0, `${state || 'empty'}: Shared work stop only for stoppable work`);
    if (state === 'completed') await capture('idle');
    if (state === 'waiting' || state === 'failed') {
      await capture(state);
      await sendPath(`Message to ${state} work`, `${state} work`);
    }
  }
  assert.deepEqual(errors, [], 'No App page errors');
  console.log(`PASS composer stop App flow; captures: ${evidenceDirectory}`);
} finally {
  try { await browser?.close(); } finally { await fixture.close(); }
}
