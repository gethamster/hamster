import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium, webkit } from 'playwright';
import { createServer } from 'vite';

const root = fileURLToPath(new URL('..', import.meta.url));
const server = await createServer({ root, server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = process.env.BROWSER === 'webkit'
  ? await webkit.launch({ headless: true })
  : await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1024, height: 900 } });
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const uploads = [];
const tiny = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==', 'base64');
await page.route('**/api/v1/attachments**', async route => {
  const request = route.request();
  if (request.method() === 'GET') return route.fulfill({ status: 200, contentType: 'image/png', body: tiny });
  const name = new URL(request.url()).searchParams.get('name');
  const body = request.postDataBuffer() ?? Buffer.alloc(0);
  uploads.push({ name, type: request.headers()['content-type'], size: body.length, body });
  if (name.startsWith('bad')) return route.fulfill({ status: 400, contentType: 'application/json', body: JSON.stringify({ error: `${name} isn't a supported file.` }) });
  const mediaType = name.endsWith('.md') ? 'text/markdown' : request.headers()['content-type'];
  return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ id: `id-${uploads.length}`, name, mediaType, size: body.length }) });
});
const composer = page.getByRole('textbox', { name: 'Message the thread' });
const send = page.getByRole('button', { name: 'Send message' });
const chips = page.locator('.composer-attachment');
const ready = async count => page.waitForFunction(count => document.querySelectorAll('.composer-attachment[data-status="ready"]').length === count, count, { timeout: 15000 })
  .catch(async error => { console.error(await page.locator('.composer-attachments').evaluate(element => element.outerHTML).catch(() => 'no chips'), uploads.map(({ name, type, size }) => ({ name, type, size })), errors); throw error; });

/** A PNG made in the page: noise compresses badly, so a Retina-sized one is several MB. */
const png = (width, height, noise) => page.evaluate(async ({ width, height, noise }) => {
  const canvas = document.createElement('canvas'); canvas.width = width; canvas.height = height;
  const context = canvas.getContext('2d');
  const image = context.createImageData(width, height);
  for (let i = 0; i < image.data.length; i++) image.data[i] = noise ? Math.random() * 255 : (i % 4 === 3 ? 255 : 120);
  context.putImageData(image, 0, 0);
  const blob = await new Promise(resolve => canvas.toBlob(resolve, 'image/png'));
  const bytes = new Uint8Array(await blob.arrayBuffer());
  let binary = ''; for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
}, { width, height, noise }).then(base64 => Buffer.from(base64, 'base64'));

