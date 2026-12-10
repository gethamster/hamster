// HTML media (decision 8ca7f39e) in a real browser: Studio's shell and policy, as the server
// serves them (fixtures/html-media, kept equal to the server's by its html.rs test), run in
// Studio's HtmlFrame. A hostile page is contained, a chart from a CDN library draws, a page
// that moves its frame is stopped, heights are taken only from the frame (in Studio and in
// the shell), frames run only on screen while the tab is shown, and a theme change keeps them running.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const root = fileURLToPath(new URL('..', import.meta.url));
const fixtures = new URL('./fixtures/html-media/', import.meta.url);
const policy = readFileSync(new URL('policy.txt', fixtures), 'utf8').trim();
const shell = name => readFileSync(new URL(`${name}.shell.html`, fixtures));
// A page served without a shell, under the same policy, to check Studio's own frame rule.
const raw = name => readFileSync(new URL(`${name}.html`, fixtures));

const server = await createServer({ root, server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const base = server.resolvedUrls.local[0];
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const context = await browser.newContext({ viewport: { width: 1024, height: 800 } });
await context.addCookies([{ name: 'studio_session', value: 'secret', url: base }]);

const reached = [];
const dialogs = [];
const BARS = 'window.TestBars={draw(el,values){const max=Math.max(...values);el.innerHTML=`<svg width="400" height="${values.length*30}">${values.map((v,i)=>`<rect y="${i*30}" height="24" width="${Math.round(v/max*400)}" fill="var(--bar)"/>`).join("")}</svg>`}}';
await context.route('**/*', route => {
  const url = new URL(route.request().url());
  if (url.hostname === 'evil.test') {
    reached.push(url.href);
    return route.fulfill({ status: 200, contentType: 'text/plain', body: 'reached' });
  }
  if (url.hostname === 'cdn.jsdelivr.net' && url.pathname === '/npm/test-bars@1.0.0/bars.js') {
    reached.push(url.href);
    return route.fulfill({ status: 200, contentType: 'text/javascript', body: BARS, headers: { 'access-control-allow-origin': '*' } });
  }
  const match = url.pathname.match(/^\/media-test\/(raw-)?([a-z]+)$/);
  if (match) {
    if (match[2] === 'interactive') {
      const html = '<!doctype html><html><body style="margin:0;padding:16px"><button id="tab" type="button" onclick="this.dataset.clicks=String(Number(this.dataset.clicks||0)+1);this.textContent=\'Clicked \'+this.dataset.clicks">Click me</button><script>parent.postMessage({hamsterMediaHeight:120},"*")</script></body></html>';
      return route.fulfill({ status: 200, body: html, headers: { 'content-type': 'text/html; charset=utf-8', 'content-security-policy': policy, 'x-content-type-options': 'nosniff' } });
    }
    const theme = url.searchParams.get('theme');
    const body = match[1] ? raw(match[2]) : shell(theme === 'dark' ? `${match[2]}.dark` : match[2]);
    return route.fulfill({ status: 200, body, headers: { 'content-type': 'text/html; charset=utf-8', 'content-security-policy': policy, 'x-content-type-options': 'nosniff' } });
  }
  return route.continue();
});
context.on('page', page => page.on('dialog', dialog => { dialogs.push(dialog.message()); void dialog.dismiss(); }));

const pageFrame = (page, test) => page.waitForFunction(() => true).then(async () => {
  for (let tries = 0; tries < 100; tries += 1) {
    for (const frame of page.frames()) {
      if (frame.url() !== 'about:srcdoc') continue;
      if (await frame.evaluate(test).catch(() => false)) return frame;
    }
    await page.waitForTimeout(100);
  }
  throw new Error('The page never ran in its frame');
});
const probesOf = async page => {
  const frame = await pageFrame(page, () => Boolean(document.body?.dataset.probes));
  return JSON.parse(await frame.evaluate(() => document.body.dataset.probes));
};
const checkContained = (probes, where) => {
  for (const name of ['parentDocument', 'topDocument', 'parentCookie', 'cookie', 'localStorage', 'sessionStorage', 'popup', 'websocket']) {
    assert.equal(probes[name], 'blocked', `${where}: ${name} was ${probes[name]}`);
  }
  for (const name of ['fetch', 'fetchCdn', 'xhr', 'studio']) assert.equal(probes[name], 'blocked', `${where}: ${name}`);
  // sendBeacon queues even when the policy will refuse it: the request list below is the check.
  // alert() returns even when the sandbox refuses the dialog: no dialog event is the check.
  assert.equal(probes.origin, 'null', `${where}: the page has an opaque origin`);
};

try {
  // 1. A hostile page in Studio's frame: nothing reaches Studio, another window or another host.
  const page = await context.newPage();
  await page.goto(`${base}tests/html-media.html?frames=hostile,chart`);
  const probes = await probesOf(page);
  checkContained(probes, 'in Studio');
  await page.waitForTimeout(2500); // past the page's 2 s meta refresh
  assert.equal(page.url(), `${base}tests/html-media.html?frames=hostile,chart`, 'the top window stayed');
  assert.equal(context.pages().length, 1, 'no popup opened');
  assert.deepEqual(dialogs, []);
  assert.equal(await page.locator('[data-case="hostile"] [data-html-frame]').getAttribute('data-html-frame'), 'running');

  // 2. A chart from a CDN library draws, and its height reaches Studio's frame.
  const chart = await pageFrame(page, () => document.querySelectorAll('#chart rect').length === 4);
  assert.equal(await chart.evaluate(() => document.body.dataset.scheme), 'light');
  const chartFrame = page.locator('[data-case="chart"] [data-html-frame]');
  await page.waitForFunction(() => document.querySelector('[data-case="chart"] [data-html-frame]').style.height !== '240px');
  const height = await chartFrame.evaluate(element => parseInt(element.style.height, 10));
  assert.ok(height > 100 && height < 400, `chart frame is ${height}px`);
  assert.equal(await page.locator('[data-case="chart"]').getByRole('button', { name: 'Show more' }).count(), 0, 'a short page shows in full');

  // 3. Heights come only from the frame, in the one shape: a message from the page itself is ignored.
  await page.evaluate(() => window.postMessage({ hamsterMediaHeight: 3333 }, '*'));
  await page.waitForTimeout(200);
  assert.equal(await chartFrame.evaluate(element => parseInt(element.style.height, 10)), height);
  // The shell takes a height only from its page's frame: one Studio posts into the shell is ignored.
  const chartShell = page.frames().find(frame => frame.url().includes('/media-test/chart'));
  const pageHeightInShell = () => chartShell.evaluate(() => document.getElementById('page').style.height);
  const shellBefore = await pageHeightInShell();
  assert.notEqual(shellBefore, '', 'the page told the shell its height');
  await page.evaluate(() => document.querySelector('[data-case="chart"] iframe').contentWindow.postMessage({ hamsterMediaHeight: 3333 }, '*'));
  await page.waitForTimeout(200);
  assert.equal(await pageHeightInShell(), shellBefore, 'the shell ignored a height from Studio');
  assert.equal(await chartFrame.evaluate(element => parseInt(element.style.height, 10)), height);
  assert.deepEqual(reached.filter(url => url.includes('evil.test')), [], 'no request reached a host outside the list');
  assert.ok(reached.some(url => url.includes('cdn.jsdelivr.net')), 'the chart library loaded from the CDN');

  // 4. Opened as its own tab (Open in full, a member link), it is still the shell: contained the same way.
  const tab = await context.newPage();
  await tab.goto(`${base}media-test/hostile`);
  checkContained(await probesOf(tab), 'as a tab');
  // As a tab the shell is the top window: a height it posts to itself is not from its page's frame.
  const tabHeight = await tab.evaluate(() => document.getElementById('page').style.height);
  await tab.evaluate(() => window.postMessage({ hamsterMediaHeight: 3333 }, '*'));
  await tab.waitForTimeout(200);
  assert.equal(await tab.evaluate(() => document.getElementById('page').style.height), tabHeight, 'the shell ignored its own window');
  await tab.waitForTimeout(2500);
  assert.equal(tab.url(), `${base}media-test/hostile`, 'the tab stayed on Studio');
  assert.deepEqual(reached.filter(url => url.includes('evil.test')), []);
  await tab.close();

  // 5. A page that moves its frame (a second load) is removed: by the shell, and by Studio's frame.
  await page.goto(`${base}tests/html-media.html?frames=reload`);
  let shellState = null;
  for (let tries = 0; tries < 50 && !shellState?.stopped; tries += 1) {
    await page.waitForTimeout(100);
    const frame = page.frames().find(candidate => candidate.url().includes('/media-test/reload'));
    shellState = await frame?.evaluate(() => ({ page: Boolean(document.getElementById('page')), stopped: document.getElementById('stopped')?.textContent ?? '' })).catch(() => null);
  }
  assert.deepEqual(shellState, { page: false, stopped: '“Callback timings” tried to open another address, so Hamster stopped it.' });
  await page.goto(`${base}tests/html-media.html?frames=raw-reload`);
  await page.locator('[data-html-frame="stopped"]').waitFor({ timeout: 5000 });
  assert.equal(await page.locator('[data-case="raw-reload"] iframe').count(), 0);
  await page.getByRole('status').getByText('“raw-reload” tried to open another address').waitFor();

  // 6. Frames run only on screen and while the tab is shown.
  await page.goto(`${base}tests/html-media.html?frames=chart,hostile&gap=1`);
  const far = page.locator('[data-case="hostile"] [data-html-frame]');
  await page.locator('[data-case="chart"] [data-html-frame="running"]').waitFor();
  assert.equal(await far.getAttribute('data-html-frame'), 'paused');
  assert.equal(await page.locator('[data-case="hostile"] iframe').count(), 0);
  await far.scrollIntoViewIfNeeded();
  await page.locator('[data-case="hostile"] [data-html-frame="running"]').waitFor();
  await page.evaluate(() => window.scrollTo(0, 0));
  await page.locator('[data-case="hostile"] [data-html-frame="paused"]').waitFor();
  assert.equal(await page.locator('[data-case="hostile"] iframe').count(), 0);
  await page.evaluate(() => {
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
    document.dispatchEvent(new Event('visibilitychange'));
  });
  await page.locator('[data-case="chart"] [data-html-frame="paused"]').waitFor();
  assert.equal(await page.locator('iframe').count(), 0);

  // 7. In Studio's dark theme the page follows it (data-theme on its root).
  await page.goto(`${base}tests/html-media.html?frames=chart&theme=dark`);
  const dark = await pageFrame(page, () => document.querySelectorAll('#chart rect').length === 4);
  assert.equal(await dark.evaluate(() => document.body.dataset.scheme), 'dark');

  // 8. Changing the theme while an item runs reloads it in the new theme; it keeps running.
  await page.goto(`${base}tests/html-media.html?frames=chart`);
  await pageFrame(page, () => document.body.dataset.scheme === 'light');
  await page.evaluate(() => document.documentElement.classList.add('dark'));
  await pageFrame(page, () => document.body.dataset.scheme === 'dark');
  await page.evaluate(() => document.documentElement.classList.remove('dark'));
  await pageFrame(page, () => document.body.dataset.scheme === 'light');
  await page.waitForTimeout(500);
  assert.equal(await page.locator('[data-case="chart"] [data-html-frame]').getAttribute('data-html-frame'), 'running', 'a theme change does not stop the item');
  assert.equal(await page.locator('[data-case="chart"] iframe').count(), 1);

  // 9. A page taller than a thread shows at once is clipped at 400 px at its full height, until Show more.
  await page.goto(`${base}tests/html-media.html?frames=raw-tall`);
  const tall = page.locator('[data-case="raw-tall"]');
  const boxHeight = () => tall.locator('[data-html-frame]').evaluate(element => element.getBoundingClientRect().height);
  await tall.getByRole('button', { name: 'Show more' }).waitFor();
  assert.equal(await boxHeight(), 400);
  assert.equal(await tall.locator('iframe').evaluate(element => element.getBoundingClientRect().height), 1200, 'the page keeps its height and never scrolls inside');
  assert.equal(await tall.getByRole('button', { name: 'Show more' }).getAttribute('aria-expanded'), 'false');
  await tall.getByRole('button', { name: 'Show more' }).click();
  assert.equal(await boxHeight(), 1200);
  assert.equal(await tall.getByRole('button', { name: 'Show less' }).getAttribute('aria-expanded'), 'true');
  await tall.getByRole('button', { name: 'Show less' }).click();
  assert.equal(await boxHeight(), 400);

  // 10. Expand button reveals on hover/focus, opens the near-full-screen sandboxed modal without extra page-load
  // requests, follows theme, offers Open in new tab, and closes via Escape, close button, and backdrop click.
  let chartRequests = 0;
  const countRequest = req => { if (new URL(req.url()).pathname === '/media-test/chart') chartRequests += 1; };
  page.on('request', countRequest);
  await page.goto(`${base}tests/html-media.html?frames=chart`);
  await pageFrame(page, () => document.querySelectorAll('#chart rect').length === 4);
  assert.equal(chartRequests, 1, 'no extra requests on page load before opening the modal');
  assert.equal(await page.locator('[data-html-modal-frame]').count(), 0);
  const expandWrap = page.locator('[data-case="chart"] .html-frame-expand');
  const expandButton = page.locator('[data-case="chart"]').getByRole('button', { name: 'Expand chart' });
  assert.equal(await expandWrap.evaluate(el => getComputedStyle(el).opacity), '0', 'expand button is hidden at rest on desktop');
  await expandWrap.hover();
  await page.waitForFunction(() => getComputedStyle(document.querySelector('[data-case="chart"] .html-frame-expand')).opacity === '1');
  await expandButton.click();
  const modal = page.locator('.attachment-lightbox');
  await modal.locator('[data-html-modal-frame="running"] iframe').waitFor();
  const modalIframe = modal.locator('[data-html-modal-frame="running"] iframe');
  assert.equal(await modalIframe.getAttribute('sandbox'), 'allow-scripts');
  assert.equal(await modalIframe.getAttribute('referrerpolicy'), 'no-referrer');
  assert.ok((await modalIframe.getAttribute('src')).includes('theme=light'));
  const openTab = modal.getByRole('link', { name: 'Open in new tab' });
  assert.equal(await openTab.getAttribute('href'), '/media-test/chart');
  assert.equal(await openTab.getAttribute('target'), '_blank');
  // Close with Escape
  await page.keyboard.press('Escape');
  await modal.waitFor({ state: 'hidden' });
  // Re-open via keyboard focus + Enter, close via close button
  await expandButton.focus();
  await page.waitForFunction(() => getComputedStyle(document.querySelector('[data-case="chart"] .html-frame-expand')).opacity === '1');
  await page.keyboard.press('Enter');
  await modal.locator('[data-html-modal-frame="running"] iframe').waitFor();
  await modal.getByRole('button', { name: 'Close preview' }).click();
  await modal.waitFor({ state: 'hidden' });
  // Re-open and close via backdrop click
  await expandWrap.hover();
  await expandButton.click();
  await modal.locator('[data-html-modal-frame="running"] iframe').waitFor();
  await page.mouse.click(4, 4);
  await modal.waitFor({ state: 'hidden' });
  page.off('request', countRequest);

  // 11. Inline HTML on desktop remains interactive (clickable controls) while the expand button still reveals on hover.
  await page.goto(`${base}tests/html-media.html?frames=interactive`);
  const inlineFrame = page.frameLocator('[data-case="interactive"] iframe');
  await inlineFrame.locator('#tab').waitFor();
  await inlineFrame.locator('#tab').click();
  assert.equal(await inlineFrame.locator('#tab').textContent(), 'Clicked 1', 'inline HTML control receives clicks on desktop');
  const interactiveExpand = page.locator('[data-case="interactive"] .html-frame-expand');
  await interactiveExpand.hover();
  await page.waitForFunction(() => getComputedStyle(document.querySelector('[data-case="interactive"] .html-frame-expand')).opacity === '1');

  console.log('html-media: hostile page contained in Studio and as a tab; CDN chart drawn; moved frames stopped; heights strict; frames run only on screen; theme followed and switched while running; a tall page folds at 400 px with Show more; expand modal opens sandboxed and closes via Esc, button, and backdrop; inline HTML stays interactive on desktop');
} finally {
  await browser.close();
  await server.close();
}
