import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const before = process.env.COPY_BEFORE === '1';
const screenshots = process.env.SCREENSHOT_DIR;
if (screenshots) await mkdir(screenshots, { recursive: true });
const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const errors = [];
try {
  for (const [name, width, dark] of [['light', 1280, false], ['phone', 390, false], ['dark', 1280, true]]) {
    const page = await browser.newPage({ viewport: { width, height: 900 } });
    page.setDefaultTimeout(10000);
    await page.route('**/auth/session', route => route.fulfill({ json: { user: { id: 'copy-check', name: 'Example member' }, organizations: [], projects: [], csrfToken: 'fixture' } }));
    page.on('pageerror', error => errors.push(error.message));
    if (process.env.THREAD_ONLY === '1') {
      for (const state of ['waiting', 'building']) {
        await page.goto(`${server.resolvedUrls.local[0]}tests/first-run-copy.html?thread=${state}`);
        await page.getByTestId('thread-build-guide').waitFor();
        await page.evaluate(dark => document.documentElement.classList.toggle('dark', dark), dark);
        const fold = page.getByRole('button', { name: /^Build on your computer/ });
        await fold.click();
        await page.getByText('Connect your agent and install the kit to join threads and raise changes.').waitFor();
        await page.evaluate(() => document.fonts.ready);
        if (screenshots) await page.screenshot({ path: `${screenshots}/thread-${state}-${name}.png`, fullPage: true, animations: 'disabled' });
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
        if (!before) {
          const box = await fold.boundingBox();
          assert.ok(box.height >= 44, 'The disclosure has room for its text and target');
          assert.equal(await fold.getAttribute('aria-expanded'), 'true');
        }
      }
      await page.close();
      continue;
    }
    await page.goto(`${server.resolvedUrls.local[0]}tests/first-run-copy.html`);
    await page.getByTestId('first-run-guide').waitFor();
    await page.evaluate(dark => document.documentElement.classList.toggle('dark', dark), dark);
    const capture = async state => {
      await page.evaluate(() => document.fonts.ready);
      if (screenshots) await page.screenshot({ path: `${screenshots}/${state}-${name}.png`, fullPage: true, animations: 'disabled' });
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, `${state} fits ${name}`);
    };
    await capture('guide');
    if (!before) {
      assert.match(await page.getByTestId('first-run-guide').innerText(), /Describe what you want built\. Chief checks what the team already knows and opens a thread\.\s+In Hamster/);
      assert.equal(await page.getByRole('button', { name: /Start a thread|Describe the idea/ }).count(), 0, 'No thread toggle or prefill button');
      const guide = await page.getByTestId('first-run-guide').innerText();
      assert.match(guide, /On your computer\s+Your agent builds in your checkout, with the team’s threads and decisions\./);
      assert.match(guide, /Ready: builds on the thread with this instance’s built-in coding session\./);
      assert.equal(await page.getByRole('link', { name: 'Connect a subscription' }).count(), 0, 'No subscription action with built-in coding');
      assert.doesNotMatch(guide, /\bplan(?:ning)?\b|Build on your computer|while you connect your code/i);
      assert.equal(await page.getByRole('button', { name: 'Build on your computer' }).count(), 0, 'One build choice, no repeated section');
    }
    await page.reload();
    const expand = page.getByRole('button', { name: before ? 'Connect local agent' : 'Expand setup guide' });
    await expand.waitFor();
    await page.evaluate(dark => document.documentElement.classList.toggle('dark', dark), dark);
    await capture('returning');
    await expand.click();
    if (!before) {
      const collapse = page.getByRole('button', { name: 'Collapse setup guide' });
      assert.equal(await collapse.getAttribute('aria-expanded'), 'true');
      assert.equal(await page.getByRole('heading', { name: 'Get started with Hamster OSS' }).locator('button').count(), 0);
    }
    const local = page.getByRole('button', { name: before ? 'Build on your computer' : 'Connect your agent', exact: true });
    await local.click();
    await page.getByText('Connect your agent and install the kit to join threads and raise changes.').waitFor();
    if (!before) {
      assert.equal(await local.getAttribute('aria-expanded'), 'true');
      assert.equal(await local.locator('svg.lucide-chevron-down').count(), 1, 'The toggle shows a chevron');
      if (width >= 640) {
        const [column, panel] = await Promise.all([page.getByText('On your computer', { exact: true }).boundingBox(), page.getByText('Connect your agent and install the kit', { exact: false }).boundingBox()]);
        assert.ok(panel.x >= column.x - 16, 'The agent setup opens under the On your computer column');
      }
    }
    await capture('local');
    if (!before) {
      await page.goto(`${server.resolvedUrls.local[0]}tests/first-run-copy.html?hosted=0&subscription=1`);
      await page.getByRole('button', { name: 'Expand setup guide' }).click();
      assert.match(await page.getByTestId('first-run-guide').innerText(), /Ready: builds on the thread with your coding subscription\./);
      assert.equal(await page.getByRole('link', { name: 'Connect a subscription' }).count(), 0, 'No subscription action once connected');
      await page.goto(`${server.resolvedUrls.local[0]}tests/first-run-copy.html?hosted=0`);
      await page.getByRole('button', { name: 'Expand setup guide' }).click();
      assert.equal(await page.getByRole('link', { name: 'Connect a subscription' }).getAttribute('href'), '#settings/personal-inference');
      const [subscription, agent] = await Promise.all([page.getByRole('link', { name: 'Connect a subscription' }), page.getByRole('button', { name: 'Connect your agent', exact: true })].map(action => action.boundingBox()));
      if (width >= 640) assert.ok(Math.abs(subscription.y - agent.y) < 1, 'Both column actions sit on one line');
      assert.equal(Math.round(subscription.height), Math.round(agent.height), 'Both column actions have the same size');
      assert.equal(await page.getByRole('link', { name: 'Connect a subscription' }).locator('svg.lucide-arrow-right').count(), 0, 'No trailing arrow');
    }
    await page.getByRole('button', { name: 'Hide for now' }).click();
    await page.getByRole('heading', { name: 'Start a thread' }).waitFor();
    await capture('opener');
    assert.doesNotMatch(await page.locator('main').innerText(), /\bplan(?:ning)?\b/i);
    await page.close();
  }
  assert.deepEqual(errors, []);
  console.log(process.env.THREAD_ONLY === '1' ? 'Waiting and building thread disclosures pass in light, dark and phone width.' : 'First landing, returning strip, local setup and Chief opener pass in light, dark and phone width.');
} finally {
  await browser.close();
  await server.close();
}
