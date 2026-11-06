import test from 'node:test';
import assert from 'node:assert/strict';
import {mkdtemp, readFile, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {publicOrigin, validateConfig, initialInstalledProof, waitForInstalled, installedProof, sandboxProof, conversationContext, validateIdentity, observationMinimum, firstPartyMatcher, ensureProject, previewPrefix, previewOriginMatches, redactedFailure, clientWriteHeader, ensureAgentConversation, agentMessageIdentity, prepareModelConnection, validateModelConnection, validatePreparation, delegationProof, dependencyRunProof} from './release-public-smoke.mjs';
const hash = 'a'.repeat(64);
const config = {schema_version: 1, producer: 'gethamster/oss-system/.github/workflows/release-tracks.yml@refs/heads/main', workflow_run_id: '123', release_id: 'candidate-1', stage: 'developer-preview', manifest_digest: hash, tenant_id: 'release-test-1', installation_id: 'install-1', instance_id: 'instance-1', target: 'linux-amd64', public_url: 'https://release-test.example', identity_file: '/private/identity.json', state_file: '/private/state.json', artifacts: {studio: '1.0.0'}, artifact_digests: {studio: hash}, feature_flags: {'studio.release-details': true}, initial_track: 'general-release', initial_manifest_digest: hash, initial_evidence_uri: 'gs://test-evidence/immutable/initial.json', evidence_uri: 'gs://test-evidence/immutable/final.json', preview: {conversation_id: 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', sandbox_name: 'sandbox-1', port: 8080, body_marker: 'release-test-marker'}};
function report() { return {status: {installed_track: config.stage, manifest_digest: hash, installed: {target: config.target, artifacts: config.artifacts}, artifact_digests: config.artifact_digests, feature_flags: config.feature_flags, phase: 'ready'}}; }
const features = {track: config.stage, manifest_digest: hash, flags: config.feature_flags};
const events = [
  {type: 'message.received', data: {message: 'marker-1', turnId: 't1'}},
  {type: 'actions.requested', data: {turnId: 't1', sequence: 0, actions: [{kind: 'tool-call', callId: 'c1', toolName: 'knowledge_files', input: {action: 'list'}}]}},
  {type: 'action.result', meta: {id: 'event-1'}, data: {turnId: 't1', sequence: 0, status: 'completed', result: {kind: 'tool-result', callId: 'c1', toolName: 'knowledge_files', output: {files: [], sandboxId: 'sandbox-1'}}}},
  {type: 'turn.completed', data: {turnId: 't1'}},
];
test('accepts only exact public origin and production stage inputs', () => {
  assert.equal(publicOrigin(config.public_url), config.public_url);
  for (const url of ['http://release-test.example', 'https://localhost', 'https://test.example/path', 'https://name:secret@test.example', 'https://test.example?token=secret']) assert.throws(() => publicOrigin(url));
  assert.equal(validateConfig(config, 'seed'), config);
  assert.equal(validateConfig(config, 'qualify'), config);
  assert.throws(() => validateConfig({...config, stage: 'general-release'}, 'qualify'));
  assert.throws(() => validateConfig({...config, preview: null}, 'qualify'));
  assert.throws(() => validateConfig({...config, stage: 'early-release'}, 'qualify'));
  assert.equal(validateConfig({...config, observation_seconds: 0}, 'qualify').observation_seconds, 0);
  assert.equal(validateConfig({...config, observation_seconds: 1}, 'qualify').observation_seconds, 1);
  assert.equal(validateConfig({...config, observation_seconds: 390}, 'qualify').observation_seconds, 390);
  for (const observation_seconds of [-1, 0.5, 86401, false]) assert.throws(() => validateConfig({...config, observation_seconds}, 'qualify'));
  assert.throws(() => validateConfig({...config, initial_evidence_uri: config.evidence_uri}, 'qualify'));
  assert.throws(() => validateConfig({...config, workflow_run_id: '1; echo bad'}, 'qualify'));
});
test('seed verifies the actual public installed snapshot independently of an empty update inbox', () => {
  const snapshot = {track: config.initial_track, manifest_digest: config.initial_manifest_digest, flags: {}};
  assert.deepEqual(initialInstalledProof(snapshot, config), {track: config.initial_track, manifest_digest: hash});
  for (const value of [null, {}, {...snapshot, track: 'early-release'}, {...snapshot, manifest_digest: 'b'.repeat(64)}]) {
    assert.throws(() => initialInstalledProof(value, config));
  }
});
test('public readiness retries incomplete snapshots but retains exact proof and a finite deadline', async () => {
  const values = [{track: null, manifest_digest: null}, {track: config.initial_track, manifest_digest: hash}];
  let pauses = 0;
  const actual = await waitForInstalled(async () => values.shift(), value => initialInstalledProof(value, config), 100, async () => { pauses++; });
  assert.equal(actual.manifest_digest, hash); assert.equal(pauses, 1);
  await assert.rejects(() => waitForInstalled(async () => ({track: config.initial_track, manifest_digest: 'b'.repeat(64)}), value => initialInstalledProof(value, config), 0, async () => {}), /Initial installed digest differs/);
  await assert.rejects(() => waitForInstalled(async () => { throw new Error('HTTP failure'); }, value => value, 100, async () => {}), /HTTP failure/);
  await assert.rejects(() => waitForInstalled(async () => ({status: null}), value => installedProof(value, features, config), 0, async () => {}), /Installed release status is unavailable/);
  let reads = 0;
  const qualified = await waitForInstalled(async () => ++reads === 1 ? {status: null} : report(), value => installedProof(value, features, config), 100, async () => {});
  assert.deepEqual(qualified.artifact_digests, config.artifact_digests); assert.equal(reads, 2);
});
test('installed proof binds exact track, digest, target, artifacts and defaults', () => {
  assert.deepEqual(installedProof(report(), features, config).artifact_digests, config.artifact_digests);
  for (const patch of [{manifest_digest: 'b'.repeat(64)}, {installed_track: 'general-release'}, {artifact_digests: {studio: 'c'.repeat(64)}}, {feature_flags: {}}, {phase: 'restarting'}, {installed: {target: 'other', artifacts: config.artifacts}}]) assert.throws(() => installedProof({status: {...report().status, ...patch}}, features, config));
  assert.throws(() => installedProof(report(), {...features, manifest_digest: 'b'.repeat(64)}, config));
});
test('requires completed matching native tool output, not self-reported text', () => {
  assert.equal(sandboxProof(events, 'marker-1').sandbox_id, 'sandbox-1');
  assert.equal(sandboxProof([{type: 'message.completed', data: {message: 'marker-1 tool passed'}}], 'marker-1'), null);
  assert.equal(sandboxProof(events.slice(0, -1), 'marker-1'), null);
  assert.equal(sandboxProof(events, 'absent'), null);
  const change = (index, fn) => events.map((event, i) => i === index ? fn(structuredClone(event)) : event);
  assert.equal(sandboxProof(change(2, event => { event.data.result.isError = true; return event; }), 'marker-1'), null);
  assert.equal(sandboxProof(change(2, event => { event.data.turnId = 'other-turn'; return event; }), 'marker-1'), null);
  assert.equal(sandboxProof(change(2, event => { event.data.sequence = 1; return event; }), 'marker-1'), null);
  assert.equal(sandboxProof(change(1, event => { event.data.actions[0].input.action = 'edit'; return event; }), 'marker-1'), null);
  assert.throws(() => sandboxProof([...events, {type: 'turn.failed', data: {turnId: 't1'}}], 'marker-1'));
});

test('seed context preserves the actual authorized conversation and project', () => {
  const actor = 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
  const org = 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb';
  const conversation = {id: 'cccccccc-cccc-4ccc-8ccc-cccccccccccc', orgId: org, projectId: 'dddddddd-dddd-4ddd-8ddd-dddddddddddd'};
  const session = {user: {id: actor}, organizations: [{id: org}]};
  const context = conversationContext(conversation, session);
  assert.deepEqual(context, {actor_id: actor, organization_id: org, conversation_id: conversation.id, project_id: conversation.projectId});
  assert.deepEqual(conversationContext(conversation, session, context), context);
  assert.throws(() => conversationContext(conversation, {...session, organizations: []}));
  assert.throws(() => conversationContext({...conversation, projectId: 'invented'}, session));
  assert.throws(() => conversationContext({...conversation, projectId: null}, session));
  assert.throws(() => conversationContext(conversation, session, {...context, actor_id: org}));
  assert.throws(() => conversationContext({...conversation, projectId: actor}, session, context));
});

test('federated credentials require the configured HTTPS authority and explicit provider', () => {
  const identity = {email: 'test@example.test', password: 'private-fixture-secret'};
  assert.deepEqual(validateIdentity(identity, config.public_url), {credentialOrigin: config.public_url});
  assert.deepEqual(validateIdentity({...identity, provider: 'Hamster', issuer_origin: 'https://identity.example.test'}, config.public_url), {provider: 'Hamster', credentialOrigin: 'https://identity.example.test'});
  for (const patch of [{provider: 'Hamster'}, {provider: 'Hamster', issuer_origin: 'http://identity.example.test'}, {provider: 'Hamster', issuer_origin: 'https://name:secret@identity.example.test'}, {provider: 'Hamster', issuer_origin: config.public_url}, {provider: 'Hamster\nInjected', issuer_origin: 'https://identity.example.test'}, {issuer_origin: 'https://identity.example.test'}]) assert.throws(() => validateIdentity({...identity, ...patch}, config.public_url));
});

test('general smoke is isolated to explicit baseline repair and never gains a release window', () => {
  assert.throws(() => validateConfig({...config, stage: 'general-release'}, 'qualify'));
  const repair = {...config, stage: 'general-release', purpose: 'baseline_repair'};
  assert.equal(observationMinimum(repair), 0);
  assert.equal(validateConfig(repair, 'qualify'), repair);
  assert.equal(validateConfig({...repair, observation_seconds: 0}, 'qualify').observation_seconds, 0);
  assert.throws(() => validateConfig({...repair, observation_seconds: 1}, 'qualify'));
  assert.throws(() => validateConfig({...repair, purpose: 'release'}, 'qualify'));
  assert.throws(() => validateConfig({...config, purpose: 'baseline_repair'}, 'qualify'));
  assert.equal(observationMinimum(config), 0);
  assert.equal(observationMinimum({...config, stage: 'early-release'}), 0);
  assert.equal(observationMinimum({...config, observation_seconds: 300}), 300);
  assert.equal(observationMinimum({...config, stage: 'early-release', observation_seconds: 1800}), 1800);
});

test('first-party error collection includes only the configured federation authority', () => {
  const identity = {email: 'test@example.test', password: 'private-fixture-secret', provider: 'Hamster', issuer_origin: 'https://identity.example.test'};
  const matches = firstPartyMatcher('https://release.example.test', identity);
  assert.equal(matches('https://release.example.test/api/v1/threads'), true);
  assert.equal(matches('https://identity.example.test/assets/login.js'), true);
  assert.equal(matches('https://identity.example.test/auth/password'), true);
  for (const value of ['https://identity.example.test.evil/assets/login.js', 'https://other.example.test/assets/login.js', 'https://identity.example.test:444/assets/login.js', 'https://redirect.invalid/auth/password']) assert.equal(matches(value), false);
  assert.equal(matches(`https://pv-${'a'.repeat(32)}.example.test/`), true);
  assert.equal(matches(`https://pv-${'a'.repeat(32)}.evil.test/`), false);
  assert.equal(matches('https://pv-arbitrary.example.test/'), false);
  const direct = firstPartyMatcher('https://release.example.test', {email: identity.email, password: identity.password});
  assert.equal(direct('https://identity.example.test/assets/login.js'), false);
});

test('isolated preview hosts bind the exact enrolled release prefix and domain', () => {
  const release = '0123456789ab' + 'a'.repeat(52);
  const prefix = 'pv-r0123456789ab';
  const host = `https://${prefix}-${'b'.repeat(32)}.example.test/`;
  assert.equal(previewPrefix(undefined, release), 'pv');
  assert.equal(previewPrefix(prefix, release), prefix);
  assert.equal(validateConfig({...config, release_id: release, preview_host_prefix: prefix}, 'qualify').preview_host_prefix, prefix);
  assert.equal(previewOriginMatches(host, 'https://release.example.test', prefix), true);
  const identity = {email: 'test@example.test', password: 'private-fixture-secret'};
  const matches = firstPartyMatcher('https://release.example.test', identity, prefix);
  assert.equal(matches(host + 'asset.js'), true);
  for (const value of [`https://pv-${'b'.repeat(32)}.example.test/`, `https://pv-r000000000000-${'b'.repeat(32)}.example.test/`, host.replace('.example.test', '.other.test')]) {
    assert.equal(previewOriginMatches(value, 'https://release.example.test', prefix), false);
    assert.equal(matches(value), false);
  }
  for (const value of ['pv-anything', prefix + '-', 'pv-r000000000000']) {
    assert.throws(() => previewPrefix(value, release));
    assert.throws(() => validateConfig({...config, release_id: release, preview_host_prefix: value}, 'qualify'));
  }
});

test('hosted status omits native target only with exact Kubernetes contract and candidate proof', () => {
  const expected = {...config, target: 'kubernetes-linux-x86_64'};
  const hosted = {status: {...report().status, installed: {release_id: 'candidate-1', artifacts: config.artifacts}}, supported_actions: ['check', 'track', 'automatic']};
  assert.deepEqual(installedProof(hosted, features, expected).artifacts, expected.artifacts);
  assert.throws(() => installedProof({...hosted, supported_actions: undefined}, features, expected));
  assert.throws(() => installedProof(hosted, features, config));
  assert.throws(() => installedProof({status: {...hosted.status, artifact_digests: {studio: 'b'.repeat(64)}}, supported_actions: hosted.supported_actions}, features, expected));
  assert.throws(() => installedProof({...hosted, status: {...hosted.status, error: 'held'}}, features, expected));
});

test('project seed uses normal authorized creation and resumes its exact project without duplication', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'release-project-'));
  try {
    const org = 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
    const actor = 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb';
    const id = 'cccccccc-cccc-4ccc-8ccc-cccccccccccc';
    const selected = {...config, state_file: join(dir, 'state.json')};
    const session = {user: {id: actor}, organizations: [{id: org}], csrfToken: 'test-csrf'};
    let projects = [], creates = 0;
    const response = value => ({status: () => 200, url: () => selected.public_url + '/api/v1/projects', json: async () => value});
    const context = {request: {
      get: async path => { assert.match(path, /^\/api\/v1\/projects\?orgId=/); return response(projects); },
    }};
    const create = async (actualOrg, name) => {
      assert.equal(actualOrg, org); creates++;
      projects = [{id, orgId: org, name}];
      return {id};
    };
    const initial = {tenant_id: selected.tenant_id, release_id: selected.release_id};
    const state = await ensureProject(context, selected, session, initial, create);
    assert.equal(state.project_id, id); assert.equal(creates, 1);
    assert.deepEqual(await ensureProject(context, selected, session, state), state);
    assert.deepEqual(await ensureProject(context, selected, session, initial, create), state);
    assert.equal(creates, 1);
    assert.deepEqual(JSON.parse(await readFile(selected.state_file, 'utf8')), state);
    await assert.rejects(() => ensureProject(context, selected, session, {...state, actor_id: org}));
    await assert.rejects(() => ensureProject(context, selected, session, {...initial, conversation_id: id, project_id: null}));
    projects = [...projects, {...projects[0], id: actor}];
    await assert.rejects(() => ensureProject(context, selected, session, initial, create));
    assert.equal(creates, 1);
  } finally { await rm(dir, {recursive: true, force: true}); }
});