try {
  await page.goto(`${server.resolvedUrls.local[0]}tests/chat-attachments.html`);
  await composer.waitFor();

  // "+" offers Upload files first; picking a Retina screenshot and a note uploads both.
  await page.getByRole('button', { name: 'Add to thread' }).click();
  await page.getByRole('menuitem', { name: 'Upload files' }).waitFor();
  const items = await page.getByRole('menuitem').allTextContents();
  assert.deepEqual(items, ['Upload files', 'Add link']);
  const screenshot = await png(3024, 1964, true);
  assert.ok(screenshot.length > 2 * 1024 * 1024, `fixture screenshot is ${screenshot.length} bytes`);
  const [chooser] = await Promise.all([page.waitForEvent('filechooser'), page.getByRole('menuitem', { name: 'Upload files' }).click()]);
  assert.equal(chooser.isMultiple(), true);
  await chooser.setFiles([
    { name: 'retina.png', mimeType: 'image/png', buffer: screenshot },
    { name: 'notes.md', mimeType: 'text/markdown', buffer: Buffer.from('kestrel\n') },
  ]);
  await ready(2);
  const resized = uploads.find(upload => upload.name.startsWith('retina'));
  assert.ok(resized.size <= 1024 * 1024, `the screenshot uploads at ${resized.size} bytes`);
  assert.match(resized.type, /^image\/(webp|jpeg)$/);
  const dimensions = await page.evaluate(async ({ base64, type }) => {
    const bitmap = await createImageBitmap(new Blob([Uint8Array.from(atob(base64), c => c.charCodeAt(0))], { type }));
    return [bitmap.width, bitmap.height];
  }, { base64: resized.body.toString('base64'), type: resized.type });
  // Noise barely compresses, so this one also steps below the 1568px edge to fit.
  assert.ok(Math.max(...dimensions) <= 1568, `resized to ${dimensions}`);
  assert.ok(Math.abs(dimensions[0] / dimensions[1] - 3024 / 1964) < 0.01, 'keeps its aspect ratio');
  assert.equal(await page.locator('.composer-attachment-image img').count(), 1, 'the image shows as a thumbnail');
  assert.equal(await send.isEnabled(), true, 'files alone can be sent');

  // A small image keeps its bytes; paste and drop attach like the picker.
  const small = await png(40, 30, false);
  await composer.evaluate((element, base64) => {
    const data = new DataTransfer();
    data.items.add(new File([Uint8Array.from(atob(base64), c => c.charCodeAt(0))], 'pasted.png', { type: 'image/png' }));
    element.dispatchEvent(new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true }));
  }, small.toString('base64'));
  await ready(3);
  const pasted = uploads.find(upload => upload.name === 'pasted.png');
  assert.equal(pasted.size, small.length, 'a small image uploads unchanged');
  await page.locator('form.chat-composer').evaluate(form => {
    const data = new DataTransfer();
    data.items.add(new File(['a,b\n1,2\n'], 'table.csv', { type: 'text/csv' }));
    form.dispatchEvent(new DragEvent('dragover', { dataTransfer: data, bubbles: true, cancelable: true }));
    form.dispatchEvent(new DragEvent('drop', { dataTransfer: data, bubbles: true, cancelable: true }));
  });
  await ready(4);

  // Failures block sending until removed: an over-budget PDF never uploads; a refused type does.
  const before = uploads.length;
  const [again] = await Promise.all([page.waitForEvent('filechooser'), (async () => {
    await page.getByRole('button', { name: 'Add to thread' }).click();
    await page.getByRole('menuitem', { name: 'Upload files' }).click();
  })()]);
  await again.setFiles([
    { name: 'big.pdf', mimeType: 'application/pdf', buffer: Buffer.alloc(Math.round(3.2 * 1024 * 1024), 37) },
    { name: 'bad.zip', mimeType: 'application/zip', buffer: Buffer.from('PK\u0003\u0004') },
  ]);
  await page.waitForFunction(() => document.querySelectorAll('.composer-attachment[data-status="error"]').length === 2);
  const reasons = await page.getByRole('alert').textContent();
  assert.match(reasons, /big\.pdf is 3\.2 MB; the limit is 1 MB per message/);
  assert.match(reasons, /bad\.zip isn't a supported file/);
  assert.equal(uploads.length, before + 1, 'only the file within budget was sent to the server');
  assert.equal(await send.isDisabled(), true, 'a failed file blocks sending');
  await page.getByRole('button', { name: 'Remove big.pdf' }).click();
  await page.getByRole('button', { name: 'Remove bad.zip' }).click();
  assert.equal(await chips.count(), 4);
  assert.equal(await send.isEnabled(), true);
  await send.click();
  const submitted = await page.evaluate(() => window.fixture.submitted);
  assert.equal(submitted.text, '');
  assert.equal(submitted.ids.length, 4, 'every ready file is sent, in attach order');

  // Sent files sit above the bubble; images open full size, other files download.
  const first = page.locator('.chat-message').first();
  assert.equal(await first.locator('.message-attachment-thumb').count(), 2);
  const order = await first.evaluate(article => [...article.children].map(child => child.className));
  assert.ok(order.indexOf('message-attachments') < order.indexOf('chat-message-body'), 'files come before the bubble');
  const download = first.locator('a.message-attachment-file').first();
  assert.equal(await download.getAttribute('download'), 'Quarterly planning brief with a very long file name.pdf');
  assert.equal(await page.locator('.chat-message').nth(1).locator('.chat-message-body').count(), 0, 'files alone show no empty bubble');
  const thumb = page.getByRole('button', { name: 'Open screenshot.webp' }).first();
  await thumb.click();
  const dialog = page.getByRole('dialog', { name: 'screenshot.webp' });
  await dialog.waitFor();
  await page.keyboard.press('Escape');
  await dialog.waitFor({ state: 'detached' });
  assert.equal(await thumb.evaluate(element => document.activeElement === element), true, 'focus returns to the thumbnail');
  await thumb.click();
  await dialog.waitFor();
  await page.mouse.click(8, 8);
  await dialog.waitFor({ state: 'detached' });

  assert.deepEqual(errors, []);
  console.log('PASS attach by menu, paste and drop; images resized to budget; failures block send; sent files render above the bubble with a lightbox');
} finally {
  await browser.close();
  await server.close();
}
