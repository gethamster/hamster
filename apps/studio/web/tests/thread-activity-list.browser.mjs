import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createActivityFixture, elapse, evidence, evidenceDirectory, settle, staleSuffix, threadId, threadSnapshot, title, until } from './thread-activity-fixture.mjs';
import { scrollToThread } from './thread-rows.mjs';
import { noToast } from './toasts.mjs';

const fixture = await createActivityFixture();
let browser;
let version = 0;
let generation = 0;
const errors = [];
const activeLabel = 'In progress';
const threadsHash = '#threads';
const listCacheKey = 'studio:owner:thread-list:org:project';
let stamps = 0;
/** A later update time at each call. A row shows no description, so its time says which response it is from. */
const stamp = () => new Date(Date.parse('2026-11-12T12:00:00.000Z') + ++stamps * 1000).toISOString();
const snapshot = options => {
  const next = threadSnapshot({ generation, version: ++version, ...options });
  return { ...next, brief: `List response ${next.version}`, updatedAt: stamp() };
};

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
  const row = (name = title) => page.locator('.thread-list .list-row')
    .filter({ has: page.getByRole('button', { name, exact: true }) });
  const openRow = () => row().locator('.list-row-title').click();
  const showList = () => page.evaluate(hash => { window.location.hash = hash; }, threadsHash);

  async function expectActivity(animate, label, name = title) {
    const target = row(name);
    await target.waitFor({ state: 'visible' });
    await target.scrollIntoViewIfNeeded();
    const indicator = target.locator('[data-thread-activity="list"]');
    await indicator.waitFor({ state: 'visible' });
    await page.waitForFunction(({ name, label, animate }) => {
      const target = Array.from(document.querySelectorAll('.thread-list .list-row'))
        .find(row => row.querySelector('.list-row-title')?.textContent.trim() === name);
      const indicator = target?.querySelector('[data-thread-activity="list"]');
      return indicator && target.querySelector('.list-row-trailing')?.innerText.trim() === label
        && indicator.querySelectorAll('[data-thread-activity-mark]').length === (animate ? 1 : 0);
    }, { name, label, animate });
    assert.equal((await target.locator('.list-row-trailing').innerText()).trim(), label, `${name}: exact list status`);
    assert.equal(await indicator.locator('[data-thread-activity-mark]').count(), animate ? 1 : 0,
      `${name}: ${animate ? 'fresh active mark' : 'static label without a mark'}`);
  }

  /** The row shows the response `next`: its title, and the update time no other response has. */
  async function consumed(next) {
    const target = row(next.title);
    await target.waitFor({ state: 'visible' });
    await target.scrollIntoViewIfNeeded();
    await target.locator(`time[datetime="${next.updatedAt}"]`).waitFor();
  }

  /** The list opens on open threads, so a thread that ended leaves it. Under every status its row
   * shows the list's own word for it, and no activity. */
  async function expectFinished(next) {
    await page.getByText('No open threads.', { exact: true }).waitFor();
    assert.equal(await row(next.title).count(), 0, 'A finished thread is not listed among the open ones');
    await page.getByRole('button', { name: 'Show all statuses', exact: true }).click();
    await consumed(next);
    const trailing = row(next.title).locator('.list-row-trailing');
    assert.equal((await trailing.innerText()).trim(), 'Done', 'A successful end reads as Done');
    assert.equal(await trailing.locator('[data-thread-activity="list"]').count(), 0, 'and shows no activity');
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

  /** A new execution on a list that is opened anew. */
  async function load(options = {}) {
    fixture.releaseList();
    generation++;
    const next = snapshot(options);
    fixture.set(next);
    fixture.setList([next]);
    await page.goto('about:blank');
    await page.goto(`${fixture.base}${threadsHash}`);
    return next;
  }

  async function mount(options = {}) {
    const next = await load(options);
    await consumed(next);
    await expectActivity(options.kind ? false : true, options.label ?? activeLabel);
    return next;
  }

  async function serve(next) {
    const before = fixture.reads.list;
    fixture.setList([next]);
    await until(() => fixture.reads.list > before, 'The App list poll requests the next summary');
  }

  async function refresh(next) {
    await serve(next);
    await consumed(next);
  }

  await mount();
  assert.equal(fixture.reads.detail, 0, 'The unopened list uses no per-row detail reads');
  await evidence(page, 'list-active.png');
  const completed = snapshot({ kind: 'terminal', reason: 'completed', state: 'completed', stage: 'Execution complete', progress: '' });
  await serve(completed);
  await expectFinished(completed);
  await evidence(page, 'list-completed.png');
  console.log(`PASS list active -> completed through the real App list poll${evidenceDirectory ? `; captures: ${evidenceDirectory}` : ''}.`);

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
    await openRow();
    await page.getByRole('combobox', { name: 'Comment on the thread' }).waitFor();
    fixture.holdList();
    const ended = { ...snapshot({ kind: 'terminal', ...terminal, progress: '' }), title: `${title} command ${version}` };
    fixture.command(ended);
    fixture.hold();
    const beforeCommand = fixture.commands.length;
    await page.getByRole('combobox', { name: 'Comment on the thread' }).fill('Record the execution outcome.');
    await page.getByRole('button', { name: 'Post comment' }).click();
    await until(() => fixture.commands.length > beforeCommand, 'The real App command records a terminal execution');
    await page.locator('.detail-pane').getByText(ended.messages.at(-1).text, { exact: true }).waitFor();
    await showList();
    await expectActivity(false, terminal.stage, ended.title);
    const released = { ...oldList, version: ++version, brief: `Released old list response ${version}`, updatedAt: stamp() };
    fixture.setList([released]);
    fixture.releaseList();
    await consumed(released);
    await expectActivity(false, terminal.stage);
    fixture.release();
  }

  // Retry belongs to a failed execution, not a stopped one.
  const failed = await mount({ kind: 'terminal', reason: 'failed', state: 'failed', stage: 'Execution failed', progress: '', label: 'Execution failed' });
  await openRow();
  await page.getByRole('combobox', { name: 'Comment on the thread' }).waitFor();
  fixture.holdList();
  generation++;
  const retry = { ...snapshot(), title: `${title} retry ${version}` };
  fixture.command(retry);
  fixture.hold();
  const beforeRetry = fixture.commands.length;
  await page.getByRole('combobox', { name: 'Comment on the thread' }).fill('Retry this work in a new execution.');
  await page.getByRole('button', { name: 'Post comment' }).click();
  await until(() => fixture.commands.length > beforeRetry, 'A comment uses the actual command path');
  assert.equal(fixture.commands.at(-1).action, 'comment');
  await page.locator('.detail-pane').getByText(retry.messages.at(-1).text, { exact: true }).waitFor();
  await showList();
  await expectActivity(false, 'Execution failed', retry.title);
  const oldFailed = { ...failed, version: ++version, brief: `Released failed list response ${version}`, updatedAt: stamp() };
  fixture.setList([oldFailed]);
  fixture.releaseList();
  await consumed(oldFailed);
  await expectActivity(false, 'Execution failed');
  const retryList = { ...retry, version: ++version, brief: `Authorized retry list response ${version}`, updatedAt: stamp() };
  await refresh(retryList);
  await expectActivity(true, activeLabel, retry.title);
  fixture.release();
  console.log('PASS terminal commands suppress consumed old list payloads; failed retry moves only after its own successful list response.');

  const outcomes = [
    { name: 'failed', kind: 'terminal', reason: 'failed', state: 'failed', stage: 'Execution failed', progress: '', label: 'Execution failed' },
    { name: 'stopped', kind: 'terminal', reason: 'stopped', state: 'stopped', stage: 'Execution stopped', progress: '', finished: true },
    { name: 'merged', kind: 'terminal', reason: 'merged', state: 'failed', stage: 'Merged', progress: 'Last edit before merge', finished: true },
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
    if (outcome.finished) {
      await serve(next);
      await expectFinished(next);
    } else {
      await refresh(next);
      await expectActivity(false, outcome.label);
    }
  }
  await expectFinished(await load({ kind: 'terminal', reason: 'completed', state: 'completed', stage: 'Execution complete', progress: '' }));
  console.log('PASS failed/waiting/suspended: exact static labels and no marks; stopped, merged and terminal-at-mount leave the open list and read Done.');

  await mount();
  for (const status of [401, 403, 404, 500, 'network']) {
    const before = fixture.reads.list;
    fixture.failList(status);
    await until(() => fixture.reads.list > before, `The actual list poll attempts refresh ${status}`);
    if ([401, 403, 404].includes(status)) {
      // A refusal replaces the rows with the server's sentence and a way to try again.
      const list = page.locator('.thread-list');
      await list.getByRole('alert').filter({ hasText: `List refresh failed (${status})` }).waitFor();
      await list.getByRole('button', { name: 'Try again' }).waitFor();
      assert.equal(await row().count(), 0, `${status}: the refusal replaces the rows`);
    } else {
      await expectActivity(false, activeLabel + staleSuffix);
    }
    // A list poll the person did not start never toasts.
    await noToast(page, `No toast after the ${status} list poll`);
    await refresh(snapshot());
    await expectActivity(true, activeLabel);
  }
  console.log('PASS list refresh failures and recovery: a refusal replaces the rows with its sentence; any other failure leaves the status stale and static; a good poll restores it.');

  fixture.holdList();
  await page.reload();
  await expectActivity(false, activeLabel + staleSuffix);
  await settle(page);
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
  await settle(page);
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
  await elapse(page, 15_500);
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
  await elapse(page, 15_500);
  await expectActivity(false, activeLabel + staleSuffix);
  fixture.releaseList();
  await expectActivity(true, activeLabel);
  console.log('PASS browser-clock freshness expires while the single list request hangs.');

  const accepted = await mount();
  const equalVersion = {
    ...threadSnapshot({ generation, version: accepted.version, kind: 'waiting', reason: 'question', state: 'waiting', stage: 'Waiting for your answer', progress: '' }),
    updatedAt: stamp(),
  };
  await refresh(equalVersion);
  await expectActivity(false, 'Waiting for your answer');
  await refresh(accepted);
  await expectActivity(true, activeLabel);
  const rejected = { ...accepted, version: accepted.version - 1 };
  fixture.setList([rejected]);
  await elapse(page, 15_500, '/api/v1/threads');
  await expectActivity(false, activeLabel + staleSuffix);
  await refresh(snapshot());
  await expectActivity(true, activeLabel);
  console.log('PASS equal-version activity changes are accepted; rejected old versions never renew retained freshness.');

  const currentResource = await mount();
  await cached(currentResource);
  const cachedResource = () => page.evaluate(({ key, id }) =>
    JSON.parse(sessionStorage.getItem(key)).find(item => item.id === id), { key: listCacheKey, id: threadId });
  const retainedResource = await cachedResource();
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
  assert.deepEqual(await cachedResource(), retainedResource, 'A returned older terminal latches activity without replacing any retained resource data');
  const laterSameExecution = snapshot();
  await refresh(laterSameExecution);
  await expectActivity(false, 'Execution complete');
  console.log('PASS older-resource terminal facts survive rejection; retained data stays unchanged and later same-execution active cannot reanimate.');

  // A thread's documents, prototypes and discussions open inside it: none of them is a row here.
  await mount();
  const children = snapshot();
  children.records.artifacts = [{ id: 'artifact-1', documentId: 'document-1', threadId, kind: 'spec', title: 'Artifact child', path: null, status: 'draft', reviews: [], pinned: false, revision: 1, version: 1 }];
  children.records.prototypes = [{ id: 'prototype-1', threadId, revision: 1, versionId: 'version-1', brief: '' }];
  children.discussions = [{ id: 'discussion-1', ownerId: threadId, parentId: null, title: 'Discussion child', handoff: '', pinned: false, lastMessage: null }];
  await refresh(children);
  await expectActivity(true, activeLabel);
  for (const name of ['Artifact child', 'Prototype', 'Discussion child']) {
    assert.equal(await page.locator('.thread-list').getByText(name, { exact: true }).count(), 0, `${name}: not listed`);
  }
  assert.equal(await page.locator('.thread-list .list-row').count(), 1, 'Only the thread itself is listed');
  console.log('PASS a thread with a document, a prototype and a discussion stays one row with its own activity.');

  await mount();
  const detail = snapshot({ stage: 'Detail execution', progress: 'Detail-only headline' });
  fixture.set(detail);
  const openDetail = async () => {
    await openRow();
    await page.getByRole('combobox', { name: 'Comment on the thread' }).waitFor();
    await detailActivity('Detail execution · Detail-only headline');
  };
  await openDetail();
  // The list is not read while a thread is open, so what it would say reaches neither page until the return.
  const starting = snapshot({ kind: 'starting', reason: 'execution_starting', stage: 'Starting', progress: '' });
  fixture.setList([starting]);
  const whileOpen = fixture.reads.list;
  await elapse(page, 6000, `/api/v1/threads/${threadId}`);
  assert.equal(fixture.reads.list, whileOpen, 'An open thread leaves the list unread');
  await detailActivity('Detail execution · Detail-only headline');
  await showList();
  await consumed(starting);
  await expectActivity(true, 'Starting…');

  // A fresh read that cannot confirm the execution says what it read (the row's own status),
  // never that it is out of date.
  await openDetail();
  const unknown = snapshot({ kind: 'unknown', reason: 'unavailable', stage: 'Unrelated unknown headline', progress: '' });
  fixture.setList([unknown]);
  await showList();
  await consumed(unknown);
  await page.waitForFunction(() => !document.querySelector('.thread-list [data-thread-activity="list"]')?.textContent.includes('Starting'));
  const unknownLabel = (await row().locator('.list-row-trailing').innerText()).trim();
  assert.ok(unknownLabel && !unknownLabel.includes(staleSuffix.trim()), `A fresh unknown read is not out of date: ${unknownLabel}`);
  assert.equal(await row().locator('[data-thread-activity-mark]').count(), 0);

  // Only a failed refresh is out of date, and it keeps the last confirmed label.
  await openDetail();
  const failedRead = page.waitForResponse(response => new URL(response.url()).pathname === '/api/v1/threads' && response.status() === 500);
  fixture.failList(500);
  await showList();
  await (await failedRead).finished();
  await expectActivity(false, 'Starting…' + staleSuffix);
  console.log('PASS offscreen list: unread while a thread is open; on return a fresh unknown shows its own label, a failure keeps Starting as out of date; detail stays fresh and independent.');

  /** `count` running threads, the newest first, as the server sends them. */
  const pagedRows = (count, name) => {
    const times = Array.from({ length: count }, stamp).reverse();
    return times.map((updatedAt, index) => ({ ...snapshot(), ...name(index), updatedAt }));
  };
  generation++;
  const wakeRows = pagedRows(100, index => ({ id: `wake-paged-${index}`, title: `Wake paged thread ${index}` }));
  fixture.setList(wakeRows, { paginate: true });
  await page.goto('about:blank');
  await page.goto(`${fixture.base}${threadsHash}`);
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
  await scrollToThread(page, row('Wake paged thread 50'), 'The loaded page');
  await consumed(wakeRows[50]);
  await expectActivity(true, activeLabel, 'Wake paged thread 50');
  await scrollToThread(page, row('Wake paged thread 0'), 'The first page');
  await expectActivity(true, activeLabel, 'Wake paged thread 0');
  fixture.releaseList();
  await scrollToThread(page, row('Wake paged thread 50'), 'The loaded page after the poll');
  await expectActivity(true, activeLabel, 'Wake paged thread 50');
  await page.evaluate(() => { delete document.visibilityState; delete document.hidden; });
  console.log('PASS loadMore crossing a wake: returned rows are fresh by their own observation.');

  // The poll is capped at 500; a loaded 501st row survives merges but is never returned again.
  generation++;
  const tailTitle = 'Retained tail';
  const rows = pagedRows(501, index => ({ id: `paged-${index}`, title: index === 500 ? tailTitle : `Paged thread ${index}` }));
  fixture.setList(rows, { paginate: true });
  await page.goto('about:blank');
  await page.goto(`${fixture.base}${threadsHash}`);
  for (let cursor = 50; cursor <= 500; cursor += 50) {
    // The button reads "Loading…" until the page before has joined the list.
    const loadMore = page.getByRole('button', { name: 'Load more threads', exact: true });
    await loadMore.waitFor();
    const loaded = page.waitForResponse(response => new URL(response.url()).searchParams.get('cursor') === String(cursor));
    // Avoid scrolling the button into its IntersectionObserver and triggering a second load.
    await loadMore.evaluate(button => button.click());
    await (await loaded).finished();
  }
  await scrollToThread(page, row(tailTitle), 'The last page');
  await consumed(rows[500]);
  await expectActivity(true, activeLabel, tailTitle);
  const beforeTailPoll = fixture.reads.list;
  await until(() => fixture.reads.list > beforeTailPoll, 'A successful unrelated poll returns only the first 500 summaries');
  await elapse(page, 15_500, '/api/v1/threads');
  await scrollToThread(page, row(tailTitle), 'The tail after the polls');
  await expectActivity(false, activeLabel + staleSuffix, tailTitle);
  await scrollToThread(page, row('Paged thread 0'), 'The polled threads');
  await expectActivity(true, activeLabel, 'Paged thread 0');
  console.log('PASS retained, nonreturned tail expires despite repeated successful polls for unrelated rows.');

  // One refresh must not announce every row: list rows are plain text, not live regions.
  const surfaces = await page.locator('[data-thread-activity="list"]').all();
  assert.ok(surfaces.length > 0, 'An activity surface is shown');
  for (const surface of surfaces) {
    assert.equal(await surface.locator('[role="status"], [aria-live]').count(), 0, 'List rows are not live regions');
  }
  assert.deepEqual(errors, [], 'No App page errors');
  console.log('PASS thread list activity: row freshness, terminal facts, wake, paging and live regions');
} finally {
  try { await browser?.close(); } finally { await fixture.close(); }
}