test('federation binds credentials to an explicit login UI and observes both trusted origins', () => {
  const identity = {email: 'test@example.test', password: 'secret', provider: 'Hamster', issuer_origin: 'https://identity.example.test', login_origin: 'https://login.example.test'};
  assert.deepEqual(validateIdentity(identity, config.public_url), {provider: 'Hamster', credentialOrigin: identity.login_origin});
  const matches = firstPartyMatcher(config.public_url, identity);
  assert.equal(matches(identity.issuer_origin + '/oauth/v2/authorize'), true);
  assert.equal(matches(identity.login_origin + '/auth/password'), true);
  assert.equal(matches('https://untrusted.example.test/auth/password'), false);
  for (const login_origin of ['http://login.example.test', 'https://name:password@login.example.test', config.public_url]) {
    assert.throws(() => validateIdentity({...identity, login_origin}, config.public_url));
  }
  assert.throws(() => validateIdentity({email: identity.email, password: identity.password, login_origin: identity.login_origin}, config.public_url));
});

test('failure diagnostics redact raw, JSON-escaped, and URL-encoded credentials', () => {
  const identity = {email: 'private@example.test', password: 'secret"with\nline'};
  const message = [identity.email, identity.password, JSON.stringify(identity.password).slice(1, -1), encodeURIComponent(identity.password)].join(' ');
  const actual = redactedFailure({name: 'TimeoutError', message, stack: message}, identity);
  assert.equal(actual.name, 'TimeoutError');
  assert.ok(!actual.message.includes('secret'));
  assert.ok(!actual.stack.includes(identity.email));
  assert.equal(actual.message, '[redacted] [redacted] [redacted] [redacted]');
});


