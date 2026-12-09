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
    await page.route('**/api/v1/provider-library', route => route.fulfill({ json: { providers: [{ id: 'claude', name: 'Claude', category: 'Subscription', methods: [] }], canManageInstance: false } }));
    await page.route('**/api/v1/providers', route => route.fulfill({ json: { connections: [], canManageInstance: false } }));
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
      const guide = await page.getByTestId('first-run-guide').innerText();
      assert.match(guide, /Describe what you want built\. Chief checks what the team already knows and opens a thread\./);
      assert.match(guide, /Connect your agent\s+Recommended\s+Use Hamster from your own agent: start deliveries, follow threads, get updates and work with the team’s decisions\.\s+Live updates in always-on agents:\s+Grok Bot\s+Capy\s+Orca\s+Duet\s+Duo\s+Muse/);
      assert.doesNotMatch(guide, /Claude Code|Codex|Cursor/);
      assert.match(guide, /Build in Hamster\s+Ready\s+Hamster builds the change on the thread with this instance’s built-in coding\./);
      assert.doesNotMatch(guide, /\bplan(?:ning)?\b|On your computer|Build on your computer|while you connect your code/i);
      assert.doesNotMatch(guide, /(^|\n)In Hamster/, 'No In Hamster column');
      assert.equal(await page.getByRole('button', { name: /Start a thread|Describe the idea|Connect a subscription/ }).count(), 0);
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
    await page.getByRole('button', { name: before ? 'Build on your computer' : 'Connect your agent', exact: true }).click();
    await page.getByText('Connect your agent and install the kit to join threads and raise changes.').waitFor();
    if (!before) assert.equal(await page.getByRole('dialog', { name: 'Connect your agent' }).count(), 1, 'Agent setup opens in a dialog');
    await capture('local');
    if (!before) {
      await page.keyboard.press('Escape');
      await page.goto(`${server.resolvedUrls.local[0]}tests/first-run-copy.html?hosted=0&subscription=1&agent=1`);
      await page.getByRole('button', { name: 'Expand setup guide' }).click();
      const done = await page.getByTestId('first-run-guide').innerText();
      assert.match(done, /Connect your agent\s+Connected/);
      assert.match(done, /Build in Hamster\s+Ready\s+Hamster builds the change on the thread with your coding subscription\./);
      assert.equal(await page.getByRole('button', { name: /Connect your agent|Connect a subscription/ }).count(), 0, 'Finished steps have no action');
      await page.goto(`${server.resolvedUrls.local[0]}tests/first-run-copy.html?hosted=0`);
      await page.getByRole('button', { name: 'Expand setup guide' }).click();
      assert.match(await page.getByTestId('first-run-guide').innerText(), /Build in Hamster\s+Needs a subscription/);
      const actions = [page.getByRole('button', { name: 'Connect a subscription' }), page.getByRole('button', { name: 'Connect your agent', exact: true })];
      const [subscription, agent] = await Promise.all(actions.map(action => action.boundingBox()));
      if (width >= 640) assert.ok(Math.abs(subscription.y - agent.y) < 1, 'Both actions sit on one line');
      assert.equal(Math.round(subscription.height), Math.round(agent.height), 'Both actions have the same size');
      for (const action of actions) assert.equal(await action.locator('svg.lucide-arrow-right, svg.lucide-chevron-down').count(), 0, 'No chevron or trailing arrow');
      await actions[0].click();
      const dialog = page.getByRole('dialog', { name: 'Connect a subscription' });
      await dialog.getByRole('heading', { name: 'Your coding subscriptions' }).waitFor();
      await dialog.getByRole('button', { name: 'Add provider' }).waitFor();
      await dialog.getByText('No providers connected').waitFor();
      await capture('subscription');
      await page.keyboard.press('Escape');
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
