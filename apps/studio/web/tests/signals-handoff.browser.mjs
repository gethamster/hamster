import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true, args: ["--headless=new"] });
const reply = (route, json, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(json) });
const on = { on: true, operator: false, canManage: true, active: true, stopped: null, startWork: false, canStartWork: true, repository: true, turnedOnBy: { id: 'user-1', name: 'Member', at: '2026-11-22T00:00:00Z' } };
const other = { id: 'user-2', name: 'Other', at: '2026-11-22T00:00:00Z' };

// The incident hand-off section of Settings > Telemetry, with the hand-off the server reports.
async function open(handoff, canManageAccess = true, canManageSource = true) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
  page.setDefaultTimeout(10000);
  const errors = [];
  const sent = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.route('**/auth/session', route => reply(route, {
    user: { id: 'user-1', name: 'Member' }, csrfToken: 'fixture', organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: false }],
    projects: [{ id: 'project-1', orgId: 'org-1', name: 'First project', backendProjectId: null, telemetryConfigured: true, canManageAccess, canManageSource }],
  }));
  await page.route('**/api/**', route => reply(route, []));
  await page.route('**/api/v1/organizations/org-1/projects/project-1/telemetry**', route => reply(route, { items: [], endpoint: 'https://otel.example.test', grpc_endpoint: 'https://otel-grpc.example.test' }));
  await page.route('**/api/v1/organizations/org-1/projects/project-1/telemetry/handoff', route => {
    const method = route.request().method();
    sent.push({ method, body: route.request().postData() });
    if (method === 'PUT') return reply(route, on);
    if (method === 'DELETE') return reply(route, { on: false, canManage: true });
    return reply(route, handoff);
  });
  await page.route('**/api/v1/organizations/org-1/projects/project-1/telemetry/handoff/start-work', route => {
    const body = JSON.parse(route.request().postData());
    sent.push({ method: 'PUT start-work', body });
    return reply(route, { ...on, startWork: body.on });
  });
  await page.goto(`${server.resolvedUrls.local[0]}tests/project-variables.html`);
  await page.getByRole('button', { name: 'Telemetry', exact: true }).click();
  return { page, errors, sent, section: page.getByRole('region', { name: 'Incident hand-off', exact: true }) };
}
async function capture({ page, section }, name) {
  if (!process.env.SIGNALS_HANDOFF_SCREENSHOTS) return;
  await mkdir(process.env.SIGNALS_HANDOFF_SCREENSHOTS, { recursive: true });
  for (const [width, theme] of [[1280, 'light'], [1280, 'dark'], [390, 'light'], [390, 'dark']]) {
    await page.setViewportSize({ width, height: 1000 });
    await page.evaluate(theme => document.documentElement.classList.toggle('dark', theme === 'dark'), theme);
    await section.scrollIntoViewIfNeeded();
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth), false, `${name} stays inside ${width}px`);
    await page.screenshot({ path: `${process.env.SIGNALS_HANDOFF_SCREENSHOTS}/${name}-${theme}-${width}.png`, animations: 'disabled' });
  }
}
try {
  // The analysis row names its outcome, state, who it runs as and its controls. It runs as the member who
  // turns it on, with nothing to pick.
  const off = await open({ on: false, canManage: true });
  await off.section.getByText('Runs with your project access.', { exact: true }).waitFor();
  await off.section.getByText('Analyze new incidents', { exact: true }).waitFor();
  await off.section.getByText('When Signals opens an incident, Chief records its analysis on the issue’s thread.', { exact: true }).waitFor();
  assert.equal(await off.section.getByText('Hand-off', { exact: true }).count(), 0, 'The row names the outcome instead of repeating the section title');
  assert.equal(await off.section.getByText('State', { exact: true }).count(), 0, 'No row names nothing but a state');
  await capture(off, 'analysis-off');
  await off.section.getByRole('button', { name: 'Turn on', exact: true }).click();
  await off.section.getByText('Running as you.', { exact: true }).waitFor();
  assert.equal(await off.section.getByRole('combobox').count(), 0, 'There is no connection to pick');
  assert.equal(await off.section.getByText(/connection|expires/).count(), 0, 'A running hand-off names no connection or expiry');
  assert.deepEqual(off.sent.filter(request => request.method === 'PUT').map(request => request.body), [null]);
  assert.equal(await off.section.getByRole('button', { name: /^(Turn on|Run as you)$/ }).count(), 0, 'Running as you, it only turns off');
  await off.section.getByRole('button', { name: 'Turn incident hand-off off', exact: true }).click();
  await off.section.getByText('Runs with your project access.', { exact: true }).waitFor();
  assert.deepEqual(off.errors, []);
  await off.page.close();

  const unavailable = await open({ on: false, canManage: false }, false);
  await unavailable.section.getByText('Off. Ask a member who manages this project’s access to turn this on.', { exact: true }).waitFor();
  assert.equal(await unavailable.section.getByRole('button').count(), 0, 'A viewer cannot enable analysis without managing project access');
  assert.equal(await unavailable.section.getByText('Start work', { exact: true }).count(), 0, 'Automatic work is not offered before analysis is on');
  await capture(unavailable, 'analysis-unavailable');
  assert.deepEqual(unavailable.errors, []);
  await unavailable.page.close();

  // Another manager runs a member's hand-off as themselves instead.
  const taking = await open({ ...on, turnedOnBy: other, canStartWork: false });
  await taking.section.getByText('Running as Other.', { exact: true }).waitFor();
  await taking.section.getByText(/Only Other can change this setting\./).waitFor();
  await taking.section.getByRole('button', { name: 'Run as you', exact: true }).click();
  await taking.section.getByText('Running as you.', { exact: true }).waitFor();
  assert.deepEqual(taking.sent.filter(request => request.method === 'PUT').map(request => request.body), [null]);
  assert.deepEqual(taking.errors, []);
  await taking.page.close();

  const starting = await open({ ...on, startWork: false });
  await starting.section.getByText('Starts a delivery sandbox when Chief recommends work and the issue’s thread has none.', { exact: true }).waitFor();
  await starting.section.getByRole('button', { name: 'Turn Start work on', exact: true }).click();
  await starting.section.getByText(/^When Chief recommends work .* as you\. It uses your edit and approve permission\./).waitFor();
  await capture(starting, 'analysis-and-work-on');
  await starting.section.getByRole('button', { name: 'Turn Start work off', exact: true }).click();
  await starting.section.getByText('Starts a delivery sandbox when Chief recommends work and the issue’s thread has none.', { exact: true }).waitFor();
  assert.deepEqual(starting.sent.filter(request => request.method === 'PUT start-work').map(request => request.body), [{ on: true }, { on: false }]);
  assert.deepEqual(starting.errors, []);
  await starting.page.close();

  // Start work changes code, so without a repository in Source it says work won't start and
  // links to this project's Source settings. Turning it off stays available.
  const unlinked = await open({ ...on, repository: false });
  const select = unlinked.section.getByRole('link', { name: 'Source', exact: true });
  await select.waitFor();
  assert.equal(await select.locator('xpath=..').innerText(), 'Work won’t start until a repository is selected in Source.');
  assert.equal(await select.getAttribute('href'), '#settings/projects/project-1/source');
  assert.equal(await unlinked.section.getByRole('button', { name: 'Turn Start work on', exact: true }).isDisabled(), true);
  await capture(unlinked, 'start-work-without-repository');
  await select.click();
  await unlinked.page.waitForURL(/#settings\/projects\/project-1\/source$/);
  assert.deepEqual(unlinked.errors, []);
  await unlinked.page.close();
  // With Start work on, the same sentence takes the place of the promise that work starts.
  const removed = await open({ ...on, repository: false, startWork: true });
  await removed.section.getByText('Work won’t start until a repository is selected in Source.', { exact: true }).waitFor();
  assert.equal(await removed.section.getByText(/work starts there/).count(), 0);
  assert.equal(await removed.section.getByRole('button', { name: 'Turn Start work off', exact: true }).isDisabled(), false);
  await removed.page.close();
  // A member who cannot open Project Source reads the sentence without a link.
  const unsourced = await open({ ...on, repository: false }, true, false);
  await unsourced.section.getByText('Work won’t start until a repository is selected in Source.', { exact: true }).waitFor();
  assert.equal(await unsourced.section.getByRole('link', { name: 'Source', exact: true }).count(), 0);
  assert.deepEqual(unsourced.errors, []);
  await unsourced.page.close();

  const another = await open({ ...on, canManage: false, canStartWork: false }, false);
  await another.section.getByText('Off. Chief analyzes incidents without starting work. You need permission to manage this project’s access to change this setting.', { exact: true }).waitFor();
  assert.equal(await another.section.getByRole('button', { name: /Start work/ }).count(), 0, 'The enabling member still needs permission to manage access');
  await another.page.close();

  const operator = await open({ on: true, operator: true, canManage: false, active: true, stopped: null });
  await operator.section.getByText('Running, managed by this installation.', { exact: true }).waitFor();
  assert.equal(await operator.section.getByRole('button').count(), 0, "The operator's hand-off has no controls");
  await operator.page.close();

  // A hand-off that cannot run says so, and why, instead of reading as running.
  for (const [handoff, why] of [
    [{ ...on, active: false, stopped: 'signals' }, /^Stopped: Signals cannot be read for this project\.$/],
    [{ on: true, operator: true, canManage: false, active: false, stopped: 'signals' }, /^Stopped: Signals cannot be read for this project\.$/],
    [{ on: true, operator: true, canManage: false, active: false, stopped: 'connection' }, /^Stopped: this installation’s agent connection expired or no longer reaches this project\. Ask your instance operator\.$/],
    [{ ...on, active: false, stopped: 'access' }, /^Stopped: you no longer have the access the hand-off needs in this project\.$/],
    [{ ...on, turnedOnBy: other, active: false, stopped: 'access' }, /^Stopped: Other no longer has the access the hand-off needs in this project\.$/],
    [{ ...on, active: false, stopped: 'connection' }, /^Stopped: your Incident hand-off connection was revoked or has ended\.$/],
    [{ ...on, turnedOnBy: other, active: false, stopped: 'connection' }, /^Stopped: Other’s Incident hand-off connection was revoked or has ended\.$/],
  ]) {
    const stopped = await open(handoff);
    await stopped.section.getByText(why).waitFor();
    assert.equal(await stopped.section.getByText(/^Running/).count(), 0, 'A hand-off that cannot run is not shown as running');
    if (!handoff.operator) {
      // A manager turns a stopped hand-off on again as themselves; a Signals outage is not theirs to fix.
      assert.equal(await stopped.section.getByRole('button', { name: 'Turn on', exact: true }).count(), handoff.stopped === 'signals' ? 0 : 1, why.source);
    }
    assert.deepEqual(stopped.errors, []);
    await stopped.page.close();
  }

  for (const [name, handoff] of [
    ['manager', { ...on, active: false, stopped: 'cursor' }],
    ['viewer', { ...on, active: false, stopped: 'cursor', canManage: false, canStartWork: false }],
    ['operator', { on: true, operator: true, canManage: false, active: false, stopped: 'cursor' }],
  ]) {
    const stopped = await open(handoff, handoff.canManage);
    const reason = 'Stopped: couldn’t pick up where it left off in Signals.';
    const recovery = 'Turn it off and on to start from the latest event. Incidents in between won’t be analyzed.';
    const expected = name === 'manager' ? `${reason} ${recovery}` : reason;
    await stopped.section.getByText(expected, { exact: true }).waitFor();
    if (handoff.canManage) await capture(stopped, 'analysis-stopped-saved-place');
    assert.equal(await stopped.section.getByRole('button', { name: 'Turn incident hand-off off', exact: true }).count(), Number(handoff.canManage), name);
    assert.equal(await stopped.section.getByRole('button', { name: 'Turn on', exact: true }).count(), 0, name);
    assert.deepEqual(stopped.errors, []);
    await stopped.page.close();
  }

  const reader = await open({ ...on, turnedOnBy: other, canManage: false, canStartWork: false, startWork: true }, false);
  await reader.section.getByText('Running as Other.', { exact: true }).waitFor();
  await reader.section.getByText(/^When Chief recommends work .* as Other\. It uses their edit and approve permission\./).waitFor();
  await reader.section.getByText(/Only Other can change this setting\./).waitFor();
  assert.equal(await reader.section.getByRole('button').count(), 0, 'A member who does not manage access only reads it');
  await reader.page.close();
  console.log('PASS A member who manages access turns the incident hand-off on as themselves and its Start work on and off; others only read it.');
} finally {
  await browser.close();
  await server.close();
}