test('write contract is learned only from the authenticated client token', () => {
  const session = {csrfToken: 'private-csrf'};
  assert.equal(clientWriteHeader({'x-client-csrf': session.csrfToken, authorization: 'other'}, session), 'x-client-csrf');
  assert.equal(clientWriteHeader({'x-client-csrf': 'wrong', authorization: session.csrfToken}, session), undefined);
  assert.throws(() => clientWriteHeader({'x-one': session.csrfToken, 'x-two': session.csrfToken}, session));
});


test('agent checks use a stage conversation while preserving the General seed and preview identity', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'release-agent-conversation-'));
  try {
    const actor = 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa', org = 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb';
    const original = 'cccccccc-cccc-4ccc-8ccc-cccccccccccc', project = 'dddddddd-dddd-4ddd-8ddd-dddddddddddd';
    const agentId = 'eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee';
    const selected = {...config, state_file: join(dir, 'state.json')};
    const state = {actor_id: actor, organization_id: org, project_id: project, conversation_id: original, thread_id: original};
    const session = {user: {id: actor}, organizations: [{id: org}], csrfToken: 'current-token', writeHeader: 'x-current-client-csrf'};
    const calls = [];
    const response = body => ({status: () => 200, json: async () => body});
    const conversation = {id: agentId, orgId: org, projectId: project, scope: 'personal'};
    const created = new Map();
    const context = {request: {
      post: async (url, value) => {
        calls.push(value); assert.equal(url, '/api/v1/conversations');
        if (!created.has(value.data.operationId)) created.set(value.data.operationId, [agentId, 'ffffffff-ffff-4fff-8fff-ffffffffffff', '11111111-1111-4111-8111-111111111111'][created.size]);
        return response({...conversation, id: created.get(value.data.operationId)});
      },
      get: async url => {assert.equal(url, `/api/v1/conversations/${agentId}`); return response(conversation);},
    }};
    const agent = await ensureAgentConversation(context, selected, session, state);
    assert.equal(agent.conversation_id, agentId); assert.equal(state.conversation_id, original);
    let persisted = JSON.parse(await readFile(selected.state_file, 'utf8'));
    assert.equal(persisted.conversation_id, original); assert.equal(persisted.thread_id, original);
    assert.equal(calls[0].data.scope, undefined); assert.equal(calls[0].headers[session.writeHeader], session.csrfToken);
    assert.equal((await ensureAgentConversation(context, selected, session, persisted)).conversation_id, agent.conversation_id);
    assert.equal(calls.length, 1);
    await ensureAgentConversation(context, selected, session, state);
    assert.equal(calls[0].data.operationId, calls[1].data.operationId);
    await ensureAgentConversation(context, {...selected, stage: 'early-release'}, session, state);
    assert.notEqual(calls[0].data.operationId, calls[2].data.operationId);
    await ensureAgentConversation(context, {...selected, evidence_uri: selected.evidence_uri + '-next'}, session, persisted);
    assert.notEqual(calls[0].data.operationId, calls[3].data.operationId);
    const next = JSON.parse(await readFile(selected.state_file, 'utf8'));
    assert.equal(next.conversation_id, original);
    assert.equal(next.agent_conversations[selected.stage].evidence_uri, selected.evidence_uri + '-next');
    assert.notEqual(next.agent_conversations[selected.stage].conversation_id, agent.conversation_id);
    await assert.rejects(() => ensureAgentConversation(context, {...selected, manifest_digest: 'b'.repeat(64)}, session, persisted), /candidate changed/);
  } finally { await rm(dir, {recursive: true, force: true}); }
});


