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
  await page.goto(`${server.resolvedUrls.local[0]}tests/thread-artifact-list.html`);
  await panel('stopped').getByText('Questions', { exact: true }).waitFor();
  // Live work waits for the respondent's answer.
  await panel('waiting').getByText('Waiting for Ada Lovelace', { exact: true }).waitFor();
  // Stopped work refuses an answer (`team_work.rs` team.answer) and Studio no longer asks for one
  // (`team_work/attention.rs::derive`), so the section keeps the question but waits for nobody.
  await panel('stopped').getByText('Which region ships first?').waitFor();
  assert.equal(await panel('stopped').getByText(/^Waiting for/).count(), 0, 'Stopped work waits for no answer');
  // Failed work refuses the answer too until a retry requeues it, so its sandbox asks for the retry instead.
  await panel('failed').getByText('Which region ships first?').waitFor();
  await panel('failed').getByRole('button', { name: 'Details', exact: true }).click();
  await panel('failed').getByText(/An authorized teammate can retry it/).first().waitFor();
  assert.equal(await panel('failed').getByText(/^Waiting for/).count(), 0, 'Failed work waits for a retry, not an answer');

  // The cost is the delivery sandbox's, on its row.
  const sandbox = panel('spend').getByRole('listitem').filter({ hasText: 'Delivery sandbox' });
  await sandbox.getByRole('button', { name: 'Details', exact: true }).click();
  await sandbox.getByText('Cost on your bill: about $0.51 · models about $0.03 (184k tokens) · delivery sandbox about $0.48 (3.0 h) · estimate', { exact: true }).waitFor();
  assert.equal(await panel('waiting').getByText(/^Cost on your bill:/).count(), 0, 'Work without metered calls shows no cost');

  // A move to Docker is said as a move, in a plain line; a real loss keeps its notice.
  for (const name of ['moved', 'lost']) await panel(name).getByRole('button', { name: 'Details', exact: true }).click();
  const moved = panel('moved').locator('.recovery-notice');
  assert.equal(await moved.innerText(), 'Moved to Docker. Moved because the agent ran: docker compose up -d. The delivery sandbox moved to one that can run Docker. The agent continues there from its last saved code.');
  assert.equal(await moved.evaluate(el => el.classList.contains('recovery-notice-quiet')), true, 'a move is not a warning');
  assert.match(await panel('lost').locator('.recovery-notice').innerText(), /^Delivery sandbox replaced\. Code was restored to a checkpoint from about 40 seconds before the loss/);
  const shots = process.env.MOVE_SHOTS;
  const shot = async name => { if (shots) await page.screenshot({ path: `${shots}/${name}.png`, clip: await box() }); };
  const box = async () => {
    const [a, b] = await Promise.all([panel('moved').boundingBox(), panel('lost').boundingBox()]);
    return { x: 0, y: a.y, width: page.viewportSize().width, height: b.y + b.height - a.y };
  };
  await shot('moved-to-docker-light');
  await page.evaluate(() => document.documentElement.classList.add('dark'));
  await shot('moved-to-docker-dark');
  await page.setViewportSize({ width: 390, height: 900 });
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth), true);
  await shot('moved-to-docker-phone');
  await page.evaluate(() => document.documentElement.classList.remove('dark'));
  await page.setViewportSize({ width: 1280, height: 720 });

  // The status line lives above the thread composer, not here.
  assert.equal(await page.locator('[data-thread-activity]').count(), 0, 'The artifacts list does not repeat the status line');
  // Stop lives on the composer or in the thread header menu, never here.
  assert.equal(await page.getByRole('button', { name: /Stop work/ }).count(), 0, 'The artifacts list has no stop');
  assert.deepEqual(errors, []);
  console.log('thread artifact list checks passed');
} finally {
  await browser.close();
  await server.close();
}
