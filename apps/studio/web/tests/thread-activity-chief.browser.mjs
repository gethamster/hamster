import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createActivityFixture, staleSuffix, threadId, threadSnapshot } from './thread-activity-fixture.mjs';

const evidenceArgument = process.argv.find(argument => argument.startsWith('--evidence-dir='));
const evidenceDirectory = resolve(evidenceArgument?.slice('--evidence-dir='.length)
  || process.env.THREAD_ACTIVITY_EVIDENCE_DIR
  || fileURLToPath(new URL('../../../../scratch/thread-activity', import.meta.url)));
const fixture = await createActivityFixture({ chief: true });
let browser;
let version = 0;
let generation = 0;
let eventIndex = 0;
const errors = [];
const activeLabel = 'In progress';
const event = (type, data) => ({ type, meta: { id: `chief-event-${++eventIndex}` }, data });
const created = (turnId = 'created-turn', id = threadId, toolName = 'create_thread') => event('action.result', {
  turnId, stepIndex: 0, result: { toolName, output: { threadId: id } },
});
const history = (ending = 'turn.completed') => [
  event('session.started', { sessionId: 'chief-session' }),
  event('turn.started', { turnId: 'created-turn' }),
  event('message.received', { turnId: 'created-turn', message: 'Start this work' }),
  created(),
  event('message.completed', { turnId: 'created-turn', stepIndex: 0, message: 'I created the requested work.' }),
  event(ending, { turnId: 'created-turn' }),
];
const snapshot = options => {
  const next = threadSnapshot({ generation, version: ++version, ...options });
  return { ...next, title: `Chief child response ${next.version}` };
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
  await page.addInitScript(origin => {
    if (location.origin === origin) sessionStorage.setItem('studio:owner:org:project:chief', 'activity-chief');
  }, new URL(fixture.base).origin);
  const reference = () => page.locator(`[data-chief-thread-reference="${threadId}"]`);
  async function expectActivity(animate, label) {
    await reference().waitFor({ state: 'visible' });
    await page.waitForFunction(({ id, animate, label }) => {
      const rows = document.querySelectorAll(`[data-chief-thread-reference="${id}"]`);
      const status = rows[0]?.querySelector('[data-thread-activity="chief"]');
      return rows.length === 1 && status?.textContent.trim() === label
        && status.querySelectorAll('[data-thread-activity-mark]').length === (animate ? 1 : 0);
    }, { id: threadId, animate, label });
    const indicator = reference().locator('[data-thread-activity="chief"]');
    assert.equal((await indicator.innerText()).trim(), label, 'Exact child status');
    assert.equal(await indicator.locator('[data-thread-activity-mark]').count(), animate ? 1 : 0);
    assert.equal(await reference().count(), 1, 'One structured reference per created thread and turn');
  }
  async function chiefIdle() {
    assert.equal(await page.getByRole('log', { name: 'Conversation', exact: true }).getAttribute('aria-busy'), 'false');
    assert.equal(await page.getByRole('button', { name: 'Waiting for Chief', exact: true }).count(), 0);
    for (const text of ['Working on it…', 'Thinking…']) {
      assert.equal(await page.getByText(text, { exact: true }).count(), 0,
        'The completed Chief turn has no own responding indicator');
    }
  }
  async function consumed(next) {
    // A child created in several turns has a reference per turn; expectActivity checks the single-turn count.
    await reference().first().getByRole('link', { name: next.title, exact: true }).waitFor();
    assert.equal(await reference().first().getByRole('link').getAttribute('href'), `#thread=${threadId}`,
      'The rendered title is a semantic link to the actual child');
  }
  async function mount(options = {}, events = history()) {
    fixture.releaseList();
    generation++;
    const next = snapshot(options);
    fixture.set(next);
    fixture.setList([next]);
    fixture.setChief(events);
    await page.goto('about:blank');
    await page.goto(`${fixture.base}#system`);
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).waitFor();
    await consumed(next);
    await until(() => fixture.chiefStreamCount > 0, 'Chief opens its existing conversation stream');
    return next;
  }
  async function refresh(next) {
    const before = fixture.reads.list;
    fixture.setList([next]);
    await until(() => fixture.reads.list > before, 'The existing organization summary poll requests the next child status');
    await consumed(next);
  }
  function noChildTransport(detailBefore = 0) {
    assert.equal(fixture.reads.detail, detailBefore, 'Chief never GETs a child detail to observe activity');
    assert.ok(fixture.streamReads.every(path => path === '/api/v1/conversations/activity-chief/stream'),
      `Only the existing Chief stream is opened: ${fixture.streamReads.join(', ')}`);
  }

  await mount();
  await expectActivity(true, activeLabel);
  // The title link reads as part of its row: the row's text size, on the status label's baseline.
  const typeset = await reference().evaluate(row => [row.querySelector('a'), row.querySelector('[data-thread-activity="chief"] span:last-child')].map(node => {
    const marker = document.createElement('span');
    marker.style.cssText = 'display:inline-block;width:0;height:0;vertical-align:baseline';
    node.appendChild(marker);
    const baseline = marker.getBoundingClientRect().top;
    marker.remove();
    const style = getComputedStyle(node);
    return { fontSize: style.fontSize, lineHeight: style.lineHeight, baseline, decoration: style.textDecorationLine };
  }));
  const [link, statusLabel] = typeset;
  assert.deepEqual([link.fontSize, link.lineHeight], [statusLabel.fontSize, statusLabel.lineHeight], `The link uses its row's text size: ${JSON.stringify(typeset)}`);
  assert.equal(link.baseline, statusLabel.baseline, `The link sits on the status label's baseline: ${JSON.stringify(typeset)}`);
  assert.equal(link.decoration, 'underline', 'The link still looks like a link');
  await chiefIdle();
  noChildTransport();
  await mkdir(evidenceDirectory, { recursive: true });
  await page.screenshot({ path: resolve(evidenceDirectory, 'chief-active.png'), fullPage: true });
  await refresh(snapshot({ kind: 'terminal', reason: 'completed', state: 'completed', stage: 'Execution complete', progress: '' }));
  await expectActivity(false, 'Execution complete');
  await chiefIdle();
  await page.screenshot({ path: resolve(evidenceDirectory, 'chief-completed.png'), fullPage: true });
  await refresh(snapshot());
  await expectActivity(false, 'Execution complete');

  const outcomes = [
    { kind: 'terminal', reason: 'completed', state: 'completed', stage: 'Execution complete', progress: '', label: 'Execution complete' },
    { kind: 'terminal', reason: 'failed', state: 'failed', stage: 'Execution failed', progress: '', label: 'Execution failed' },
    { kind: 'terminal', reason: 'stopped', state: 'stopped', stage: 'Execution stopped', progress: '', label: 'Execution stopped' },
    { kind: 'terminal', reason: 'merged', state: 'failed', stage: 'Merged', progress: 'Last edit before merge', label: 'Merged' },
    { kind: 'waiting', reason: 'question', state: 'waiting', stage: 'Waiting for your answer', progress: '', label: 'Waiting for your answer' },
    { kind: 'asleep', reason: 'suspended', state: 'running', workspace: { phase: 'suspended' }, label: 'Paused' },
  ];
  for (const outcome of outcomes) {
    await mount();
    await expectActivity(true, activeLabel);
    const next = snapshot(outcome);
    if (outcome.reason === 'merged') assert.equal(next.teamWork.state, 'failed');
    await refresh(next);
    await expectActivity(false, outcome.label);
    if (outcome.kind === 'terminal') {
      await refresh(snapshot());
      await expectActivity(false, outcome.label);
    }
    await mount(outcome);
    await expectActivity(false, outcome.label);
  }
  noChildTransport();

  await mount();
  for (const status of [401, 403, 404]) {
    const before = fixture.reads.list;
    fixture.failList(status);
    await until(() => fixture.reads.list > before, `The summary poll attempts refresh ${status}`);
    await expectActivity(false, activeLabel + staleSuffix);
    await refresh(snapshot());
    await expectActivity(true, activeLabel);
  }
  fixture.holdList();
  await page.reload();
  await expectActivity(false, activeLabel + staleSuffix);
  fixture.releaseList();
  await expectActivity(true, activeLabel);
  // A wake requests a fresh summary at once and changes nothing else: the reference keeps its mark.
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
  await until(() => fixture.reads.list > beforeFocus, 'Wake requests a fresh organization summary');
  await page.waitForTimeout(150);
  await expectActivity(true, activeLabel);
  fixture.releaseList();
  await expectActivity(true, activeLabel);
  // A return after longer than the limit is out of date by its age until the summary answers.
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
  await until(() => fixture.reads.list > beforeWake, 'A long-absent wake requests a fresh organization summary');
  await expectActivity(false, activeLabel + staleSuffix);
  fixture.releaseList();
  await expectActivity(true, activeLabel);
  await page.evaluate(() => { delete document.visibilityState; delete document.hidden; });
  fixture.holdList();
  await page.waitForTimeout(15500);
  await expectActivity(false, activeLabel + staleSuffix);
  fixture.releaseList();
  await expectActivity(true, activeLabel);
  noChildTransport();

  // Only a structured top-level create_thread output can make a reference.
  await mount({}, [
    event('session.started', { sessionId: 'chief-session' }),
    event('turn.started', { turnId: 'unrelated' }),
    created('unrelated', 'not-a-created-child', 'inspect_thread'),
    event('message.completed', { turnId: 'unrelated', message: 'I created thread prose-only-child; output.threadId=prose-only-child' }),
    event('turn.completed', { turnId: 'unrelated' }),
    ...history(),
  ]);
  await expectActivity(true, activeLabel);
  assert.equal(await page.locator('[data-chief-thread-reference]').count(), 1,
    'Unrelated tool output and assistant prose do not invent extra child references');
  const replay = created();
  fixture.emitChief([replay, replay, event('message.completed', { turnId: 'replay-barrier', message: 'Replay consumed' }), event('turn.completed', { turnId: 'replay-barrier' })]);
  await page.getByText('Replay consumed', { exact: true }).waitFor();
  await expectActivity(true, activeLabel);

  await mount({}, [
    event('session.started', { sessionId: 'chief-session' }),
    event('message.completed', { turnId: 'preceding', message: 'Before the tool result' }),
    event('turn.completed', { turnId: 'preceding' }),
    event('turn.started', { turnId: 'orphan' }),
    created('orphan'),
    event('turn.completed', { turnId: 'orphan' }),
  ]);
  await expectActivity(true, activeLabel);
  const orphanPlacement = await reference().evaluate(element => ({
    insideBubble: !!element.closest('.chat-message'),
    precedingText: element.previousElementSibling?.textContent,
  }));
  assert.equal(orphanPlacement.insideBubble, false, 'Orphan structured status is outside the preceding message bubble');
  assert.match(orphanPlacement.precedingText ?? '', /Before the tool result/,
    'Orphan status remains at its tool-result point immediately after the preceding message');
  fixture.emitChief([
    event('message.completed', { turnId: 'orphan', stepIndex: 0, message: 'Assistant arrived after the creation result' }),
    event('turn.completed', { turnId: 'orphan' }),
  ]);
  await page.getByText('Assistant arrived after the creation result', { exact: true }).waitFor();
  await expectActivity(true, activeLabel);
  assert.match(await reference().evaluate(element => element.closest('.chat-message-assistant')?.textContent ?? ''), /Assistant arrived after the creation result/,
    'The structured anchor moves under its own assistant when it arrives');

  // The projector deduplicates per turn, so the same child created in two turns keeps one anchor under each assistant.
  await mount({}, [
    ...history(),
    event('turn.started', { turnId: 'second-turn' }),
    event('message.received', { turnId: 'second-turn', message: 'Start it again' }),
    created('second-turn'),
    event('message.completed', { turnId: 'second-turn', stepIndex: 0, message: 'I created it again.' }),
    event('turn.completed', { turnId: 'second-turn' }),
  ]);
  await page.getByText('I created it again.', { exact: true }).waitFor();
  await reference().first().locator('[data-thread-activity="chief"]').getByText(activeLabel, { exact: true }).waitFor();
  const anchors = await reference().evaluateAll(elements => elements.map(element => element.closest('.chat-message-assistant')?.textContent ?? ''));
  assert.equal(anchors.length, 2, 'A child created in two turns keeps a reference in each turn');
  assert.match(anchors[0], /I created the requested work\./, 'The first reference stays under its own turn');
  assert.match(anchors[1], /I created it again\./, 'The second reference sits under its own turn');

  await mount({}, [
    event('session.started', { sessionId: 'chief-session' }),
    event('turn.started', { turnId: 'orphan-first' }),
    created('orphan-first'),
    event('turn.completed', { turnId: 'orphan-first' }),
  ]);
  await expectActivity(true, activeLabel);
  assert.equal(await page.locator('.conversation .messages .chat-message').count(), 0,
    'An orphan before all rendered messages needs no invented assistant prose');
  await mount({}, history('turn.failed'));
  await expectActivity(true, activeLabel);
  await chiefIdle();
  noChildTransport();

  // Summary resolution is organization-wide, not restricted to Chief's selected project.
  const otherProject = { ...snapshot(), projectId: 'other-project', project: 'Other project' };
  await refresh(otherProject);
  await expectActivity(true, activeLabel);
  const missingVersion = ++version;
  fixture.setList([]);
  await page.waitForResponse(response => new URL(response.url()).pathname === '/api/v1/threads' && response.status() === 200);
  await expectActivity(false, activeLabel + staleSuffix);
  await refresh({ ...otherProject, version: missingVersion + 1, title: `Readable again ${missingVersion}` });
  await expectActivity(true, activeLabel);

  // The semantic link navigates to the child, then an explicit failed retry is shared back to Chief.
  const failed = snapshot(outcomes[1]);
  await refresh(failed);
  await expectActivity(false, 'Execution failed');
  fixture.set(failed);
  const detailBefore = fixture.reads.detail;
  await reference().getByRole('link', { name: failed.title, exact: true }).click();
  await page.getByRole('combobox', { name: 'Message the thread' }).waitFor();
  assert.equal(new URL(page.url()).hash, `#thread=${threadId}`);
  assert.ok(fixture.reads.detail > detailBefore, 'Clicking the actual child link loads that child detail');
  fixture.holdList();
  generation++;
  const retry = snapshot();
  fixture.command(retry);
  fixture.hold();
  const beforeRetry = fixture.commands.length;
  await page.getByRole('combobox', { name: 'Message the thread' }).fill('Retry this failed work in a new execution.');
  await page.getByRole('button', { name: 'Send message', exact: true }).click();
  await until(() => fixture.commands.length > beforeRetry, 'Explicit retry uses the existing command path');
  assert.equal(fixture.commands.at(-1).action, 'message');
  await page.locator('.detail-pane').getByText(retry.messages.at(-1).text, { exact: true }).waitFor();
  await page.evaluate(() => { window.location.hash = 'system'; });
  await consumed(retry);
  const detailReadsAfterNavigation = fixture.reads.detail;
  // The reference keeps the list's own recent observation of the failed execution: navigation does
  // not make it out of date, and the detail-only retry does not animate it.
  await expectActivity(false, 'Execution failed');
  const oldFailed = { ...failed, version: ++version, title: `Consumed failed response ${version}` };
  fixture.setList([oldFailed]);
  fixture.releaseList();
  await consumed(oldFailed);
  await expectActivity(false, 'Execution failed');
  await refresh({ ...retry, version: ++version, title: `Authorized retry response ${version}` });
  await expectActivity(true, activeLabel);
  fixture.release();
  noChildTransport(detailReadsAfterNavigation);

  // One refresh must not announce every row: chief thread references are plain text, not live regions.
  const surfaces = await page.locator('[data-thread-activity="chief"]').all();
  assert.ok(surfaces.length > 0, 'An activity surface is shown');
  for (const surface of surfaces) {
    assert.equal(await surface.locator('[role="status"], [aria-live]').count(), 0, 'Chief thread references are not live regions');
  }
  assert.deepEqual(errors, [], 'No App page errors');
  console.log(`PASS Chief structured child activity, shared summary lifecycle, protocol anchoring and navigation; evidence: ${evidenceDirectory}`);
} finally {
  try { await browser?.close(); } finally { await fixture.close(); }
}