test('agent message operation identity is stable only for the same conversation resource', () => {
  const first = agentMessageIdentity(config, 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa');
  assert.deepEqual(first, agentMessageIdentity(config, 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa'));
  const other = agentMessageIdentity(config, 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb');
  assert.notEqual(first.operationId, other.operationId);
  assert.notEqual(first.marker, other.marker);
});


test('terminal native session failure is surfaced before any message marker', () => {
  assert.throws(() => sandboxProof([{type: 'session.failed', data: {code: 'WORKFLOW_EXECUTION_FAILED', message: 'OpenShell admission failed'}}], 'absent'), /Native agent session failed: OpenShell admission failed/);
  assert.throws(() => sandboxProof([{type: 'session.cancelled', data: {}}], 'absent'), /Native agent session failed/);
});


const modelRequest = {operation_id: '11111111-1111-4111-8111-111111111111', label: 'Release Google model',
  binding: {project_id: 'test-project', location: 'global', model_id: 'gemini-4-argon', service_account: 'platform-models@test-project.iam.gserviceaccount.com'}};
const modelOrg = '22222222-2222-4222-8222-222222222222';
const modelActor = '33333333-3333-4333-8333-333333333333';
function modelFixture(change = value => value) {
  const calls = [];
  const base = {id: modelRequest.operation_id, provider: 'google.vertex.chat', ownership: 'platform',
    label: modelRequest.label, revision: 1, state: 'active', selected: true, binding: modelRequest.binding};
  const response = value => ({status: () => 200, json: async () => value});
  const context = {request: {
    post: async (path, options) => { calls.push({path, ...options}); return response(change({...base})); },
    get: async path => { calls.push({path}); return response({connections: [change({...base})]}); },
  }};
  const session = {user: {id: modelActor}, organizations: [{id: modelOrg}], csrfToken: 'fresh-token', writeHeader: 'x-studio-csrf'};
  return {context, session, calls, state: {actor_id: modelActor, organization_id: modelOrg}};
}
test('model preparation uses the normal tenant API and exact durable selection without claiming qualification', async () => {
  const value = {...config, model_connection: modelRequest};
  const fixture = modelFixture();
  const result = await prepareModelConnection(fixture.context, value, fixture.session, fixture.state);
  assert.equal(result.connection_id, modelRequest.operation_id); assert.equal(result.revision, 1);
  assert.deepEqual(result.binding, modelRequest.binding);
  assert.equal(result.observation_seconds, undefined); assert.equal(result.inference_verified, undefined);
  assert.deepEqual(fixture.calls[0].data, {provider: 'google.vertex.chat', label: modelRequest.label, operationId: modelRequest.operation_id});
  assert.deepEqual(fixture.calls[0].headers, {Origin: config.public_url, 'x-studio-csrf': 'fresh-token'});
  assert.deepEqual(fixture.calls[1].data, {action: 'select', revision: 1});
  assert.ok(fixture.calls[1].path.endsWith(modelRequest.operation_id));
  await prepareModelConnection(fixture.context, value, fixture.session, fixture.state);
  assert.equal(fixture.calls[3].data.operationId, fixture.calls[0].data.operationId);
});
test('model preparation rejects wrong binding, identity, revision and selection', async () => {
  for (const change of [v => ({...v, id: modelOrg}), v => ({...v, revision: 2}),
    v => ({...v, provider: 'anthropic.messages'}), v => ({...v, selected: false}),
    v => ({...v, binding: {...v.binding, model_id: 'different'}})]) {
    const f = modelFixture(change);
    await assert.rejects(() => prepareModelConnection(f.context, {...config, model_connection: modelRequest}, f.session, f.state));
  }
  const f = modelFixture();
  await assert.rejects(() => prepareModelConnection(f.context, {...config, model_connection: modelRequest}, f.session, {...f.state, actor_id: modelOrg}));
  assert.equal(f.calls.length, 0);
});
test('model setup is allowed only for the release-owned preview or early tenant', () => {
  const scoped = {...config, release_id: hash, tenant_id: `rt-${hash.slice(0,12)}-p`, model_connection: modelRequest};
  assert.equal(validateConfig(scoped, 'prepare-model'), scoped);
  assert.throws(() => validateConfig({...scoped, tenant_id: 'stable-installation'}, 'prepare-model'));
  assert.throws(() => validateConfig({...scoped, stage: 'general-release', purpose: 'baseline_repair'}, 'prepare-model'));
  assert.throws(() => validateModelConnection({...modelRequest, api_key: 'not-allowed'}));
});


test('dependency qualification requires both source providers and exact source pins', () => {
  const value = {platform: 'linux/arm64', timeout_seconds: 900, fixtures: ['github', 'our_git'].map(provider => ({provider, repository: 'fixtures/dependencies', branch: 'main', revision: 'a'.repeat(40)}))};
  assert.equal(validatePreparation(value), value);
  for (const patch of [{platform: 'darwin/arm64'}, {fixtures: [value.fixtures[0]]}, {fixtures: value.fixtures.map(item => ({...item, revision: 'main'}))}]) assert.throws(() => validatePreparation({...value, ...patch}));
});
test('dependency receipt requires correlated accepted native delegation', () => {
  const delegated = structuredClone(events);
  delegated[1].data.actions[0].toolName = 'create_thread';
  delegated[2].data.result.toolName = 'create_thread';
  delegated[2].data.result.output = {threadId: 'cccccccc-cccc-4ccc-8ccc-cccccccccccc', scopeBinding: {revision: 'accepted'}};
  assert.equal(delegationProof(delegated, 'marker-1').thread_id, delegated[2].data.result.output.threadId);
  assert.equal(delegationProof(events, 'marker-1'), null);
  delegated[2].data.result.isError = true;
  assert.equal(delegationProof(delegated, 'marker-1'), null);
});
test('dependency proof requires real validation, pinned clean source and boot reuse', () => {
  const fixture = {revision: 'a'.repeat(40)};
  const metrics = {schema_version: 1, phase: 'warm', platform: 'linux/arm64', sandbox_id: 'sandbox', thread_id: 'thread', generation: 1, ecosystems: Object.fromEntries(['python', 'node', 'rust', 'go'].map(name => [name, {tests_passed: true, elapsed_ms: 1, disk_bytes: 1}]))};
  const thread = {id: 'thread', teamWork: {validationRuns: [{command: ['python3', 'qualification.py', '--phase', 'warm', '--platform', 'linux/arm64'], exitCode: 0, revisions: {'/sandbox/fixture': {commit: fixture.revision, dirty: false}}, generation: 1, outputTail: 'DEPENDENCY_PREPARATION_PROOF=' + JSON.stringify(metrics)}], startImages: [{generation: 1, sandboxId: 'sandbox', source: 'thread-image', dependencyPreparation: {status: 'reused', preparations: [{status: 'reused', build_id: 'b'.repeat(64)}]}}]}};
  assert.equal(dependencyRunProof(thread, fixture, 'warm', 'linux/arm64').metrics.phase, 'warm');
  for (const patch of [{exitCode: 1}, {outputTail: 'Assistant says it passed'}, {revisions: {'/sandbox/fixture': {commit: fixture.revision, dirty: true}}}]) {
    const changed = structuredClone(thread); Object.assign(changed.teamWork.validationRuns[0], patch);
    assert.throws(() => dependencyRunProof(changed, fixture, 'warm', 'linux/arm64'));
  }
  const recovered = structuredClone(thread); recovered.teamWork.validationRuns[0].generation = 2;
  recovered.teamWork.validationRuns[0].outputTail = 'DEPENDENCY_PREPARATION_PROOF=' + JSON.stringify({...metrics, generation: 2});
  assert.equal(dependencyRunProof(recovered, fixture, 'warm', 'linux/arm64').metrics.generation, 2);
  const unrelated = structuredClone(thread); unrelated.teamWork.startImages[0].sandboxId = 'unrelated';
  assert.throws(() => dependencyRunProof(unrelated, fixture, 'warm', 'linux/arm64'));
  thread.teamWork.startImages[0].dependencyPreparation.status = 'installing_normally';
  assert.throws(() => dependencyRunProof(thread, fixture, 'warm', 'linux/arm64'));
});
