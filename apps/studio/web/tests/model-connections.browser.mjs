// Real isolated Studio flow. Opt into gateway mutations only with a disposable
// OpenShell workspace; this test never supplies broker enrollment attestations.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';

const base = process.env.STUDIO_PUBLIC_ORIGIN;
const smoke = process.env.STUDIO_SMOKE_TOKEN;
const gateway = process.env.STUDIO_PROVIDER_GATEWAY === '1';
assert.ok(base && smoke, 'Provide an isolated loopback Studio and its fixture login token.');
assert.ok(['localhost', '127.0.0.1'].includes(new URL(base).hostname));
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const context = await browser.newContext({ baseURL: base, viewport: { width: 1440, height: 1000 } });
const prefix = `Provider browser ${crypto.randomUUID()}`;
const owned = new Set();
const checks = [];
let session;
let priorInstance;
let touchedInstance = false;

async function providers() {
  const response = await context.request.get('/api/v1/providers');
  assert.equal(response.status(), 200);
  return (await response.json()).connections;
}
async function disconnectRemaining() {
  if (!session || !gateway) return;
  const remaining = (await providers()).filter(connection => owned.has(connection.id) || connection.name.startsWith(prefix));
  for (const connection of remaining) {
    const response = await context.request.post(`/api/v1/providers/${connection.id}`, {
      headers: { Origin: base, 'X-Studio-CSRF': session.csrfToken },
      data: { action: 'revoke', revision: connection.revision },
    });
    assert.equal(response.status(), 200, `Cleanup failed for disposable provider ${connection.id}`);
  }
  if (touchedInstance && priorInstance) {
    const current = await providers();
    const prior = current.find(connection => connection.id === priorInstance.id);
    const otherSelected = current.some(connection => connection.scope === 'instance' && connection.libraryId === 'openrouter' && connection.selected);
    if (prior?.state === 'active' && prior.revision === priorInstance.revision && !otherSelected) {
      const restored = await context.request.post(`/api/v1/providers/${prior.id}`, {
        headers: { Origin: base, 'X-Studio-CSRF': session.csrfToken },
        data: { action: 'select', revision: prior.revision },
      });
      assert.equal(restored.status(), 200, 'Restore the fixture’s previous instance provider selection.');
    }
  }
}

