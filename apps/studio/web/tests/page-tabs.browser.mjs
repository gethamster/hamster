import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || process.env.AGENT_BROWSER_EXECUTABLE_PATH || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  args: (process.env.AGENT_BROWSER_ARGS || '').split(',').filter(Boolean), headless: true });
const page = await browser.newPage();
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const project = '11111111-1111-4111-8111-111111111111';
const reply = (route, json) => route.fulfill({ json });
let reader = false;
await page.route('**/auth/session', route => reply(route, {
  user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: !reader,
  organizations: [{ id: 'org', name: 'System', canManageOrganization: !reader }],
  projects: [{ id: project, name: 'System', orgId: 'org', canReadGit: true, telemetryConfigured: true }],
}));
await page.route('**/api/**', route => {
  const path = new URL(route.request().url()).pathname;
  if (path === '/api/v1/provider-library') return reply(route, { providers: [], canManageInstance: true });
  if (path === '/api/v1/providers') return reply(route, { connections: [], canManageInstance: true });
  if (path === '/api/v1/alerts') return reply(route, { projects: [{ id: project, name: 'System' }], destinations: [], agents: [], items: [] });
  if (path.endsWith('/releases/changes')) return reply(route, { changes: [] });
  if (path.includes('/telemetry')) return reply(route, { items: [] });
  if (path === '/api/v1/admin/organizations/org') return reply(route, { members: [], projects: [], units: [], groups: [], roles: [], resources: [], actions: [], audit: [] });
  if (path === '/api/v1/identity/org') return reply(route, { issuer: 'https://identity.example.test', mode: 'local', users: [], invitations: [], providers: [], capabilities: { manageIdentity: true, inviteMembers: true, inviteNewIdentity: true, emailInvitations: true } });
  if (path === '/api/v1/identity/me/account') return reply(route, { accountId: 'fixture-account' });
  if (path === '/api/v1/identity/me/password') return reply(route, { configured: true });
  if (path === '/api/v1/identity/me/password-policy') return reply(route, { minLength: 8, hasUppercase: false, hasLowercase: false, hasNumber: false, hasSymbol: false });
  if (path === '/api/v1/identity/me/totp') return reply(route, { configured: false });
  if (path === '/api/v1/identity/me/passkeys') return reply(route, { passkeys: [] });
  if (path === '/api/v1/identity/me/providers') return reply(route, { providers: [] });
  if (path === '/api/v1/models/settings') return reply(route, {
    defaults: [], connections: [], unusable: [], canManageInstance: true,
    installationDefault: { provider: 'vertex', modelId: 'gemini-4-argon', source: 'installation' }, reasoning: [],
    reasoningOptions: { personal: { supported: [], default: null, adjustable: false }, instance: { supported: [], default: null, adjustable: false } },
    decisions: { platformConnectionId: 'platform', models: [], connections: [] },
  });
  return reply(route, []);
});
const cases = [
  { title: 'Releases', label: 'Release views', hash: `#releases?project=${project}` },
  { title: 'Signals', label: 'Signals views', hash: `#signals&project=${project}&view=incidents` },
  { title: 'Inference', label: 'Inference sections', hash: '#settings/personal-inference' },
  { title: 'Provider library', label: 'Inference sections', hash: '#settings/personal-inference', openLibrary: true },
  { title: 'People', label: 'People sections', hash: '#settings/people' },
  { title: 'Security', label: 'Security sections', hash: '#settings/security' },
];
let current;
let navigation = 0;
try {
  for (const width of [1440, 600, 390, 375, 360]) for (const dark of [false, true]) for (const item of cases) {
    if (width !== 1440 && width !== 390 && item.title !== 'Signals') continue;
    current = { ...item, width, dark };
    await page.setViewportSize({ width, height: 900 });
    await page.goto(`${server.resolvedUrls.local[0]}tests/thread-list.html?tabs=${++navigation}${item.hash}`);
    await page.locator('html').evaluate((el, dark) => el.classList.toggle('dark', dark), dark);
    if (item.openLibrary) {
      await page.getByRole('button', { name: 'Add provider', exact: true }).click();
      await page.getByRole('heading', { name: item.title, exact: true }).waitFor();
      await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    }
    const list = page.getByRole('tablist', { name: item.label, exact: true });
    await list.waitFor();
    await page.waitForFunction(() => document.getAnimations().every(animation =>
      animation.playState !== 'running' || animation.effect?.getComputedTiming().iterations === Infinity));
    if (item.title === 'Signals' && width === 390) {
      const toolbar = page.locator('.list-panel-toolbar');
      const button = toolbar.getByRole('button', { name: 'Filters', exact: true });
      await button.click();
      await page.getByRole('group', { name: 'Status', exact: true }).getByRole('button', { name: 'Open', exact: true }).click();
      await page.keyboard.press('Escape');
      const [status, filters, row] = await Promise.all([
        toolbar.getByRole('combobox', { name: 'Status', exact: true }).boundingBox(), button.boundingBox(), toolbar.boundingBox(),
      ]);
      assert.ok(status && filters && row, 'Signals: Status and Filters have visible bounds');
      assert.ok(Math.abs(status.y + status.height / 2 - filters.y - filters.height / 2) < 1 && status.x >= filters.x + filters.width,
        'Signals at 390px: a set status follows Filters on the same row');
      assert.ok(Math.abs(filters.x - row.x) < 1,
        'Signals at 390px: Filters starts the row on Incidents, which has no time range');
    }
    const geometry = await list.evaluate(list => {
      const header = list.closest('header');
      const title = header.querySelector('h1,h2').getBoundingClientRect();
      const strip = list.getBoundingClientRect();
      return {
        headerWidth: header.clientWidth, panelHeader: header.classList.contains('panel-content-header'),
        titleRight: title.right, titleMiddle: title.y + title.height / 2,
        stripLeft: strip.left, stripMiddle: strip.y + strip.height / 2,
        stripWidth: list.clientWidth, scrollWidth: list.scrollWidth,
      };
    });
    if (geometry.panelHeader ? geometry.headerWidth > 512 : width === 1440) {
      const gap = geometry.stripLeft - geometry.titleRight;
      assert.ok(gap >= 24, `${item.title}: title and tabs have the shared doubled gap`);
      if (geometry.panelHeader) assert.ok(gap <= 25, `${item.title}: the title leaves room for tabs`);
      assert.ok(Math.abs(geometry.titleMiddle - geometry.stripMiddle) < 1,
        `${item.title}: title and tabs share one row`);
    } else {
      assert.ok(geometry.stripMiddle > geometry.titleMiddle, `${item.title}: narrow tabs use their own row`);
      if (!geometry.panelHeader) {
        assert.equal(geometry.stripWidth, geometry.headerWidth, `${item.title}: tabs span the header`);
        assert.equal(geometry.scrollWidth, geometry.stripWidth, `${item.title}: no tabs are clipped`);
      }
    }
    if (item.title === 'Signals' && width !== 1440) {
      await list.locator('[aria-selected="true"]').focus();
      await page.keyboard.press('Shift+Tab');
      const action = page.getByRole('button', { name: 'Suggested Threads' });
      assert.ok(await action.evaluate(button => document.activeElement === button),
        'the action precedes the tabs in the stacked header’s focus order');
    }
    await list.getByRole('tab').first().focus();
    await page.keyboard.press('End');
    const last = list.getByRole('tab').last();
    await page.waitForFunction(label => {
      const list = [...document.querySelectorAll('[role="tablist"]')].find(el => el.getAttribute('aria-label') === label);
      const tabs = list?.querySelectorAll('[role="tab"]');
      return tabs?.length && tabs[tabs.length - 1] === document.activeElement && document.activeElement.getAttribute('aria-selected') === 'true';
    }, item.label);
    assert.equal(await last.evaluate(el => el === document.activeElement), true, `${item.title}: keyboard reaches the last tab`);
    await page.waitForFunction(() => {
      const el = document.activeElement, strip = el?.closest('[role=tablist]');
      if (!strip) return false;
      const tab = el.getBoundingClientRect(), box = strip.getBoundingClientRect();
      return tab.left >= box.left - 1 && tab.right <= box.right + 1;
    });
    assert.equal(await last.evaluate(el => {
      const r = el.getBoundingClientRect(), list = el.closest('[role=tablist]').getBoundingClientRect();
      return r.left >= list.left - 1 && r.right <= list.right + 1;
    }), true, `${item.title}: selected tab scrolls into view`);
    const panelId = await last.getAttribute('aria-controls');
    assert.ok(panelId, `${item.title}: selected tab owns a panel`);
    await page.locator(`[id="${panelId}"]`).waitFor();
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, `${item.title}: no page overflow`);
    if (process.env.PAGE_TABS_SCREENSHOTS) {
      await mkdir(process.env.PAGE_TABS_SCREENSHOTS, { recursive: true });
      await page.screenshot({ path: `${process.env.PAGE_TABS_SCREENSHOTS}/${item.title.toLowerCase()}-${width}-${dark ? 'dark' : 'light'}.png`, animations: 'disabled' });
    }
  }
  reader = true;
  for (const view of ['', '&view=builds']) {
    current = { title: 'Releases with one view', view };
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(`${server.resolvedUrls.local[0]}tests/thread-list.html?tabs=${++navigation}#releases?project=${project}${view}`);
    await page.getByRole('heading', { name: 'Releases', exact: true }).waitFor();
    if (!view) await page.locator('.list-panel-items').waitFor();
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    const shape = await page.evaluate(() => ({
      tabs: document.querySelectorAll('[role="tablist"], [role="tab"], [role="tabpanel"]').length,
      dangling: [...document.querySelectorAll('[aria-labelledby]')].filter(el => el.getAttribute('aria-labelledby').split(' ').some(id => !document.getElementById(id))).length,
      panels: [...document.querySelectorAll('.list-panel-items[data-scroll-region]')].length,
    }));
    assert.deepEqual(shape, { tabs: 0, dangling: 0, panels: view ? 0 : 1 }, `Releases with one view shows no tab control${view ? ' and a link to a view it cannot see stays empty' : ''}`);
  }
  assert.deepEqual(errors, []);
  console.log('Page tabs: responsive headers, keyboard selection, and panel ownership passed.');
} catch (error) {
  console.error(current, await page.evaluate(() => {
    const el = document.activeElement, list = el?.closest('[role=tablist]');
    return { active: el && { tag: el.tagName, label: el.getAttribute('aria-label'), text: el.textContent?.slice(0, 100) }, list: list && { width: list.clientWidth, scrollWidth: list.scrollWidth, scrollLeft: list.scrollLeft, bounds: list.getBoundingClientRect().toJSON(), tab: el.getBoundingClientRect().toJSON() } };
  }));
  throw error;
} finally {
  await browser.close();
  await server.close();
}
