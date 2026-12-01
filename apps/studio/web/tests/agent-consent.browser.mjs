// Client interaction regression only. Server validation/PKCE and real grant
// issuance are covered by postgres_agent_access_smoke, not these UI fixtures.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1024, height: 900 } });
const origin = server.resolvedUrls.local[0].replace(/\/$/, '');
const request = {
  response_type: 'code', client_id: 'consent-ui-fixture', redirect_uri: `${origin}/callback`,
  code_challenge: 'c'.repeat(43), code_challenge_method: 'S256', state: 'fixture-state', scope: 'system:access',
};
const query = new URLSearchParams(request).toString();
const url = `${origin}/agent-consent#${new URLSearchParams({ request: query })}`;
const errors = [];
const decisions = [];
const signInNavigations = [];
let mode = 'active';
let rejectApproval = true;
let sessionEnded = false;
const signedOut = route => route.fulfill({ status: 401, json: { error: 'Sign in to continue.' } });
// A pending promise holds the connection request's load until the test releases it.
let held = null;
let workspaceSessionReads = 0;
page.on('pageerror', error => errors.push(error.message));
page.on('request', value => { if (new URL(value.url()).pathname === '/auth/session') workspaceSessionReads++; });
await page.route('**/callback?**', route => route.fulfill({ contentType: 'text/html', body: '<h1>Fixture callback</h1>' }));
await page.route('**/oauth/authorize?**', async route => {
  if (route.request().isNavigationRequest()) {
    signInNavigations.push(route.request().url());
    return route.fulfill({ contentType: 'text/html', body: '<h1>Sign in</h1>' });
  }
  assert.equal(route.request().headers().accept, 'application/json');
  if (held) await held;
  if (sessionEnded) return signedOut(route);
  const body = mode === 'signed-out' ? { error: 'Sign in to continue.' }
    : mode === 'unavailable' ? { error: 'Hamster couldn’t load this connection request. Reload the page.' }
    : mode === 'no-project' ? { client: { name: 'Example agent', verified: true, redirectHost: 'client.example' },
        userName: 'Fixture admin', projects: [], createProjectIn: [{ id: 'org-a', name: 'Acme' }, { id: 'org-b', name: 'Beta' }], request, csrfToken: 'fixture-csrf' }
    : mode === 'one-project' ? { client: { name: 'Example agent', verified: true, redirectHost: 'client.example' },
        userName: 'Fixture member', projects: [{ id: 'project-a', name: 'Project A', orgId: 'org-a' }], request, csrfToken: 'fixture-csrf' }
    : mode === 'forbidden' ? { error: "You aren't in a project yet. An admin of this instance has to add you to one before you can connect an agent." }
      : { client: { name: 'Example <b>agent</b>', verified: false, redirectHost: 'client.example' },
          userName: 'Fixture member', projects: [{ id: 'project-a', name: 'Project A', orgId: 'org-a' }, { id: 'project-b', name: 'Project B', orgId: 'org-a' }, { id: 'project-c', name: 'Project C', orgId: 'org-b' }],
          request, csrfToken: 'fixture-csrf' };
  const status = { active: 200, 'no-project': 200, 'one-project': 200,
    'signed-out': 401, unavailable: 500, forbidden: 403 }[mode];
  await route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
});
await page.route(value => value.pathname === '/' && value.searchParams.has('identityError'), route => {
  signInNavigations.push(route.request().url());
  return route.fulfill({ contentType: 'text/html', body: '<h1>Sign in</h1>' });
});
await page.route('**/oauth/authorize', async route => {
  assert.equal(route.request().headers()['x-studio-csrf'], 'fixture-csrf');
  const decision = route.request().postDataJSON();
  if (sessionEnded) return signedOut(route);
  decisions.push(decision);
  assert.deepEqual(decision.request, request);
  if (decision.approve && rejectApproval) {
    rejectApproval = false;
    return route.fulfill({ status: 403, contentType: 'application/json', body: JSON.stringify({ error: 'Your access changed. Reload this request.' }) });
  }
  await route.fulfill({ contentType: 'application/json', body: JSON.stringify({ redirectUrl: `${origin}/callback?result=${decision.approve ? 'approved' : 'denied'}` }) });
});

