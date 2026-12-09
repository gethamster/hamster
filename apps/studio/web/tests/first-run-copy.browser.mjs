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
      assert.match(await page.getByTestId('first-run-guide').innerText(), /Start a thread/);
      assert.match(await page.getByTestId('first-run-guide').innerText(), /your agent builds it and raises the change on the thread for review/);
      assert.doesNotMatch(await page.getByTestId('first-run-guide').innerText(), /\bplan(?:ning)?\b/i);
      const build = page.getByText('In Hamster, the thread builds it.', { exact: false });
      assert.equal(await build.evaluate(element => element.scrollHeight <= element.clientHeight), true, 'Build it copy is fully visible');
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
      await page.getByRole('button', { name: 'Describe the idea' }).click();
      assert.equal(await page.getByRole('textbox', { name: 'Message Chief', exact: true }).inputValue(), 'Describe the idea: ');
    }
    await page.getByRole('button', { name: 'Build on your computer', exact: true }).click();
    await page.getByText('Connect your agent and install the kit to join threads and raise changes.').waitFor();
    await capture('local');
    await page.getByRole('button', { name: 'Hide for now' }).click();
    await page.getByRole('heading', { name: before ? 'What should Chief work on?' : 'Start a thread' }).waitFor();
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
