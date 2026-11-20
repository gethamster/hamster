import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage();
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const panel = name => page.locator(`[data-case="${name}"]`);

try {
  await page.goto(`${server.resolvedUrls.local[0]}tests/team-work-summary.html`);
  await panel('stopped').getByText('Shared work', { exact: true }).waitFor();
  // Live work waits for the respondent's answer.
  await panel('waiting').getByText('Waiting for Ada Lovelace', { exact: true }).waitFor();
  // Stopped work refuses an answer (`team_work.rs` team.answer) and Studio no longer asks for one
  // (`team_work/attention.rs::derive`), so the panel keeps the question but waits for nobody.
  await panel('stopped').getByText('Which region ships first?').waitFor();
  assert.equal(await panel('stopped').getByText(/^Waiting for/).count(), 0, 'Stopped work waits for no answer');
  // Failed work refuses the answer too until a retry requeues it, so the panel asks for the retry instead.
  await panel('failed').getByText('Which region ships first?').waitFor();
  await panel('failed').getByText(/An authorized teammate can retry it/).first().waitFor();
  assert.equal(await panel('failed').getByText(/^Waiting for/).count(), 0, 'Failed work waits for a retry, not an answer');

  await panel('spend').getByText('Cost on your bill: about $0.51 · models about $0.03 (184k tokens) · delivery sandbox about $0.48 (3.0 h) · estimate', { exact: true }).waitFor();
  assert.equal(await panel('waiting').getByText(/^Cost on your bill:/).count(), 0, 'Work without metered calls shows no cost');

  // The status line lives above the thread composer, not here.
  assert.equal(await page.locator('[data-thread-activity]').count(), 0, 'Shared work does not repeat the status line');
  // Stop lives on the composer or in the thread header menu, never here.
  assert.equal(await page.getByRole('button', { name: /Stop work/ }).count(), 0, 'Shared work has no stop');
  assert.deepEqual(errors, []);
  console.log('team work summary checks passed');
} finally {
  await browser.close();
  await server.close();
}