const created = [];
await page.route('**/api/v1/admin/organizations/org-b/projects', async route => {
  assert.equal(route.request().headers()['x-studio-csrf'], 'fixture-csrf');
  if (sessionEnded) return signedOut(route);
  created.push(route.request().postDataJSON());
  await route.fulfill({ contentType: 'application/json', body: JSON.stringify({ id: 'project-new', executionConfigured: false }) });
});

async function nameProject() {
  await page.getByRole('combobox', { name: 'Organization', exact: true }).click();
  await page.getByRole('option', { name: 'Beta', exact: true }).click();
  await page.getByRole('textbox', { name: 'Project name', exact: true }).fill('Storefront');
}

try {
  const initial = await page.goto(url);
  assert.equal(initial.headers()['x-frame-options'], 'DENY');
  assert.equal(initial.headers()['referrer-policy'], 'no-referrer');
  await page.getByRole('heading', { name: 'Connect Example <b>agent</b>', exact: true }).waitFor();
  assert.equal(await page.locator('b').count(), 0, 'Client-provided names are rendered as text.');
  await page.getByText('Unverified agent:', { exact: true }).waitFor();
  await page.getByText('client.example', { exact: true }).waitFor();
  assert.equal(await page.locator('select').count(), 0);
  assert.equal(await page.getByRole('button', { name: 'Connect agent', exact: true }).isEnabled(), false);
  await page.getByRole('button', { name: 'Cancel', exact: true }).click();
  await page.waitForURL('**/callback?result=denied');
  assert.equal(decisions[0].approve, false);
  assert.equal(decisions[0].projectId, null);

  await page.goto(url);
  const picker = page.getByRole('combobox', { name: 'Project', exact: true });
  await picker.click();
  await page.getByRole('option', { name: 'Project B', exact: true }).click();
  assert.equal(await picker.innerText(), 'Project B');
  // The connection may also cover other projects of the first project's organization, and only those.
  const also = page.getByRole('group', { name: 'Also work in', exact: true });
  assert.deepEqual(await also.getByRole('checkbox').evaluateAll(boxes => boxes.map(box => box.parentElement.innerText.trim())), ['Project A']);
  await also.getByRole('checkbox', { name: 'Project A', exact: true }).check();
  if (process.env.AGENT_CONSENT_SCREENSHOT) await page.screenshot({ path: process.env.AGENT_CONSENT_SCREENSHOT });
  await page.getByRole('button', { name: 'Connect agent', exact: true }).click();
  await page.getByRole('alert').filter({ hasText: 'Your access changed. Reload this request.' }).waitFor();
  assert.equal(await picker.isEnabled(), true);
  await page.getByRole('button', { name: 'Connect agent', exact: true }).click();
  await page.waitForURL('**/callback?result=approved');
  assert.equal(decisions.at(-1).approve, true);
  assert.equal(decisions.at(-1).projectId, 'project-b');
  assert.deepEqual(decisions.at(-1).alsoProjectIds, ['project-a']);
  assert.deepEqual(decisions[0].alsoProjectIds, []);

  // "Not you?" ends the session with the CSRF header, then restarts sign-in for this request in
  // account-chooser mode. The sign-in link names no provider, so nothing opens by itself.
  mode = 'active';
  let ended = null;
  await page.route('**/auth/session/end', route => { ended = route.request().headers()['x-studio-csrf']; return route.fulfill({ json: {} }); });
  await page.route('**/auth/login?**', route => route.fulfill({ contentType: 'text/html', body: '<h1>Sign in methods</h1>' }));
  await page.goto(url);
  await page.getByText('Signed in as Fixture member.', { exact: false }).waitFor();
  await page.getByRole('button', { name: 'Use another account', exact: true }).click();
  await page.getByRole('heading', { name: 'Sign in methods', exact: true }).waitFor();
  assert.equal(ended, 'fixture-csrf');
  const signInUrl = new URL(page.url());
  assert.equal(signInUrl.pathname, '/auth/login');
  assert.equal(signInUrl.searchParams.get('another_account'), 'true');
  assert.equal(signInUrl.searchParams.get('provider'), null);
  assert.equal(signInUrl.searchParams.get('next'), `/oauth/authorize?${query}`);

  // An admin with no project names one here; one click creates it and connects the agent to it.
  mode = 'no-project';
  await page.goto(url);
  await page.getByText('Name a project for this agent to work in.', { exact: false }).waitFor();
  assert.equal(await page.getByRole('button', { name: 'Connect agent', exact: true }).count(), 0);
  await nameProject();
  if (process.env.AGENT_CONSENT_NO_PROJECT_SCREENSHOT) await page.screenshot({ path: process.env.AGENT_CONSENT_NO_PROJECT_SCREENSHOT });
  await page.getByRole('button', { name: 'Create project and connect', exact: true }).click();
  await page.waitForURL('**/callback?result=approved');
  assert.deepEqual(created, [{ name: 'Storefront' }]);
  assert.equal(decisions.at(-1).projectId, 'project-new');

  // While the request loads, no heading stands in for the agent's name; a single project is already chosen.
  mode = 'one-project';
  let release;
  held = new Promise(resolve => { release = resolve; });
  await page.goto(url);
  await page.getByText('Loading connection request…', { exact: true }).waitFor();
  assert.equal(await page.getByRole('heading', { name: 'Connect your agent', exact: true }).count(), 0, 'No placeholder heading while loading');
  release();
  held = null;
  await page.getByRole('heading', { name: 'Connect Example agent', exact: true }).waitFor();
  assert.equal(await page.getByRole('combobox', { name: 'Project', exact: true }).innerText(), 'Project A');
  assert.equal(await page.getByRole('button', { name: 'Connect agent', exact: true }).isEnabled(), true);
  await page.getByRole('button', { name: 'Cancel', exact: true }).click();
  await page.waitForURL('**/callback?result=denied');

  for (const action of ['Connect agent', 'Cancel', 'Create project and connect']) {
    const createsProject = action === 'Create project and connect';
    mode = createsProject ? 'no-project' : 'one-project';
    await page.goto(url);
    await page.getByRole('button', { name: action, exact: true }).waitFor();
    if (createsProject) await nameProject();

    const beforeDecisions = decisions.length;
    const beforeProjects = created.length;
    sessionEnded = true;
    await page.getByRole('button', { name: action, exact: true }).click();
    await page.getByRole('heading', { name: 'Sign in', exact: true }).waitFor();
    assert.equal(page.url(), `${origin}/oauth/authorize?${query}`);
    assert.equal(decisions.length, beforeDecisions);
    assert.equal(created.length, beforeProjects);

    sessionEnded = false;
    await page.goto(url);
    await page.getByRole('button', { name: action, exact: true }).waitFor();
    assert.equal(decisions.length, beforeDecisions, 'Returning never submits the approval.');
    if (createsProject) await nameProject();
    await page.getByRole('button', { name: action, exact: true }).click();
    const result = action === 'Cancel' ? 'denied' : 'approved';
    await page.waitForURL(`**/callback?result=${result}`);
    assert.equal(decisions.length, beforeDecisions + 1);
  }
  signInNavigations.length = 0;

  const loadFailure = 'Hamster couldn’t load this connection request. Reload the page.';
  mode = 'unavailable';
  await page.goto(url);
  await page.getByRole('alert').filter({ hasText: loadFailure }).waitFor();
  assert.equal(signInNavigations.length, 0);

  const navigationTime = new Date('2026-11-17T12:00:00Z');
  await page.clock.install({ time: navigationTime });
  await page.clock.setFixedTime(navigationTime);
  mode = 'signed-out';
  await page.reload();
  await page.getByRole('heading', { name: 'Sign in', exact: true }).waitFor();
  assert.equal(page.url(), `${origin}/oauth/authorize?${query}`);
  assert.equal(signInNavigations.length, 1);

  await page.clock.setFixedTime(new Date(navigationTime.getTime() + 9_999));
  await page.goto(url);
  await page.getByRole('alert').filter({ hasText: loadFailure }).waitFor();
  assert.equal(signInNavigations.length, 1);

  await page.clock.setFixedTime(new Date(navigationTime.getTime() + 10_001));
  await page.reload();
  await page.getByRole('heading', { name: 'Sign in', exact: true }).waitFor();
  assert.equal(page.url(), `${origin}/oauth/authorize?${query}`);
  assert.equal(signInNavigations.length, 2);

  mode = 'active';
  await page.goto(url);
  await page.getByText('Signed in as Fixture member.', { exact: false }).waitFor();
  mode = 'signed-out';
  await page.reload();
  await page.getByRole('heading', { name: 'Sign in', exact: true }).waitFor();
  assert.equal(signInNavigations.length, 3);

  for (const reason of ['accessDenied', 'cancelled']) {
    for (const inRequest of [false, true]) {
      const failedQuery = inRequest ? `${query}&identityError=${reason}` : query;
      let search = '';
      if (!inRequest) search = `?identityError=${reason}`;
      const fragment = new URLSearchParams({ request: failedQuery });
      await page.goto(`${origin}/agent-consent${search}#${fragment}`);
      await page.getByRole('heading', { name: 'Sign in', exact: true }).waitFor();
      const destination = new URL(page.url());
      assert.equal(destination.pathname, '/');
      assert.equal(destination.searchParams.get('identityError'), reason);
      assert.equal(destination.searchParams.get('next'), `/oauth/authorize?${query}`);
    }
  }
  await page.addInitScript(() => {
    const storage = window.sessionStorage;
    Object.defineProperty(window, 'sessionStorage', {
      get() {
        if (window.name === 'consent-storage-denied') {
          throw new DOMException('Storage denied', 'SecurityError');
        }
        return storage;
      },
    });
  });
  for (const action of ['Connect agent', 'load']) {
    mode = 'one-project';
    await page.goto(url);
    await page.getByRole('button', { name: 'Connect agent', exact: true }).waitFor();
    await page.evaluate(() => { window.name = 'consent-storage-denied'; });
    if (action === 'load') {
      mode = 'signed-out';
      await page.reload();
    } else {
      sessionEnded = true;
      await page.getByRole('button', { name: action, exact: true }).click();
    }

    await page.getByRole('heading', { name: 'Sign in', exact: true }).waitFor();
    assert.equal(page.url(), `${origin}/oauth/authorize?${query}`);
    assert.equal(await page.getByText('Loading connection request…', { exact: true }).count(), 0);
    await page.evaluate(() => { window.name = ''; });
    sessionEnded = false;
  }

  mode = 'forbidden';
  await page.goto(url);
  await page.getByRole('alert').filter({ hasText: "You aren't in a project yet. An admin of this instance has to add you to one before you can connect an agent." }).waitFor();
  assert.equal(await page.getByRole('combobox').count(), 0);
  assert.equal(workspaceSessionReads, 0, 'Consent does not mount workspace session or storage flows.');
  assert.deepEqual(errors, []);
  console.log('PASS shared consent picker, admin creates a first project, explicit approve/cancel, current-access error, safe client text and sign-in continuation (UI fixtures only)');
} finally {
  await browser.close();
  await server.close();
}
