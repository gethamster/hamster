import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

// Hosted Claude sign-in: the member pastes the code from Claude's page back into Studio.
const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const context = await browser.newContext({ viewport: { width: 1280, height: 1000 }, permissions: ['clipboard-read', 'clipboard-write'] });
const page = await context.newPage();
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(body) });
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
const transportMessage = 'Your provider is connected, but this hosted instance is not configured to use personal API keys. Ask your instance operator to enable provider transport.';
let transportConfigured = false;
let settingsUnavailable = false;
await context.route('https://claude.com/**', route => route.fulfill({ contentType: 'text/html', body: '<p>Claude</p>' }));
await context.route('**/api/**', route => reply(route, []));
// Later routes win: the attempt-status pattern also matches `oauth/start`, so it goes first.
await context.route(/\/api\/v1\/providers\/oauth\/[\w-]+$/, route => reply(route, { status }));
await context.route('**/auth/session', route => reply(route, { user: { id: 'member', name: 'Member' }, csrfToken: 'fixture', organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: false }], projects: [] }));
await context.route('**/api/v1/provider-library', route => reply(route, { providers: library, canManageInstance: false }));
await context.route('**/api/v1/providers', route => {
  if (route.request().method() === 'POST') {
    const input = route.request().postDataJSON();
    connections = [{ id: 'personal-key', libraryId: input.libraryId, method: input.method, name: input.name, scope: input.scope, state: 'active', selected: true, configuration: {}, revision: 1, canManage: true }];
    return reply(route, connections[0]);
  }
  return reply(route, { connections, canManageInstance: false });
});
await context.route('**/api/v1/models/settings', route => settingsUnavailable
  ? route.fulfill({ status: 503, contentType: 'application/json', body: JSON.stringify({ error: 'Model settings unavailable' }) })
  : reply(route, {
    defaults: [], unusable: [], canManageInstance: false, installationDefault: null,
    connections: connections.map(connection => ({ ...connection, usable: transportConfigured,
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
try {
  await page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html#settings/providers`);
  const providers = page.getByRole('region', { name: 'Providers', exact: true });
  const choose = async name => {
    await providers.getByRole('button', { name: 'Add provider' }).click();
    await providers.getByRole('group', { name: 'Provider library' }).getByRole('button', { name: new RegExp(`^${name}`) }).click();
    await providers.getByRole('button', { name: `Sign in with ${name}`, exact: true }).click();
    await providers.getByRole('status').filter({ hasText: `Finish signing in with ${name}.` }).waitFor();
  };
  const paste = providers.getByRole('textbox', { name: 'Paste the code from Claude', exact: true });
  const openSignIn = providers.getByRole('link', { name: 'Open sign-in', exact: true });

  // A device-code sign-in shows its code and takes nothing back.
  await choose('Codex');
  await providers.getByText('ABCD-1234', { exact: true }).waitFor();
  assert.equal(await providers.getByRole('textbox', { name: /Paste the code/ }).count(), 0);
  assert.equal(await providers.getByRole('button', { name: 'Continue', exact: true }).count(), 0);
  await providers.getByRole('button', { name: 'Copy code', exact: true }).click();
  await providers.getByRole('button', { name: 'Copied', exact: true }).waitFor();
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
  await providers.getByRole('button', { name: 'Back to providers' }).click();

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
  await providers.getByRole('button', { name: 'Add provider' }).waitFor();
  assert.deepEqual(codes, ['bad#one', 'good#two']);
  await providers.getByRole('button', { name: 'Add provider' }).click();
  await providers.getByRole('group', { name: 'Provider library' }).getByRole('button', { name: /^OpenRouter/ }).click();
  await providers.getByLabel('API key', { exact: true }).fill('fixture-key');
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
  assert.ok(await providers.getByRole('button', { name: 'Add provider', exact: true }).isEnabled(), 'eligibility failure must not block provider management');
  await providers.getByRole('button', { name: 'Replace credentials', exact: true }).click();
  await providers.getByRole('button', { name: 'Save', exact: true }).waitFor();
  await providers.getByRole('button', { name: 'Back to providers', exact: true }).click();
  assert.deepEqual(errors, []);
  console.log('provider sign-in browser test passed');
} finally {
  await browser.close();
  await server.close();
}
