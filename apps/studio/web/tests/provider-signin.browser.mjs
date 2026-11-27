import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import refusals from '../src/model-refusals.json' with { type: 'json' };
import { toastWith } from './toasts.mjs';

// Exercise the shared scoped composition independently of Settings navigation aliases.
const inferenceFixture = {
  name: 'inference-settings-fixture',
  configureServer(server) {
    server.middlewares.use('/tests/inference-scopes.html', async (request, response, next) => {
      try {
        const html = await server.transformIndexHtml('/tests/inference-scopes.html', `<!doctype html><html><body><div id="root"></div><script type="module">
          import React from 'react';
          import { createRoot } from 'react-dom/client';
          import { AuthBoundary } from '/src/auth/AuthBoundary.tsx';
          import { InferenceSettings } from '/src/InferenceSettings.tsx';
          import { SettingsLayout } from '/src/components/SettingsLayout.tsx';
          import { Toaster } from '/src/components/ui/sonner.tsx';
          import '/src/index.css';
          const query = new URLSearchParams(location.search);
          createRoot(document.getElementById('root')).render(React.createElement(AuthBoundary, null,
            React.createElement('main', { className: 'mx-auto max-w-4xl p-4' }, React.createElement(SettingsLayout, null,
              React.createElement(InferenceSettings, { scope: query.get('scope') || 'personal', initialView: query.get('view') || 'connections' }))),
            React.createElement(Toaster)));
        </script></body></html>`);
        response.setHeader('Content-Type', 'text/html'); response.end(html);
      } catch (error) { next(error); }
    });
  },
};

// Hosted Claude sign-in: the member pastes the code from Claude's page back into Studio.
const server = await createServer({ plugins: [inferenceFixture], cacheDir: process.env.VITE_CACHE_DIR, root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const context = await browser.newContext({ viewport: { width: 1280, height: 1000 }, permissions: ['clipboard-read', 'clipboard-write'] });
const page = await context.newPage();
page.setDefaultTimeout(10000);
const screenshotRoot = process.env.SETTINGS_PERSONAL_SCREENSHOT_DIR;
async function capture(page, name) {
  if (!screenshotRoot) return;
  await mkdir(screenshotRoot, { recursive: true });
  const originalClass = await page.locator('html').getAttribute('class');
  const viewport = page.viewportSize();
  for (const theme of ['light', 'dark']) {
    await page.evaluate(theme => document.documentElement.classList.toggle('dark', theme === 'dark'), theme);
    for (const width of [1280, 390]) {
      await page.setViewportSize({ width, height: 1000 });
      await page.screenshot({ path: join(screenshotRoot, `${name}-${theme}-${width}.png`), fullPage: true, animations: 'disabled' });
    }
  }
  await page.evaluate(value => document.documentElement.className = value ?? '', originalClass);
  await page.setViewportSize(viewport);
}
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
const method = { id: 'subscription', name: 'Subscription', instruction: '', fields: [], flow: 'oauth' };
const library = [
  { id: 'claude-code', name: 'Claude', category: 'Subscription', slot: 'claude-code', methods: [method] },
  { id: 'codex', name: 'Codex', category: 'Subscription', slot: 'codex', methods: [method] },
  { id: 'openrouter', name: 'OpenRouter', category: 'API', slot: 'model', methods: [{ id: 'key', name: 'API key', flow: 'credentials', instruction: '', fields: [{ id: 'key', label: 'API key', secret: true, required: true, defaultValue: '' }] }] },
];
const link = state => `https://claude.com/cai/oauth/authorize?redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback&state=${state}`;
const codes = [];
const cancelled = [];
let status = 'pending';
let connections = [];
const transportMessage = refusals.sentences.hosted_provider_transport_not_configured;
let transportConfigured = false;
let settingsUnavailable = false;
let connectFailure = '';
let providersFailure = null;
let canManageInstance = false;
await context.route('https://claude.com/**', route => route.fulfill({ contentType: 'text/html', body: '<p>Claude</p>' }));
await context.route('**/api/**', route => reply(route, []));
// Later routes win: the attempt-status pattern also matches `oauth/start`, so it goes first.
await context.route(/\/api\/v1\/providers\/oauth\/[\w-]+$/, route => reply(route, { status }));
await context.route('**/auth/session', route => reply(route, { user: { id: 'member', name: 'Member' }, csrfToken: 'fixture', organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: false }], projects: [], canManageInstance }));
await context.route('**/api/v1/provider-library', route => reply(route, { providers: library, canManageInstance }));
await context.route('**/api/v1/providers', route => {
  if (route.request().method() === 'POST') {
    if (connectFailure) return reply(route, { error: connectFailure }, 422);
    const input = route.request().postDataJSON();
    connections = [{ id: 'personal-key', libraryId: input.libraryId, method: input.method, name: input.name, scope: input.scope, state: 'active', selected: true, configuration: {}, revision: 1, canManage: true }];
    return reply(route, connections[0]);
  }
  if (providersFailure) return reply(route, { error: providersFailure.error }, providersFailure.status);
  return reply(route, { connections, canManageInstance });
});
await context.route('**/api/v1/models/settings', route => settingsUnavailable
  ? route.fulfill({ status: 503, contentType: 'application/json', body: JSON.stringify({ error: 'Model settings unavailable' }) })
  : reply(route, {
    defaults: [], unusable: [], canManageInstance, installationDefault: null,
    reasoning: [], reasoningOptions: { personal: { supported: [], default: null, adjustable: false }, instance: { supported: [], default: null, adjustable: false } },
    decisions: { platformConnectionId: 'platform', connections: [], models: [] },
    connections: connections.filter(connection => connection.scope !== 'organization').map(connection => ({ ...connection, usable: transportConfigured,
      ...(!transportConfigured ? { unusableReason: 'hosted_provider_transport_not_configured', unusableMessage: transportMessage } : {}),
    })),
  }));
