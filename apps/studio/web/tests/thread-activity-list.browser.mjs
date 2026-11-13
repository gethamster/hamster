import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createActivityFixture, staleSuffix, threadId, threadSnapshot, title } from './thread-activity-fixture.mjs';

const baselineOnly = process.argv.includes('--baseline-only');
const evidenceArgument = process.argv.find(argument => argument.startsWith('--evidence-dir='));
const evidenceDirectory = resolve(evidenceArgument?.slice('--evidence-dir='.length)
  || process.env.THREAD_ACTIVITY_EVIDENCE_DIR
  || fileURLToPath(new URL('../../../../scratch/thread-activity', import.meta.url)));
const fixture = await createActivityFixture();
let browser;
let version = 0;
let generation = 0;
const errors = [];
const activeLabel = 'In progress';
const snapshot = options => {
  const next = threadSnapshot({ generation, version: ++version, ...options });
  return { ...next, brief: `List response ${next.version}` };
};

async function until(predicate, message, timeout = 12000) {
  const deadline = Date.now() + timeout;
  while (!predicate() && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve, 20));
  assert.ok(predicate(), message);
}

try {
  browser = await chromium.launch({
    ...(process.env.CHROME_EXECUTABLE ? { executablePath: process.env.CHROME_EXECUTABLE }
      : process.platform === 'darwin' ? { executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' } : {}),
    headless: true,
  });
  const page = await browser.newPage({ viewport: { width: 1440, height: 1100 } });
  page.setDefaultTimeout(10000);
  page.on('pageerror', error => errors.push(error.message));
  const row = (name = title) => page.locator('.thread-list').getByRole('button', { name: new RegExp(`^${name}\\b`) });

  async function expectActivity(animate, label, name = title) {
    const target = row(name);
    await target.waitFor({ state: 'visible' });
    await target.scrollIntoViewIfNeeded();
    const indicator = target.locator('[data-thread-activity="list"]');
    await indicator.waitFor({ state: 'visible' });
    await page.waitForFunction(({ name, label, animate }) => {
      const target = Array.from(document.querySelectorAll('.thread-list button'))
        .find(button => button.querySelector('.list-row-title')?.textContent.trim() === name);
      const indicator = target?.querySelector('[data-thread-activity="list"]');
      return indicator && target.querySelector('.list-row-trailing')?.innerText.trim() === label
        && indicator.querySelectorAll('[data-thread-activity-mark]').length === (animate ? 1 : 0);
    }, { name, label, animate });
    assert.equal((await target.locator('.list-row-trailing').innerText()).trim(), label, `${name}: exact list status`);
    assert.equal(await indicator.locator('[data-thread-activity-mark]').count(), animate ? 1 : 0,
      `${name}: ${animate ? 'fresh active mark' : 'static label without a mark'}`);
  }

  async function consumed(next) {
    const target = row(next.title);
    const subtitle = target.locator('.list-row-subtitle');
    await target.waitFor({ state: 'visible' });
    await target.scrollIntoViewIfNeeded();
    await subtitle.getByText(next.brief, { exact: true }).waitFor();
    await subtitle.scrollIntoViewIfNeeded();
    // content-visibility can expose the row before its subtitle has rendered text.
    await page.waitForFunction(({ name, brief }) => {
      const target = Array.from(document.querySelectorAll('.thread-list button'))
        .find(button => button.querySelector('.list-row-title')?.textContent.trim() === name);
      return target?.querySelector('.list-row-subtitle')?.innerText.trim() === brief;
    }, { name: next.title, brief: next.brief });
    assert.equal((await subtitle.innerText()).trim(), next.brief,
      'The response-specific list description is rendered');
  }

  async function cached(next) {
    await page.waitForFunction(brief => Object.keys(sessionStorage)
      .some(key => key.includes('thread') && sessionStorage.getItem(key)?.includes(brief)), next.brief);
  }

  async function detailActivity(label) {
    for (const name of ['conversation']) {
      const indicator = page.locator(`[data-thread-activity="${name}"]`);
      await indicator.getByText(label, { exact: true }).first().waitFor();
      assert.equal(await indicator.locator('[data-thread-activity-mark]').count(), 1,
        `${name}: list observations do not replace fresh detail activity`);
    }
  }

  async function mount(options = {}) {
    fixture.releaseList();
    generation++;
    const next = snapshot(options);
    fixture.set(next);
    fixture.setList([next]);
    await page.goto('about:blank');
    await page.goto(fixture.base);
    await consumed(next);
    await expectActivity(options.kind ? false : true, options.label ?? activeLabel);
    return next;
  }

  async function refresh(next) {
    const before = fixture.reads.list;
    fixture.setList([next]);
    await until(() => fixture.reads.list > before, 'The existing App list poll requests the next summary');
    await consumed(next);
  }

  await mount();
  assert.equal(fixture.reads.detail, 0, 'The unopened list uses no per-row detail reads');
  await mkdir(evidenceDirectory, { recursive: true });
  await page.screenshot({ path: resolve(evidenceDirectory, 'list-active.png'), fullPage: true });
  await refresh(snapshot({ kind: 'terminal', reason: 'completed', state: 'completed', stage: 'Execution complete', progress: '' }));
  await expectActivity(false, 'Execution complete');
  await page.screenshot({ path: resolve(evidenceDirectory, 'list-completed.png'), fullPage: true });
  console.log('PASS list active -> completed; real App list poll and screenshot evidence.');

  if (!baselineOnly) {
    await refresh(snapshot());
    await expectActivity(false, 'Execution complete');
    console.log('PASS list terminal memory: later same-execution active payload remains static.');

    // Terminal command facts stop old list activity; only a fresh list read can authorize a retry.
    for (const terminal of [
      { reason: 'stopped', state: 'stopped', stage: 'Execution stopped' },
      { reason: 'completed', state: 'completed', stage: 'Execution complete' },
      { reason: 'merged', state: 'failed', stage: 'Merged' },
      { reason: 'failed', state: 'failed', stage: 'Execution failed' },
    ]) {
      const oldList = await mount();
      await row().click();
      await page.getByRole('combobox', { name: 'Message the thread' }).waitFor();
      fixture.holdList();
      const ended = { ...snapshot({ kind: 'terminal', ...terminal, progress: '' }), title: `${title} command ${version}` };
      fixture.command(ended);
      fixture.hold();
      const beforeCommand = fixture.commands.length;
      await page.getByRole('combobox', { name: 'Message the thread' }).fill('Record the execution outcome.');
      await page.getByRole('button', { name: 'Send message' }).click();
      await until(() => fixture.commands.length > beforeCommand, 'The real App command records a terminal execution');
      await page.locator('.detail-pane').getByText(ended.messages.at(-1).text, { exact: true }).waitFor();
      await page.evaluate(() => { window.location.hash = ''; });
      await expectActivity(false, terminal.stage, ended.title);
      const released = { ...oldList, version: ++version, brief: `Released old list response ${version}` };
      fixture.setList([released]);
      fixture.releaseList();
      await consumed(released);
      await expectActivity(false, terminal.stage);
      fixture.release();
    }

    // Retry belongs to a failed execution, not a stopped one.
    const failed = await mount({ kind: 'terminal', reason: 'failed', state: 'failed', stage: 'Execution failed', progress: '', label: 'Execution failed' });
    await row().click();
    await page.getByRole('combobox', { name: 'Message the thread' }).waitFor();
    fixture.holdList();
    generation++;
    const retry = { ...snapshot(), title: `${title} retry ${version}` };
    fixture.command(retry);
    fixture.hold();
    const beforeRetry = fixture.commands.length;
    await page.getByRole('combobox', { name: 'Message the thread' }).fill('Retry this work in a new execution.');
    await page.getByRole('button', { name: 'Send message' }).click();
    await until(() => fixture.commands.length > beforeRetry, 'An explicit retry uses the actual command path');
    assert.equal(fixture.commands.at(-1).action, 'message');
    await page.locator('.detail-pane').getByText(retry.messages.at(-1).text, { exact: true }).waitFor();
    await page.evaluate(() => { window.location.hash = ''; });
    await expectActivity(false, 'Execution failed', retry.title);
    const oldFailed = { ...failed, version: ++version, brief: `Released failed list response ${version}` };
    fixture.setList([oldFailed]);
    fixture.releaseList();
    await consumed(oldFailed);
    await expectActivity(false, 'Execution failed');
    const retryList = { ...retry, version: ++version, brief: `Authorized retry list response ${version}` };
    await refresh(retryList);
    await expectActivity(true, activeLabel, retry.title);
    fixture.release();
    console.log('PASS terminal commands suppress consumed old list payloads; failed retry moves only after its own successful list response.');

    const outcomes = [
      { name: 'failed', kind: 'terminal', reason: 'failed', state: 'failed', stage: 'Execution failed', progress: '', label: 'Execution failed' },
      { name: 'stopped', kind: 'terminal', reason: 'stopped', state: 'stopped', stage: 'Execution stopped', progress: '', label: 'Execution stopped' },
      { name: 'merged', kind: 'terminal', reason: 'merged', state: 'failed', stage: 'Merged', progress: 'Last edit before merge', label: 'Merged' },
      { name: 'waiting', kind: 'waiting', reason: 'question', state: 'waiting', stage: 'Waiting for your answer', progress: '', label: 'Waiting for your answer' },
      { name: 'parked-other-person', kind: 'waiting', reason: 'question', state: 'waiting', attentionState: 'Working', stage: 'Waiting for an answer', progress: '', label: 'Waiting for an answer' },
      { name: 'failed-turn-with-progress-heading', kind: 'waiting', reason: 'failed_turn', state: 'running', attentionState: 'Working', stage: 'Execution in progress', progress: 'Editing files', label: 'Execution needs attention' },
      { name: 'ready-with-progress-heading', kind: 'waiting', reason: 'ready', state: 'ready', attentionState: 'Working', stage: 'Execution in progress', progress: 'Editing files', label: 'Waiting for a message' },
      { name: 'suspended', kind: 'asleep', reason: 'suspended', state: 'running', workspace: { phase: 'suspended' }, label: 'Paused' },
    ];
    for (const outcome of outcomes) {
      await mount();
      const next = snapshot(outcome);
      if (outcome.name === 'merged') {
        assert.equal(next.teamWork.state, 'failed');
        assert.equal(next.teamWork.attention.state, 'Done');
        assert.equal(next.state, 'Done');
        assert.equal(next.teamWork.activity.reason, 'merged');
      }
      if (outcome.name.endsWith('-with-progress-heading')) {
        assert.equal(next.teamWork.state, outcome.state);
        assert.equal(next.teamWork.attention.state, 'Working');
        assert.equal(next.teamWork.attention.stage, 'Execution in progress');
        assert.equal(next.teamWork.progress, 'Editing files');
        assert.equal(next.teamWork.activity.kind, 'waiting');
        assert.equal(next.teamWork.activity.reason, outcome.reason);
      }
      await refresh(next);
      await expectActivity(false, outcome.label);
    }
    await mount({ kind: 'terminal', reason: 'completed', state: 'completed', stage: 'Execution complete', progress: '', label: 'Execution complete' });
    await expectActivity(false, 'Execution complete');
    console.log('PASS failed/stopped/merged/waiting/suspended and terminal-at-mount: exact static labels and no marks.');

    await mount();
    for (const status of [401, 403, 404, 500, 'network']) {
      const before = fixture.reads.list;
      fixture.failList(status);
      await until(() => fixture.reads.list > before, `The actual list poll attempts refresh ${status}`);
      await expectActivity(false, activeLabel + staleSuffix);
      await refresh(snapshot());
      await expectActivity(true, activeLabel);
    }
    console.log('PASS list refresh failures and recovery: retained status is stale and static until success.');

    fixture.holdList();
    await page.reload();
    await expectActivity(false, activeLabel + staleSuffix);
    await page.waitForTimeout(150);
    await expectActivity(false, activeLabel + staleSuffix);
    fixture.releaseList();
    await expectActivity(true, activeLabel);
    console.log('PASS session cache hydration: no movement before the first fresh list response.');

    // A wake starts a list read at once and changes nothing else.
    fixture.holdList();
    const beforeFocus = fixture.reads.list;
    await page.evaluate(() => {
      Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
      Object.defineProperty(document, 'hidden', { configurable: true, get: () => true });
      document.dispatchEvent(new Event('visibilitychange'));
      Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' });
      Object.defineProperty(document, 'hidden', { configurable: true, get: () => false });
      document.dispatchEvent(new Event('visibilitychange'));
      window.dispatchEvent(new Event('focus'));
    });
    await until(() => fixture.reads.list > beforeFocus, 'A wake causes a real list request at once');
    await page.waitForTimeout(150);
    await expectActivity(true, activeLabel);
    fixture.releaseList();
    await expectActivity(true, activeLabel);
    // A return after longer than the limit is out of date by its age until the read it starts answers.
    fixture.holdList();
    await page.evaluate(() => {
      Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
      Object.defineProperty(document, 'hidden', { configurable: true, get: () => true });
      document.dispatchEvent(new Event('visibilitychange'));
    });
    await page.waitForTimeout(15500);
    const beforeWake = fixture.reads.list;
    await page.evaluate(() => {
      Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' });
      Object.defineProperty(document, 'hidden', { configurable: true, get: () => false });
      document.dispatchEvent(new Event('visibilitychange'));
      window.dispatchEvent(new Event('focus'));
    });
    await until(() => fixture.reads.list > beforeWake, 'Wake causes a real fresh list request');
    await expectActivity(false, activeLabel + staleSuffix);
    fixture.releaseList();
    await expectActivity(true, activeLabel);
    await page.evaluate(() => { delete document.visibilityState; delete document.hidden; });
    console.log('PASS wake: list rows keep fresh observations across a wake; a long absence is out of date until the poll answers.');

    fixture.holdList();
    await page.waitForTimeout(15500);
    await expectActivity(false, activeLabel + staleSuffix);
    fixture.releaseList();
    await expectActivity(true, activeLabel);
    console.log('PASS browser-clock freshness expires while the single list request hangs.');

    const accepted = await mount();
    const equalVersion = threadSnapshot({ generation, version: accepted.version, kind: 'waiting', reason: 'question', state: 'waiting', stage: 'Waiting for your answer', progress: '' });
    await refresh(equalVersion);
    await expectActivity(false, 'Waiting for your answer');
    await refresh(accepted);
    await expectActivity(true, activeLabel);
    const rejected = { ...accepted, version: accepted.version - 1 };
    fixture.setList([rejected]);
    await page.waitForTimeout(15500);
    await expectActivity(false, activeLabel + staleSuffix);
    await refresh(snapshot());
    await expectActivity(true, activeLabel);
    console.log('PASS equal-version activity changes are accepted; rejected old versions never renew retained freshness.');

    const currentResource = await mount();
    await cached(currentResource);
    const retainedResource = await page.evaluate(id =>
      JSON.parse(sessionStorage.getItem('studio:owner:thread-list:org')).find(item => item.id === id), threadId);
    const olderTerminal = {
      ...snapshot({ version: currentResource.version - 1, kind: 'terminal', reason: 'completed', state: 'completed', stage: 'Execution complete', progress: '' }),
      title: 'Rejected older terminal title',
      brief: 'Rejected older terminal description',
    };
    const terminalResponse = page.waitForResponse(response =>
      new URL(response.url()).pathname === '/api/v1/threads' && response.status() === 200);
    fixture.setList([olderTerminal]);
    await (await terminalResponse).finished();
    await expectActivity(false, 'Execution complete');
    await consumed(currentResource);
    assert.equal(await row(olderTerminal.title).count(), 0, 'Rejected terminal resource fields do not replace the retained title');
    assert.deepEqual(await page.evaluate(id =>
      JSON.parse(sessionStorage.getItem('studio:owner:thread-list:org')).find(item => item.id === id), threadId),
    retainedResource, 'A returned older terminal latches activity without replacing any retained resource data');
    const laterSameExecution = snapshot();
    await refresh(laterSameExecution);
    await expectActivity(false, 'Execution complete');
    console.log('PASS older-resource terminal facts survive rejection; retained data stays unchanged and later same-execution active cannot reanimate.');

    const children = await mount();
    children.records.artifacts = [{ id: 'artifact-1', documentId: 'document-1', threadId, kind: 'spec', title: 'Artifact child', path: null, status: 'draft', reviews: [], pinned: false, revision: 1, version: 1 }];
    children.records.prototypes = [{ id: 'prototype-1', threadId, revision: 1, versionId: 'version-1', brief: '' }];
    children.discussions = [{ id: 'discussion-1', ownerId: threadId, parentId: null, title: 'Discussion child', handoff: '', pinned: false, lastMessage: null }];
    await refresh(children);
    await expectActivity(true, activeLabel);
    for (const [name, label] of [['Artifact child', 'No action needed'], ['Prototype', 'In progress'], ['Discussion child', 'In progress']]) {
      await row(name).waitFor();
      assert.equal(await row(name).locator('.list-row-trailing').innerText(), label, `${name}: unchanged native child output`);
      assert.equal(await row(name).locator('[data-thread-activity-mark]').count(), 0, `${name}: inherited owner activity cannot pulse`);
      assert.equal(await row(name).locator('[data-thread-activity="list"]').count(), 0, `${name}: no root-only activity surface`);
    }
    console.log('PASS synthetic artifact/prototype/discussion children retain their labels and never pulse.');

    await mount();
    const detail = snapshot({ stage: 'Detail execution', progress: 'Detail-only headline' });
    fixture.set(detail);
    await row().click();
    await page.getByRole('combobox', { name: 'Message the thread' }).waitFor();
    await detailActivity('Detail execution · Detail-only headline');
    const starting = snapshot({ kind: 'starting', reason: 'execution_starting', stage: 'Starting', progress: '' });
    fixture.setList([starting]);
    await cached(starting);
    await detailActivity('Detail execution · Detail-only headline');
    for (const failure of ['unknown', 500]) {
      if (failure === 'unknown') {
        const unknown = snapshot({ kind: 'unknown', reason: 'unavailable', stage: 'Unrelated unknown headline', progress: '' });
        fixture.setList([unknown]);
        await cached(unknown);
        await detailActivity('Detail execution · Detail-only headline');
        await page.evaluate(() => { window.location.hash = ''; });
        await consumed(unknown);
      } else {
        await row().click();
        await page.getByRole('combobox', { name: 'Message the thread' }).waitFor();
        const beforeFailure = fixture.reads.list;
        const response = page.waitForResponse(response => new URL(response.url()).pathname === '/api/v1/threads' && response.status() === 500);
        fixture.failList(500);
        await until(() => fixture.reads.list > beforeFailure, 'The offscreen list issues the failing refresh');
        await (await response).finished();
        await detailActivity('Detail execution · Detail-only headline');
        await page.evaluate(() => { window.location.hash = ''; });
      }
      // A fresh read that cannot confirm the execution says what it read (the row's own status),
      // never that it is out of date; only the failed refresh is, keeping the last confirmed label.
      if (failure === 'unknown') {
        const trailing = row(title).locator('.list-row-trailing');
        await page.waitForFunction(() => !document.querySelector('.thread-list [data-thread-activity="list"]')?.textContent.includes('Starting'));
        const label = (await trailing.innerText()).trim();
        assert.ok(label && !label.includes(staleSuffix.trim()), `A fresh unknown read is not out of date: ${label}`);
        assert.equal(await row(title).locator('[data-thread-activity-mark]').count(), 0);
      } else await expectActivity(false, 'Starting…' + staleSuffix);
    }
    console.log('PASS offscreen list: a fresh unknown shows its own label, a failure keeps Starting as out of date; detail stays fresh and independent.');

    generation++;
    const wakeRows = Array.from({ length: 100 }, (_, index) => ({
      ...snapshot(), id: `wake-paged-${index}`, title: `Wake paged thread ${index}`,
    }));
    fixture.setList(wakeRows, { paginate: true });
    await page.goto(fixture.base);
    await expectActivity(true, activeLabel, 'Wake paged thread 0');
    fixture.holdList();
    await page.getByRole('button', { name: 'Load more threads', exact: true }).evaluate(button => button.click());
    await until(() => fixture.pendingListSearches.some(search => new URLSearchParams(search).get('cursor') === '50'),
      'The real loadMore request is held before wake');
    await page.evaluate(() => {
      Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
      Object.defineProperty(document, 'hidden', { configurable: true, get: () => true });
      document.dispatchEvent(new Event('visibilitychange'));
      Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' });
      Object.defineProperty(document, 'hidden', { configurable: true, get: () => false });
      document.dispatchEvent(new Event('visibilitychange'));
    });
    await until(() => fixture.pendingListSearches.some(search => !new URLSearchParams(search).has('cursor')),
      'The post-wake poll is independently held');
    // Rows a loadMore returns are observed when it answers: fresh by their own age, whatever the wake.
    fixture.releaseList({ cursor: '50', keepHeld: true });
    await consumed(wakeRows[50]);
    await expectActivity(true, activeLabel, 'Wake paged thread 50');
    await expectActivity(true, activeLabel, 'Wake paged thread 0');
    fixture.releaseList();
    await expectActivity(true, activeLabel, 'Wake paged thread 50');
    await page.evaluate(() => { delete document.visibilityState; delete document.hidden; });
    console.log('PASS loadMore crossing a wake: returned rows are fresh by their own observation.');

    // The poll is capped at 500; a loaded 501st row survives merges but is never returned again.
    generation++;
    const tailTitle = 'Retained tail';
    const rows = Array.from({ length: 501 }, (_, index) => ({
      ...snapshot(), id: `paged-${index}`, title: index === 500 ? tailTitle : `Paged thread ${index}`,
    }));
    fixture.setList(rows, { paginate: true });
    await page.goto(fixture.base);
    while (!(await row(tailTitle).count())) {
      const loadMore = page.getByRole('button', { name: 'Load more threads', exact: true });
      await loadMore.waitFor();
      const beforeCount = await page.locator('.thread-list .list-row-title').count();
      // Avoid scrolling the button into its IntersectionObserver and triggering a second load.
      await loadMore.evaluate(button => button.click());
      await page.waitForFunction(count =>
        document.querySelectorAll('.thread-list .list-row-title').length > count, beforeCount);
    }
    await consumed(rows[500]);
    await expectActivity(true, activeLabel, tailTitle);
    const beforeTailPoll = fixture.reads.list;
    await until(() => fixture.reads.list > beforeTailPoll, 'A successful unrelated poll returns only the first 500 summaries');
    await page.waitForTimeout(15500);
    await expectActivity(false, activeLabel + staleSuffix, tailTitle);
    await expectActivity(true, activeLabel, 'Paged thread 0');
    console.log('PASS retained, nonreturned tail expires despite repeated successful polls for unrelated rows.');
  }

  // One refresh must not announce every row: list rows are plain text, not live regions.
  const surfaces = await page.locator('[data-thread-activity="list"]').all();
  assert.ok(surfaces.length > 0, 'An activity surface is shown');
  for (const surface of surfaces) {
    assert.equal(await surface.locator('[role="status"], [aria-live]').count(), 0, 'List rows are not live regions');
  }
  assert.deepEqual(errors, [], 'No App page errors');
  console.log(`PASS list activity ${baselineOnly ? 'baseline' : 'D2 scenarios'}; evidence: ${evidenceDirectory}`);
} finally {
  try { await browser?.close(); } finally { await fixture.close(); }
}
