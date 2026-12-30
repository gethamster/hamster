// A failed thread takes no message, so the line for its failed turn names the retry a person asks
// Chief for. While the thread is open for messages, the same line says to send one.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceThemes, threadId, threadSnapshot } from './thread-activity-fixture.mjs';

const fixture = await createActivityFixture();
let browser;
try {
  browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
  for (const [state, activity, step] of [
    ['failed', { kind: 'terminal', reason: 'failed', state: 'failed', stage: 'Execution failed', progress: 'Delivery execution failed.' }, 'Ask Chief to retry this thread.'],
    ['ready', { kind: 'waiting', reason: 'ready', state: 'ready', stage: 'Ready', progress: 'Ready for a message.' }, 'Send a message to continue.'],
  ]) {
    const page = await browser.newPage({ viewport: { width: 1280, height: 720 } });
    page.setDefaultTimeout(10000);
    const events = [
      { type: 'turn.started', meta: { id: 'turn-1-start' }, data: { turnId: 'turn-1' } },
      { type: 'turn.failed', meta: { id: 'turn-1-failed' }, data: { turnId: 'turn-1', code: 'MODEL_CALL_FAILED' } },
    ];
    await page.route(url => url.pathname.startsWith('/api/v1/conversations/thread-agent'), route =>
      route.request().url().includes('/stream')
        ? route.fulfill({ contentType: 'application/x-ndjson', body: `${events.map(event => JSON.stringify(event)).join('\n')}\n` })
        : route.fulfill({ json: { id: 'thread-agent', events: [], agentSessionId: 'thread-agent-session' } }));
    fixture.set({ ...threadSnapshot(activity), conversationId: 'thread-agent' });
    await page.goto(`${fixture.base}#thread=${threadId}`);
    const line = page.locator('.detail-pane p.failed-turn[role="alert"]');
    await line.waitFor();
    assert.equal(await line.textContent(), `A model call failed. The work before it stands. ${step} (Error turn-1-failed)`, state);
    if (state === 'failed') await evidenceThemes(page, 'thread-failed-turn', { fullPage: false });
    console.log(`PASS ${state}: the failed turn's line says "${step}"`);
    await page.close();
  }
} finally {
  try { await browser?.close(); } finally { await fixture.close(); }
}
