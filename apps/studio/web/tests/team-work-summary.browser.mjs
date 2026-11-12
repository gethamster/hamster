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

  // The status line lives above the thread composer, not here.
  assert.equal(await page.locator('[data-thread-activity]').count(), 0, 'Shared work does not repeat the status line');
  // Stoppable work that is not moving keeps its stop here; ended work has none.
  assert.equal(await panel('stopped').getByRole('button', { name: 'Stop work…' }).count(), 0);
  await panel('waiting').getByRole('button', { name: 'Stop work…' }).click();
  const confirmation = page.getByRole('dialog', { name: 'Stop work', exact: true });
  await confirmation.getByText(/Its environment is deleted, unpushed changes are lost, and its agent takes no more messages\./).waitFor();
  assert.equal(await confirmation.evaluate(popup => popup.classList.contains('overlay-surface')), true);
  await page.keyboard.press('Escape');
  await confirmation.waitFor({ state: 'detached' });
  assert.deepEqual(errors, []);
  console.log('team work summary checks passed');
} finally {
  await browser.close();
  await server.close();
}
