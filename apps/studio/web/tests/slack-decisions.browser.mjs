import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { toastWith } from './toasts.mjs';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const path = '/api/v1/admin/organizations/org-1/chat/slack/decisions';
const reply = (route, json, status = 200) => route.fulfill({ status, json });
try {
  for (const width of [1280, 390]) for (const theme of ['light', 'dark']) {
    const page = await browser.newPage({ viewport: { width, height: 1000 } });
    page.setDefaultTimeout(10000);
    const errors = [], writes = [];
    page.on('pageerror', error => errors.push(error.message));
    const decision = {
      id: 'decision-1', createdAt: '2026-11-26T10:00:00Z', conversationId: 'conversation-1', threadId: 'thread-1',
      outcome: 'decided', shouldEngage: true, suggestedMode: 'reply', posted: true,
      excerpt: Array.from({ length: 60 }, (_, index) => `Message ${index + 1}: the deployment needs its verification.`).join('\n'),
      failure: null, engageP: 0.9, thresholds: { engage: 0.7, reply: 0.8 }, reason: null, suppressedReason: null,
      cite: null, candidates: [{ id: 'knowledge-1', title: 'Deployment verification', standing: 'accepted', score: 0.9 }],
      post: { text: 'Run the deployment smoke check.' }, label: null,
    };
    let releaseWrite, gate, failure = '';
    await page.addInitScript(value => localStorage.setItem('studio.appearance', value), theme);
    await page.route('**/auth/session', route => reply(route, {
      user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture',
      organizations: [{ id: 'org-1', name: 'System', canManageOrganization: true }],
      projects: [{ id: 'project-1', orgId: 'org-1', name: 'Website', canManageAccess: true }],
    }));
    await page.route('**/api/**', async route => {
      const url = new URL(route.request().url()), method = route.request().method();
      if (url.pathname === `${path}/decision-1/label`) {
        assert.equal(route.request().headers()['x-studio-csrf'], 'fixture');
        const body = method === 'DELETE' ? null : route.request().postDataJSON();
        writes.push({ method, body });
        if (gate) await gate;
        if (failure) return reply(route, { error: failure }, 409);
        decision.label = method === 'DELETE' ? null : { ...body, labelledByName: 'Owner', labelledAt: '2026-11-26T10:05:00Z' };
        return reply(route, decision);
      }
      if (url.pathname === path) return reply(route, { decisions: [decision], next: null, summary: { posted: 1, postedLabelled: decision.label ? 1 : 0, helpful: decision.label?.label === 'helpful' ? 1 : 0, precision: decision.label ? Number(decision.label.label === 'helpful') : null, silent: 0, silentLabelled: 0, shouldHavePosted: 0 } });
      return reply(route, []);
    });
    try {
      await page.goto(`${server.resolvedUrls.local[0]}#settings/slack-decisions`);
      const details = page.getByRole('button', { name: 'Details', exact: true });
      await details.waitFor();
      assert.equal(await details.getAttribute('aria-haspopup'), 'dialog');
      const before = await page.locator('.settings-content .detail-row').boundingBox(), url = page.url();
      await details.focus(); await page.keyboard.press('Enter');
      const viewer = page.getByRole('dialog', { name: 'Decision details', exact: true });
      const content = viewer.getByRole('region', { name: 'Decision details content', exact: true });
      await content.waitFor();
      assert.equal(await content.evaluate(node => node === document.activeElement), true);
      const after = await page.locator('.settings-content .detail-row').boundingBox();
      assert.ok(Math.abs(before.height - after.height) < 1, 'Opening details does not expand the Settings row');
      assert.equal(await page.locator('.settings-content pre').count(), 0, 'Evidence stays out of the Settings body');
      assert.equal(page.url(), url);
      assert.ok(await content.evaluate(node => node.scrollHeight > node.clientHeight && getComputedStyle(node).overflowY === 'auto'), 'Long evidence scrolls inside the dialog');
      const bounds = await viewer.boundingBox();
      assert.ok(bounds.x >= 0 && bounds.y >= 0 && bounds.x + bounds.width <= width + 1 && bounds.y + bounds.height <= 1000, 'Viewer fits the viewport');
      const destination = process.env.SLACK_DECISIONS_SCREENSHOTS;
      if (destination) {
        await mkdir(destination, { recursive: true });
        await page.screenshot({ animations: 'disabled', path: `${destination}/decision-details-${width}-${theme}.png` });
      }
      await viewer.getByLabel('Note for the next review').fill('Useful verification reminder.');
      gate = new Promise(resolve => { releaseWrite = resolve; });
      const helpful = viewer.getByRole('button', { name: 'Helpful', exact: true });
      await helpful.click();
      assert.equal(await helpful.isDisabled(), true);
      releaseWrite(); gate = null;
      await page.waitForFunction(() => document.querySelector('[role="dialog"] [aria-label="Label decision"] button[aria-pressed="true"]'));
      assert.deepEqual(writes[0], { method: 'PUT', body: { label: 'helpful', note: 'Useful verification reminder.' } });
      assert.equal(await viewer.isVisible(), true, 'The review remains open after labeling and reloading');
      assert.equal(await viewer.getByLabel('Note for the next review').inputValue(), 'Useful verification reminder.');
      await helpful.click();
      await page.waitForFunction(() => !document.querySelector('[role="dialog"] [aria-label="Label decision"] button[aria-pressed="true"]'));
      assert.equal(writes[1].method, 'DELETE', 'Choosing the current label still clears it');
      failure = 'The decision label could not be saved.';
      await viewer.getByRole('button', { name: 'Not helpful', exact: true }).click();
      await toastWith(page, failure).waitFor();
      assert.equal(await viewer.isVisible(), true);
      assert.equal(await viewer.getByLabel('Note for the next review').inputValue(), 'Useful verification reminder.', 'A rejection keeps the review note');
      await page.keyboard.press('Escape'); await viewer.waitFor({ state: 'hidden' });
      assert.equal(await page.getByRole('dialog', { name: 'Settings', exact: true }).isVisible(), true);
      assert.equal(await details.evaluate(node => node === document.activeElement), true, 'Closing the viewer restores its trigger');
      assert.equal(page.url(), url);
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      assert.deepEqual(errors, []);
    } finally { await page.close(); }
  }
  console.log('PASS Slack decision evidence opens in a scrollable dialog without inline expansion; keyboard, note labeling/clearing, rejection recovery, focus, URL, and desktop/mobile themes are preserved.');
} finally { await browser.close(); await server.close(); }
