import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import refusals from '../src/model-refusals.json' with { type: 'json' };

const server = await createServer({ cacheDir: process.env.VITE_CACHE_DIR, root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage();
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(body) });
const installationDefault = { provider: 'vertex', modelId: 'gemini-4-argon', source: 'installation' };
const noReasoning = { supported: [], default: null, adjustable: false };
const jev = { id: 'jev-1.14.0', name: 'Jev 1.14', libraryId: 'openrouter' };
const platform = { id: 'platform', libraryId: 'hamster-platform', name: 'Hamster (platform)', scope: 'platform', state: 'active', selected: true, usable: true, billed: true };
const complete = { defaults: [], connections: [], unusable: [], canManageInstance: false, installationDefault,
  reasoning: [], reasoningOptions: { personal: noReasoning, instance: noReasoning },
  decisions: { platformConnectionId: 'platform', models: [jev], connections: [platform] } };
const reasoningWrites = [];
const connection = { id: 'mine', libraryId: 'openrouter', name: 'OpenRouter', scope: 'personal', state: 'active', selected: true, usable: true };
let settings = complete;
const writes = [];
let saveFailure = '';
let settingsFailure = 0;
let catalogModels = [{ id: 'particle-ai/particle-1', name: 'Particle' }];
await page.route('**/api/**', route => reply(route, []));
// Scope navigation opens Connections before Models, using the same provider contracts.
await page.route('**/api/v1/provider-library', route => reply(route, { providers: [], canManageInstance: settings.canManageInstance }));
await page.route('**/api/v1/providers', route => reply(route, { connections: [], canManageInstance: settings.canManageInstance }));
const catalogRequests = [];
await page.route('**/api/v1/models/settings', route => {
  if (route.request().method() === 'POST') {
    if (saveFailure) return route.fulfill({ status: 409, contentType: 'application/json', body: JSON.stringify({ error: saveFailure }) });
    const input = route.request().postDataJSON();
    writes.push(input);
    settings = { ...settings, defaults: [
      ...settings.defaults.filter(item => item.scope !== input.scope || item.role !== input.role),
      ...(input.connectionId ? [input] : []),
    ] };
    return reply(route, { saved: true });
  }
  if (settingsFailure) return route.fulfill({ status: settingsFailure, contentType: 'application/json', body: JSON.stringify({ error: 'Model settings could not be loaded. Try again.' }) });
  return reply(route, settings);
});
await page.route('**/api/v1/models/reasoning', route => {
  const input = route.request().postDataJSON();
  reasoningWrites.push(input);
  settings = { ...settings, reasoning: [
    ...settings.reasoning.filter(item => item.scope !== input.scope),
    ...(input.effort ? [input] : []),
  ] };
  return reply(route, { saved: true });
});
await page.route('**/api/v1/models/catalog?*', route => {
  catalogRequests.push(new URL(route.request().url()).searchParams.get('connectionId'));
  return reply(route, { models: catalogModels });
});
await page.route('**/auth/session', route => reply(route, {
  user: { id: 'user-1', name: 'Local test' }, csrfToken: 'fixture',
  organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: false }],
  projects: [], canManageInstance: false,
}));

