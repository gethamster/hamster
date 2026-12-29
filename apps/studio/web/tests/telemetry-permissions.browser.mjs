import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const reply = (route, json, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(json) });
const credential = { id: 'credential-1', name: 'web', scope: 'product', environment: 'development' };
const endpoints = { endpoint: 'https://otel.example.test', grpc_endpoint: 'https://otel-grpc.example.test', envLines: [
  'OTEL_EXPORTER_OTLP_ENDPOINT=https://otel.example.test',
  'OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf',
  'OTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer%20<your token>',
  'OTEL_SERVICE_NAME=<your app>',
] };

// What the server lets each person do: any project member reads the credentials; only manage_access adds or revokes one.
async function open(canManageAccess, items, binding = { backendProjectId: 'backend-1', telemetryConfigured: true }, incidents = {}, list = {}, keys = [], others = [], link = '') {
  const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
  page.setDefaultTimeout(10000);
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.route('**/auth/session', route => reply(route, {
    user: { id: 'user-1', name: 'Member' }, csrfToken: 'fixture', organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: false }],
    projects: [{ id: 'project-1', orgId: 'org-1', name: 'First project', ...binding, canManageAccess }, ...others],
  }));
  await page.route('**/api/**', route => reply(route, []));
  await page.route('**/api/v1/organizations/org-1/projects/project-1/telemetry**', route => reply(route, { items, ...endpoints, ...list }));
  await page.route('**/telemetry/keys', route => keys ? reply(route, { items: keys }) : reply(route, { error: 'Fixture keys failure' }, 409));
  await page.route('**/telemetry/handoff', route => reply(route, { on: false, canManage: canManageAccess }));
  await page.route('**/telemetry/incident-destinations*', route => reply(route, { notifyAdmins: true, notifyAdders: true, channel: null, channelStopped: false, canManage: canManageAccess, slackConnected: false, channels: [], channelsError: null, ...incidents }));
  await page.goto(`${server.resolvedUrls.local[0]}tests/project-variables.html${link}`);
  await page.getByRole('button', { name: 'Telemetry', exact: true }).click();
  return { page, errors, telemetry: page.getByRole('region', { name: 'Telemetry', exact: true }) };
}
try {
  for (const [who, canManageAccess] of [['A member who manages access', true], ['A member who does not', false]]) {
    const listed = await open(canManageAccess, [credential]);
    await listed.telemetry.getByText('web', { exact: true }).waitFor();
    assert.equal(await listed.telemetry.getByRole('button', { name: 'Add application', exact: true }).count(), canManageAccess ? 1 : 0, `${who}: Add application`);
    assert.equal(await listed.telemetry.getByRole('button', { name: 'Revoke web', exact: true }).count(), canManageAccess ? 1 : 0, `${who}: Revoke`);
    const filter = listed.telemetry.locator('header').getByRole('combobox', { name: 'Environment', exact: true });
    await filter.waitFor();
    const protocol = listed.telemetry.getByRole('combobox', { name: 'Protocol', exact: true });
    const setup = listed.telemetry.getByRole('button', { name: 'Endpoint and protocol', exact: true });
    assert.equal(await protocol.isVisible(), false, 'Existing applications start with setup details collapsed');
    await setup.click();
    await listed.telemetry.getByText(endpoints.endpoint, { exact: true }).waitFor();
    await listed.telemetry.getByText('OTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer%20<your token>', { exact: false }).waitFor();
    const inset = await protocol.evaluate(element => element.closest('[data-slot=settings-row], .settings-field').getBoundingClientRect().right - element.getBoundingClientRect().right);
    assert.ok(Math.abs(inset - 16) < 1, `Protocol ends at the card inset: ${inset}`);
    await listed.page.setViewportSize({ width: 390, height: 1000 });
    assert.equal(await listed.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    await filter.waitFor();
    assert.deepEqual(listed.errors, []);
    await listed.page.close();
    const empty = await open(canManageAccess, []);
    await empty.telemetry.getByText('Nothing has sent telemetry yet', { exact: true }).waitFor();
    await empty.telemetry.getByRole('combobox', { name: 'Protocol', exact: true }).waitFor();
    assert.equal(await empty.telemetry.getByRole('button', { name: 'Add application', exact: true }).count(), canManageAccess ? 1 : 0, `${who}: Add application when nothing is listed`);
    assert.deepEqual(empty.errors, []);
    await empty.page.close();
  }
  // A link from Chief's answer opens the form with the application it names, for a person who may add it.
  for (const canManageAccess of [true, false]) {
    const asked = await open(canManageAccess, [credential], undefined, {}, {}, [], [], '#settings/projects/project-1/telemetry?add=web-worker&environment=production');
    await asked.telemetry.getByText('web', { exact: true }).waitFor();
    const name = asked.telemetry.getByLabel('Application name');
    if (canManageAccess) {
      assert.equal(await name.inputValue(), 'web-worker');
      assert.equal(await asked.telemetry.getByRole('textbox', { name: /^Environment/ }).inputValue(), 'production');
      await asked.telemetry.locator('form').getByRole('button', { name: 'Cancel', exact: true }).click();
    }
    assert.equal(await name.count(), 0);
    assert.deepEqual(asked.errors, []);
    await asked.page.close();
  }
  // A hosted project has no repository connection; the instance's Signals still serves it.
  const unconnected = await open(true, [], { backendProjectId: null, telemetryConfigured: true });
  await unconnected.telemetry.getByText('Nothing has sent telemetry yet', { exact: true }).waitFor();
  assert.equal(await unconnected.telemetry.getByRole('button', { name: 'Add application', exact: true }).count(), 1, 'A project with no repository adds an application');
  assert.deepEqual(unconnected.errors, []);
  await unconnected.page.close();
  const revokedRow = { ...credential, id: 'credential-2', name: 'old-web', revoked_at: '2026-12-01T00:00:00Z' };
  const split = await open(true, [credential, revokedRow]);
  await split.telemetry.getByText('web', { exact: true }).waitFor();
  assert.equal(await split.telemetry.getByText('old-web', { exact: true }).count(), 0, 'A revoked application is not in the main list');
  await split.telemetry.getByRole('button', { name: 'Revoked (1)', exact: true }).click();
  await split.telemetry.getByText('old-web', { exact: true }).waitFor();
  await split.telemetry.getByText('development · Revoked', { exact: true }).waitFor();
  assert.equal(await split.telemetry.getByRole('button', { name: /^Revoke / }).count(), 1, 'Only the active application can be revoked');
  assert.deepEqual(split.errors, []);
  await split.page.close();
  // Signals can keep a revoked application or drop it at once; the focus stays in Telemetry either way.
  for (const kept of [true, false]) {
    const revoking = await open(true, [credential]);
    const { page, telemetry } = revoking;
    await telemetry.getByRole('button', { name: 'Revoke web', exact: true }).press('Enter');
    await page.route('**/telemetry/credential-1/revoke', route => reply(route, {}));
    await page.route('**/telemetry?view=credentials', route => reply(route, { items: kept ? [{ ...credential, revoked_at: '2026-12-01T00:00:00Z' }] : [], ...endpoints }));
    const settled = page.waitForResponse('**/telemetry?view=credentials');
    await telemetry.getByRole('region', { name: 'Revoke web', exact: true }).getByRole('button', { name: 'Revoke', exact: true }).press('Enter');
    await settled;
    await telemetry.getByText('web revoked.', { exact: true }).waitFor();
    await telemetry.getByRole('button', { name: 'Revoked (1)', exact: true }).waitFor({ state: kept ? 'visible' : 'detached' });
    assert.equal(await page.evaluate(() => document.activeElement?.getAttribute('aria-label')), 'Telemetry', `Focus after revoke, row ${kept ? 'kept' : 'dropped'}`);
    assert.deepEqual(revoking.errors, []);
    await page.close();
  }
  // The first answer to Create was lost, so the second one has no token. The list alone says if the application is still active.
  for (const active of [false, true]) {
    const { page, telemetry, errors } = await open(true, []);
    const hold = Promise.withResolvers();
    await telemetry.getByRole('button', { name: 'Add application', exact: true }).click();
    await telemetry.getByLabel('Application name', { exact: true }).fill('web');
    await page.route('**/api/v1/organizations/org-1/projects/project-1/telemetry**', async route => {
      if (route.request().method() === 'POST') return reply(route, { id: credential.id });
      await hold.promise;
      return reply(route, { items: active ? [credential] : [], ...endpoints });
    });
    await telemetry.getByRole('button', { name: 'Create credential', exact: true }).click();
    await telemetry.getByRole('alert').filter({ hasText: 'This credential was already created.' }).waitFor();
    assert.equal(await telemetry.getByText('web', { exact: true }).count(), 0, 'A repeated create adds no row of its own');
    const reloaded = page.waitForResponse('**/telemetry?view=credentials');
    hold.resolve();
    await reloaded;
    if (active) await telemetry.getByText('web', { exact: true }).waitFor();
    else await telemetry.getByText('Nothing has sent telemetry yet', { exact: true }).waitFor();
    assert.deepEqual(errors, []);
    await page.close();
  }
  // Signals skips a service whose name breaks its rule, so the form refuses that name before any request.
  const naming = await open(true, []);
  await naming.telemetry.getByRole('button', { name: 'Add application', exact: true }).click();
  const applicationName = naming.telemetry.getByLabel('Application name', { exact: true });
  let creates = 0;
  await naming.page.route('**/api/v1/organizations/org-1/projects/project-1/telemetry', route => {
    if (route.request().method() === 'POST') creates++;
    return route.fallback();
  });
  for (const [value, works] of [['Checkout API', false], ['-api', false], ['checkout-api', true], ['a.b_c:d-e', true]]) {
    await applicationName.fill(value);
    assert.equal(await applicationName.evaluate(element => element.checkValidity()), works, `Application name ${value}`);
  }
  const environmentName = naming.telemetry.getByRole('textbox', { name: /^Environment/ });
  for (const [value, works] of [['pre prod', false], ['pre-prod', true]]) {
    await environmentName.fill(value);
    assert.equal(await environmentName.evaluate(element => element.checkValidity()), works, `Environment ${value}`);
  }
  await applicationName.fill('Checkout API');
  await naming.telemetry.getByRole('button', { name: 'Create credential', exact: true }).click();
  assert.equal(creates, 0, 'A refused name sends nothing');
  assert.equal(await applicationName.getAttribute('title'), 'Start with a letter or number. After that, use letters, numbers, dots, dashes, colons and underscores, with no spaces.');
  assert.deepEqual(naming.errors, []);
  await naming.page.close();
  const onlyRevoked = await open(true, [revokedRow]);
  await onlyRevoked.telemetry.getByText('No active applications', { exact: true }).waitFor();
  assert.equal(await onlyRevoked.telemetry.getByText('Nothing has sent telemetry yet', { exact: true }).count(), 0, 'A revoked application can have sent telemetry');
  assert.equal(await onlyRevoked.telemetry.getByRole('button', { name: 'Revoked (1)', exact: true }).getAttribute('aria-expanded'), 'false');
  assert.deepEqual(onlyRevoked.errors, []);
  await onlyRevoked.page.close();
  console.log('PASS Telemetry keeps revoked applications in a closed group under the active ones.');

  // The installer's own applications are listed beside the ones people add, and cannot be revoked.
  const platformItems = [
    { id: 'platform-1', name: 'model-broker', scope: 'inference', environment: 'production', last_received_at: '2026-12-22T10:00:00Z' },
    { id: 'added-1', name: 'failure-alerts', scope: 'product', environment: 'production' },
  ];
  for (const [who, canManageAccess] of [['A member who manages access', true], ['A member who does not', false]]) {
    const platform = await open(canManageAccess, platformItems, undefined, {}, { addRefusal: null });
    const own = platform.telemetry.getByRole('listitem').filter({ hasText: 'model-broker' });
    await own.getByText('Used by the platform', { exact: true }).waitFor();
    await own.getByText(/Last received/).waitFor();
    assert.equal(await own.getByRole('button').count(), 0, `${who}: the platform's application has no Revoke and no Edit alerts`);
    const added = platform.telemetry.getByRole('listitem').filter({ hasText: 'failure-alerts' });
    assert.equal(await added.getByRole('button', { name: 'Revoke failure-alerts', exact: true }).count(), canManageAccess ? 1 : 0, `${who}: Revoke on an added application`);
    assert.equal(await added.getByText('Used by the platform', { exact: true }).count(), 0);
    assert.equal(await platform.telemetry.getByRole('button', { name: 'Add application', exact: true }).count(), canManageAccess ? 1 : 0, `${who}: Add application`);
    await added.getByText(/^Incident alerts:/).waitFor();
    assert.equal(await added.getByRole('button', { name: 'Edit alerts for failure-alerts', exact: true }).count(), canManageAccess ? 1 : 0, `${who}: Edit alerts`);
    assert.equal(await own.getByText(/^Incident alerts:/).count(), 0, `${who}: only an added application's incidents notify people`);
    if (canManageAccess && process.env.PLATFORM_SOURCE_SCREENSHOT) await platform.page.screenshot({ path: process.env.PLATFORM_SOURCE_SCREENSHOT });
    assert.deepEqual(platform.errors, []);
    await platform.page.close();
    const reason = 'This project\'s telemetry is kept in a separate Signals, which your app cannot reach. Add the application in another project.';
    const otherProject = { orgId: 'org-1', backendProjectId: 'backend-2', telemetryConfigured: true };
    const refused = await open(canManageAccess, platformItems.slice(0, 1), undefined, {}, { addRefusal: reason }, [], [
      { ...otherProject, id: 'project-2', name: 'Read only', canManageAccess: false },
      { ...otherProject, id: 'project-3', name: 'Checkout', canManageAccess },
    ]);
    await refused.telemetry.getByText('model-broker', { exact: true }).waitFor();
    assert.equal(await refused.telemetry.getByRole('button', { name: 'Add application', exact: true }).count(), 0, `${who}: no Add application when the server refuses it`);
    assert.equal(await refused.telemetry.getByText(reason).count(), canManageAccess ? 1 : 0, `${who}: the reason`);
    const elsewhere = refused.telemetry.getByRole('link', { name: 'Open Telemetry in Checkout', exact: true });
    assert.equal(await elsewhere.count(), canManageAccess ? 1 : 0, `${who}: a link to a project that takes one`);
    if (canManageAccess) assert.equal(await elsewhere.getAttribute('href'), '#settings/projects/project-3/telemetry');
    if (canManageAccess && process.env.PLATFORM_REFUSED_SCREENSHOT) await refused.page.screenshot({ path: process.env.PLATFORM_REFUSED_SCREENSHOT });
    if (canManageAccess) {
      await elsewhere.click();
      await refused.page.waitForURL(/#settings\/projects\/project-3\/telemetry$/);
    }
    assert.deepEqual(refused.errors, []);
    await refused.page.close();
  }
  console.log('PASS Telemetry marks applications the platform uses, revokes only the added ones, and says why none can be added.');
  // The app still uses the token that was replaced: the server's own rule says it stopped, so it is not "waiting for the first" batch.
  const shop = { ...credential, id: 'credential-5', name: 'shop', environment: 'production' };
  const replaced = await open(true, [shop, { ...shop, id: 'credential-6', name: 'new-shop' }, { ...shop, id: 'credential-7', revoked_at: '2026-12-23T14:30:00Z', last_received_at: '2026-12-23T14:00:00Z' }], undefined, {}, {
    applications: [{ name: 'shop', environment: 'production', state: 'stopped', lastReceivedAt: '2026-12-23T14:00:00Z' }, { name: 'new-shop', environment: 'production', state: 'never_sent', lastReceivedAt: null }],
  });
  await replaced.telemetry.getByText(/^production · Last received Dec 2[34](, 2026)?, \d+:\d\d:00\s[AP]M with another token\. Check that your app uses this one\./).waitFor();
  assert.equal(await replaced.telemetry.getByText('production · Waiting for the first telemetry batch', { exact: false }).count(), 1, 'Only the application that never sent waits for its first batch');
  assert.deepEqual(replaced.errors, []);
  await replaced.page.close();
  console.log('PASS Telemetry says when only a replaced token received data.');

  // A stored token that does not open is named, apart from one that is ready to copy, and a new one replaces it.
  const lost = { ...credential, id: 'credential-8', name: 'checkout', environment: 'production' };
  const waiting = { environment: 'production', expiresAt: '2026-12-25T00:00:00Z' };
  const unread = await open(true, [lost], undefined, {}, {}, [
    { ...waiting, id: 'setup-1', credentialId: lost.id, name: 'checkout', unreadable: true },
    { ...waiting, id: 'setup-2', credentialId: 'credential-9', name: 'api', unreadable: false, key: 'fixture-kept', headerLine: 'fixture-header' },
  ]);
  const tokens = unread.telemetry.getByLabel('Tokens to store', { exact: true });
  await tokens.getByText('Hamster cannot open this token. If you have not stored it yet, create a new one.', { exact: true }).waitFor();
  assert.equal(await tokens.getByRole('button', { name: 'I have stored it', exact: true }).count(), 2);
  assert.equal(await tokens.getByText('Copy header line', { exact: true }).count(), 1, 'Only a token that opens can be copied');
  const calls = [];
  await unread.page.route('**/api/v1/organizations/org-1/projects/project-1/telemetry**', route => {
    const request = route.request();
    if (request.method() === 'GET') return reply(route, { items: [{ ...lost, id: 'credential-10' }, { ...lost, revoked_at: '2026-12-24T00:00:00Z' }], ...endpoints });
    calls.push([new URL(request.url()).pathname.split('/telemetry')[1], request.postDataJSON()]);
    if (!request.url().endsWith('/revoke')) return reply(route, { id: 'credential-10', token: 'fixture-new' });
    return reply(route, {});
  });
  await tokens.getByRole('button', { name: 'Create a new token', exact: true }).click();
  const confirm = tokens.getByRole('region', { name: 'Create a new token for checkout', exact: true });
  await confirm.getByText('Create a new token for checkout? The old token stops working.', { exact: true }).waitFor();
  assert.deepEqual(calls, [], 'Nothing changes before the person confirms');
  await confirm.getByRole('button', { name: 'Create and end the old one', exact: true }).click();
  await unread.telemetry.getByText(/Bearer%20fixture-new/).waitFor();
  await tokens.getByText('Token for checkout (production)', { exact: true }).waitFor({ state: 'detached' });
  await tokens.getByText('Token for api (production)', { exact: true }).waitFor();
  assert.deepEqual(calls.map(([path]) => path), ['', `/${lost.id}/revoke`], 'The new token exists before the old one ends');
  assert.equal(calls[0][1].name, 'checkout');
  assert.equal(calls[0][1].environment, 'production');
  assert.equal(await unread.page.evaluate(() => document.activeElement?.getAttribute('aria-label')), 'Telemetry', 'The focus stays in Telemetry');
  assert.deepEqual(unread.errors, []);
  await unread.page.close();
  // When the old token cannot be ended, the new one still shows, and the notice stays.
  const half = await open(true, [lost], undefined, {}, {}, [{ ...waiting, id: 'setup-1', credentialId: lost.id, name: 'checkout', unreadable: true }]);
  await half.page.route('**/telemetry', route => reply(route, { id: 'credential-10', token: 'fixture-new' }));
  await half.page.route('**/telemetry/*/revoke', route => reply(route, { error: 'Fixture revoke failure' }, 409));
  await half.telemetry.getByRole('button', { name: 'Create a new token', exact: true }).click();
  await half.telemetry.getByRole('region', { name: 'Create a new token for checkout', exact: true }).getByRole('button', { name: 'Create and end the old one', exact: true }).click();
  await half.telemetry.getByText(/Bearer%20fixture-new/).waitFor();
  await half.page.getByText('Fixture revoke failure', { exact: true }).waitFor();
  await half.telemetry.getByText('Token for checkout (production)', { exact: true }).waitFor();
  assert.deepEqual(half.errors, []);
  await half.page.close();
  // A list of tokens that does not load says so.
  const unloaded = await open(true, [lost], undefined, {}, {}, null);
  await unloaded.telemetry.getByRole('alert').filter({ hasText: 'Fixture keys failure' }).waitFor();
  await unloaded.page.close();
  console.log('PASS Telemetry names a stored token that does not open and replaces it.');

  const unconfigured = await open(true, [], { backendProjectId: null, telemetryConfigured: false });
  await unconfigured.telemetry.getByText('Signals finds problems in application telemetry.', { exact: false }).waitFor();
  assert.equal(await unconfigured.telemetry.getByRole('button', { name: 'Add application', exact: true }).count(), 0, 'Without Signals there is nothing to add');
  await unconfigured.page.close();
  console.log('PASS Telemetry offers Add application and Revoke only to a member who manages access, with or without a repository.');

  const production = { ...credential, environment: 'production' };
  // Refresh asks Slack again, so a channel Hamster was just invited to is listed.
  const setting = { slackConnected: true, channels: [{ id: 'C1', name: 'ops' }] };
  const alerts = await open(true, [production, { ...production, id: 'credential-3', name: 'api' }, { ...credential, id: 'credential-4', name: 'dev' }], undefined, setting);
  const edit = alerts.telemetry.getByRole('button', { name: /^Edit alerts for / });
  await edit.first().waitFor();
  assert.equal(await edit.count(), 2, 'Only production applications offer Edit alerts');
  await edit.first().click();
  const section = alerts.telemetry.getByRole('region', { name: 'When a production incident opens', exact: true });
  const asked = alerts.page.waitForRequest('**/telemetry/incident-destinations?refresh=true');
  await section.getByRole('button', { name: 'Refresh', exact: true }).click();
  await asked;
  if (process.env.INCIDENT_ALERTS_SCREENSHOT) await alerts.page.screenshot({ path: process.env.INCIDENT_ALERTS_SCREENSHOT });
  const admins = section.getByRole('checkbox', { name: 'DM the instance admins', exact: true });
  const focused = () => alerts.page.evaluate(() => document.activeElement?.textContent);
  // One panel at a time, and Cancel drops the unsaved choice.
  await admins.click();
  await alerts.telemetry.getByRole('button', { name: 'Revoke web', exact: true }).click();
  assert.equal(await section.count(), 0, 'Revoke closes Edit alerts');
  await edit.first().click();
  assert.equal(await alerts.telemetry.getByRole('region', { name: 'Revoke web', exact: true }).count(), 0, 'Edit alerts closes Revoke');
  await admins.click();
  await section.getByRole('button', { name: 'Cancel', exact: true }).click();
  assert.equal(await focused(), 'Edit alerts', 'Cancel returns the focus');
  await edit.first().click();
  assert.equal(await admins.isChecked(), true, 'Cancel drops unsaved changes');
  // Refresh lists new channels and keeps unsaved choices; Save updates every production row.
  await alerts.page.route('**/telemetry/incident-destinations*', route => {
    const body = route.request().method() === 'PUT' ? route.request().postDataJSON() : { notifyAdmins: true, notifyAdders: true };
    return reply(route, { channelStopped: false, canManage: true, channelsError: null, ...setting, ...body, channel: body.channel ? { id: 'C1', name: 'ops' } : null });
  });
  await admins.click();
  await section.getByLabel('Channel', { exact: true }).selectOption('C1');
  await section.getByRole('button', { name: 'Refresh', exact: true }).click();
  await section.getByRole('button', { name: 'Save', exact: true }).click();
  await section.waitFor({ state: 'detached' });
  assert.equal(await alerts.telemetry.getByText('Incident alerts: adder by DM, #ops', { exact: true }).count(), 2);
  assert.equal(await focused(), 'Edit alerts', 'Save returns the focus');
  assert.deepEqual(alerts.errors, []);
  await alerts.page.close();
  // A service with its own alert route: the row and the panel say who hears about it, and a save leaves it alone.
  const routes = [{ service: 'platform-lifecycle', people: [{ id: 'user-1', name: 'Ana' }, { id: 'user-2', name: 'Bo' }], channel: true }, { service: 'platform-billing', people: [{ id: 'user-1', name: 'Ana' }], channel: false }];
  const routed = await open(true, [production], undefined, { ...setting, notifyAdmins: false, notifyAdders: false, routes });
  await routed.telemetry.getByText('Incident alerts: 2 services have their own', { exact: true }).waitFor();
  await routed.telemetry.getByRole('button', { name: 'Edit alerts for web', exact: true }).click();
  const own = routed.telemetry.getByRole('region', { name: 'When a production incident opens', exact: true });
  await own.getByText('platform-lifecycle: Ana and Bo by DM, no channel chosen', { exact: true }).waitFor();
  assert.equal(await own.getByText('Nobody is told.', { exact: false }).count(), 0, 'A route tells someone');
  await own.getByLabel('Channel', { exact: true }).selectOption('C1');
  await own.getByText('platform-lifecycle: Ana and Bo by DM, #ops', { exact: true }).waitFor();
  await own.getByText('platform-billing: Ana by DM', { exact: true }).waitFor();
  if (process.env.INCIDENT_ROUTES_SCREENSHOT) await routed.page.screenshot({ path: process.env.INCIDENT_ROUTES_SCREENSHOT });
  const saved = routed.page.waitForRequest(request => request.method() === 'PUT' && request.url().includes('/telemetry/incident-destinations'));
  await own.getByRole('button', { name: 'Save', exact: true }).click();
  assert.deepEqual((await saved).postDataJSON(), { notifyAdmins: false, notifyAdders: false, channel: 'C1' }, 'A save without routes keeps them');
  assert.deepEqual(routed.errors, []);
  await routed.page.close();
  // "No channel" would silence a service whose alerts go only there: the form names it and does not save.
  const posting = [{ service: 'platform-lifecycle', people: [], channel: true }, routes[1]];
  const silenced = await open(true, [production], undefined, { ...setting, channel: { id: 'C1', name: 'ops' }, routes: posting });
  await silenced.telemetry.getByRole('button', { name: 'Edit alerts for web', exact: true }).click();
  const quiet = silenced.telemetry.getByRole('region', { name: 'When a production incident opens', exact: true });
  const save = quiet.getByRole('button', { name: 'Save', exact: true });
  assert.equal(await save.isDisabled(), false);
  await quiet.getByLabel('Channel', { exact: true }).selectOption('');
  await quiet.getByRole('alert').getByText('Nobody would hear when platform-lifecycle fails. Choose a channel, because its alerts go there.', { exact: true }).waitFor();
  assert.equal(await save.isDisabled(), true);
  assert.equal(await quiet.getByRole('link', { name: 'Settings → Personal → Agents', exact: true }).getAttribute('href'), '#settings/agents');
  assert.equal(await quiet.getByText('ask Chief', { exact: false }).count(), 0);
  if (process.env.INCIDENT_SILENCED_SCREENSHOT) await silenced.page.screenshot({ path: process.env.INCIDENT_SILENCED_SCREENSHOT });
  await quiet.getByLabel('Channel', { exact: true }).selectOption('C1');
  assert.equal(await quiet.getByRole('alert').count(), 0);
  assert.equal(await save.isDisabled(), false);
  // The server also knows who gets no Slack messages: its refusal shows here, and the choices stay.
  const refusal = 'Nobody would hear when platform-billing fails, because no one chosen for it gets Slack messages from Hamster.';
  await silenced.page.route('**/telemetry/incident-destinations*', route => route.fulfill({ status: 400, contentType: 'application/json', body: JSON.stringify({ error: refusal }) }));
  await save.click();
  await quiet.getByRole('alert').getByText(refusal, { exact: false }).waitFor();
  assert.deepEqual(silenced.errors.filter(error => !/400/.test(error)), []);
  await silenced.page.close();
  // Another admin's newer channel survives a Refresh and a Save of one checkbox. The panel stays while that save
  // runs, and a revoke that finishes on one row leaves the form on another row open.
  const shared = await open(true, [production, { ...production, id: 'credential-3', name: 'api' }], undefined, setting);
  const row = name => shared.telemetry.getByRole('button', { name, exact: true });
  const form = shared.telemetry.getByRole('region', { name: 'When a production incident opens', exact: true });
  const saves = [];
  const saveHold = Promise.withResolvers();
  await row('Edit alerts for web').click();
  await shared.page.route('**/telemetry/incident-destinations*', async route => {
    if (route.request().method() === 'PUT') {
      saves.push(route.request().postDataJSON());
      await saveHold.promise;
      return reply(route, { error: 'Fixture save failure' }, 409);
    }
    return reply(route, { notifyAdmins: true, notifyAdders: true, channel: { id: 'C1', name: 'ops' }, channelStopped: false, canManage: true, channelsError: null, ...setting });
  });
  await form.getByRole('button', { name: 'Refresh', exact: true }).click();
  await shared.telemetry.getByText('Incident alerts: admins and adder by DM, #ops', { exact: true }).first().waitFor();
  assert.equal(await form.getByLabel('Channel', { exact: true }).inputValue(), 'C1', 'Refresh shows the channel someone else set');
  await form.getByRole('checkbox', { name: 'DM the instance admins', exact: true }).click();
  await form.getByRole('button', { name: 'Save', exact: true }).click();
  await form.getByRole('button', { name: 'Saving…', exact: true }).waitFor();
  for (const name of ['Edit alerts for web', 'Edit alerts for api', 'Revoke web', 'Revoke api']) assert.equal(await row(name).isDisabled(), true, `${name} waits for the save`);
  saveHold.resolve();
  await form.getByRole('alert').filter({ hasText: 'Fixture save failure' }).waitFor();
  assert.deepEqual(saves, [{ notifyAdmins: false, notifyAdders: true, channel: 'C1' }]);
  const revokeHold = Promise.withResolvers();
  await shared.page.route('**/telemetry/credential-1/revoke', async route => { await revokeHold.promise; return reply(route, {}); });
  await row('Revoke web').click();
  await shared.telemetry.getByRole('region', { name: 'Revoke web', exact: true }).getByRole('button', { name: 'Revoke', exact: true }).click();
  await row('Edit alerts for api').click();
  revokeHold.resolve();
  await shared.telemetry.getByText('web revoked.', { exact: true }).waitFor();
  assert.equal(await form.count(), 1, 'Revoking web leaves the form of api open');
  assert.deepEqual(shared.errors, []);
  await shared.page.close();
  const reader = await open(false, [production], undefined, { slackConnected: true, channel: { id: 'C1', name: 'ops' }, channelStopped: true });
  await reader.telemetry.getByText('Incident alerts: admins and adder by DM, #ops', { exact: true }).waitFor();
  await reader.telemetry.getByText('Hamster is no longer in #ops. Add it back or choose another channel.', { exact: true }).waitFor();
  assert.equal(await reader.telemetry.getByRole('button', { name: /^Edit alerts/ }).count(), 0, 'Only a project admin edits alerts');
  await reader.page.close();
  const longName = `${'preview-customer-'.repeat(7)}green`;
  const narrow = await open(true, [{ ...production, environment: longName }]);
  await narrow.page.setViewportSize({ width: 390, height: 844 });
  const longFilter = narrow.telemetry.getByRole('combobox', { name: 'Environment', exact: true });
  await longFilter.click();
  await narrow.page.getByRole('option', { name: longName, exact: true }).click();
  await narrow.page.keyboard.press('Escape');
  assert.deepEqual(await longFilter.evaluate(pill => {
    const box = pill.getBoundingClientRect(), header = pill.closest('header').getBoundingClientRect(), title = pill.parentElement.querySelector('h2'), words = pill.querySelector('.filter-pill-summary');
    return { title: pill.title, inside: box.left >= header.left && box.right <= header.right, shortened: words.scrollWidth > words.clientWidth,
      titleRows: Math.round(title.offsetHeight / parseFloat(getComputedStyle(title).lineHeight)) };
  }), { title: `Environment: ${longName}`, inside: true, shortened: true, titleRows: 1 }, 'A long environment name ends in an ellipsis beside the Telemetry title');
  await narrow.page.close();
  const { page, telemetry, errors } = await open(true, [production]);
  await telemetry.getByText('web', { exact: true }).waitFor();
  const filter = telemetry.getByRole('combobox', { name: 'Environment', exact: true });
  await filter.click();
  await page.getByRole('option', { name: 'production', exact: true }).click();
  await page.keyboard.press('Escape');
  assert.equal(await filter.innerText(), 'Environment: production');
  await page.context().grantPermissions(['clipboard-read', 'clipboard-write']);
  const { promise: reloadHold, resolve: releaseReload } = Promise.withResolvers();
  let created;
  await page.route('**/api/v1/organizations/org-1/projects/project-1/telemetry**', async route => {
    if (route.request().method() === 'POST') {
      const { name, environment } = route.request().postDataJSON();
      created = { id: `credential-${name}`, name, environment, scope: 'product' };
      return reply(route, { id: created.id, token: `fixture-token-${name}` });
    }
    if (created.name === 'worker') return reply(route, { error: 'You no longer have access to this project.' }, 403);
    await reloadHold;
    const reported = { ...created, last_received_at: '2026-12-01T00:00:00Z' };
    return reply(route, { items: [production, reported], ...endpoints });
  });
  const addApplication = async name => {
    await telemetry.getByRole('button', { name: 'Add application', exact: true }).click();
    await telemetry.getByText(name === 'checkout' ? endpoints.endpoint : endpoints.grpc_endpoint, { exact: true }).waitFor();
    await telemetry.getByLabel('Application name', { exact: true }).fill(name);
    if (name === 'checkout') {
      await telemetry.getByRole('combobox', { name: 'Protocol', exact: true }).click();
      await page.getByRole('option', { name: 'OTLP gRPC', exact: true }).click();
    }
    await telemetry.getByRole('button', { name: 'Create credential', exact: true }).click();
  };
  const reloadRequested = page.waitForRequest(request => request.url().endsWith('/telemetry?view=credentials'));
  const checkout = telemetry.getByText('checkout', { exact: true });
  const copy = telemetry.getByRole('button', { name: 'Copy configuration', exact: true });
  const copied = telemetry.getByRole('button', { name: 'Configuration copied', exact: true });
  const dismiss = telemetry.getByRole('button', { name: 'Dismiss token', exact: true });
  const receiptInstruction = telemetry.getByText(/Last received.*here|here.*Last received|reload this page to see “Last received”/);
  const regressions = [];
  try {
    await addApplication('checkout');
    await reloadRequested;
    await copy.waitFor();
    await telemetry.getByText(endpoints.grpc_endpoint, { exact: true }).waitFor();
    if (!(await checkout.isVisible()) || await filter.innerText() !== 'All environments') {
      regressions.push('Creating in development clears the production filter and shows the new application before reload.');
      await filter.click();
      await page.getByRole('option', { name: 'All environments', exact: true }).click();
      await page.keyboard.press('Escape');
    }
    if (!(await receiptInstruction.textContent()).includes('reload this page')) {
      regressions.push('Receipt instructions tell the reader to reload after sending telemetry.');
    }
    await telemetry.getByText(/Copy this configuration into your app’s environment.*The token is shown once/).waitFor();
    await telemetry.getByText('development · Waiting for the first telemetry batch', { exact: true }).last().waitFor();
    await copy.click();
    await copied.waitFor();
    assert.equal(await page.evaluate(() => navigator.clipboard.readText()), [
      `OTEL_EXPORTER_OTLP_ENDPOINT=${endpoints.grpc_endpoint}`,
      'OTEL_EXPORTER_OTLP_PROTOCOL=grpc',
      'OTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer%20fixture-token-checkout',
      'OTEL_SERVICE_NAME=checkout',
    ].join('\n'));
  } finally {
    releaseReload();
  }
  await telemetry.getByText(/^development · Last received/).waitFor();
  assert.equal(await checkout.count(), 1, 'the reloaded application replaces the confirmed row');
  await dismiss.click();
  assert.ok(await checkout.isVisible(), 'dismissing the token keeps the application listed');
  assert.equal(await dismiss.count(), 0);

  await addApplication('worker');
  await telemetry.getByRole('alert').filter({ hasText: 'You no longer have access to this project.' }).waitFor();
  assert.ok(await telemetry.getByText(endpoints.grpc_endpoint, { exact: true }).isVisible(),
    'The issued endpoint is visible in the open setup details after the list is refused.');
  assert.equal(await telemetry.getByRole('button', { name: /^Revoke / }).count(), 0);
  if (await receiptInstruction.isVisible()) {
    regressions.push('Receipt instructions are hidden when the credential list is refused.');
  }
  await copy.click();
  await copied.waitFor();
  assert.match(await page.evaluate(() => navigator.clipboard.readText()), /Bearer%20fixture-token-worker/);
  assert.deepEqual(errors, []);
  assert.deepEqual(regressions, []);
  console.log('PASS Telemetry shows the added application before reload, reconciles it once, and clears rows while keeping the token on refusal.');
} finally {
  await browser.close();
  await server.close();
}
