#!/usr/bin/env node
/** Real production-browser qualification. Inputs and evidence remain operator-private. */
import assert from 'node:assert/strict';
import {createHash, randomUUID} from 'node:crypto';
import {readFile, writeFile, mkdir, stat, rename, chmod} from 'node:fs/promises';
import {createRequire} from 'node:module';
import {resolve, dirname, join} from 'node:path';
import {fileURLToPath} from 'node:url';
const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const require = createRequire(join(root, 'apps/studio/web/package.json'));
const sha = value => createHash('sha256').update(value).digest('hex');
const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;
const digest = /^[0-9a-f]{64}$/;
export const requiredChecks = ['sign-in', 'thread-persistence', 'agent-openshell', 'preview-access', 'authorization-denials'];
export function publicOrigin(value) {
  const url = new URL(value);
  assert.equal(url.protocol, 'https:', 'Production smoke requires HTTPS.');
  assert.ok(!url.username && !url.password && !url.search && !url.hash && url.pathname === '/');
  assert.ok(!['localhost', '127.0.0.1', '[::1]'].includes(url.hostname));
  return url.origin;
}
export function observationMinimum(input) {
  if (input.stage === 'general-release') {
    assert.equal(input.purpose, 'baseline_repair', 'General testing requires explicit baseline repair enrollment.');
    assert.equal(input.observation_seconds ?? 0, 0, 'Baseline repair does not require an observation interval.');
    return 0;
  }
  assert.equal(input.purpose, undefined, 'Baseline repair cannot authorize a normal release stage.');
  assert.ok(['developer-preview', 'early-release'].includes(input.stage));
  const seconds = input.observation_seconds ?? 0;
  assert.ok(Number.isInteger(seconds) && seconds >= 0 && seconds <= 86400, 'Observation must use the frozen candidate interval from 0 to 86400 seconds.');
  return seconds;
}
export function previewPrefix(value = 'pv', releaseId) {
  assert.ok(value === 'pv' || (/^[a-f0-9]{64}$/.test(releaseId) && value === `pv-r${releaseId.slice(0, 12)}`), 'Preview prefix must identify the enrolled release cohort.');
  return value;
}
export function previewOriginMatches(value, tenantOrigin, prefix = 'pv') {
  assert.ok(prefix === 'pv' || /^pv-r[a-f0-9]{12}$/.test(prefix), 'Invalid preview host prefix.');
  const url = new URL(value);
  const domain = new URL(publicOrigin(tenantOrigin)).hostname.split('.').slice(1).join('.');
  const suffix = '.' + domain;
  if (url.protocol !== 'https:' || url.port || url.username || url.password || !url.hostname.endsWith(suffix)) return false;
  const label = url.hostname.slice(0, -suffix.length);
  return label.startsWith(prefix + '-') && /^[a-f0-9]{32}$/.test(label.slice(prefix.length + 1));
}
export function validateConfig(input, mode) {
  assert.equal(input.schema_version, 1);
  observationMinimum(input);
  assert.match(input.manifest_digest, digest);
  assert.ok(typeof input.release_id === 'string' && /^[a-zA-Z0-9_.:-]{1,128}$/.test(input.release_id));
  previewPrefix(input.preview_host_prefix, input.release_id);
  assert.match(input.workflow_run_id, /^[1-9][0-9]*$/);
  assert.equal(input.producer, 'gethamster/oss-system/.github/workflows/release-tracks.yml@refs/heads/main');
  for (const field of ['tenant_id', 'installation_id', 'instance_id', 'target']) assert.match(input[field], /^[a-zA-Z0-9_.:-]{1,128}$/);
  publicOrigin(input.public_url);
  for (const field of ['identity_file', 'state_file']) assert.ok(input[field]?.startsWith('/'));
  assert.ok(input.artifacts && Object.keys(input.artifacts).length > 0);
  assert.ok(input.artifact_digests && Object.keys(input.artifact_digests).length > 0);
  for (const value of Object.values(input.artifact_digests)) assert.match(value, digest);
  if (mode === 'seed') {
    assert.ok(['general-release', 'early-release'].includes(input.initial_track));
    assert.match(input.initial_manifest_digest, digest);
  }
  assert.ok(input.feature_flags && Object.values(input.feature_flags).every(value => typeof value === 'boolean'));
  assert.ok(Number.isInteger(input.timeout_seconds ?? 180) && (input.timeout_seconds ?? 180) >= 30 && (input.timeout_seconds ?? 180) <= 300);
  if (input.dependency_preparation) validatePreparation(input.dependency_preparation);
  if (mode === 'qualify') {
    assert.match(input.evidence_uri, /^gs:\/\/[^/]+\/[^?#]+$/);
    assert.match(input.initial_evidence_uri, /^gs:\/\/[^/]+\/[^?#]+$/);
    assert.notEqual(input.evidence_uri, input.initial_evidence_uri);
    const preview = input.preview;
    assert.ok(preview, 'A release-owned running sandbox preview fixture is required.');
    assert.match(preview.conversation_id, uuid);
    assert.match(preview.sandbox_name, /^[a-z0-9][a-z0-9-]{0,62}$/);
    assert.ok(Number.isInteger(preview.port) && preview.port > 0 && preview.port <= 65535);
    assert.match(preview.body_marker, /^[a-zA-Z0-9._:-]{8,128}$/);
    if (input.stage === 'early-release') {
      assert.ok(input.peer && input.peer.tenant_id !== input.tenant_id);
      assert.notEqual(publicOrigin(input.peer.public_url), publicOrigin(input.public_url));
      assert.match(input.peer.thread_id, uuid);
    }
  }
  if (mode === 'prepare-model') {
    assert.ok(['developer-preview', 'early-release'].includes(input.stage), 'Model setup requires the installed preview or early candidate.');
    assert.match(input.release_id, digest);
    assert.match(input.tenant_id, new RegExp(`^rt-${input.release_id.slice(0, 12)}-(p|e1|e2)$`), 'Model setup is limited to release-owned tenants.');
    validateModelConnection(input.model_connection);
  }
  return input;
}
export function validateModelConnection(value) {
  assert.deepEqual(Object.keys(value ?? {}).sort(), ['binding', 'label', 'operation_id']);
  assert.match(value.operation_id, uuid);
  assert.ok(typeof value.label === 'string' && value.label.trim() === value.label && value.label.length > 0 && value.label.length <= 120);
  const binding = value.binding;
  assert.deepEqual(Object.keys(binding ?? {}).sort(), ['location', 'model_id', 'project_id', 'service_account']);
  assert.match(binding.project_id, /^[a-z][a-z0-9-]{4,28}[a-z0-9]$/);
  assert.match(binding.location, /^[a-z][a-z0-9-]{0,62}$/);
  assert.match(binding.model_id, /^[A-Za-z0-9._-]{1,128}$/);
  assert.ok(typeof binding.service_account === 'string' && binding.service_account.endsWith(`@${binding.project_id}.iam.gserviceaccount.com`));
  return value;
}
export async function prepareModelConnection(context, config, session, state) {
  const expected = validateModelConnection(config.model_connection);
  const org = state.organization_id;
  assert.match(org, uuid);
  assert.equal(state.actor_id, session.user.id, 'Model setup identity differs from the seeded owner.');
  assert.ok(session.organizations.some(item => item.id === org), 'Model organization is not in the authenticated session.');
  assert.match(session.writeHeader, /^x-[a-z0-9-]+$/, 'No installed client CSRF contract.');
  const headers = {Origin: publicOrigin(config.public_url), [session.writeHeader]: session.csrfToken};
  const path = `/api/v1/organizations/${org}/model-connections`;
  const verify = connection => {
    assert.equal(connection.id, expected.operation_id);
    assert.equal(connection.provider, 'google.vertex.chat');
    assert.equal(connection.ownership, 'platform');
    assert.equal(connection.label, expected.label);
    assert.equal(connection.state, 'active');
    assert.equal(connection.revision, 1);
    assert.deepEqual(connection.binding, expected.binding);
    return connection;
  };
  verify(await json(await context.request.post(path, {headers, data: {
    provider: 'google.vertex.chat', label: expected.label, operationId: expected.operation_id,
  }})));
  const selected = verify(await json(await context.request.post(`${path}/${expected.operation_id}`, {
    headers, data: {action: 'select', revision: 1},
  })));
  assert.equal(selected.selected, true);
  const listed = await json(await context.request.get(path));
  assert.ok(Array.isArray(listed.connections));
  const current = listed.connections.filter(item => item.provider === 'google.vertex.chat' && item.selected);
  assert.equal(current.length, 1, 'Exactly one Google connection must be selected.');
  verify(current[0]);
  return {schema_version: 1, tenant_id: config.tenant_id, release_id: config.release_id,
    manifest_digest: config.manifest_digest, organization_id: org, connection_id: selected.id,
    revision: selected.revision, binding: selected.binding, configured_at: Math.floor(Date.now() / 1000)};
}
/** Native completed tool output is the proof, never the assistant's prose. */
export function sandboxProof(events, marker) {
  const failure = events.find(event => ['session.failed', 'session.cancelled'].includes(event.type));
  assert.ok(!failure, `Native agent session failed: ${String(failure?.data?.message ?? failure?.data?.code ?? failure?.type).slice(0, 2000)}`);
  const index = events.findIndex(event => event.type === 'message.received' && event.data?.message?.includes(marker));
  if (index < 0) return null;
  const turn = events[index].data?.turnId;
  if (!turn) return null;
  const current = events.slice(index).filter(event => event.data?.turnId === turn);
  assert.ok(!current.some(event => ['turn.failed', 'session.failed', 'turn.cancelled', 'session.cancelled'].includes(event.type)), 'Agent execution failed.');
  const requests = new Map(); let proof;
  for (const event of current) {
    for (const action of event.type === 'actions.requested' ? event.data?.actions ?? [] : []) if (action.kind === 'tool-call') requests.set(`${event.data?.sequence}:${action.callId}`, action);
    const result = event.data?.result; const request = requests.get(`${event.data?.sequence}:${result?.callId}`);
    if (event.type !== 'action.result' || event.data?.status !== 'completed' || result?.kind !== 'tool-result' || result.isError || !request) continue;
    if (result.toolName !== request.toolName || request.toolName !== 'knowledge_files' || request.input?.action !== 'list') continue;
    let output = result.output;
    if (typeof output === 'string') { try { output = JSON.parse(output); } catch { continue; } }
    if (typeof output?.sandboxId === 'string' && output.sandboxId.length > 0 && Array.isArray(output.files)) proof = {call_id: result.callId, sandbox_id: output.sandboxId, event_id: event.meta?.id};
  }
  return proof && current.some(event => event.type === 'turn.completed') ? proof : null;
}
export function initialInstalledProof(features, expected) {
  assert.equal(features?.track, expected.initial_track, 'Initial installed track differs.');
  assert.equal(features?.manifest_digest, expected.initial_manifest_digest, 'Initial installed digest differs.');
  return {track: features.track, manifest_digest: features.manifest_digest};
}
export async function waitForInstalled(read, verify, timeoutMs, pause) {
  const deadline = Date.now() + timeoutMs;
  let failure;
  for (;;) {
    if (failure && Date.now() >= deadline) throw failure;
    const value = await read();
    try {
      const proof = verify(value);
      if (Date.now() > deadline) throw new Error('Public installation readiness timed out.');
      return proof;
    }
    catch (error) {
      if (error.code !== 'ERR_ASSERTION' || Date.now() >= deadline) throw error;
      failure = error;
    }
    await pause(Math.max(1, Math.min(1000, deadline - Date.now())));
  }
}
export function installedProof(report, features, expected) {
  const status = report.status;
  assert.ok(status, 'Installed release status is unavailable.');
  assert.equal(status.installed_track, expected.stage); assert.equal(status.manifest_digest, expected.manifest_digest);
  if (expected.target === 'kubernetes-linux-x86_64') {
    assert.deepEqual(report.supported_actions, ['check', 'track', 'automatic'], 'Expected the hosted updater contract.');
    if (status.installed?.target !== undefined) assert.equal(status.installed.target, expected.target);
  } else assert.equal(status.installed?.target, expected.target);
  assert.deepEqual(status.installed?.artifacts, expected.artifacts); assert.deepEqual(status.feature_flags, expected.feature_flags);
  assert.equal(features.track, expected.stage); assert.equal(features.manifest_digest, expected.manifest_digest);
  for (const [key, value] of Object.entries(features.flags)) assert.equal(value, expected.feature_flags[key] ?? false);
  assert.ok(Object.keys(status.artifact_digests ?? {}).length > 0, 'Installed artifact digest proof is missing.');
  for (const value of Object.values(status.artifact_digests)) assert.match(value, digest);
  assert.deepEqual(status.artifact_digests, expected.artifact_digests);
  assert.ok(!status.error, 'Installed updater reports an error.');
  assert.ok(!['failed', 'held', 'recovery_required', 'restarting', 'downloading'].includes(status.phase));
  return {artifacts: status.installed.artifacts, feature_flags: status.feature_flags, artifact_digests: status.artifact_digests};
}
async function privateJson(path) {
  const info = await stat(path);
  assert.ok(info.isFile() && info.size <= 1024 * 1024 && (info.mode & 0o077) === 0, 'Private input must be a bounded owner-only file.');
  return JSON.parse(await readFile(path, 'utf8'));
}
async function save(path, value) { const temporary = `${path}.${randomUUID()}.tmp`; await writeFile(temporary, JSON.stringify(value, null, 2) + '\n', {mode: 0o600, flag: 'wx'}); await rename(temporary, path); }
async function json(response) {
  if (response.status() !== 200) {
    const content = await response.text();
    let detail; try { const error = JSON.parse(content).error; detail = typeof error === 'string' ? error : error?.message; } catch {}
    const title = content.match(/<title>([^<]{1,200})<\/title>/i)?.[1] ?? detail?.slice(0, 512) ?? response.headers()['content-type'];
    assert.fail(`Unexpected HTTP ${response.status()} from ${new URL(response.url()).pathname} (${title}).`);
  }
  return response.json();
}
export function validateIdentity(identity, tenantOrigin) {
  assert.ok(identity && typeof identity === 'object' && !Array.isArray(identity));
  assert.ok(typeof (identity.email || identity.username) === 'string' && /^[^\r\n]{1,254}$/.test(identity.email || identity.username));
  assert.ok(typeof identity.password === 'string' && identity.password.length > 0 && identity.password.length <= 1024);
  if (identity.provider !== undefined) {
    assert.ok(typeof identity.provider === 'string' && /^[A-Za-z0-9][A-Za-z0-9 ._()-]{0,79}$/.test(identity.provider));
    const issuer = publicOrigin(identity.issuer_origin);
    assert.notEqual(issuer, publicOrigin(tenantOrigin), 'Federated identity requires its explicitly trusted authority origin.');
    const login = identity.login_origin === undefined ? issuer : publicOrigin(identity.login_origin);
    assert.notEqual(login, publicOrigin(tenantOrigin), 'Federated credentials require the explicitly trusted login origin.');
    return {provider: identity.provider, credentialOrigin: login};
  }
  assert.equal(identity.issuer_origin, undefined, 'An issuer origin requires an explicit provider.');
  assert.equal(identity.login_origin, undefined, 'A login origin requires an explicit provider.');
  return {credentialOrigin: publicOrigin(tenantOrigin)};
}
export function firstPartyMatcher(tenantOrigin, identity, prefix = 'pv') {
  const tenant = publicOrigin(tenantOrigin);
  const authority = validateIdentity(identity, tenantOrigin).credentialOrigin;
  const origins = new Set([tenant, authority]);
  if (identity.provider) origins.add(publicOrigin(identity.issuer_origin));
  return value => {
    const url = new URL(value);
    if (origins.has(url.origin)) return true;
    return previewOriginMatches(value, tenant, prefix);
  };
}
export function redactedFailure(error, identity) {
  const redact = value => {
    let text = String(value ?? '');
    for (const secret of [identity.password, identity.email, identity.username].filter(Boolean)) {
      for (const variant of new Set([secret, JSON.stringify(secret).slice(1, -1), encodeURIComponent(secret)])) text = text.split(variant).join('[redacted]');
    }
    return text.slice(0, 24000);
  };
  return {name: redact(error.name), message: redact(error.message), stack: redact(error.stack)};
}
async function authenticate(page, context, config, identity) {
  const binding = validateIdentity(identity, config.public_url);
  await page.goto(config.public_url);
  if (binding.provider) {
    const ready = identity.login_origin ? [page.waitForResponse(response =>
      new URL(response.url()).origin === binding.credentialOrigin && new URL(response.url()).pathname === '/auth/options'
    ).then(async response => { assert.ok(response.ok(), 'Login options failed.'); await response.finished(); })] : [];
    await Promise.all([page.waitForURL(url => url.origin === binding.credentialOrigin), ...ready,
      page.getByRole('button', {name: `Continue with ${binding.provider}`, exact: true}).click()]);
  }
  const atCredentialOrigin = () => assert.equal(new URL(page.url()).origin, binding.credentialOrigin, 'Refusing credentials on an unconfigured login origin.');
  // Bind the actual password submission as well as the displayed form. A
  // cross-origin provider redirect never receives the fixture password.
  const guard = async route => {
    if (new URL(route.request().url()).origin !== binding.credentialOrigin) await route.abort('blockedbyclient');
    else await route.continue();
  };
  await context.route('**/auth/password', guard);
  try {
    atCredentialOrigin(); await page.getByLabel('Email', {exact: true}).fill(identity.email || identity.username);
    atCredentialOrigin(); await page.getByLabel('Password', {exact: true}).fill(identity.password);
    atCredentialOrigin();
    const [login] = await Promise.all([
      page.waitForResponse(response => new URL(response.url()).origin === binding.credentialOrigin && new URL(response.url()).pathname === '/auth/password' && response.request().method() === 'POST'),
      page.getByRole('button', {name: 'Sign in', exact: true}).click(),
    ]);
    assert.ok(login.ok(), `Normal password sign-in returned HTTP ${login.status()}.`);
    await page.waitForURL(url => url.origin === publicOrigin(config.public_url));
    await page.getByRole('button', {name: /^Account menu for /}).waitFor();
  } finally { await context.unroute('**/auth/password', guard); }
  assert.equal(new URL(page.url()).origin, publicOrigin(config.public_url));
  const session = await json(await context.request.get('/auth/session'));
  assert.ok(uuid.test(session.user?.id) && session.organizations?.length && session.csrfToken); return session;
}
async function signOut(page, config) {
  await page.goto(config.public_url);
  await page.getByRole('button', {name: /^Account menu for /}).click();
  const [response] = await Promise.all([
    page.waitForResponse(value => new URL(value.url()).origin === publicOrigin(config.public_url) && new URL(value.url()).pathname === '/auth/session/end'),
    page.getByRole('menuitem', {name: 'Sign out', exact: true}).click(),
  ]);
  assert.equal(response.status(), 200);
}

export function conversationContext(conversation, session, previous = {}) {
  assert.match(session.user?.id, uuid);
  assert.match(conversation.id, uuid); assert.match(conversation.orgId, uuid);
  assert.ok(session.organizations.some(organization => organization.id === conversation.orgId));
  assert.match(conversation.projectId, uuid, 'Release test conversation requires its actual project identity.');
  if (previous.actor_id) assert.equal(previous.actor_id, session.user.id, 'Seed identity changed.');
  if (previous.organization_id) assert.equal(previous.organization_id, conversation.orgId);
  if (previous.conversation_id) assert.equal(previous.conversation_id, conversation.id);
  if (Object.hasOwn(previous, 'project_id')) assert.equal(previous.project_id, conversation.projectId);
  return {actor_id: session.user.id, organization_id: conversation.orgId, conversation_id: conversation.id, project_id: conversation.projectId};
}
export function clientWriteHeader(headers, session) {
  const names = Object.entries(headers).filter(([name, value]) => /^x-[a-z0-9-]+$/i.test(name) && value === session.csrfToken).map(([name]) => name.toLowerCase());
  assert.ok(names.length <= 1, 'Ambiguous installed client write contract.');
  return names[0];
}
function writeContract(config, session, state) {
  if (!session.writeHeader) return state;
  return {...state, client_write_header: {manifest_digest: config.manifest_digest, name: session.writeHeader}};
}
async function createProject(page, config, org, name) {
  await page.getByRole('button', {name: /^Account menu for /}).click();
  await page.getByRole('menuitem', {name: 'Settings', exact: true}).click();
  const dialog = page.getByRole('dialog', {name: 'Settings', exact: true});
  await dialog.getByRole('button', {name: 'Projects', exact: true}).click();
  await dialog.getByRole('button', {name: 'Add project', exact: true}).click();
  await dialog.getByLabel('Name', {exact: true}).fill(name);
  const [response] = await Promise.all([
    page.waitForResponse(value => new URL(value.url()).origin === publicOrigin(config.public_url) && new URL(value.url()).pathname === `/api/v1/admin/organizations/${org}/projects` && value.request().method() === 'POST'),
    dialog.getByRole('button', {name: 'Create', exact: true}).click(),
  ]);
  const result = await json(response);
  await dialog.getByRole('button', {name: 'Close settings', exact: true}).click();
  return result;
}
export async function ensureProject(context, config, session, state, create) {
  const org = state.organization_id ?? session.organizations[0].id;
  assert.ok(session.organizations.some(item => item.id === org));
  if (state.actor_id) assert.equal(state.actor_id, session.user.id, 'Seed identity changed.');
  assert.ok(!(state.conversation_id && !state.project_id), 'Existing seed conversation has no project; cannot rebind its durable identity.');
  const key = sha(`${config.release_id}:${config.tenant_id}`).slice(0, 24);
  const name = `Release qualification ${key}`;
  const projects = await json(await context.request.get(`/api/v1/projects?orgId=${encodeURIComponent(org)}`));
  assert.ok(Array.isArray(projects));
  const matches = projects.filter(project => project.orgId === org && project.name === name);
  assert.ok(matches.length <= 1, 'Duplicate release-owned projects.');
  let project = matches[0];
  if (state.project_id) assert.equal(project?.id, state.project_id, 'Seed project identity changed.');
  if (!project) {
    assert.equal(typeof create, 'function', 'Project creation requires the installed client UI.');
    const created = await create(org, name);
    project = {id: created.id, orgId: org, name};
  }
  assert.match(project.id, uuid);
  const saved = writeContract(config, session, {...state, actor_id: session.user.id, organization_id: org, project_id: project.id, project_name: name});
  await save(config.state_file, saved);
  return saved;
}
async function ensureConversation(context, config, session, state) {
  let conversation;
  if (state.conversation_id) conversation = await json(await context.request.get(`/api/v1/conversations/${state.conversation_id}`));
  else {
    assert.ok(session.writeHeader, 'No verified installed client write contract.');
    const id = sha(`${config.release_id}:${config.tenant_id}:${state.project_id}:conversation`);
    const operationId = `${id.slice(0, 8)}-${id.slice(8, 12)}-4${id.slice(13, 16)}-8${id.slice(17, 20)}-${id.slice(20, 32)}`;
    conversation = await json(await context.request.post('/api/v1/conversations', {headers: {Origin: publicOrigin(config.public_url), [session.writeHeader]: session.csrfToken}, data: {orgId: state.organization_id, projectId: state.project_id, operationId}}));
  }
  const saved = {...state, ...conversationContext(conversation, session, state)};
  await save(config.state_file, saved);
  return saved;
}
export async function ensureAgentConversation(context, config, session, state) {
  assert.ok(session.writeHeader, 'No verified installed client write contract.');
  assert.match(config.evidence_uri, /^gs:\/\/[^/]+\/[^?#]+$/);
  const previous = state.agent_conversations?.[config.stage];
  const saved = previous?.evidence_uri === config.evidence_uri ? previous : undefined;
  if (saved) assert.equal(saved.manifest_digest, config.manifest_digest, 'Agent stage candidate changed.');
  const id = sha(`${config.release_id}:${config.tenant_id}:${config.stage}:${config.manifest_digest}:${config.evidence_uri}:agent-conversation`);
  const operationId = `${id.slice(0, 8)}-${id.slice(8, 12)}-4${id.slice(13, 16)}-8${id.slice(17, 20)}-${id.slice(20, 32)}`;
  const conversation = saved
    ? await json(await context.request.get(`/api/v1/conversations/${saved.conversation_id}`))
    : await json(await context.request.post('/api/v1/conversations', {headers: {Origin: publicOrigin(config.public_url), [session.writeHeader]: session.csrfToken}, data: {orgId: state.organization_id, projectId: state.project_id, operationId}}));
  assert.equal(conversation.scope, 'personal');
  const {conversation_id: originalConversation, ...owner} = state;
  const agent = conversationContext(conversation, session, saved ? {...owner, conversation_id: saved.conversation_id} : owner);
  assert.notEqual(agent.conversation_id, originalConversation, 'Agent operation must preserve the seeded conversation.');
  await save(config.state_file, {...state, agent_conversations: {...state.agent_conversations, [config.stage]: {manifest_digest: config.manifest_digest, evidence_uri: config.evidence_uri, conversation_id: agent.conversation_id}}});
  return {...state, ...agent};
}
async function openLinks(page) {
  await page.getByRole('button', {name: 'Add to thread', exact: true}).click();
  await page.getByRole('menuitem', {name: 'Add link', exact: true}).click();
}
async function seed(page, context, config, session, state) {
  const marker = `Release qualification ${sha(`${config.release_id}:${config.tenant_id}`).slice(0, 24)}`;
  const threads = await json(await context.request.get(`/api/v1/threads?orgId=${encodeURIComponent(state.organization_id)}&projectId=${encodeURIComponent(state.project_id)}`));
  const rows = Array.isArray(threads) ? threads : threads.threads; assert.ok(Array.isArray(rows));
  const existing = rows.filter(thread => thread.title === marker); assert.ok(existing.length <= 1, 'Duplicate release-owned seed threads.');
  if (state.thread_id || existing.length) {
    state.thread_id ??= existing[0].id; await page.goto(`${config.public_url}/#thread=${state.thread_id}`);
  } else {
    await page.getByRole('button', {name: 'New thread', exact: true}).first().click();
    await page.getByRole('combobox', {name: 'Project', exact: true}).click();
    await page.getByRole('option', {name: state.project_name, exact: true}).click();
    await page.getByRole('combobox', {name: 'What do you want to work on?'}).fill(marker);
    await page.getByRole('button', {name: 'Start thread', exact: true}).click();
    await page.getByRole('heading', {name: marker, exact: true}).waitFor();
    state.thread_id = new URLSearchParams(new URL(page.url()).hash.slice(1)).get('thread');
    assert.match(state.thread_id, uuid); await save(config.state_file, state);
  }
  await page.getByRole('heading', {name: marker, exact: true}).waitFor();
  const link = `https://example.com/release-qualification/${sha(config.release_id).slice(0, 16)}`;
  const thread = await json(await context.request.get(`/api/v1/threads/${state.thread_id}`)); assert.equal(thread.title, marker);
  assert.equal(thread.projectId, state.project_id); assert.equal(thread.orgId, state.organization_id);
  await openLinks(page);
  if (!thread.jobs?.context?.some(item => item.url === link)) {
    await page.getByRole('button', {name: 'Add link', exact: true}).click();
    await page.getByRole('textbox', {name: 'Link URL'}).fill(link);
    await page.getByRole('button', {name: 'Add link', exact: true}).last().click();
  }
  await page.locator(`a[href="${link}"]`).waitFor();
  await page.reload(); await page.getByRole('heading', {name: marker, exact: true}).waitFor();
  await openLinks(page); await page.locator(`a[href="${link}"]`).waitFor();
  const persisted = await json(await context.request.get(`/api/v1/threads/${state.thread_id}`));
  assert.equal(persisted.title, marker); assert.equal(persisted.projectId, state.project_id); assert.ok(persisted.jobs.context.some(item => item.url === link));
  await save(config.state_file, writeContract(config, session, state)); return {thread_id: state.thread_id};
}
export function agentMessageIdentity(config, conversationId) {
  const marker = `release-smoke-${sha(`${config.release_id}:${config.stage}:${config.tenant_id}:${config.workflow_run_id}:${conversationId}`).slice(0, 24)}`;
  const hash = sha(marker);
  return {marker, operationId: `${hash.slice(0, 8)}-${hash.slice(8, 12)}-4${hash.slice(13, 16)}-8${hash.slice(17, 20)}-${hash.slice(20, 32)}`};
}
async function agentOperation(page, context, config, session, state) {
  const {marker, operationId: messageOperation} = agentMessageIdentity(config, state.conversation_id);
  let conversation = await json(await context.request.get(`/api/v1/conversations/${state.conversation_id}`));
  const alreadySent = (conversation.events ?? []).some(event => event.type === 'message.received' && event.data?.message?.includes(marker));
  await page.goto(`${config.public_url}/#system`);
  const text = `Release qualification ${marker}. Perform exactly one bounded read: call knowledge_files with action list to refresh the current team's knowledge in your OpenShell workspace, then report completion and this marker. Do not create, edit, publish, delegate, or start any other work.`;
  await page.evaluate(({key, id, pendingKey, pending}) => {
    sessionStorage.setItem(key, id);
    if (pending) sessionStorage.setItem(pendingKey, JSON.stringify(pending));
  }, {key: `studio:${session.user.id}:${state.organization_id}:chief`, id: state.conversation_id,
      pendingKey: `studio:${session.user.id}:operation:chief-message:${state.conversation_id}`,
      pending: alreadySent ? null : {operationId: messageOperation, value: {text}}});
  await page.reload();
  if (!alreadySent) {
    const [response] = await Promise.all([
      page.waitForResponse(value => new URL(value.url()).pathname === `/api/v1/conversations/${state.conversation_id}/messages` && value.request().method() === 'POST'),
      page.getByRole('button', {name: 'Retry message', exact: true}).click(),
    ]);
    await json(response);
  }
  const until = Date.now() + (config.timeout_seconds ?? 180) * 1000;
  while (Date.now() < until) {
    conversation = await json(await context.request.get(`/api/v1/conversations/${state.conversation_id}`));
    const proof = sandboxProof(conversation.events ?? [], marker); if (proof) return {...proof, conversation_id: state.conversation_id};
    await page.waitForTimeout(2000);
  }
  throw new Error('Bounded agent/OpenShell operation did not finish with native tool evidence.');
}
export function validatePreparation(input) {
  assert.ok(input && ['linux/arm64', 'linux/amd64'].includes(input.platform));
  assert.ok(Number.isInteger(input.timeout_seconds) && input.timeout_seconds >= 60 && input.timeout_seconds <= 1800);
  assert.ok(Array.isArray(input.fixtures) && input.fixtures.length === 2, 'Qualification requires both source providers.');
  assert.deepEqual(input.fixtures.map(item => item.provider).sort(), ['github', 'our_git']);
  for (const fixture of input.fixtures) {
    assert.match(fixture.repository, /^[a-zA-Z0-9_.-]+\/[a-zA-Z0-9_.-]+$/);
    assert.match(fixture.branch, /^[a-zA-Z0-9][a-zA-Z0-9_./-]{0,200}$/);
    assert.match(fixture.revision, /^[a-f0-9]{40}$/);
    if (fixture.credential_file) {
      assert.equal(fixture.provider, 'our_git');
      assert.ok(fixture.credential_file.startsWith('/'));
    }
  }
  return input;
}
export function delegationProof(events, marker) {
  const start = events.findIndex(event => event.type === 'message.received' && event.data?.message?.includes(marker));
  if (start < 0) return null;
  const turn = events[start].data?.turnId;
  if (!turn) return null;
  const requests = new Map();
  for (const event of events.slice(start).filter(event => event.data?.turnId === turn)) {
    assert.ok(!['turn.failed', 'session.failed', 'turn.cancelled'].includes(event.type), 'Fixture delegation failed.');
    for (const action of event.type === 'actions.requested' ? event.data?.actions ?? [] : []) if (action.kind === 'tool-call') requests.set(`${event.data.sequence}:${action.callId}`, action);
    const result = event.data?.result, request = requests.get(`${event.data?.sequence}:${result?.callId}`);
    if (event.type !== 'action.result' || event.data?.status !== 'completed' || result?.kind !== 'tool-result' || result.isError || !request || request.toolName !== result.toolName || request.toolName !== 'create_thread') continue;
    let value = result.output;
    if (typeof value === 'string') { try { value = JSON.parse(value); } catch { continue; } }
    if (uuid.test(value?.threadId) && value.scopeBinding) return {thread_id: value.threadId, call_id: result.callId, event_id: event.meta?.id};
  }
  return null;
}
export function dependencyRunProof(thread, fixture, phase, platform) {
  const command = ['python3', 'qualification.py', '--phase', phase, '--platform', platform];
  const runs = thread.teamWork?.validationRuns ?? [];
  for (const run of runs) {
    if (JSON.stringify(run.command) !== JSON.stringify(command)) continue;
    assert.equal(run.exitCode, 0, 'Fixture validation did not pass.');
    const revisions = Object.values(run.revisions ?? {});
    assert.ok(revisions.some(value => value.commit === fixture.revision && value.dirty === false), 'Fixture source revision is not the pinned clean checkout.');
    const lines = (run.outputTail ?? '').split('\n').filter(line => line.startsWith('DEPENDENCY_PREPARATION_PROOF='));
    assert.equal(lines.length, 1, 'Missing runtime-recorded dependency proof.');
    const proof = JSON.parse(lines[0].slice('DEPENDENCY_PREPARATION_PROOF='.length));
    assert.equal(proof.schema_version, 1); assert.equal(proof.phase, phase); assert.equal(proof.platform, platform);
    assert.deepEqual(Object.keys(proof.ecosystems).sort(), ['go', 'node', 'python', 'rust']);
    for (const value of Object.values(proof.ecosystems)) {
      assert.equal(value.tests_passed, true);
      assert.ok(Number.isFinite(value.elapsed_ms) && value.elapsed_ms > 0);
      assert.ok(Number.isFinite(value.disk_bytes) && value.disk_bytes >= 0);
    }
    const starts = thread.teamWork.startImages ?? [];
    assert.equal(proof.generation, run.generation);
    assert.equal(proof.thread_id, thread.id ?? thread.threadId);
    assert.ok(typeof proof.sandbox_id === 'string' && proof.sandbox_id.length > 0);
    const start = starts.find(value => value.sandboxId === proof.sandbox_id && value.generation <= run.generation);
    assert.ok(start && start.source === 'thread-image', 'Fixture did not use the standard image.');
    assert.equal(start.dependencyPreparation?.status, phase === 'warm' ? 'reused' : 'installing_normally');
    const receipts = start.dependencyPreparation.preparations ?? [];
    if (phase === 'warm') assert.ok(receipts.some(value => value.status === 'reused' && digest.test(value.build_id)), 'Warm thread has no successful artifact receipt.');
    return {validation_operation_id: run.operationId, command, revisions: run.revisions, started_at: run.startedAt, finished_at: run.finishedAt, start_image: start, metrics: proof};
  }
  return null;
}
async function selectDependencySource(page, context, config, state, fixture) {
  await page.goto(`${config.public_url}/#settings/projects/${state.project_id}/source`);
  const picker = page.getByRole('combobox', {name: 'Source provider settings'});
  await picker.click(); await page.getByRole('option', {name: fixture.provider === 'github' ? 'GitHub' : 'Our Git', exact: true}).click();
  if (fixture.provider === 'github') {
    await page.getByRole('button', {name: 'Choose', exact: true}).click();
    await page.getByRole('checkbox', {name: fixture.repository, exact: true}).check();
    await page.getByRole('textbox', {name: `${fixture.repository} base branch`, exact: true}).fill(fixture.branch);
    await page.getByRole('button', {name: 'Save', exact: true}).click();
    await page.getByText('Repositories saved.', {exact: true}).waitFor();
  } else {
    await page.getByRole('button', {name: fixture.credential_file ? 'Connect repository' : 'Connect with installation access', exact: true}).click();
    await page.getByLabel('Repository', {exact: true}).fill(fixture.repository);
    await page.getByLabel('Base branch', {exact: true}).fill(fixture.branch);
    if (fixture.credential_file) {
      const credential = await privateJson(fixture.credential_file);
      assert.ok(typeof credential.token === 'string' && credential.token.length > 0);
      await page.getByLabel('Delivery access token', {exact: true}).fill(credential.token);
    }
    await page.getByRole('button', {name: 'Connect and use repository', exact: true}).click();
    await page.getByText('Our Git source selected. New threads use this repository.', {exact: true}).waitFor();
  }
  const source = await json(await context.request.get(`/api/v1/admin/organizations/${state.organization_id}/projects/${state.project_id}/source`));
  assert.ok(source.repositories.some(value => value.fullName === fixture.repository && value.defaultBranch === fixture.branch), 'Source selection was not retained.');
  return source.repositories;
}
async function dependencyThread(page, context, config, session, state, fixture, phase) {
  const started = Date.now();
  const stageConfig = {...config, evidence_uri: `${config.evidence_uri}/dependencies/${fixture.provider}/${phase}`};
  const agent = await ensureAgentConversation(context, stageConfig, session, state);
  const {marker, operationId} = agentMessageIdentity({...stageConfig, stage: `${config.stage}-${phase}`}, agent.conversation_id);
  const command = ['python3', 'qualification.py', '--phase', phase, '--platform', config.dependency_preparation.platform];
  const text = `Release qualification ${marker}. Create exactly one new Delivery thread in project ${state.project_id} using create_thread and an accepted scope. Task: in the selected repository ${fixture.repository} at ${fixture.revision}, run exactly ${JSON.stringify(command)} through the runtime validation tool so System records argv, exit status, code revision and output. This is a read-only dependency qualification task. Do not modify tracked source, publish, merge, deploy, or reuse an existing thread. Let the fixture install dependencies and execute its tests; do not pre-install dependencies yourself. Do not fabricate evidence. Return the actual thread receipt.`;
  await page.goto(`${config.public_url}/#system`);
  await page.evaluate(({key, id, pendingKey, pending}) => { sessionStorage.setItem(key, id); sessionStorage.setItem(pendingKey, JSON.stringify(pending)); }, {
    key: `studio:${session.user.id}:${state.organization_id}:chief`, id: agent.conversation_id,
    pendingKey: `studio:${session.user.id}:operation:chief-message:${agent.conversation_id}`, pending: {operationId, value: {text}},
  });
  await page.reload();
  const [response] = await Promise.all([
    page.waitForResponse(value => new URL(value.url()).pathname === `/api/v1/conversations/${agent.conversation_id}/messages` && value.request().method() === 'POST'),
    page.getByRole('button', {name: 'Retry message', exact: true}).click(),
  ]); await json(response);
  const deadline = Date.now() + config.dependency_preparation.timeout_seconds * 1000;
  let delegation;
  while (Date.now() < deadline) {
    if (!delegation) delegation = delegationProof((await json(await context.request.get(`/api/v1/conversations/${agent.conversation_id}`))).events ?? [], marker);
    if (delegation) {
      const thread = await json(await context.request.get(`/api/v1/threads/${delegation.thread_id}`));
      assert.equal(thread.projectId, state.project_id); assert.equal(thread.orgId, state.organization_id);
      const proof = dependencyRunProof(thread, fixture, phase, config.dependency_preparation.platform);
      if (proof) return {...delegation, ...proof, startup_to_passing_test_ms: Date.parse(proof.finished_at) - started};
    }
    await page.waitForTimeout(2000);
  }
  throw new Error(`Dependency ${phase} Delivery did not produce runtime evidence.`);
}
async function dependencyPreparation(page, context, config, session, state, output) {
  const settings = validatePreparation(config.dependency_preparation);
  const fixtures = [];
  for (const fixture of settings.fixtures) {
    await page.goto(`${config.public_url}/#system`);
    const fixtureConfig = {...config, release_id: `${config.release_id}-${fixture.provider}`, state_file: join(output, `${fixture.provider}-state.json`)};
    const project = await ensureProject(context, fixtureConfig, session, {organization_id: state.organization_id}, (org, name) => createProject(page, config, org, name));
    const sourceStarted = Date.now();
    const source = await selectDependencySource(page, context, config, project, fixture);
    const cold = await dependencyThread(page, context, config, session, project, fixture, 'cold');
    cold.source_to_passing_test_ms = Date.parse(cold.finished_at) - sourceStarted;
    fixtures.push({fixture, project, source, cold});
  }
  await save(join(output, 'dependency-preparation-cold.json'), {schema_version: 1, release_id: config.release_id, tenant_id: config.tenant_id, manifest_digest: config.manifest_digest, fixtures});
  const deadline = Date.now() + settings.timeout_seconds * 1000;
  for (const entry of fixtures) {
    for (;;) {
      const prepared = await json(await context.request.get(`/api/v1/organizations/${entry.project.organization_id}/projects/${entry.project.project_id}/dependency-preparations`));
      const complete = prepared.preparations.filter(item => item.status?.result?.outcome?.status === 'succeeded' && item.platform === settings.platform);
      if (['python', 'node', 'rust', 'go'].every(ecosystem => complete.some(item => item.ecosystem === ecosystem))) { entry.preparations = complete; break; }
      assert.ok(Date.now() < deadline, 'Background dependency preparation did not complete.');
      await page.waitForTimeout(2000);
    }
    entry.warm = await dependencyThread(page, context, config, session, entry.project, entry.fixture, 'warm');
    assert.notEqual(entry.cold.thread_id, entry.warm.thread_id);
    assert.ok(entry.warm.startup_to_passing_test_ms > 0 && entry.warm.startup_to_passing_test_ms < entry.cold.startup_to_passing_test_ms, 'Prepared thread did not improve startup-to-passing-test time.');
    for (const ecosystem of ['python', 'rust', 'go']) assert.ok(entry.warm.metrics.ecosystems[ecosystem].elapsed_ms < entry.cold.metrics.ecosystems[ecosystem].elapsed_ms, `${ecosystem} preparation did not improve measured test time.`);
  }
  return {platform: settings.platform, fixtures};
}
async function previewOperation(page, context, config, state) {
  await page.goto(`${config.public_url}/sandbox-previews`);
  const conversations = await json(await context.request.get(`/sandbox-previews/conversations?org_id=${encodeURIComponent(state.organization_id)}`));
  const selected = conversations.findIndex(item => item.id === config.preview.conversation_id);
  assert.ok(selected >= 0, 'The enrolled preview conversation is not authorized.');
  await page.getByRole('combobox', {name: 'Conversation', exact: true}).click();
  await page.getByRole('option').nth(selected).click();
  await page.getByLabel('Sandbox', {exact: true}).fill(config.preview.sandbox_name);
  await page.getByLabel('Port', {exact: true}).fill(String(config.preview.port));
  const popup = context.waitForEvent('page'); await page.getByRole('button', {name: 'Open preview', exact: true}).click(); const preview = await popup;
  const prefix = previewPrefix(config.preview_host_prefix, config.release_id);
  await preview.waitForURL(url => previewOriginMatches(url, config.public_url, prefix)
    && url.pathname === '/' && !url.search && !url.hash);
  const previewUrl = new URL(preview.url());
  assert.ok(previewOriginMatches(previewUrl, config.public_url, prefix), 'Preview left the enrolled cohort.');
  assert.notEqual(previewUrl.origin, publicOrigin(config.public_url));
  await preview.getByText(config.preview.body_marker, {exact: true}).waitFor(); assert.equal(await preview.evaluate(() => window.opener), null);
  const cookies = await context.cookies(preview.url());
  assert.ok(cookies.some(cookie => cookie.name === '__Host-preview' && cookie.secure && cookie.httpOnly));
  assert.ok(cookies.every(cookie => !cookie.name.includes('studio-session')));
  const url = preview.url(); await page.getByRole('button', {name: 'Revoke preview', exact: true}).click();
  await page.getByRole('button', {name: 'Revoke preview', exact: true}).waitFor({state: 'detached'});
  assert.ok([401, 403, 404].includes((await context.request.get(url)).status()), 'Revoked preview remains accessible.');
  await preview.close(); return {origin: new URL(url).origin, host_prefix: prefix, revoked: true};
}
async function denials(browser, context, config, state) {
  const anonymous = await browser.newContext({baseURL: config.public_url});
  try {
    for (const path of ['/auth/session', `/api/v1/threads/${state.thread_id}`, '/sandbox-previews/session']) assert.ok([401, 403].includes((await anonymous.request.get(path)).status()), `Anonymous access accepted at ${path}.`);
    if (config.peer) {
      assert.ok([403, 404].includes((await context.request.get(`/api/v1/threads/${config.peer.thread_id}`)).status()), 'Peer tenant thread became readable.');
      const cookies = (await context.cookies(config.public_url)).map(cookie => `${cookie.name}=${cookie.value}`).join('; ');
      const replay = await anonymous.request.get(`${publicOrigin(config.peer.public_url)}/auth/session`, {headers: {Cookie: cookies}});
      assert.ok([401, 403].includes(replay.status()), 'A session cookie authenticated a different tenant.');
    }
  } finally { await anonymous.close(); }
}
export async function execute(config, mode, output) {
  validateConfig(config, mode); await mkdir(output, {recursive: true, mode: 0o700});
  const identity = await privateJson(config.identity_file);
  const firstParty = firstPartyMatcher(config.public_url, identity, previewPrefix(config.preview_host_prefix, config.release_id));
  const {chromium} = require('playwright');
  const browser = await chromium.launch({headless: true, ...(process.env.CHROME_EXECUTABLE ? {executablePath: process.env.CHROME_EXECUTABLE} : {})});
  const context = await browser.newContext({baseURL: config.public_url, viewport: {width: 1440, height: 1000}, serviceWorkers: 'block'}); context.setDefaultTimeout(30000);
  const errors = {browser: [], resources: [], server: [], crashes: [], restarts: []}; const checks = [];
  const observed = {preview_host_prefix: previewPrefix(config.preview_host_prefix, config.release_id)}; const processIds = new Set();
  const started = Math.floor(Date.now() / 1000); let collecting = true;
  context.on('page', page => { page.on('pageerror', error => { if (collecting) errors.browser.push(error.name); }); page.on('crash', () => { if (collecting) errors.crashes.push('browser-page-crashed'); }); });
  context.on('response', response => {
    if (!collecting || !firstParty(response.url())) return;
    const path = new URL(response.url()).pathname;
    if (response.status() >= 500) errors.server.push({path, status: response.status()});
    if (response.status() >= 400 && ['script', 'stylesheet', 'font', 'image'].includes(response.request().resourceType())) errors.resources.push({path, status: response.status()});
    const identity = new URL(response.url()).origin === publicOrigin(config.public_url) && response.headers()['x-system-health-instance'];
    if (identity) {
      processIds.add(identity); if (processIds.size > 1) errors.restarts.push('studio-process-identity-changed');
      const at = Number(response.headers()['x-system-health-observed-at']);
      if (!Number.isFinite(at) || Math.abs(Date.now() / 1000 - at) > 90) errors.server.push('stale-runtime-telemetry');
    }
  });
  context.on('requestfailed', request => { if (collecting && firstParty(request.url()) && (['script', 'stylesheet', 'font', 'image'].includes(request.resourceType()) || request.failure()?.errorText !== 'net::ERR_ABORTED')) errors.resources.push({path: new URL(request.url()).pathname, error: request.failure()?.errorText}); });
  let state; let session; let failure; let modelConnection;
  async function persist(prefix, evidenceUri) {
    const finished = Math.floor(Date.now() / 1000);
    const observationSeconds = observationMinimum(config) > 0 && observed.observation_finished_at ? observed.observation_finished_at - observed.observation_started_at : 0;
    const evidence = {schema_version: 1, mode, workflow_run_id: config.workflow_run_id, release_id: config.release_id, tenant_id: config.tenant_id, stage: config.stage, manifest_digest: config.manifest_digest, public_url: publicOrigin(config.public_url), started_at: started, finished_at: finished, observation_seconds: observationSeconds, checks, errors, observed};
    const bytes = JSON.stringify(evidence, null, 2) + '\n'; const evidenceFile = join(output, `${prefix}-evidence.json`);
    await writeFile(evidenceFile, bytes, {mode: 0o600}); await chmod(evidenceFile, 0o600);
    if (mode === 'qualify') await save(join(output, `${prefix}-receipt.json`), {schema_version: 1, producer: config.producer, workflow_run_id: config.workflow_run_id, release_id: config.release_id, stage: config.stage, tenant_id: config.tenant_id, installation_id: config.installation_id, instance_id: config.instance_id, target: config.target, manifest_digest: config.manifest_digest, public_url: publicOrigin(config.public_url), artifacts: observed.installed?.artifacts ?? {}, feature_flags: observed.installed?.feature_flags ?? {}, checks, errors, started_at: started, finished_at: finished, observation_seconds: observationSeconds, evidence: {uri: evidenceUri, sha256: sha(bytes)}});
    return {evidence_file: evidenceFile, receipt_file: join(output, `${prefix}-receipt.json`)};
  }
  const clean = () => assert.ok(Object.values(errors).every(items => items.length === 0), 'Unexpected browser, resource, server, crash, or restart evidence.');
  try {
    try { state = await privateJson(config.state_file); } catch (error) { if (error.code !== 'ENOENT') throw error; state = {release_id: config.release_id, tenant_id: config.tenant_id}; }
    assert.equal(state.release_id, config.release_id); assert.equal(state.tenant_id, config.tenant_id);
    const page = await context.newPage(); observed.phase = 'sign-in';
    session = await authenticate(page, context, config, identity); checks.push('sign-in');
    observed.phase = 'installed-release';
    const installed = await waitForInstalled(async () => {
      const features = await json(await context.request.get('/api/v1/system/features'));
      if (mode === 'seed') return {features};
      const report = await json(await context.request.get('/api/v1/system/updates'));
      if (report.status?.error || ['failed', 'held', 'recovery_required'].includes(report.status?.phase)) throw new Error('Installed updater reports a failure.');
      return {report, features};
    }, value => mode === 'seed' ? initialInstalledProof(value.features, config) : installedProof(value.report, value.features, config),
    (config.timeout_seconds ?? 180) * 1000, delay => page.waitForTimeout(delay));
    if (mode === 'qualify') observed.installed = installed;
    else observed.initial = installed;
    const learned = state.client_write_header;
    if (learned?.manifest_digest === config.manifest_digest && /^x-[a-z0-9-]+$/.test(learned.name)) session.writeHeader = learned.name;
    context.on('request', request => {
      if (new URL(request.url()).origin === publicOrigin(config.public_url) && !['GET', 'HEAD', 'OPTIONS'].includes(request.method())) {
        const name = clientWriteHeader(request.headers(), session);
        if (name) session.writeHeader = name;
      }
    });
    if (mode === 'prepare-model') {
      if (!session.writeHeader) {
        await signOut(page, config);
        const writeHeader = session.writeHeader;
        assert.ok(writeHeader, 'The installed client did not supply its write contract.');
        session = await authenticate(page, context, config, identity);
        session.writeHeader = writeHeader;
      }
      observed.phase = 'model-connection';
      modelConnection = await prepareModelConnection(context, config, session, state);
      observed.model_connection = modelConnection;
    } else {
    observed.phase = 'project'; state = await ensureProject(context, config, session, state, (org, name) => createProject(page, config, org, name));
    await page.reload();
    observed.phase = 'thread'; observed.thread = await seed(page, context, config, session, state); checks.push('thread-persistence');
    state = await privateJson(config.state_file);
    if (!session.writeHeader && (!state.conversation_id || mode === 'qualify')) {
      await signOut(page, config);
      const writeHeader = session.writeHeader;
      assert.ok(writeHeader, 'The installed client did not supply its write contract.');
      session = await authenticate(page, context, config, identity);
      session.writeHeader = writeHeader;
      state = writeContract(config, session, state); await save(config.state_file, state);
    }
    observed.phase = 'conversation'; state = await ensureConversation(context, config, session, state);
    observed.conversation = {actor_id: state.actor_id, organization_id: state.organization_id, conversation_id: state.conversation_id, project_id: state.project_id};
    if (mode === 'qualify') {
      observed.phase = 'agent';
      const agentState = await ensureAgentConversation(context, config, session, state);
      observed.agent = await agentOperation(page, context, config, session, agentState); checks.push('agent-openshell');
      if (config.dependency_preparation) {
        observed.phase = 'dependency-preparation';
        observed.dependency_preparation = await dependencyPreparation(page, context, config, session, state, output);
        checks.push('dependency-preparation');
      }
      observed.phase = 'preview'; observed.preview = await previewOperation(page, context, config, state); checks.push('preview-access');
      observed.phase = 'authorization-denials';
      await denials(browser, context, config, state); checks.push('authorization-denials'); if (config.stage === 'early-release') checks.push('tenant-isolation');
      installedProof(await json(await context.request.get('/api/v1/system/updates')), await json(await context.request.get('/api/v1/system/features')), config);
      clean(); assert.equal(processIds.size, 1, 'Live process telemetry is required.');
      observed.observation_started_at = Math.floor(Date.now() / 1000);
      observed.phase = 'observation';
      console.log(JSON.stringify({status: 'observing', ...await persist('initial-browser', config.initial_evidence_uri), observation_seconds: config.observation_seconds ?? observationMinimum(config)}));
      const until = Date.now() + (config.observation_seconds ?? observationMinimum(config)) * 1000;
      while (Date.now() < until) {
        await page.waitForTimeout(Math.min(30000, Math.max(1, until - Date.now())));
        const persisted = await json(await context.request.get(`/api/v1/threads/${state.thread_id}`));
        assert.equal(persisted.id, state.thread_id);
        installedProof(await json(await context.request.get('/api/v1/system/updates')), await json(await context.request.get('/api/v1/system/features')), config);
        clean();
      }
      observed.observation_finished_at = Math.floor(Date.now() / 1000);
    }
    }
    clean();
  } catch (error) {
    failure = error; errors.browser.push(error.name || 'QualificationError');
    observed.failure = redactedFailure(error, identity);
    observed.pages = [];
    for (const page of context.pages().slice(0, 4)) {
      try {
        const url = new URL(page.url());
        const text = await page.locator('body').innerText({timeout: 3000});
        observed.pages.push({url: url.origin + url.pathname, title: await page.title(),
          text: redactedFailure({message: text}, identity).message});
      } catch { /* Preserve the original failure when its page has already closed. */ }
    }
  }
  finally {
    collecting = false;
    if (session) { try { await signOut(context.pages()[0], config); }
      catch { errors.browser.push('test-session-cleanup-failed'); failure ??= new Error('Test session cleanup failed.'); } }
    await context.close(); await browser.close();
  }
  await persist('browser', config.evidence_uri);
  if (failure) throw failure;
  if (mode === 'prepare-model') {
    const path = join(output, 'model-connection.json');
    await save(path, modelConnection);
    return {connection_file: path, ...modelConnection};
  }
  return {state_file: config.state_file, evidence_file: join(output, 'browser-evidence.json'), ...(mode === 'qualify' ? {receipt_file: join(output, 'browser-receipt.json')} : {}), thread_id: state.thread_id};
}
if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    const [mode, configPath, outputPath] = process.argv.slice(2); assert.ok(['seed', 'qualify', 'prepare-model'].includes(mode) && configPath && outputPath, 'Usage: release-public-smoke.mjs <seed|qualify|prepare-model> PRIVATE_CONFIG OUTPUT_DIRECTORY');
    console.log(JSON.stringify(await execute(await privateJson(resolve(configPath)), mode, resolve(outputPath))));
  } catch (error) { console.error(`Production browser qualification failed (${error.name || 'Error'}). See the private evidence file.`); process.exitCode = 1; }
}