try {
  {
    const modelRead = Promise.withResolvers();
    const newAdmin = route => reply(route, {
      user: { id: 'new-admin', name: 'Local test' }, csrfToken: 'fixture', canManageInstance: true,
      organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }], projects: [],
    });
    const firstRead = async route => {
      await modelRead.promise;
      await reply(route, { ...complete, canManageInstance: true, installationDefault: null });
    };
    await page.route('**/auth/session', newAdmin);
    await page.route('**/api/v1/models/settings', firstRead);
    await page.goto(server.resolvedUrls.local[0]);
    try {
      await page.getByRole('status').filter({ hasText: 'Loading setup…' }).waitFor({ state: 'attached' });
      assert.equal(await page.getByRole('textbox', { name: 'Name', exact: true }).count(), 0);
    } finally { modelRead.resolve(); }
    await page.getByRole('heading', { name: 'Choose Chief’s model' }).waitFor();
    await page.unroute('**/api/v1/models/settings', firstRead);

    const heldRead = Promise.withResolvers();
    const lateAnswer = Promise.withResolvers();
    const holdRead = async route => {
      heldRead.resolve();
      await lateAnswer.promise;
      await reply(route, { ...complete, canManageInstance: true, installationDefault: null });
    };
    await page.route('**/api/v1/models/settings', holdRead);
    await page.clock.install({ time: new Date('2026-01-01T00:00:00Z') });
    await page.clock.pauseAt(new Date('2026-01-01T00:01:00Z'));
    await page.reload();
    await heldRead.promise;
    const name = page.getByRole('textbox', { name: 'Name', exact: true });
    await page.clock.fastForward(14_999);
    assert.equal(await name.count(), 0);
    const aborted = page.waitForEvent('requestfailed', request => request.url().endsWith('/api/v1/models/settings'));
    await page.clock.fastForward(1);
    // The project form loads lazily. Let React finish revealing it after the deadline.
    await page.clock.resume();
    await name.fill('Fieldwork');
    lateAnswer.resolve();
    await aborted;
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    assert.equal(await name.inputValue(), 'Fieldwork');
    assert.equal(await page.getByRole('heading', { name: 'Choose Chief’s model' }).count(), 0);
    await page.unroute('**/api/v1/models/settings', holdRead);
    await page.unroute('**/auth/session', newAdmin);
  }
  const modelScope = async scope => {
    const dialog = page.getByRole('dialog', { name: 'Settings', exact: true });
    const group = dialog.getByRole('region', { name: scope === 'instance' ? 'Instance settings' : 'Personal', exact: true });
    await group.getByRole('button', { name: 'Inference', exact: true }).click();
    await page.waitForURL(`**#settings/${scope}-inference`);
    await dialog.getByRole('tab', { name: 'Models', exact: true }).click();
    await dialog.getByRole('region', { name: 'Default model', exact: true }).waitFor();
  };
  const open = async () => {
    await page.goto(`${server.resolvedUrls.local[0]}#settings/models`);
    await page.reload();
  };
  for (const field of ['defaults', 'connections', 'unusable', 'canManageInstance', 'installationDefault', 'reasoning', 'reasoningOptions', 'decisions']) {
    settings = Object.fromEntries(Object.entries(complete).filter(([key]) => key !== field));
    await open();
    const dialog = page.getByRole('dialog', { name: 'Settings', exact: true });
    await dialog.getByRole('alert').getByText('Model settings are unavailable. Refresh the page, or ask an administrator to check the installation.').waitFor();
    await dialog.getByRole('button', { name: 'Appearance', exact: true }).click();
    await dialog.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
    await dialog.getByRole('button', { name: 'Close settings', exact: true }).click();
    await page.getByRole('heading', { name: 'No projects available', exact: true }).waitFor();
  }
  for (const eligibility of [
    { usable: undefined },
    ...[null, 'false', 0].map(usable => ({ usable })),
    { usable: false, unusableMessage: 'Provider unavailable' },
    { usable: false, unusableReason: 'hosted_provider_transport_not_configured' },
    { usable: false, unusableReason: 0, unusableMessage: 'Provider unavailable' },
    { usable: false, unusableReason: 'hosted_provider_transport_not_configured', unusableMessage: 0 },
  ]) {
    settings = { ...complete, connections: [{ ...connection, ...eligibility }] };
    await open();
    await page.getByRole('dialog', { name: 'Settings', exact: true }).getByRole('alert')
      .getByText('Model settings are unavailable. Refresh the page, or ask an administrator to check the installation.').waitFor();
  }
  settings = complete;
  await open();
  const dialog = page.getByRole('dialog', { name: 'Settings', exact: true });
  const defaultModel = dialog.getByRole('region', { name: 'Default model', exact: true });
  const provider = defaultModel.getByRole('combobox', { name: 'Default provider', exact: true });
  await provider.filter({ hasText: 'Use instance default · Vertex AI' }).waitFor();
  await defaultModel.getByText('gemini-4-argon', { exact: true }).waitFor();
  await defaultModel.getByText('Inherited from installation configuration', { exact: true }).waitFor();
  assert.equal(await dialog.getByRole('alert').count(), 0);

  settingsFailure = 503;
  await open();
  await dialog.getByRole('alert').getByText('Model settings could not be loaded. Try again.', { exact: true }).waitFor();
  settingsFailure = 0;
  await dialog.getByRole('button', { name: 'Try again', exact: true }).click();
  await defaultModel.getByText('gemini-4-argon', { exact: true }).waitFor();

  settings = { ...complete, installationDefault: null };
  await open();
  await defaultModel.getByText('Installation default unavailable', { exact: true }).waitFor();

  const personalDefault = { scope: 'personal', role: 'system', connectionId: 'mine', modelId: 'particle-ai/particle-1' };
  settings = { ...complete, connections: [connection], defaults: [personalDefault] };
  await open();
  await provider.filter({ hasText: 'OpenRouter' }).waitFor();
  await defaultModel.getByRole('combobox', { name: 'Default model', exact: true }).filter({ hasText: 'Particle' }).waitFor();
  assert.equal(await defaultModel.getByText('Source', { exact: true }).count(), 0);
  const discovery = dialog.getByRole('region', { name: 'Discovery model', exact: true });
  await discovery.getByText('particle-ai/particle-1', { exact: true }).waitFor();
  await discovery.getByText('Inherited from personal', { exact: true }).waitFor();
  // The installation default takes no reasoning level, so Discovery says how to get one.
  await discovery.getByText('Choose a provider and model above to set how much the model reasons.', { exact: true }).waitFor();

  // Discovery offers the levels its model advertises, and saves the one the person picks.
  const particle = { supported: ['low', 'medium', 'high', 'xhigh', 'max'], default: 'high', adjustable: true };
  settings = { ...settings, reasoningOptions: { personal: particle, instance: noReasoning } };
  await open();
  const reasoning = discovery.getByRole('combobox', { name: 'Discovery reasoning', exact: true });
  await reasoning.filter({ hasText: 'Model default · High' }).waitFor();
  assert.equal(await defaultModel.getByRole('combobox', { name: 'Default reasoning', exact: true }).count(), 0, 'only Discovery has a reasoning level');
  await reasoning.click();
  await page.getByRole('option', { name: 'Max', exact: true }).waitFor();
  assert.deepEqual(await page.getByRole('option').allTextContents(), ['Model default · High', 'Low', 'Medium', 'High', 'Extra', 'Max']);
  await page.getByRole('option', { name: 'Low', exact: true }).click();
  await reasoning.filter({ hasText: 'Low' }).waitFor();
  assert.deepEqual(reasoningWrites, [{ scope: 'personal', role: 'discovery', effort: 'low' }]);
  // A level saved for an earlier model shows that this model does not offer it.
  settings = { ...settings, reasoning: [{ scope: 'personal', role: 'discovery', effort: 'minimal' }] };
  await open();
  await reasoning.filter({ hasText: 'Minimal · not offered by this model' }).waitFor();
  await reasoning.click();
  await page.getByRole('option', { name: 'Model default · High', exact: true }).click();
  await reasoning.filter({ hasText: 'Model default · High' }).waitFor();
  assert.deepEqual(reasoningWrites.at(-1), { scope: 'personal', role: 'discovery', effort: null });
  settings = { ...settings, reasoning: [], reasoningOptions: { personal: { supported: [], default: null, adjustable: true }, instance: noReasoning } };
  await open();
  await discovery.getByText('This model does not offer reasoning levels.', { exact: true }).waitFor();
  settings = { ...complete, connections: [connection], defaults: [personalDefault] };
  await open();

  await modelScope('instance');
  await provider.filter({ hasText: 'Use installation default · Vertex AI' }).waitFor();
  await defaultModel.getByText('gemini-4-argon', { exact: true }).waitFor();
  assert.equal(await defaultModel.getByText('particle-ai/particle-1', { exact: true }).count(), 0);

  await modelScope('personal');
  // A failed save shows at the page, not as a toast, and puts the saved choice back.
  saveFailure = 'Reload the changed model default.';
  await provider.click();
  await page.getByRole('option', { name: 'Use instance default · Vertex AI', exact: true }).click();
  await dialog.getByRole('alert').getByText('Reload the changed model default.', { exact: true }).waitFor();
  await provider.filter({ hasText: 'OpenRouter' }).waitFor();
  assert.equal(await page.locator('li[data-sonner-toast]').count(), 0, 'a failed save is not toasted');
  assert.deepEqual(writes, []);
  saveFailure = '';
  await provider.click();
  await page.getByRole('option', { name: 'Use instance default · Vertex AI', exact: true }).click();
  await defaultModel.getByText('gemini-4-argon', { exact: true }).waitFor();
  await defaultModel.getByText('Inherited from installation configuration', { exact: true }).waitFor();
  assert.deepEqual(writes, [{ scope: 'personal', role: 'system', connectionId: null, modelId: null }]);

  const claude = { name: 'Claude', scope: 'personal', category: 'Subscription' };
  settings = { ...complete, unusable: [claude], installationDefault: null };
  await open();
  await dialog.getByText('No API-key providers connected', { exact: true }).waitFor();
  settings = { ...complete, unusable: [claude], connections: [{ ...connection, id: 'shared', scope: 'instance' }],
    defaults: [{ ...personalDefault, scope: 'instance', connectionId: 'shared' }] };
  await open();
  await defaultModel.getByText('particle-ai/particle-1', { exact: true }).waitFor();
  await defaultModel.getByText('Inherited from instance', { exact: true }).waitFor();
  assert.equal(await dialog.getByText('No API-key providers connected', { exact: true }).count(), 0, 'a personal Claude subscription does not trigger a warning when instance OpenRouter is usable');
  assert.equal(await dialog.getByText('Using organization default models', { exact: true }).count(), 0, 'a personal Claude subscription does not trigger a notice when instance OpenRouter is usable');
  assert.equal(await dialog.getByText('Model providers unavailable', { exact: true }).count(), 0, 'a personal Claude subscription does not trigger a warning when instance OpenRouter is usable');

  const transportMessage = refusals.sentences.hosted_provider_transport_not_configured;
  const unavailableConnection = { ...connection, usable: false, unusableReason: 'hosted_provider_transport_not_configured', unusableMessage: transportMessage };
  settings = { ...complete, connections: [unavailableConnection] };
  await open();
  await defaultModel.getByText('gemini-4-argon', { exact: true }).waitFor();
  assert.equal(await dialog.getByText(transportMessage, { exact: true }).count(), 0, 'an unused connection does not make the installation default unavailable');
  await provider.click();
  assert.equal(await page.getByRole('option', { name: 'OpenRouter — Unavailable', exact: true }).getAttribute('aria-disabled'), 'true');
  await page.keyboard.press('Escape');
  const catalogCount = catalogRequests.length;
  const writeCount = writes.length;
  settings = { ...settings, defaults: [personalDefault] };
  await open();
  await defaultModel.getByRole('status').getByText(transportMessage, { exact: true }).waitFor();
  assert.ok(await defaultModel.getByRole('textbox', { name: 'Default model ID', exact: true }).isDisabled());
  await discovery.getByRole('status').getByText(transportMessage, { exact: true }).waitFor();
  assert.equal(catalogRequests.length, catalogCount, 'unusable saved defaults must not load the catalog');
  assert.equal(writes.length, writeCount, 'unusable saved defaults must not be silently rewritten');
  await provider.click();
  await page.getByRole('option', { name: 'Use instance default · Vertex AI', exact: true }).click();
  await defaultModel.getByText('gemini-4-argon', { exact: true }).waitFor();
  assert.equal(writes.at(-1).connectionId, null, 'an unusable saved default can still be cleared');

  const unsupportedMessage = "This installation's hosted model transport does not support the selected provider yet.";
  settings = { ...complete, connections: [{ ...unavailableConnection, unusableReason: 'provider_not_supported_on_hosted_transport', unusableMessage: unsupportedMessage }], defaults: [personalDefault] };
  await open();
  await defaultModel.getByRole('status').getByText(unsupportedMessage, { exact: true }).waitFor();
  assert.ok(await defaultModel.getByRole('textbox', { name: 'Default model ID', exact: true }).isDisabled());
  const unsupportedCodex = { ...unavailableConnection, id: 'unused-codex', libraryId: 'codex', name: 'Codex', unusableReason: 'provider_not_supported_on_hosted_transport', unusableMessage: unsupportedMessage };
  settings = { ...complete, connections: [connection, unsupportedCodex], defaults: [personalDefault] };
  const writesBeforeUnused = writes.length;
  await open();
  await defaultModel.getByRole('combobox', { name: 'Default model', exact: true }).filter({ hasText: 'Particle' }).waitFor();
  await discovery.getByText('Inherited from personal', { exact: true }).waitFor();
  assert.equal(await dialog.getByText('Model providers unavailable', { exact: true }).count(), 0, 'a coding provider does not create a page-wide warning about usable model choices');
  assert.equal(await dialog.getByText(unsupportedMessage, { exact: true }).count(), 0);
  assert.equal(writes.length, writesBeforeUnused, 'opening settings preserves the saved model choices');
  await provider.click();
  assert.equal(await page.getByRole('option', { name: 'Codex — Unavailable', exact: true }).getAttribute('aria-disabled'), 'true', 'unsupported providers remain disabled');
  await page.keyboard.press('Escape');
  if (process.env.MODEL_SETTINGS_SHOTS) {
    for (const [theme, width] of [['light', 1440], ['dark', 1440], ['light', 390]]) {
      await page.emulateMedia({ colorScheme: theme });
      await page.setViewportSize({ width, height: 1000 });
      await page.waitForFunction(theme => document.documentElement.classList.contains('dark') === (theme === 'dark'), theme);
      await page.evaluate(async () => { await Promise.all(document.getAnimations().map(animation => animation.finished.catch(() => undefined))); });
      await dialog.screenshot({ path: `${process.env.MODEL_SETTINGS_SHOTS}/unused-codex-${theme}-${width}.png` });
    }
    await page.emulateMedia({ colorScheme: 'light' });
    await page.setViewportSize({ width: 1280, height: 720 });
  }
  settings = { ...complete, connections: [connection] };
  await open();
  await provider.click();
  await page.getByRole('option', { name: 'OpenRouter', exact: true }).click();
  await defaultModel.getByRole('combobox', { name: 'Default model', exact: true }).click();
  await page.getByRole('option', { name: 'Particle', exact: true }).click();
  assert.equal(await defaultModel.getByText('Source', { exact: true }).count(), 0);
  assert.deepEqual(writes.at(-1), { scope: 'personal', role: 'system', connectionId: 'mine', modelId: 'particle-ai/particle-1' }, 'usable connections still save model choices');
  // Providers without a catalog use an explicit submit; moving focus must not save a partial ID.
  catalogModels = [];
  settings = { ...complete, connections: [connection] };
  await open();
  await provider.click();
  await page.getByRole('option', { name: 'OpenRouter', exact: true }).click();
  const manual = defaultModel.getByRole('textbox', { name: 'Default model ID', exact: true });
  await manual.fill('example/manual-model');
  const writesBeforeManual = writes.length;
  await manual.press('Tab');
  assert.equal(writes.length, writesBeforeManual, 'blur does not save a manual model ID');
  const manualSaved = page.waitForResponse(response => response.url().endsWith('/api/v1/models/settings') && response.request().method() === 'GET');
  await defaultModel.getByRole('button', { name: 'Save', exact: true }).click();
  await manualSaved;
  assert.deepEqual(writes.at(-1), { scope: 'personal', role: 'system', connectionId: 'mine', modelId: 'example/manual-model' });
  catalogModels = [{ id: 'particle-ai/particle-1', name: 'Particle' }];
  // An admin whose only provider is a personal Codex: the instance Models view explains
  // that personal providers don't cover shared work, and names the fallback.
  const codex = { ...connection, id: 'codex', libraryId: 'codex', name: 'Codex' };
  const shots = process.env.MODEL_SETTINGS_SHOTS;
  for (const [installation, label, text] of [
    [installationDefault, 'Using the installation default', 'Team chats and other members use gemini-4-argon.'],
    [null, 'No instance model providers', 'Connect a provider with Entire instance access'],
  ]) {
    settings = { ...complete, canManageInstance: true, installationDefault: installation, connections: [codex] };
    await open();
    await modelScope('instance');
    await dialog.getByText(label, { exact: true }).waitFor();
    await dialog.getByText(text, { exact: false }).waitFor();
    assert.equal(await dialog.getByText(label === 'No instance model providers' ? 'Using the installation default' : 'No instance model providers', { exact: true }).count(), 0);
    if (shots) await dialog.screenshot({ path: `${shots}/instance-${installation ? 'installation' : 'none'}.png` });
    await modelScope('personal');
    assert.equal(await dialog.getByText(label, { exact: true }).count(), 0, 'personal Models has no instance notice');
    if (shots) await dialog.screenshot({ path: `${shots}/personal-${installation ? 'installation' : 'none'}.png` });
  }
  // Members who can't manage the instance get no admin notice.
  settings = { ...complete, installationDefault: null, connections: [codex] };
  await open();
  await modelScope('instance');
  await dialog.getByText('Only an instance administrator can change these defaults.', { exact: true }).waitFor();
  assert.equal(await dialog.getByText('No instance model providers', { exact: true }).count(), 0);

  // Built-in coding: one choice for the instance. It follows Default, never Discovery.
  const shared = { ...connection, id: 'shared', name: 'Team OpenRouter', scope: 'instance' };
  const shares = (role, modelId) => ({ scope: 'instance', role, connectionId: 'shared', modelId });
  catalogModels = [{ id: 'particle-ai/particle-1', name: 'Particle' }, { id: 'vendor/chief', name: 'Chief only' }, { id: 'vendor/coder', name: 'Coder' }];
  settings = { ...complete, canManageInstance: true, connections: [shared],
    defaults: [shares('system', 'particle-ai/particle-1'), shares('discovery', 'vendor/chief')] };
  await open();
  assert.equal(await dialog.getByRole('region', { name: 'Built-in coding model', exact: true }).count(), 0, 'Personal has no Built-in coding');
  await modelScope('instance');
  const builtIn = dialog.getByRole('region', { name: 'Built-in coding model', exact: true });
  await builtIn.getByText('particle-ai/particle-1', { exact: true }).waitFor();
  assert.equal(await builtIn.getByText('vendor/chief', { exact: true }).count(), 0, 'built-in coding never follows Discovery');
  await builtIn.scrollIntoViewIfNeeded();
  if (shots) await dialog.screenshot({ path: `${shots}/built-in-coding-default.png` });
  await builtIn.getByRole('combobox', { name: 'Built-in coding provider', exact: true }).click();
  await page.getByRole('option', { name: 'Team OpenRouter', exact: true }).click();
  await builtIn.getByRole('combobox', { name: 'Built-in coding model', exact: true }).click();
  const codingSaved = page.waitForResponse(response => response.url().endsWith('/api/v1/models/settings') && response.request().method() === 'GET');
  await page.getByRole('option', { name: 'Coder', exact: true }).click();
  await codingSaved;
  await builtIn.getByRole('combobox', { name: 'Built-in coding model', exact: true }).filter({ hasText: 'Coder' }).waitFor();
  assert.deepEqual(writes.at(-1), { scope: 'instance', role: 'coding', connectionId: 'shared', modelId: 'vendor/coder' });
  if (shots) await dialog.screenshot({ path: `${shots}/built-in-coding-own.png` });
  // The server's reason shows here before a job starts, on the instance page only.
  const problem = 'The model `vendor/coder` cannot call tools, so it cannot write code. Choose another model.';
  settings = { ...settings, codingProblem: problem };
  await open();
  assert.equal(await dialog.getByText(problem, { exact: true }).count(), 0, 'Personal does not show it');
  await modelScope('instance');
  await builtIn.getByText('Built-in coding cannot start', { exact: true }).waitFor();
  await builtIn.getByText(problem, { exact: true }).waitFor();
  await builtIn.scrollIntoViewIfNeeded();
  if (shots) await dialog.screenshot({ path: `${shots}/built-in-coding-problem.png` });
  catalogModels = [{ id: 'particle-ai/particle-1', name: 'Particle' }];

  // Decisions: instance-wide, so only Instance Models shows it; nothing chosen is Automatic.
  const team = { ...connection, id: 'team', name: 'Team OpenRouter', scope: 'instance' };
  settings = { ...complete, canManageInstance: true, connections: [team],
    decisions: { ...complete.decisions, connections: [platform, team] } };
  await open();
  assert.equal(await dialog.getByRole('region', { name: 'Decisions model', exact: true }).count(), 0, 'Personal has no Decisions');
  await modelScope('instance');
  const decisions = dialog.getByRole('region', { name: 'Decisions model', exact: true });
  await decisions.getByRole('combobox', { name: 'Decisions provider', exact: true }).filter({ hasText: 'Automatic' }).waitFor();
  await decisions.getByText('Jev 1.14 · jev-1.14.0', { exact: true }).waitFor();
  if (shots) await dialog.screenshot({ path: `${shots}/decisions-default.png` });
  await decisions.getByRole('combobox', { name: 'Decisions provider', exact: true }).click();
  await page.getByRole('option', { name: 'Team OpenRouter', exact: true }).waitFor();
  assert.deepEqual(await page.getByRole('option').allTextContents(), ['Automatic', 'Hamster (platform)', 'Team OpenRouter']);
  await page.getByRole('option', { name: 'Hamster (platform)', exact: true }).click();
  await decisions.getByText('The model broker’s own OpenRouter key.', { exact: false }).waitFor();
  assert.deepEqual(writes.at(-1), { scope: 'instance', role: 'decisions', connectionId: 'platform', modelId: 'jev-1.14.0' });
  if (shots) await dialog.screenshot({ path: `${shots}/decisions-platform.png` });
  await decisions.getByRole('combobox', { name: 'Decisions provider', exact: true }).click();
  await page.getByRole('option', { name: 'Team OpenRouter', exact: true }).click();
  await decisions.getByText('Your OpenRouter key. You pay OpenRouter.', { exact: false }).waitFor();
  assert.deepEqual(writes.at(-1), { scope: 'instance', role: 'decisions', connectionId: 'team', modelId: 'jev-1.14.0' });
  if (shots) await dialog.screenshot({ path: `${shots}/decisions-own-key.png` });
  await decisions.getByRole('combobox', { name: 'Decisions provider', exact: true }).click();
  await page.getByRole('option', { name: 'Automatic', exact: true }).click();
  await decisions.getByRole('combobox', { name: 'Decisions provider', exact: true }).filter({ hasText: 'Automatic' }).waitFor();
  assert.deepEqual(writes.at(-1), { scope: 'instance', role: 'decisions', connectionId: null, modelId: null });
  await modelScope('personal');

  settings = { ...complete, connections: [{ ...connection, id: 'shared', scope: 'instance' }],
    defaults: [{ ...personalDefault, scope: 'instance', connectionId: 'shared' }] };
  await open();
  await defaultModel.getByText('particle-ai/particle-1', { exact: true }).waitFor();
  await page.setViewportSize({ width: 390, height: 844 });
  assert.ok(await dialog.evaluate(element => element.scrollWidth <= element.clientWidth), 'Model settings should fit the narrow dialog');
  assert.deepEqual(errors, []);
  console.log('model settings fallback, source, personal precedence, and dialog recovery checks passed');
} finally {
  await browser.close();
  await server.close();
}
