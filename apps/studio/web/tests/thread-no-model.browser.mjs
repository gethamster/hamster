// A thread that stopped because no AI model fits it names two Settings pages. The real App shows
// both as links wherever it shows the sentence: in the timeline, in the opened status over the
// composer and in the delivery sandbox's details.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceThemes, threadId, threadSnapshot } from './thread-activity-fixture.mjs';

const root = process.env.STUDIO_WEB_ROOT || fileURLToPath(new URL('..', import.meta.url));
const sentence = JSON.parse(await readFile(resolve(root, 'src/model-refusals.json'), 'utf8')).sentences.thread_has_no_model;
const pages = [
  ['Settings → Personal → Inference → Connections', '#settings/personal-inference?tab=connections'],
  ['Settings → Instance → Inference → Models', '#settings/instance-inference?tab=models'],
];

const fixture = await createActivityFixture();
let browser;
try {
  browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
  const page = await browser.newPage({ viewport: { width: 1280, height: 720 } });
  page.setDefaultTimeout(10000);
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));

  const snapshot = threadSnapshot({ kind: 'terminal', reason: 'failed', state: 'failed', stage: 'Execution failed', progress: `Delivery execution failed: ${sentence}` });
  const at = '2026-11-12T12:05:00.000Z';
  // As `team_work/thread_conversation.rs` words a failed delivery: its reason without the full stop.
  const summary = `Delivery failed: ${sentence.replace(/\.$/, '')}`;
  fixture.set({
    ...snapshot,
    teamWork: { ...snapshot.teamWork, updatedAt: at },
    conversation: [{ id: 'ended', kind: 'outcome', at, by: null, about: null, summary, data: { state: 'failed', reason: sentence } }],
  });

  /** Both pages are links in `place`; text shown as Markdown writes them from the `root`. */
  async function linked(place, where, root = '') {
    for (const [name, href] of pages) {
      const link = place.getByRole('link', { name, exact: true });
      assert.equal(await link.count(), 1, `${where} links ${name}`);
      assert.equal(await link.getAttribute('href'), `${root}${href}`, `${where} opens ${name}`);
    }
  }

  await page.goto(`${fixture.base}#thread=${threadId}`);
  const detail = page.locator('.detail-pane');
  const line = detail.locator('.timeline-event-line').filter({ hasText: 'Delivery failed:' });
  await line.waitFor();
  await evidenceThemes(page, 'thread-no-model', { fullPage: false });
  assert.ok((await line.textContent()).includes(summary), 'The timeline keeps the whole sentence');
  await linked(line, 'The timeline');
  console.log('PASS timeline: a thread without a model links both Settings pages and names who can change the team’s.');

  // The status over the composer shows one line; opened, it shows the whole sentence.
  const status = detail.locator('[data-thread-activity="conversation"]');
  await status.getByRole('button', { name: 'Show all' }).click();
  await status.getByRole('link').first().waitFor();
  await linked(status, 'The opened status', '/');
  console.log('PASS status: the opened status over the composer links both pages.');

  const sandbox = page.getByRole('region', { name: 'Artifacts' }).getByRole('listitem').filter({ hasText: 'Delivery sandbox' });
  await sandbox.getByText('Details', { exact: true }).click();
  await linked(sandbox, 'The delivery sandbox', '/');
  console.log('PASS details: the delivery sandbox’s details link both pages.');

  await line.getByRole('link', { name: pages[0][0], exact: true }).click();
  await page.waitForFunction(hash => window.location.hash.startsWith(hash), pages[0][1]);
  console.log('PASS open: the person’s connections page opens from the thread.');
  assert.deepEqual(errors, [], 'No App page errors');
} finally {
  try { await browser?.close(); } finally { await fixture.close(); }
}