await context.route('**/api/v1/providers/oauth/start', route => {
  const { libraryId } = route.request().postDataJSON();
  return reply(route, libraryId === 'codex'
    ? { attemptId: 'codex-attempt', authorizationUrl: 'https://claude.com/device', userCode: 'ABCD-1234', codeEntry: false }
    : { attemptId: 'claude-attempt', authorizationUrl: link('one'), userCode: null, codeEntry: true });
});
await context.route('**/api/v1/providers/oauth/*/cancel', route => {
  cancelled.push(route.request().url().split('/').at(-2));
  return reply(route, {});
});
await context.route('**/api/v1/providers/oauth/*/code', route => {
  const { code } = route.request().postDataJSON();
  codes.push(code);
  if (code === 'bad#one') return reply(route, { status: 'retry', authorizationUrl: link('two'), message: "Claude didn't accept that code. Open sign-in again and paste the new code." });
  status = 'connected';
  return reply(route, { status: 'pending' });
});
await context.route('**/api/v1/providers/personal-key', route => {
  const revoked = { ...connections[0], state: 'revoked' };
  connections = [];
  return reply(route, revoked);
});
try {
  await page.goto(`${server.resolvedUrls.local[0]}tests/inference-scopes.html?scope=personal`);
  const providers = page.getByRole('region', { name: 'Providers', exact: true });
  const choose = async name => {
    await page.getByRole('button', { name: 'Add provider' }).click();
    if (name === 'Codex') await capture(page, 'providers-library');
    await providers.getByRole('group', { name: 'Provider library' }).getByRole('button', { name: new RegExp(`^${name}`) }).click();
    await providers.getByRole('button', { name: `Sign in with ${name}`, exact: true }).click();
    await providers.getByRole('status').filter({ hasText: `Finish signing in with ${name}.` }).waitFor();
  };
  const paste = providers.getByRole('textbox', { name: 'Paste the code from Claude', exact: true });
  const openSignIn = providers.getByRole('link', { name: 'Open sign-in', exact: true });
  const frames = () => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  const pollProviders = async expected => {
    const response = page.waitForResponse(response => new URL(response.url()).pathname === '/api/v1/providers' && response.request().method() === 'GET' && response.status() === expected);
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await response;
    await frames();
  };

  // A device-code sign-in shows its code and takes nothing back.
  await choose('Codex');
  await providers.getByText('ABCD-1234', { exact: true }).waitFor();
  await capture(page, 'providers-device-signin');
  assert.equal(await providers.getByText('Entire instance', { exact: true }).count(), 0, 'a member who cannot share with the instance is not asked who gets access');
  assert.equal(await providers.getByRole('textbox', { name: /Paste the code/ }).count(), 0);
  assert.equal(await providers.getByRole('button', { name: 'Continue', exact: true }).count(), 0);
  await providers.getByRole('button', { name: 'Copy code', exact: true }).click();
  await providers.getByRole('button', { name: 'Code copied', exact: true }).waitFor();
  assert.equal(await page.evaluate(() => navigator.clipboard.readText()), 'ABCD-1234');
  // Once sign-in finishes, saving to the workspace shows its own stage and can't be cancelled.
  status = 'saving';
  await providers.getByRole('status').filter({ hasText: 'Signed in with Codex. Saving to your workspace…' }).waitFor();
  assert.ok(await providers.getByRole('button', { name: 'Cancel', exact: true }).isDisabled());
  assert.equal(await openSignIn.count(), 0);
  status = 'pending';
  await providers.getByRole('status').filter({ hasText: 'Finish signing in with Codex.' }).waitFor();
  await providers.getByRole('button', { name: 'Cancel', exact: true }).click();
  await providers.getByRole('button', { name: 'Sign in with Codex', exact: true }).waitFor();
  await page.getByRole('button', { name: 'Back to connections' }).click();

  // A hosted Claude sign-in asks for the code; a rejected code moves the link to the client's new sign-in.
  await choose('Claude');
  assert.equal(await openSignIn.getAttribute('href'), link('one'));
  await paste.fill('bad#one');
  await providers.getByRole('button', { name: 'Continue', exact: true }).click();
  await providers.getByRole('alert').filter({ hasText: "Claude didn't accept that code." }).waitFor();
  assert.equal(await openSignIn.getAttribute('href'), link('two'));
  // The new link belongs to the same attempt: the retry must not cancel it.
  assert.ok(!cancelled.includes('claude-attempt'), `cancelled ${cancelled}`);
  assert.equal(await paste.inputValue(), '');
  await paste.fill('good#two');
  await paste.press('Enter');
  await page.getByRole('button', { name: 'Add provider' }).waitFor();
  assert.deepEqual(codes, ['bad#one', 'good#two']);
  await page.getByRole('button', { name: 'Add provider' }).click();
  await providers.getByRole('group', { name: 'Provider library' }).getByRole('button', { name: /^OpenRouter/ }).click();
  await providers.getByLabel('API key', { exact: true }).fill('fixture-key');
  // A failed connect shows the server's reason at the form and keeps what was typed.
  connectFailure = 'OpenRouter rejected that API key.';
  await providers.getByRole('button', { name: 'Connect', exact: true }).click();
  await providers.getByRole('alert').filter({ hasText: 'OpenRouter rejected that API key.' }).waitFor();
  assert.equal(await toastWith(page, 'OpenRouter rejected that API key.').count(), 0, 'a failed connect is not toasted');
  assert.equal(await providers.getByLabel('API key', { exact: true }).inputValue(), 'fixture-key');
  connectFailure = '';
  await providers.getByRole('button', { name: 'Connect', exact: true }).click();
  await providers.getByText(transportMessage, { exact: true }).waitFor();
  await providers.getByRole('button', { name: 'Replace credentials', exact: true }).waitFor();
  assert.equal(await providers.getByRole('alert').count(), 0, 'credential storage succeeds even without hosted transport');
  transportConfigured = true;
  await page.reload();
  await providers.getByRole('button', { name: 'Replace credentials', exact: true }).waitFor();
  assert.equal(await providers.getByText(transportMessage, { exact: true }).count(), 0, 'configured transport has no unavailable notice');
  transportConfigured = false;
  await page.reload();
  await providers.getByText(transportMessage, { exact: true }).waitFor();
  settingsUnavailable = true;
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  await providers.getByText(transportMessage, { exact: true }).waitFor({ state: 'hidden' });
  assert.equal(await providers.getByRole('alert').count(), 0, 'advisory eligibility failure must not show an alert');
  assert.equal(await providers.getByText('Provider transport unavailable', { exact: true }).count(), 0, 'advisory eligibility failure clears stale notices');
  assert.ok(await providers.getByRole('button', { name: 'Replace credentials', exact: true }).isVisible(), 'eligibility failure must not hide connected providers');
  assert.ok(await page.getByRole('button', { name: 'Add provider', exact: true }).isEnabled(), 'eligibility failure must not block provider management');
  await providers.getByRole('button', { name: 'Replace credentials', exact: true }).click();
  await providers.getByRole('button', { name: 'Save', exact: true }).waitFor();
  await page.getByRole('button', { name: 'Back to connections', exact: true }).click();
  // A poll that fails while providers are on screen shows nothing and keeps them.
  providersFailure = { status: 503, error: 'Provider status is unavailable.' };
  await pollProviders(503);
  assert.ok(await providers.getByRole('button', { name: 'Replace credentials', exact: true }).isVisible(), 'a failed poll keeps the last providers');
  assert.equal(await providers.getByRole('alert').count(), 0, 'a failed poll shows no inline alert');
  assert.equal(await toastWith(page, 'Provider status is unavailable.').count(), 0, 'a failed poll shows no toast');
  // A poll that loses access shows the refusal in place of the providers and closes an open form.
  await providers.getByRole('button', { name: 'Replace credentials', exact: true }).click();
  await providers.getByRole('button', { name: 'Save', exact: true }).waitFor();
  providersFailure = { status: 403, error: 'You no longer have access to these providers.' };
  await pollProviders(403);
  await providers.getByRole('alert').filter({ hasText: 'You no longer have access to these providers.' }).waitFor();
  assert.equal(await providers.getByRole('button', { name: 'Save', exact: true }).count(), 0, 'a refused poll closes the open form');
  assert.equal(await providers.getByRole('button', { name: 'Replace credentials', exact: true }).count(), 0, 'a refused poll drops the stale providers');
  assert.equal(await toastWith(page, 'You no longer have access to these providers.').count(), 0, 'a refusal is not toasted');
  assert.equal(await providers.getByRole('button', { name: 'Try again', exact: true }).count(), 0, 'a refused poll offers no Try again');
  // A later transient poll failure keeps the refusal and brings back no Try again.
  providersFailure = { status: 503, error: 'Provider status is unavailable.' };
  await pollProviders(503);
  assert.ok(await providers.getByRole('alert').filter({ hasText: 'You no longer have access to these providers.' }).isVisible(), 'a transient failure keeps the refusal');
  assert.equal(await providers.getByText('Provider status is unavailable.', { exact: true }).count(), 0, 'a transient failure does not replace the refusal');
  assert.equal(await providers.getByRole('button', { name: 'Try again', exact: true }).count(), 0, 'a transient failure after a refusal offers no Try again');
  // A first load that fails shows the reason in place, and Try again loads the providers.
  providersFailure = { status: 503, error: 'Provider status is unavailable.' };
  await page.reload();
  await providers.getByRole('alert').filter({ hasText: 'Provider status is unavailable.' }).waitFor();
  assert.equal(await toastWith(page, 'Provider status is unavailable.').count(), 0, 'a first-load failure is not toasted');
  providersFailure = null;
  await providers.getByRole('button', { name: 'Try again', exact: true }).click();
  await providers.getByRole('button', { name: 'Replace credentials', exact: true }).waitFor();
  assert.equal(await providers.getByRole('alert').count(), 0, 'a successful retry clears the load failure');
  // A disconnect that succeeds while the reload fails shows the provider gone and warns that the list may be stale, not that the disconnect failed.
  await providers.getByRole('button', { name: 'Disconnect', exact: true }).click();
  await providers.getByText('Disconnect OpenRouter? You cannot undo this.', { exact: true }).waitFor();
  providersFailure = { status: 503, error: 'Provider status is unavailable.' };
  await providers.getByRole('button', { name: 'Disconnect', exact: true }).click();
  const providersReload = toastWith(page, 'Changes saved, but the latest providers could not be loaded. Refresh the page.');
  await providersReload.waitFor();
  assert.equal(await providersReload.locator('[data-description]').innerText(), 'Provider status is unavailable.', 'the reload warning carries the server sentence');
  await providers.getByText('No providers connected', { exact: true }).waitFor();
  assert.equal(await providers.getByRole('button', { name: 'Replace credentials', exact: true }).count(), 0, 'the disconnected provider is gone');
  assert.equal(await toastWith(page, 'Could not refresh provider status.').count(), 0, 'a reload failure is not reported as a failed disconnect');
  assert.equal(await providers.getByRole('alert').count(), 0, 'a reload failure after a disconnect leaves no inline alert');
  providersFailure = null;
  // Navigation fixes the scope of new credentials, while legacy organization rows remain reachable.
  canManageInstance = true; transportConfigured = true; settingsUnavailable = false;
  const personalConnection = { id: 'own', libraryId: 'openrouter', method: 'key', name: 'Personal key', scope: 'personal', state: 'active', selected: true, configuration: {}, revision: 1, canManage: true };
  const instanceConnection = { ...personalConnection, id: 'shared', name: 'Instance key', scope: 'instance' };
  const legacyConnection = { ...personalConnection, id: 'legacy', name: 'Legacy organization key', scope: 'organization', reconnect: true };
  const resetConnections = () => { connections = [personalConnection, instanceConnection, legacyConnection]; };
  const scoped = (scope, view = 'connections') => page.goto(`${server.resolvedUrls.local[0]}tests/inference-scopes.html?scope=${scope}&view=${view}`);
  const inferenceTabs = page.getByRole('tablist', { name: 'Inference sections', exact: true });
  const scopedProviders = page.getByRole('region', { name: 'Providers', exact: true });
  for (const scope of ['personal', 'instance']) {
    resetConnections();
    await scoped(scope);
    await page.getByRole('heading', { name: 'Inference', exact: true }).waitFor();
    await scopedProviders.getByText(scope === 'personal' ? 'Personal key' : 'Instance key', { exact: true }).waitFor();
    assert.equal(await scopedProviders.getByText(scope === 'personal' ? 'Instance key' : 'Personal key', { exact: true }).count(), 0);
    assert.equal(await scopedProviders.getByRole('heading', { name: 'Providers', exact: true }).count(), 0, 'The composition has one page heading');
    assert.equal(await scopedProviders.getByText('Legacy organization key', { exact: true }).count(), scope === 'instance' ? 1 : 0);
    if (scope === 'instance') {
      await scopedProviders.getByRole('region', { name: 'Organization connections', exact: true }).waitFor();
      await scopedProviders.getByRole('button', { name: 'Reconnect', exact: true }).click();
      await scopedProviders.getByText('Reconnect access', { exact: true }).waitFor();
      await scopedProviders.getByRole('group', { name: 'Provider access', exact: true }).waitFor();
      await scopedProviders.getByRole('button', { name: 'Cancel', exact: true }).click();
    }
    await capture(page, `inference-${scope}-connections`);
    await page.getByRole('button', { name: 'Add provider', exact: true }).click();
    await scopedProviders.getByRole('group', { name: 'Provider library', exact: true }).getByRole('button', { name: /^OpenRouter/ }).click();
    assert.equal(await scopedProviders.getByRole('group', { name: 'Provider access', exact: true }).count(), 0, 'The current scope is not asked twice');
    await scopedProviders.getByLabel('API key', { exact: true }).fill('fixture-only-key');
    const created = page.waitForRequest(request => new URL(request.url()).pathname === '/api/v1/providers' && request.method() === 'POST');
    await scopedProviders.getByRole('button', { name: 'Connect', exact: true }).click();
    assert.equal((await created).postDataJSON().scope, scope, 'Credential creation uses the navigation scope');
    await scopedProviders.getByText('OpenRouter', { exact: true }).waitFor();
    await inferenceTabs.getByRole('tab', { name: 'Models', exact: true }).click();
    await page.getByRole('region', { name: 'Default model', exact: true }).waitFor();
    assert.equal(await page.getByRole('tablist', { name: 'Model settings scope', exact: true }).count(), 0, 'Embedded models do not repeat Personal/Instance tabs');
    assert.equal(await page.getByRole('heading', { name: 'Models', exact: true }).count(), 0);
    assert.equal(await page.getByRole('region', { name: 'Decisions model', exact: true }).count(), scope === 'instance' ? 1 : 0);
    await capture(page, `inference-${scope}-models`);
  }
  // A bookmarked Models view opens directly, and instance credentials stay read-only to ordinary members.
  resetConnections(); canManageInstance = false;
  connections = connections.map(connection => ({ ...connection, canManage: false }));
  await scoped('instance', 'models');
  await page.getByText('Only an instance administrator can change these defaults.', { exact: true }).waitFor();
  assert.equal(await inferenceTabs.getByRole('tab', { name: 'Models', exact: true }).getAttribute('aria-selected'), 'true');
  await inferenceTabs.getByRole('tab', { name: 'Connections', exact: true }).click();
  await scopedProviders.getByText('Instance key', { exact: true }).waitFor();
  assert.equal(await page.getByRole('button', { name: 'Add provider', exact: true }).isDisabled(), true);
  assert.equal(await scopedProviders.getByRole('button', { name: 'Replace credentials', exact: true }).count(), 0);
  await capture(page, 'inference-instance-read-only');

  assert.deepEqual(errors, []);
  console.log('provider sign-in browser test passed');
} finally {
  await browser.close();
  await server.close();
}