try {
  const login = await context.request.post('/auth/smoke', {
    headers: { 'X-Studio-Smoke-Token': smoke, Origin: base },
    data: { identity: `provider-browser-${crypto.randomUUID()}`, name: 'Provider connection browser' },
  });
  assert.equal(login.status(), 200);
  session = await (await context.request.get('/auth/session')).json();
  const libraryResponse = await context.request.get('/api/v1/provider-library');
  assert.equal(libraryResponse.status(), 200);
  const library = await libraryResponse.json();
  priorInstance = (await providers()).find(connection => connection.scope === 'instance' && connection.libraryId === 'openrouter' && connection.selected);
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  page.on('request', request => {
    if (request.method() === 'POST' && new URL(request.url()).pathname === '/api/v1/providers') {
      const body = request.postDataJSON();
      if (body.name?.startsWith(prefix)) {
        owned.add(body.operationId);
        if (body.scope === 'instance') touchedInstance = true;
      }
    }
  });
  await page.goto('/');
  await page.getByRole('button', { name: /Account menu for/ }).click();
  await page.getByRole('menuitem', { name: 'Settings', exact: true }).click();
  const settings = page.getByRole('dialog', { name: 'Settings', exact: true });
  assert.equal(await settings.getByRole('button', { name: 'Models', exact: true }).count(), 0);
  assert.equal(await settings.getByRole('button', { name: 'Coding subscriptions', exact: true }).count(), 0);
  await settings.getByRole('button', { name: 'Providers', exact: true }).click();
  const panel = page.getByRole('region', { name: 'Providers', exact: true });
  await panel.getByRole('button', { name: 'Add provider', exact: true }).click();
  const choices = panel.locator('[aria-label="Provider library"]');
  for (const [name, category] of [
    ['Claude', 'Subscription'], ['Codex', 'Subscription'], ['Cursor', 'Subscription'],
    ['OpenRouter', 'API'], ['Tuara', 'API'], ['OpenAI', 'API'], ['Anthropic', 'API'],
    ['Amazon Bedrock', 'Cloud'], ['GCP Agent Platform', 'Cloud'], ['Azure AI Foundry', 'Cloud'],
    ['OpenAI-compatible', 'API'],
  ]) {
    await choices.getByRole('button', { name: `${name} ${category}`, exact: true }).waitFor();
  }
  checks.push('one Providers destination and complete provider library');
  await panel.getByLabel('Search providers', { exact: true }).fill('openrouter');
  assert.equal(await choices.getByRole('button').count(), 1);
  await choices.getByRole('button', { name: 'OpenRouter API', exact: true }).click();
  const access = panel.getByRole('group', { name: 'Provider access', exact: true });
  assert.equal(await access.getByRole('button', { name: 'Just me', exact: true }).getAttribute('aria-pressed'), 'true');
  assert.equal(await access.getByRole('button', { name: 'Entire instance', exact: true }).isEnabled(), library.canManageInstance);
  const key = panel.getByLabel('API key', { exact: true });
  assert.equal(await key.getAttribute('type'), 'password');
  assert.equal(await panel.locator('select').count(), 0, 'Provider setup must not use native dropdown popups.');
  await panel.getByLabel('Name', { exact: true }).fill(`${prefix} personal`);
  await panel.getByRole('button', { name: 'Connect', exact: true }).click();
  assert.equal(await key.evaluate(element => element.validity.valueMissing), true);
  assert.equal(owned.size, 0, 'Native required-field validation must block an empty credential before sending.');
  checks.push('personal default, scoped access controls and masked required credential');

  const headers = { Origin: base, 'X-Studio-CSRF': session.csrfToken };
  const invalidScope = await context.request.post('/api/v1/providers', {
    headers,
    data: { operationId: crypto.randomUUID(), libraryId: 'openrouter', method: 'api-key', scope: 'organization', name: `${prefix} rejected`, values: { apiKey: 'synthetic-rejected-key' } },
  });
  assert.equal(invalidScope.status(), 403, 'The old organization scope cannot bypass personal/instance authorization.');
  if (!library.canManageInstance) {
    const denied = await context.request.post('/api/v1/providers', {
      headers,
      data: { operationId: crypto.randomUUID(), libraryId: 'openrouter', method: 'api-key', scope: 'instance', name: `${prefix} rejected`, values: { apiKey: 'synthetic-rejected-key' } },
    });
    assert.equal(denied.status(), 403, 'An ordinary fixture member cannot create an instance-wide provider.');
    checks.push('instance scope denied for an ordinary member');
  }

  if (gateway) {
    const scopes = library.canManageInstance ? ['personal', 'instance'] : ['personal'];
    for (const scope of scopes) {
      if (scope === 'instance') {
        await panel.getByRole('button', { name: 'Add provider', exact: true }).click();
        await choices.getByRole('button', { name: 'OpenRouter API', exact: true }).click();
        await access.getByRole('button', { name: 'Entire instance', exact: true }).click();
      }
      const name = `${prefix} ${scope}`;
      await panel.getByLabel('Name', { exact: true }).fill(name);
      const syntheticKey = `synthetic-openrouter-browser-${crypto.randomUUID()}`;
      await panel.getByLabel('API key', { exact: true }).fill(syntheticKey);
      const accepted = page.waitForResponse(response => new URL(response.url()).pathname === '/api/v1/providers' && response.request().method() === 'POST');
      await panel.getByRole('button', { name: 'Connect', exact: true }).click();
      const response = await accepted;
      assert.equal(response.status(), 200, 'Configured gateway must perform real provider/profile creation.');
      const connection = await response.json();
      owned.add(connection.id);
      assert.equal(connection.state, 'active');
      assert.equal(connection.scope, scope);
      assert.equal(connection.selected, true);
      assert.equal(JSON.stringify(connection).includes(syntheticKey), false);
      const row = panel.getByRole('listitem').filter({ hasText: name });
      await row.getByText('Connected', { exact: false }).waitFor();
      assert.equal(await panel.getByLabel('API key', { exact: true }).count(), 0);
      assert.equal(JSON.stringify(await providers()).includes(syntheticKey), false);
      const screenshot = process.env.PROVIDERS_SCREENSHOT || process.env.MODEL_CONNECTION_SCREENSHOT;
      if (screenshot && scope === 'personal') await page.screenshot({ path: screenshot });
      await row.getByRole('button', { name: 'Disconnect', exact: true }).click();
      const revoked = page.waitForResponse(result => new URL(result.url()).pathname === `/api/v1/providers/${connection.id}` && result.request().method() === 'POST');
      await row.getByRole('button', { name: 'Disconnect', exact: true }).click();
      assert.equal((await revoked).status(), 200);
      await row.waitFor({ state: 'detached' });
      assert.equal((await providers()).some(item => item.id === connection.id), false);
      checks.push(`real OpenShell ${scope} provider connected and disconnected`);
    }
  }
  assert.deepEqual(errors, []);
  console.log(JSON.stringify({
    ok: true,
    checks,
    gatewayLifecycle: gateway ? 'real Studio-to-OpenShell create and revoke succeeded' : 'not exercised; set STUDIO_PROVIDER_GATEWAY=1 with a disposable gateway',
    instanceLifecycle: gateway && library.canManageInstance ? 'exercised' : 'not exercised; requires an installation administrator fixture',
    providerInference: 'not exercised; synthetic credentials never authorize a model call',
  }));
} finally {
  try { await disconnectRemaining(); }
  finally { await context.close(); await browser.close(); }
}
