// Chief's answer shows a picture that the reader may open. One that they may not open leaves a
// short line in its place, not a broken picture.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const PNG = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==', 'base64');
const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({
  ...(process.env.CHROME_EXECUTABLE ? { executablePath: process.env.CHROME_EXECUTABLE }
    : process.platform === 'darwin' ? { executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' } : {}),
  headless: true,
});
const page = await browser.newPage();
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));

try {
  // As Studio answers for a picture that the reader may not open.
  await page.route('**/api/v1/media/11111111-*', route => route.fulfill({ status: 404, json: { error: 'Not found' } }));
  await page.route('**/api/v1/media/22222222-*/preview', route => route.fulfill({ contentType: 'image/png', body: PNG }));
  await page.goto(`${server.resolvedUrls.local[0]}tests/markdown-image.html`);
  await page.getByText('This picture is not available.', { exact: true }).waitFor();
  assert.equal(await page.getByRole('img', { name: 'Earlier picture' }).count(), 0, 'no broken picture stays');
  const shown = page.getByRole('img', { name: 'Own prototype' });
  assert.equal(await shown.count(), 1);
  await page.waitForFunction(image => image.complete && image.naturalWidth > 0, await shown.elementHandle());
  assert.equal(await page.getByText('Not found').count(), 0, 'no error is shown');
  assert.deepEqual(errors, []);
  console.log('A picture that cannot be opened leaves a short line in its place.');
} finally {
  await browser.close();
  await server.close();
}
