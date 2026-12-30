import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { activeLabel, createActivityFixture, elapse, evidence, settle as settleFrames, staleSuffix, threadId, threadSnapshot, title, until } from './thread-activity-fixture.mjs';
import { noToast } from './toasts.mjs';

const fixture = await createActivityFixture();
let browser;
const errors = [];
let version = 0;
let generation = 0;
const snapshot = options => threadSnapshot({ generation, version: ++version, ...options });

try {
  browser = await chromium.launch({
    ...(process.env.CHROME_EXECUTABLE ? { executablePath: process.env.CHROME_EXECUTABLE }
      : process.platform === 'darwin' ? { executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' } : {}),
    headless: true,
  });
  const page = await browser.newPage({ viewport: { width: 1440, height: 1100 } });
  // Browser time is the page's own clock, so the 15-second freshness limit passes without waiting for it.
  await page.clock.install();
  page.setDefaultTimeout(10000);
  page.on('pageerror', error => errors.push(error.message));
  const surface = name => page.locator(`[data-thread-activity="${name}"]`);
  const settle = () => settleFrames(page);

  async function expectActivity(animate, label) {
    // The status line is shown once, above the composer; the artifacts list does not repeat it.
    assert.equal(await surface('summary').count(), 0, 'The artifacts list does not repeat the status line');
    for (const name of ['conversation']) {
      const indicator = surface(name);
      await indicator.waitFor({ state: 'visible' });
      await page.waitForFunction(({ name, label, animate }) => {
        const indicator = document.querySelector(`[data-thread-activity="${name}"]`);
        return indicator && Array.from(indicator.querySelectorAll('span')).some(element => element.textContent.trim() === label)
          && indicator.querySelectorAll('[data-thread-activity-mark]').length === (animate ? 1 : 0);
      }, { name, label, animate });
      assert.equal((await indicator.getByText(label, { exact: true }).first().textContent()).trim(), label, `${name}: exact activity label`);
      assert.equal(await indicator.locator('[data-thread-activity-mark]').count(), animate ? 1 : 0,
        `${name}: ${animate ? 'fresh active brand mark is present' : 'static state has no moving brand mark'}`);
    }
  }

  /** Ended work (attention Done) has no bar above the composer: the timeline and the delivery
   * sandbox entry say how it ended. Its last mark is gone with the bar. */
  async function expectEnded() {
    await surface('conversation').waitFor({ state: 'detached' });
    assert.equal(await page.locator('[data-thread-activity-mark]').count(), 0, 'Ended work has no moving mark');
  }

  async function mount(options = {}) {
    generation++;
    fixture.set(snapshot(options));
    await page.goto('about:blank');
    await page.goto(`${fixture.base}#thread=${threadId}`);
    await page.getByText('Thread detail loaded', { exact: true }).first().waitFor();
    await page.getByRole('combobox', { name: 'Comment on the thread' }).waitFor();
  }

  async function refresh(options) {
    const before = fixture.reads.detail;
    const next = snapshot(options);
    fixture.set(next);
    await until(() => fixture.reads.detail > before, 'The actual App detail poll reads the configured snapshot');
    await page.locator('.detail-pane').getByText(next.messages.at(-1).text, { exact: true }).waitFor();
    return next;
  }

  await mount();
  // This is deliberately the first feature assertion: origin/main loads the real page but has no brand mark.
  try {
    await surface('conversation').locator('[data-thread-activity-mark]').waitFor({ state: 'visible', timeout: 5000 });
  } catch (cause) {
    throw new Error('Active brand mark missing after the real App thread page loaded', { cause });
  }
  await expectActivity(true, activeLabel);
  async function expectRunningMarks() {
    for (const name of ['conversation']) {
      const motion = await surface(name).locator('[data-thread-activity-mark]').evaluate(element => ({
        name: getComputedStyle(element).animationName,
        running: element.getAnimations().some(animation => animation.playState === 'running'),
      }));
      assert.notEqual(motion.name, 'none', `${name}: active mark has a CSS animation`);
      assert.equal(motion.running, true, `${name}: active mark animation is running`);
    }
  }
  await expectRunningMarks();
  console.log('PASS detail active: real App routing and fresh HTTP observation show both brand marks.');

  await page.emulateMedia({ reducedMotion: 'reduce' });
  await settle();
  for (const name of ['conversation']) {
    const mark = surface(name).locator('[data-thread-activity-mark]');
    assert.equal(await mark.evaluate(element => getComputedStyle(element).animationName), 'none',
      `${name}: reduced motion disables the active mark animation`);
    assert.equal((await surface(name).getByText(activeLabel, { exact: true }).first().textContent()).trim(), activeLabel, 'Reduced motion preserves the status label');
  }
  await page.emulateMedia({ reducedMotion: 'no-preference' });
  await settle();
  await expectRunningMarks();
  console.log('PASS reduced motion: both active marks are static and retain their labels.');
  await evidence(page, 'active.png');

  await refresh({ kind: 'terminal', reason: 'completed', state: 'completed', stage: 'Execution complete', progress: '' });
  await expectEnded();
  await evidence(page, 'completed.png');
  console.log('PASS active -> completed: the mark and the bar go; ended work is told by the timeline.');

  // Even a later-dated active response cannot resurrect an execution that already ended.
  await refresh({ kind: 'active' });
  await expectActivity(false, 'Execution complete');
  console.log('PASS terminal memory: a stale active snapshot for the same execution does not reanimate.');

  await mount({ kind: 'terminal', reason: 'failed', state: 'failed', stage: 'Execution failed', progress: '' });
  await expectActivity(false, 'Execution failed');
  // A viewer's comment goes through the App's command path; its response is a fresh observation of a new execution.
  generation++;
  const retry = snapshot();
  fixture.command(retry);
  fixture.hold();
  const beforeCommand = fixture.commands.length;
  await page.getByRole('combobox', { name: 'Comment on the thread' }).fill('Retry this work in a new execution.');
  await page.getByRole('button', { name: 'Post comment' }).click();
  await until(() => fixture.commands.length > beforeCommand, 'The comment uses the actual App command path');
  assert.equal(fixture.commands.at(-1).action, 'comment');
  await page.locator('.detail-pane').getByText(retry.messages.at(-1).text, { exact: true }).waitFor();
  await expectActivity(true, activeLabel);
  fixture.release();
  console.log('PASS command response: a command response with a new execution identity can animate.');

  const outcomes = [
    { name: 'failed', options: { kind: 'terminal', reason: 'failed', state: 'failed', stage: 'Execution failed', progress: '' }, label: 'Execution failed' },
    { name: 'stopped', options: { kind: 'terminal', reason: 'stopped', state: 'stopped', stage: 'Execution stopped', progress: '' }, label: 'Execution stopped' },
    { name: 'merged', options: { kind: 'terminal', reason: 'merged', state: 'failed', stage: 'Merged', progress: '' }, label: 'Merged' },
    { name: 'waiting', options: { kind: 'waiting', reason: 'question', state: 'waiting', stage: 'Waiting for your answer', progress: '' }, label: 'Waiting for your answer' },
    { name: 'parked-other-person', options: { kind: 'waiting', reason: 'question', state: 'waiting', attentionState: 'Working', stage: 'Waiting for an answer', progress: '' }, label: 'Waiting for an answer' },
    { name: 'failed-turn-with-progress-heading', options: { kind: 'waiting', reason: 'failed_turn', state: 'running', attentionState: 'Working', stage: 'Execution in progress', progress: 'Editing files' }, label: 'Execution needs attention' },
    { name: 'ready-with-progress-heading', options: { kind: 'waiting', reason: 'ready', state: 'ready', attentionState: 'Working', stage: 'Execution in progress', progress: 'Editing files' }, label: 'Waiting for a message' },
    { name: 'suspended', options: { kind: 'asleep', reason: 'suspended', state: 'running', workspace: { phase: 'suspended' } }, label: 'Paused' },
  ];
  for (const { name, options, label } of outcomes) {
    await mount();
    await expectActivity(true, activeLabel);
    const observed = await refresh(options);
    if (name === 'merged') {
      assert.equal(observed.teamWork.state, 'failed');
      assert.equal(observed.teamWork.attention.state, 'Done');
      assert.equal(observed.teamWork.attention.stage, 'Merged');
    }
    if (name.endsWith('-with-progress-heading')) {
      assert.equal(observed.teamWork.state, options.state);
      assert.equal(observed.teamWork.attention.state, 'Working');
      assert.equal(observed.teamWork.attention.stage, 'Execution in progress');
      assert.equal(observed.teamWork.progress, 'Editing files');
      assert.equal(observed.teamWork.activity.kind, 'waiting');
      assert.equal(observed.teamWork.activity.reason, options.reason);
    }
    if (observed.teamWork.attention.state === 'Done') await expectEnded();
    else await expectActivity(false, label);
    console.log(`PASS active -> ${name}: correct static label, or no bar for ended work, and no mark above the composer.`);
  }

  await mount({ kind: 'terminal', reason: 'completed', state: 'completed', stage: 'Execution complete', progress: '' });
  await expectEnded();
  console.log('PASS terminal-at-mount: ended work shows no bar on its first successful observation.');

  await mount();
  await expectActivity(true, activeLabel);
  for (const status of [401, 403, 404, 500, 'network']) {
    const before = fixture.reads.detail;
    fixture.fail(status);
    await until(() => fixture.reads.detail > before, `App attempts the ${status} detail refresh`);
    if ([401, 403, 404].includes(status)) {
      // A refusal replaces the thread with the server's sentence (thread-outcomes.browser.mjs covers its way back).
      await page.locator('.detail-pane').getByRole('alert').filter({ hasText: `Activity refresh failed (${status})` }).waitFor();
      assert.equal(await surface('conversation').count(), 0, `${status}: the refusal replaces the thread`);
      console.log(`PASS refresh refusal ${status}: the sentence replaces the thread.`);
    } else {
      await expectActivity(false, activeLabel + staleSuffix);
      console.log(`PASS refresh failure ${status}: retained label gains stale suffix and both marks disappear.`);
    }
    // A poll the person did not start says nothing more: no toast.
    await noToast(page, `No toast after the ${status} detail poll`);
    await refresh({});
    await expectActivity(true, activeLabel);
    console.log(`PASS recovery after ${status}: a fresh successful read restores both active marks.`);
  }

  // Reopen the same detail without remounting App: its observation is judged by its own age, not by
  // the navigation. Inside the limit it keeps its state and mark while the reopening read is held.
  await page.evaluate(() => { window.location.hash = '#threads'; });
  await page.getByRole('button', { name: new RegExp(`^${title}`) }).waitFor();
  fixture.hold();
  const beforeReopen = fixture.reads.detail;
  await page.getByRole('button', { name: new RegExp(`^${title}`) }).click();
  await until(() => fixture.reads.detail > beforeReopen, 'Reopening the detail starts a fresh read');
  await page.getByText('Thread detail loaded', { exact: true }).first().waitFor();
  await expectActivity(true, activeLabel);
  await settle();
  await expectActivity(true, activeLabel);
  fixture.release();
  await expectActivity(true, activeLabel);
  console.log('PASS reopen: a recent observation keeps its state across navigation while the new read is held.');

  // A wake starts a read at once and changes nothing else: an observation inside the limit stays fresh.
  fixture.hold();
  const beforeFocus = fixture.reads.detail;
  await page.evaluate(() => {
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => true });
    document.dispatchEvent(new Event('visibilitychange'));
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' });
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => false });
    document.dispatchEvent(new Event('visibilitychange'));
    window.dispatchEvent(new Event('focus'));
  });
  await until(() => fixture.reads.detail > beforeFocus, 'A wake starts a real App detail read at once');
  await settle();
  await expectActivity(true, activeLabel);
  fixture.release();
  await expectActivity(true, activeLabel);
  // A return after longer than the limit is out of date by its age until the read it starts answers.
  fixture.hold();
  await page.evaluate(() => {
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => true });
    document.dispatchEvent(new Event('visibilitychange'));
  });
  await elapse(page, 15_500);
  const beforeWake = fixture.reads.detail;
  await page.evaluate(() => {
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' });
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => false });
    document.dispatchEvent(new Event('visibilitychange'));
    window.dispatchEvent(new Event('focus'));
  });
  await until(() => fixture.reads.detail > beforeWake, 'Tab wake starts a fresh real App detail read');
  await expectActivity(false, activeLabel + staleSuffix);
  fixture.release();
  await expectActivity(true, activeLabel);
  await page.evaluate(() => {
    delete document.visibilityState;
    delete document.hidden;
  });
  console.log('PASS wake: a fresh observation keeps its mark across a wake; a long absence is out of date until the read answers.');

  fixture.hold();
  await elapse(page, 15_500);
  await expectActivity(false, activeLabel + staleSuffix);
  fixture.release();
  await expectActivity(true, activeLabel);
  console.log('PASS freshness expiry: a pending refresh cannot keep an old active observation animated.');

  assert.deepEqual(errors, [], 'No App page errors');
  console.log('PASS thread detail activity: fresh, terminal, failed, waiting, wake and expiry states');
} finally {
  try { await browser?.close(); } finally { await fixture.close(); }
}
