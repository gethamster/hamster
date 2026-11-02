// Real isolated Studio + Adam services only. Never mock auth, grants, or handshake state.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { chromium } from 'playwright';
import { cloudUnreachable, connectSkillPath, reachableFromCloud, setupPrompt } from '../src/agent-setup.mjs';

const environment = (process.env.STUDIO_SMOKE_ENV_FILE)
  ? JSON.parse(await readFile((process.env.STUDIO_SMOKE_ENV_FILE), 'utf8')) : process.env;
const base = environment.STUDIO_PUBLIC_ORIGIN;
const token = environment.STUDIO_SMOKE_TOKEN;
assert.ok(base && token, 'Provide the explicitly isolated origin and smoke identity configuration.');
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const context = await browser.newContext({ baseURL: base, viewport: { width: 1440, height: 1000 } });
await context.grantPermissions(['clipboard-read', 'clipboard-write'], { origin: base });
const failures = [];
try {
  const login = await context.request.post('/auth/smoke', {
    headers: { 'X-Studio-Smoke-Token': token, Origin: base },
    data: { identity: `agent-connection-browser-${crypto.randomUUID()}`, name: 'Agent connection browser' },
  }).catch(() => { throw new Error('Could not reach the isolated authentication endpoint.'); });
  assert.equal(login.status(), 200, 'Isolated smoke identity must authenticate.');
  let session = await (await context.request.get('/auth/session')).json();
  if (!session.projects.length) {
    assert.ok(session.organizations.length, 'The isolated smoke identity must have an organization.');
    const project = await context.request.post(`/api/v1/admin/organizations/${session.organizations[0].id}/projects`, {
      headers: { 'X-Studio-CSRF': session.csrfToken, Origin: base },
      data: { name: 'Agent integration canary' },
    }).catch(() => { throw new Error('Could not reach the isolated project endpoint.'); });
    assert.equal(project.status(), 200, 'Create a real isolated project through the authorized organization API.');
    session = await (await context.request.get('/auth/session')).json();
  }
  assert.ok(session.projects.length, 'The isolated smoke identity must have a project.');
  const fresh = await context.newPage();
  await fresh.goto('/');
  await fresh.getByText('Connect your agent to get started.', { exact: true }).waitFor();
  await fresh.getByRole('button', { name: 'Connect your agent', exact: true }).click();
  await fresh.getByRole('region', { name: 'Agent connections' }).waitFor();
  await fresh.close();
  const nativePost = (path, data) => context.request.post(path, {
    headers: { 'X-Studio-CSRF': session.csrfToken, Origin: base }, data,
  });
  const operation = () => `browser-review-${crypto.randomUUID()}`;
  const projectScope = session.projects[0];
  const fixtureResponse = await nativePost('/api/v1/threads', {
    orgId: projectScope.orgId, projectId: projectScope.id,
    idea: 'Isolated native approval qualification', operationId: operation(),
  });
  assert.equal(fixtureResponse.status(), 200, 'Create an isolated native approval fixture.');
  let fixture = await fixtureResponse.json();
  const artifactId = fixture.records.artifacts[0].documentId;
  const command = async (action, payload, expectedStatus = 200) => {
    const response = await nativePost(`/api/v1/threads/${fixture.id}/commands`, {
      operationId: operation(), action, payload,
    });
    assert.equal(response.status(), expectedStatus, `Native ${action} must return ${expectedStatus}.`);
    if (expectedStatus === 200) fixture = await response.json();
  };
  const artifact = () => fixture.records.artifacts.find(item => item.documentId === artifactId);
  await command('request_review', { artifactId, reviewerId: session.user.id, version: artifact().version });
  const reviewVersion = artifact().version;
  assert.ok(artifact().reviews.some(review => review.reviewerId === session.user.id && review.version === reviewVersion));
  const otherActor = await browser.newContext({ baseURL: base });
  try {
    const otherLogin = await otherActor.request.post('/auth/smoke', {
      headers: { 'X-Studio-Smoke-Token': token, Origin: base },
      data: { identity: `unassigned-reviewer-${crypto.randomUUID()}`, name: 'Unassigned isolated reviewer' },
    });
    assert.equal(otherLogin.status(), 200);
    const otherSession = await (await otherActor.request.get('/auth/session')).json();
    const wrongActor = await otherActor.request.post(`/api/v1/threads/${fixture.id}/commands`, {
      headers: { 'X-Studio-CSRF': otherSession.csrfToken, Origin: base },
      data: { operationId: operation(), action: 'review', payload: {
        artifactId, version: reviewVersion, decision: 'approved', reviewerId: session.user.id,
      } },
    });
    assert.equal(wrongActor.status(), 403, 'A different authenticated actor cannot approve by spoofing the assigned reviewer.');
  } finally { await otherActor.close(); }
  await command('review', { artifactId, version: reviewVersion - 1, decision: 'approved' }, 409);
  const approvalEvidence = [];
  for (const decision of ['changes_requested', 'approved']) {
    await command('review', { artifactId, version: reviewVersion, decision,
      comment: decision === 'changes_requested' ? 'Clarify the isolated acceptance criteria.' : '' });
    const review = artifact().reviews.find(item => item.reviewerId === session.user.id && item.version === reviewVersion);
    assert.equal(review.status, decision);
    const persisted = await (await context.request.get(`/api/v1/threads/${fixture.id}`)).json();
    assert.ok(persisted.records.artifacts.find(item => item.documentId === artifactId).reviews.some(item =>
      item.reviewerId === session.user.id && item.version === reviewVersion && item.status === decision));
    approvalEvidence.push({ actorId: session.user.id, threadId: fixture.id, artifactId, version: reviewVersion, decision });
  }
  console.log(JSON.stringify({ ok: true, nativeApprovalEvidence: approvalEvidence, staleVersionStatus: 409, wrongActorStatus: 403 }));
  if ((process.env.STUDIO_NATIVE_APPROVAL_ONLY) === '1') process.exitCode = 0;
  else {
  const page = await context.newPage();
  page.on('pageerror', error => failures.push(error.message));
  await page.goto('/#system');
  await page.getByRole('button', { name: 'Connect your agent', exact: true }).click();
  await page.getByRole('heading', { name: 'Agents', exact: true }).waitFor();
  await page.getByRole('heading', { name: 'Connect your agent', exact: true }).waitFor();
  await page.getByRole('heading', { name: 'Your Claude or Codex plan', exact: true }).waitFor();
  await page.getByRole('heading', { name: 'PERSONAL', exact: true }).waitFor();
  await page.getByRole('heading', { name: 'ORGANIZATION', exact: true }).waitFor();
  const panel = page.getByRole('region', { name: 'Agent connections' });
  const initial = await (await context.request.get('/api/v1/agent-connections')).json();
  assert.ok(initial.mcpUrl, 'Real MCP endpoint must be configured.');
  const clientRegistration = Boolean((await (await context.request.get('/.well-known/oauth-authorization-server')).json()).registration_endpoint);
  const clipboard = () => page.evaluate(() => navigator.clipboard.readText());
  if (clientRegistration) {
    await panel.getByRole('button', { name: 'Copy prompt', exact: true }).click();
    assert.equal(await clipboard(), setupPrompt(initial.mcpUrl));
    const guide = await context.request.get(connectSkillPath);
    assert.equal(guide.status(), 200);
    assert.match(guide.headers()['content-type'], /^text\/markdown/);
  }
  for (const [label, provider, copyLabel, snippet] of [
    ['Claude Code', 'claude', 'Copy command', `claude mcp add --transport http system ${initial.mcpUrl}`],
    ['Cursor', null, 'Copy config', JSON.stringify({ mcpServers: { system: { url: initial.mcpUrl } } }, null, 2)],
    ['Codex', 'openai', 'Copy command', `codex mcp add system --url ${initial.mcpUrl}`],
    ['Grok Bot', 'grok', 'Copy message', `Add this MCP server: ${initial.mcpUrl}`],
    ['OpenCode', null, 'Copy command', `opencode mcp add system --url ${initial.mcpUrl}`],
  ]) {
    await panel.getByRole('button', { name: label, exact: true }).click();
    if (label === 'Grok Bot' && !reachableFromCloud(initial.mcpUrl)) await panel.getByText(cloudUnreachable(label), { exact: true }).waitFor();
    else if (clientRegistration || initial.oauthClients.some(client => client.provider === provider)) {
      const setup = panel.getByRole('list', { name: `${label} setup` });
      assert.equal(await setup.getByLabel(`${label} ${copyLabel.replace('Copy ', '')}`, { exact: true }).textContent(), snippet);
      await setup.getByRole('button', { name: copyLabel, exact: true }).click();
      await setup.getByRole('button', { name: 'Copied', exact: true }).waitFor();
      assert.equal(await clipboard(), snippet);
    } else await panel.getByText(`Native OAuth setup for ${label} is not configured`, { exact: false }).waitFor();
    assert.equal(await panel.getByRole('button', { name: 'Create MCP access token' }).count(), 0);
  }
  await panel.getByRole('button', { name: 'Other MCP client', exact: true }).click();
  const selectedProject = await panel.getByRole('combobox', { name: 'Project', exact: true }).inputValue();
  assert.ok(session.projects.some(project => project.id === selectedProject));
  if ((process.env.STUDIO_AGENT_SCREENSHOT)) await page.screenshot({ path: (process.env.STUDIO_AGENT_SCREENSHOT).replace(/\.png$/, '-setup.png'), fullPage: true });
  const createdPromise = page.waitForResponse(response => response.url().endsWith('/api/v1/agent-connections') && response.request().method() === 'POST');
  await panel.getByRole('button', { name: 'Create MCP access token', exact: true }).click();
  const created = await (await createdPromise).json();
  assert.equal(created.connection.status, 'pending');
  assert.equal(created.connection.projectId, selectedProject);
  const firstToken = await panel.getByLabel('Access token', { exact: true }).inputValue();
  assert.ok(firstToken.length > 20);
  assert.equal(await page.evaluate(secret => JSON.stringify({ local: { ...localStorage }, session: { ...sessionStorage } }).includes(secret), firstToken), false);
  await page.getByRole('button', { name: 'Close settings', exact: true }).click();
  await page.getByRole('button', { name: 'Connect your agent', exact: true }).click();
  assert.equal(await panel.getByLabel('Access token', { exact: true }).count(), 0, 'Closing settings must discard the one-time token.');
  await panel.getByText('Waiting for agent handshake', { exact: false }).first().waitFor();

  const handshake = accessToken => context.request.post(initial.mcpUrl, {
    headers: { Authorization: `Bearer ${accessToken}`, Accept: 'application/json, text/event-stream' },
    data: { jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-03-26', capabilities: {}, clientInfo: { name: 'studio-browser-smoke', version: '1.0' } } },
  }).catch(() => { throw new Error('Could not complete the real MCP request.'); });
  assert.equal((await handshake(firstToken)).status(), 200, 'Real authenticated MCP handshake must succeed.');
  await panel.getByRole('button', { name: 'Refresh connections' }).click();
  await panel.getByText(/^Connected · /).first().waitFor();
  let current = await (await context.request.get('/api/v1/agent-connections')).json();
  assert.equal(current.connections.find(connection => connection.id === created.connection.id).status, 'connected');
  await panel.getByRole('button', { name: 'Reconnect', exact: true }).first().click();
  const replacedPromise = page.waitForResponse(response => response.url().endsWith(`/${created.connection.id}/reconnect`) && response.request().method() === 'POST');
  await panel.getByRole('button', { name: 'Replace token', exact: true }).click();
  const replaced = await (await replacedPromise).json();
  const secondToken = await panel.getByLabel('Access token', { exact: true }).inputValue();
  assert.ok(firstToken !== secondToken, 'Rotation must return a new credential.');
  assert.notEqual(created.connection.id, replaced.connection.id);
  assert.equal(replaced.connection.status, 'pending');
  assert.ok([401, 403].includes((await handshake(firstToken)).status()), 'Old token must stop working after rotation.');
  await panel.getByRole('button', { name: 'Done', exact: true }).click();
  assert.equal((await handshake(secondToken)).status(), 200);
  await panel.getByRole('button', { name: 'Refresh connections' }).click();
  await panel.getByText(/^Connected · /).first().waitFor();
  await page.getByRole('button', { name: 'Close settings', exact: true }).click();
  await page.getByRole('button', { name: 'Connect your agent', exact: true }).click();
  const another = panel.locator('details', { hasText: 'Connect another agent' });
  assert.equal(await another.evaluate(details => details.open), false, 'A connected agent folds the setup guide away on load.');
  await panel.getByText(/^Connected · /).first().waitFor();
  if ((process.env.STUDIO_AGENT_SCREENSHOT)) await page.screenshot({ path: (process.env.STUDIO_AGENT_SCREENSHOT), fullPage: true });
  await panel.getByRole('button', { name: 'Revoke', exact: true }).first().click();
  const revokedPromise = page.waitForResponse(response => response.url().endsWith(`/${replaced.connection.id}`) && response.request().method() === 'DELETE');
  await panel.getByRole('button', { name: 'Revoke access', exact: true }).click();
  assert.equal((await revokedPromise).status(), 204);
  assert.ok([401, 403].includes((await handshake(secondToken)).status()), 'Revoked token must stop working.');
  await page.reload();
  await page.getByRole('button', { name: 'Connect your agent', exact: true }).click();
  current = await (await context.request.get('/api/v1/agent-connections')).json();
  assert.equal(current.connections.find(connection => connection.id === replaced.connection.id).status, 'revoked');
  assert.equal(await panel.getByLabel('Access token', { exact: true }).count(), 0);
  await page.setViewportSize({ width: 390, height: 844 });
  await page.getByRole('combobox', { name: 'Settings page', exact: true }).selectOption('agents');
  await panel.getByRole('button', { name: 'Other MCP client', exact: true }).click();
  assert.equal(await panel.evaluate(element => element.scrollWidth > element.clientWidth), false, 'Mobile panel should not overflow horizontally.');
  if ((process.env.STUDIO_AGENT_SCREENSHOT)) await page.screenshot({ path: (process.env.STUDIO_AGENT_SCREENSHOT).replace(/\.png$/, '-mobile.png'), fullPage: true });
  assert.deepEqual(failures, []);
  console.log(JSON.stringify({ ok: true, origin: base, checks: ['current settings preserved', 'real pending grant', 'MCP handshake', 'rotation', 'revocation', 'memory-only token', 'mobile layout'], identityEvidence: 'isolated smoke identity, not Google or native provider qualification' }));
  }
} finally { await context.close(); await browser.close(); }
