import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createActivityFixture, elapse, evidence, threadId, threadSnapshot, until } from './thread-activity-fixture.mjs';

/**
 * A thread that Chief answered, open and visible while Chief's workspace sleeps: the stored
 * answer stays, the page asks no more often than for a thread without an answer (plus the one
 * read of the answer), and it follows the workspace again when that wakes. The same holds for a
 * page opened while the workspace was awake, whose stream goes silent when it stops. It counts on
 * the built page (`npm run build` first): the development one starts every effect twice.
 */
const conversation = 'stored-conversation';
const answered = 'The export keeps the old file names.';
const later = 'The new report has them too.';
const event = (id, text) => ({ type: 'message.completed', meta: { id, at: '2026-11-12T12:01:00.000Z' }, data: { turnId: id, stepIndex: 0, message: text } });
const threadPath = `/api/v1/threads/${threadId}`;
const conversationPath = `/api/v1/conversations/${conversation}`;

const fixture = await createActivityFixture({ built: true });
let browser;
const asleep = { id: conversation, live: false, storedThrough: '1.0' };
const awake = { id: conversation, live: true, storedThrough: null };
let agent = asleep;
let silent = false;
const asked = [];
const count = path => asked.filter(item => item === path).length;
/** How often each path was asked for in the two minutes. */
const tally = () => new Map([...new Set(asked)].map(path => [path, count(path)]));
const errors = [];

try {
  browser = await chromium.launch({
    ...(process.env.CHROME_EXECUTABLE ? { executablePath: process.env.CHROME_EXECUTABLE }
      : process.platform === 'darwin' ? { executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' } : {}),
    headless: true,
  });
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  page.setDefaultTimeout(12000);
  page.on('pageerror', error => errors.push(error.message));
  page.on('request', request => {
    const path = new URL(request.url()).pathname;
    if (path.startsWith('/api/')) asked.push(path);
  });
  // As Studio answers: the repeated read says whether an agent can be followed, and so does the
  // conversation; the stream answers only while one can.
  await page.route('**/api/v1/intelligence/presentation?**', route => {
    const named = new URL(route.request().url()).searchParams.get('conversationId') === conversation;
    return route.fulfill({ json: { inputs: [], records: [], ...(named ? { agent } : {}) } });
  });
  await page.route(`**${conversationPath}`, route => route.fulfill({
    json: { id: conversation, agentSessionId: 'session', events: [event('first', answered)], agent },
  }));
  await page.route(`**${conversationPath}/stream?**`, route => {
    if (!agent.live) return route.fulfill({ status: 503, json: { error: 'Chief’s workspace is asleep.' } });
    // A stream that brings nothing and never ends.
    if (silent) return;
    return route.fulfill({ contentType: 'application/x-ndjson', body: `${JSON.stringify(event('second', later))}\n` });
  });
  await page.clock.install();
  const open = async conversationId => {
    fixture.set({ ...threadSnapshot({ delegated: false }), conversationId });
    await page.goto('about:blank');
    asked.length = 0;
    await page.goto(`${fixture.base}#thread=${threadId}`);
    await page.getByText('Thread detail loaded', { exact: true }).first().waitFor();
  };

  await open(null);
  await elapse(page, 120_000, threadPath);
  const without = asked.length;
  const usual = tally();

  await open(conversation);
  await page.getByText(answered, { exact: true }).waitFor();
  await elapse(page, 120_000, threadPath);
  await page.getByText(answered, { exact: true }).waitFor();
  assert.equal(count(`${conversationPath}/stream`), 0, 'the stream is not tried while the workspace sleeps');
  assert.equal(count(conversationPath), 1, 'the stored answer is read once in two minutes');
  // Measured on the built page: 88 requests, and 86 for a thread without an answer. Each read that
  // repeats may fall one more time into one of the two spans, so nothing is asked twice more often.
  for (const [path, times] of tally()) {
    assert.ok(times <= (usual.get(path) ?? 0) + 1, `${path}: asked ${times} times, ${usual.get(path) ?? 0} for a thread without an answer`);
  }
  const during = asked.length;
  assert.ok(during <= without + 3, `${during} requests in two minutes, ${without} for a thread without an answer`);
  await evidence(page, 'thread-sleeping-workspace.png', { fullPage: false });

  await page.evaluate(() => { window.__sameVisit = true; });
  agent = awake;
  await elapse(page, 3_000, threadPath);
  await page.getByText(later, { exact: true }).waitFor();
  await until(() => count(`${conversationPath}/stream`) >= 1, 'the page follows the workspace again');
  assert.equal(await page.evaluate(() => window.__sameVisit), true, 'without a reload');

  // The page is open while the workspace is awake, and follows it.
  silent = true;
  await open(conversation);
  await page.getByText(answered, { exact: true }).waitFor();
  await page.evaluate(() => { window.__sameVisit = true; });
  await until(() => count(`${conversationPath}/stream`) === 1, 'the page follows the workspace that is awake');
  await elapse(page, 18_000, threadPath);
  assert.equal(count(`${conversationPath}/stream`), 1, 'a quiet stream is not opened twice');
  // The workspace falls asleep, and nothing ends the stream.
  agent = asleep;
  await elapse(page, 6_000, threadPath);
  asked.length = 0;
  await elapse(page, 120_000, threadPath);
  await page.getByText(answered, { exact: true }).waitFor();
  assert.equal(await page.getByText(later, { exact: true }).count(), 0);
  assert.equal(count(`${conversationPath}/stream`), 0, 'the stream is not tried while the workspace sleeps');
  assert.equal(count(conversationPath), 0, 'the last words are read already');
  const slept = asked.length;
  assert.ok(slept <= without + 3, `${slept} requests in two minutes, ${without} for a thread without an answer`);
  // Something from elsewhere wakes it, and Chief answers.
  silent = false;
  agent = awake;
  await elapse(page, 3_000, threadPath);
  await page.getByText(later, { exact: true }).waitFor();
  assert.equal(await page.evaluate(() => window.__sameVisit), true, 'without a reload');
  await evidence(page, 'thread-woken-workspace.png', { fullPage: false });

  assert.deepEqual(errors, []);
  console.log(`Sleeping workspace: ${during} requests in two minutes, ${without} without an answer, the answer read once, followed again after the wake.`);
  console.log(`Opened while awake: ${slept} requests in two minutes asleep, and the next answer shown within 3 seconds of the wake, without a reload.`);
} finally {
  await browser?.close();
  await fixture.close();
}
