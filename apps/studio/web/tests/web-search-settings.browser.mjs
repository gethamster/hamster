import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { liveToastWith } from './toasts.mjs';

// Real Settings composition; deterministic API replies keep this a small UI check.
const fixture = {
  name: 'web-search-settings-fixture',
  configureServer(server) {
    server.middlewares.use('/tests/web-search.html', async (_request, response, next) => {
      try {
        const html = await server.transformIndexHtml('/tests/web-search.html', `<!doctype html><html><body><div id="root"></div><script type="module">
          import React from 'react';
          import { createRoot } from 'react-dom/client';
          import { AuthBoundary } from '/src/auth/AuthBoundary.tsx';
          import { WebSearchSettings } from '/src/WebSearchSettings.tsx';
          import { SettingsLayout } from '/src/components/SettingsLayout.tsx';
          import { Toaster } from '/src/components/ui/sonner.tsx';
          import '/src/index.css';
          createRoot(document.getElementById('root')).render(React.createElement(AuthBoundary, null,
            React.createElement(React.Fragment, null,
              React.createElement('main', { className: 'mx-auto max-w-4xl p-4' }, React.createElement(SettingsLayout, null,
                React.createElement(WebSearchSettings))),
              React.createElement(Toaster))));
        </script></body></html>`);
        response.setHeader('Content-Type', 'text/html'); response.end(html);
      } catch (error) { next(error); }
    });
  },
};
const server = await createServer({ plugins: [fixture], root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
try {
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  page.setDefaultTimeout(10000);
  const errors = [], writes = [];
  page.on('pageerror', error => errors.push(error.message));
  const reply = (route, value, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(value) });
  await page.route('**/api/**', route => reply(route, []));
  let administrator = true;
  await page.route('**/auth/session', route => reply(route, { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', organizations: [], projects: [], canManageInstance: administrator }));
  let saved = { provider: 'auto', serverUrl: null, hasApiKey: false };
  let saveFailure = null;
  await page.route('**/api/v1/settings/instance/current/web-search', route => reply(route, { entries: administrator ? [
    { key: 'web-search/provider', state: 'readable', value: saved.provider },
    { key: 'web-search/server-address', state: 'needs_person', value: saved.serverUrl },
    { key: 'web-search/api-key', state: 'needs_person', value: { present: saved.hasApiKey } },
  ] : [] }));
  await page.route('**/api/v1/web-search', route => {
    if (route.request().method() === 'PUT') {
      const input = route.request().postDataJSON(); writes.push(input);
      if (saveFailure) return reply(route, { error: saveFailure }, 400);
      saved = { ...saved, provider: input.provider, serverUrl: input.serverUrl };
    }
    return reply(route, saved);
  });
  await page.goto(`${server.resolvedUrls.local[0]}tests/web-search.html`);
  const provider = page.getByRole('combobox', { name: 'Provider' });
  await provider.click();
  await page.getByRole('option', { name: 'Automatic', exact: true }).waitFor();
  assert.deepEqual(await page.getByRole('option').allTextContents(), ['Choose provider', 'Automatic', 'Off', 'Brave', 'Tavily', 'Exa', 'SearXNG']);
  await page.getByRole('option', { name: 'Off', exact: true }).click();
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await liveToastWith(page, 'Web search settings saved.');
  assert.equal(await page.getByRole('status').filter({ hasText: /^Saved$/ }).count(), 0, 'no inline Saved indicator');
  await provider.click();
  await page.getByRole('option', { name: 'Automatic', exact: true }).click();
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await liveToastWith(page, 'Web search settings saved.');
  assert.deepEqual(writes.map(input => input.provider), ['off', 'auto']);
  await page.reload();
  await provider.filter({ hasText: 'Automatic' }).waitFor();
  assert.match(await page.locator('body').innerText(), /without Hamster’s link and address checks/);
  const output = process.env.WEB_SEARCH_SCREENSHOT_DIR;
  for (const [name, theme, width] of [['light', 'light', 1280], ['dark', 'dark', 1280], ['phone', 'light', 390]]) {
    await page.evaluate(theme => document.documentElement.classList.toggle('dark', theme === 'dark'), theme);
    await page.setViewportSize({ width, height: 900 });
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
    if (output) {
      await mkdir(output, { recursive: true });
      await page.screenshot({ path: join(output, `web-search-${name}.png`), fullPage: true, animations: 'disabled' });
    }
  }
  saveFailure = 'Enter a public HTTPS SearXNG server address.';
  await page.setViewportSize({ width: 1280, height: 900 });
  await provider.click();
  await page.getByRole('option', { name: 'SearXNG', exact: true }).click();
  await page.getByRole('textbox', { name: 'Server address' }).fill('https://169.254.169.254/');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await page.getByRole('alert').filter({ hasText: saveFailure }).waitFor();
  assert.equal(await page.getByRole('alert').innerText(), saveFailure);
  assert.equal(saved.provider, 'auto', 'a rejected save keeps the previous setting');
  if (output) await page.screenshot({ path: join(output, 'web-search-invalid-server.png'), fullPage: true, animations: 'disabled' });
  await page.reload();
  await provider.filter({ hasText: 'Automatic' }).waitFor();
  await page.evaluate(() => history.pushState({}, '', '#settings/web-search?control=provider'));
  await page.reload();
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Provider');
  const openLink = control => page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html#settings/web-search?control=${control}`);
  for (const [provider, control, field] of [['searxng', 'server-address', 'Server address'], ['brave', 'api-key', 'API key']]) {
    saved = { ...saved, provider, serverUrl: provider === 'searxng' ? 'https://search.example.test' : null, hasApiKey: provider === 'brave' };
    await openLink(control);
    const input = page.getByLabel(field, { exact: true });
    await input.waitFor();
    assert.equal(await input.evaluate(element => element === document.activeElement), true);
    const controls = await page.getByRole('region', { name: 'Web search' }).locator('form :is(input, select, textarea, button, a[href]):visible:not([aria-hidden="true"])').evaluateAll(elements =>
      elements.map(element => element.getAttribute('aria-label') || element.labels?.[0]?.textContent.trim() || element.textContent.trim()));
    assert.deepEqual(controls, ['Provider', field, 'Save'], 'Save is the existing browser form action, not a settings key');
    administrator = false;
    await page.reload();
    await page.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
    assert.equal(await input.count(), 0);
    await page.goto(`${server.resolvedUrls.local[0]}tests/web-search.html`);
    await page.getByRole('alert').filter({ hasText: 'You do not have access to this action.' }).waitFor();
    assert.equal(await page.locator('form').count(), 0);
    administrator = true;
  }
  assert.deepEqual(errors, []);
  console.log('PASS: one Automatic option; Off/Automatic save and reload; native-search explanation; light/dark/390px without overflow; blocked-address validation message and previous setting retained');
} finally {
  await browser.close(); await server.close();
}
