import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import refusals from '../src/model-refusals.json' with { type: 'json' };
import { createActivityFixture, evidenceThemes, threadId, threadSnapshot } from './thread-activity-fixture.mjs';

// Ended billing: a failed turn shows the sentence and its next step. Only an admin gets the link
// to the instance's page on the account site, and a link to any other address stays text.
const settings = 'https://account.example/tenants/t-1/settings';
const step = url => `Ask the people who run this Hamster installation to start billing again for [this instance](${url}).`;
const linked = 'Ask the people who run this Hamster installation to start billing again for this instance.';
const asked = 'Ask an organization admin to get billing started again.';
const failed = [
  { type: 'turn.started', meta: { id: 'start' }, data: { turnId: 'turn' } },
  { type: 'turn.failed', meta: { id: 'failed' }, data: { turnId: 'turn', code: 'MODEL_CALL_FAILED', message: 'upstream text',
    details: { personFacingReason: 'installation_billing_ended', retryable: false } } },
];
const fixture = await createActivityFixture();
let browser;
try {
  browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
  for (const [name, offer, shown, href] of [
    ['admin', { text: step(settings), admin: true, tryAgain: 'Try again' }, linked, settings],
    ['other-link', { text: step(`${settings}?next=https://other.example`), admin: true, tryAgain: 'Try again' }, linked, null],
    ['member', { text: asked, admin: false, tryAgain: 'Try again' }, asked, null],
  ]) {
    const page = await browser.newPage();
    fixture.set({ ...threadSnapshot('failed'), conversationId: 'thread-agent' });
    await page.route(url => url.pathname.startsWith('/api/v1/conversations/thread-agent'), route => {
      const { pathname } = new URL(route.request().url());
      if (pathname.endsWith('/model-fallback')) return route.fulfill({ json: offer });
      if (pathname.endsWith('/stream')) return route.fulfill({ contentType: 'application/x-ndjson', body: `${failed.map(event => JSON.stringify(event)).join('\n')}\n` });
      return route.fulfill({ json: { id: 'thread-agent', events: failed, agentSessionId: 'thread-agent-session' } });
    });
    await page.goto(`${fixture.base}#thread=${threadId}`);
    await page.getByText(refusals.sentences.installation_billing_ended).first().waitFor();
    await page.getByText(shown, { exact: true }).first().waitFor();
    const link = page.getByRole('link', { name: 'this instance', exact: true });
    assert.equal(await link.count() > 0, Boolean(href), `${name}: the link shows only for its page and reader`);
    if (href) assert.equal(await link.first().getAttribute('href'), href);
    assert.equal(await page.getByText('upstream text').count(), 0, `${name}: the upstream text is nowhere on the page`);
    await evidenceThemes(page, `billing-ended-${name}`, { fullPage: false });
    await page.close();
  }
  console.log('PASS ended billing names its next step, and links only an admin to the instance page');
} finally {
  await browser?.close();
  await fixture.close();
}
