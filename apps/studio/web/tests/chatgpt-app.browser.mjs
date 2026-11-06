// The MCP Apps card surface against a real Studio: the ChatGPT- and Claude-shaped OAuth flows (DCR,
// PKCE, consent, RFC 9207 `iss`), real seed data (the Tessera demo team's knowledge), the gated tool
// list, and every card rendered in an MCP Apps host across states, themes, widths and host shapes
// (ChatGPT's, claude.ai's with its style variables, and Claude Desktop's results without
// structuredContent). Never mock auth or the server.
// The only non-live tool results are the files in chatgpt-host/fixtures (`*.shaped.json`, written
// to the server's exact result shapes for states a live run can't produce on demand) and the
// capture results recorded from this stack in $TMPDIR/supabuild-chatgpt/recorded.
//
// Env: STUDIO_PUBLIC_ORIGIN, and STUDIO_LOGIN_EMAIL + STUDIO_LOGIN_PASSWORD (`cargo dev login`)
// Optional SUPABUILD_HARNESS_SHOTS (screenshot folder).
// `--seed-only` stops after signing in, connecting and seeding.
import assert from 'node:assert/strict';
import { createHash, randomBytes, randomUUID } from 'node:crypto';
import { existsSync, readdirSync, statSync } from 'node:fs';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, extname, join, normalize } from 'node:path';
import { Readable } from 'node:stream';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { build } from 'vite';
import { CARD_WORDS } from '../src/mcp-apps-cards.mjs';

const origin = process.env.STUDIO_PUBLIC_ORIGIN?.replace(/\/+$/, '');
const email = process.env.STUDIO_LOGIN_EMAIL;
const password = process.env.STUDIO_LOGIN_PASSWORD;
const teammateLogin = { email: process.env.SUPABUILD_HARNESS_TEAMMATE_EMAIL, password: process.env.SUPABUILD_HARNESS_TEAMMATE_PASSWORD };
assert.ok(origin && email && password,
  'Set STUDIO_PUBLIC_ORIGIN and STUDIO_LOGIN_EMAIL/STUDIO_LOGIN_PASSWORD.');
const seedOnly = process.argv.includes('--seed-only');
// `--only=decision,thread` runs just those card variants of the grid; `accept` runs the card-action steps (decide, stale,
// host refusal, outage and scroll-back re-read), `change` (and `thread`) the thread card's Submit and Approve steps, and
// `touch` the touch-target check. `--hosts=claude,desktop` runs the grid in just those host shapes.
const only = process.argv.find(arg => arg.startsWith('--only='))?.slice(7).split(',');
const hosts = process.argv.find(arg => arg.startsWith('--hosts='))?.slice(8).split(',') ?? ['chatgpt', 'claude', 'desktop'];
// `--capture=fixtures` skips recording a live capture (it needs the stack's model access): capture's completed state is
// left out, and its other states draw from fixtures and a refused call.
// `--capture=audit` renders the audit grid instead (see auditGrid) and records no live capture either.
const audit = process.argv.includes('--capture=audit');
const liveCapture = !process.argv.includes('--capture=fixtures') && !audit;
const work = join(tmpdir(), 'supabuild-chatgpt');
const shots = process.env.SUPABUILD_HARNESS_SHOTS || join(work, 'harness-shots');
const recorded = join(work, 'recorded');
const hostRoot = fileURLToPath(new URL('./chatgpt-host', import.meta.url));
const fixtures = join(hostRoot, 'fixtures');
const hostDist = join(work, 'harness-host');

const CHATGPT_CALLBACK = 'https://chatgpt.com/connector_platform_oauth_redirect';
// The callback Claude's web, Desktop and mobile clients share, so Studio pins the connection as Claude's.
const CLAUDE_CALLBACK = 'https://claude.ai/api/mcp/auth_callback';
// One version names both the ui:// resource and the asset path; Studio and the view build read the same file.
const VIEW_VERSION = (await readFile(new URL('../chatgpt-view-version', import.meta.url), 'utf8')).trim();
const VIEW_URI = `ui://supabuild/view-${VIEW_VERSION}.html`;
const ASSETS = `${origin}/chatgpt/${VIEW_VERSION}`;
const PATH_TOOLS = ['read', 'search', 'create', 'update', 'message', 'delete'];
/** Model tools beside the path tools: agents report tool problems with `submit_feedback`. */
const MODEL_TOOLS = [...PATH_TOOLS, 'submit_feedback'];
const DECIDE_TOOL = 'decide_proposal';
// The card's own actions: hidden from the model, callable only by the card.
const APP_ONLY_TOOLS = [DECIDE_TOOL, 'submit_change', 'approve_change', 'ask_for_changes'];
function appOnly(tools, host) {
  for (const name of APP_ONLY_TOOLS) {
    assert.deepEqual(tools.find(tool => tool.name === name)?._meta?.ui?.visibility, ['app'], `${name} is app-only for ${host}.`);
  }
  return tools.filter(tool => !APP_ONLY_TOOLS.includes(tool.name));
}
const CARD_META = 'supabuild/card';
const PORTS = { seeded: 4171, host: 4172, sandbox: 4173, empty: 4174, claude: 4175, scratch: 4176 };
const ORIGINS = Object.fromEntries(Object.entries(PORTS).map(([name, port]) => [name, `http://localhost:${port}`]));
const DEMO_PROJECT = 'Tessera cards';
const EMPTY_PROJECT = 'Tessera cards (empty)';
/** Every flow that creates or decides documents runs here, seeded like the demo project, so the demo project holds
 * only its seeded documents (its lists show no harness proposals) and its history keeps the seeded proposers within
 * Studio's 100-publication history window. */
const SCRATCH_PROJECT = 'Tessera cards (scratch)';
const FULLSCREEN_CLEARANCE = 184;

// ---------- Studio session, projects and the ChatGPT- and Claude-shaped OAuth connections ----------

async function signIn(browser, login = { email, password }) {
  const context = await browser.newContext({ baseURL: origin });
  const page = await context.newPage();
  await page.goto('/');
  await page.getByLabel('Email', { exact: true }).fill(login.email);
  await page.getByLabel('Password', { exact: true }).fill(login.password);
  const response = page.waitForResponse(r => new URL(r.url()).pathname === '/auth/password');
  await page.getByRole('button', { name: 'Sign in', exact: true }).click();
  assert.equal((await response).status(), 200, 'Password sign-in must succeed.');
  await page.getByRole('button', { name: /^Account menu for / }).waitFor();
  await page.close();
  return context;
}

const session = async context => (await context.request.get('/auth/session')).json();

/** Lets the teammate signed in as `member` publish in `project`: the founder (`context`) grants them, once, the
 * organization's narrowest role that can create and edit there but not approve. Returns `member`. */
async function grantProject(context, member, project) {
  const { csrfToken, organizations } = await session(context);
  const base = `/api/v1/admin/organizations/${organizations[0].id}`;
  const memberId = (await session(member)).user.id;
  const { grants } = await (await context.request.get(`${base}/resources/${project.id}/access`)).json();
  if (grants.some(grant => grant.subject_id === memberId && grant.resource_id === project.id && grant.effect === 'allow')) return member;
  const { roles } = await (await context.request.get(base)).json();
  const role = roles.map(item => ({ ...item, permissions: item.actions ?? [] }))
    .filter(item => ['create', 'edit'].every(action => item.permissions.includes(action)) && !item.permissions.includes('approve'))
    .sort((a, b) => a.permissions.length - b.permissions.length)[0];
  assert.ok(role, 'The organization needs a role that can create and edit without approving.');
  const granted = await context.request.post(`${base}/grants`, {
    headers: { 'X-Studio-CSRF': csrfToken, Origin: origin },
    data: { resourceId: project.id, subjectType: 'user', subjectId: memberId, roleId: role.id, effect: 'allow', delegable: false, expiresAt: null },
  });
  assert.ok(granted.ok(), `Grant the teammate ${role.name} on ${project.name}: ${await granted.text()}`);
  return member;
}

async function ensureProject(context, name) {
  let current = await session(context);
  let project = current.projects.find(item => item.name === name);
  if (!project) {
    assert.ok(current.organizations.length, 'The signed-in member needs an organization.');
    const created = await context.request.post(`/api/v1/admin/organizations/${current.organizations[0].id}/projects`, {
      headers: { 'X-Studio-CSRF': current.csrfToken, Origin: origin }, data: { name },
    });
    assert.equal(created.status(), 200, `Create the "${name}" project.`);
    current = await session(context);
    project = current.projects.find(item => item.name === name);
  }
  assert.ok(project, `Project "${name}" must exist.`);
  return project;
}

const base64url = bytes => Buffer.from(bytes).toString('base64url');

/** OAuth clients this run registered; their connections are revoked when it ends. */
const ownClients = new Set();

/** Revokes this run's connections, so repeated runs stay under Studio's per-member connection limit. */
async function revokeOwnConnections(context) {
  const { csrfToken } = await session(context);
  const { connections } = await (await context.request.get('/api/v1/agent-connections')).json();
  for (const connection of connections.filter(item => ownClients.has(item.clientId) && item.status !== 'revoked')) {
    const response = await context.request.delete(`/api/v1/agent-connections/${connection.id}`, { headers: { 'X-Studio-CSRF': csrfToken, Origin: origin } });
    assert.equal(response.status(), 204, `Revoke connection ${connection.id}`);
  }
}

/** Connects the way ChatGPT (or, with Claude's name and callback, Claude) does and returns the access token. This
 * is the auth integration test. */
async function connectAs(context, project, { name = 'ChatGPT', callback = CHATGPT_CALLBACK } = {}) {
  const prm = await (await fetch(`${origin}/.well-known/oauth-protected-resource/mcp`)).json();
  assert.equal(prm.resource, `${origin}/mcp`);
  assert.deepEqual(prm.authorization_servers, [origin]);
  const metadata = await (await fetch(`${origin}/.well-known/oauth-authorization-server`)).json();
  assert.equal(metadata.issuer, origin, 'PRM authorization_servers[0] must equal the issuer.');
  assert.equal(metadata.authorization_response_iss_parameter_supported, true, 'The AS must advertise RFC 9207 iss.');
  assert.deepEqual(metadata.code_challenge_methods_supported, ['S256']);

  const registered = await fetch(metadata.registration_endpoint, {
    method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ client_name: name, redirect_uris: [callback], token_endpoint_auth_method: 'none' }),
  });
  assert.equal(registered.status, 201, `Dynamic client registration must accept ${name}'s callback.`);
  const { client_id: clientId } = await registered.json();
  ownClients.add(clientId);

  const verifier = base64url(randomBytes(32));
  const request = {
    response_type: 'code', client_id: clientId, redirect_uri: callback,
    code_challenge: base64url(createHash('sha256').update(verifier).digest()), code_challenge_method: 'S256',
    state: base64url(randomBytes(12)), scope: 'system:access', resource: prm.resource,
  };
  const page = await context.request.get(`/oauth/authorize?${new URLSearchParams(request)}`, { maxRedirects: 0 });
  assert.equal(page.status(), 303);
  assert.ok(page.headers().location.startsWith('/agent-consent#request='), 'A signed-in member goes to consent.');

  const { csrfToken } = await session(context);
  const consent = async approve => {
    const response = await context.request.post('/oauth/authorize', {
      headers: { 'X-Studio-CSRF': csrfToken, Origin: origin }, data: { request, projectId: project.id, approve },
    });
    assert.equal(response.status(), 200, `consent (approve=${approve}): ${await response.text()}`);
    return new URL((await response.json()).redirectUrl);
  };
  const denied = await consent(false);
  assert.equal(`${denied.origin}${denied.pathname}`, callback);
  assert.equal(denied.searchParams.get('error'), 'access_denied');
  assert.equal(denied.searchParams.get('state'), request.state);
  assert.equal(denied.searchParams.get('iss'), origin, 'A denied authorization must carry iss.');
  const approved = await consent(true);
  assert.equal(`${approved.origin}${approved.pathname}`, callback);
  assert.equal(approved.searchParams.get('state'), request.state);
  assert.equal(approved.searchParams.get('iss'), origin, 'An approved authorization must carry iss.');
  const code = approved.searchParams.get('code');
  assert.ok(code);

  const token = await fetch(metadata.token_endpoint, {
    method: 'POST', headers: { 'content-type': 'application/x-www-form-urlencoded' },
    body: new URLSearchParams({ grant_type: 'authorization_code', client_id: clientId, redirect_uri: callback, code, code_verifier: verifier, resource: prm.resource }),
  });
  assert.equal(token.status, 200);
  const issued = await token.json();
  assert.equal(issued.token_type, 'Bearer');
  assert.equal(issued.scope, 'system:access');
  assert.ok(!('refresh_token' in issued));
  return issued.access_token;
}

let rpcId = 0;
/** One stateless MCP request with the connection's bearer. */
async function rpc(token, method, params = {}) {
  const response = await fetch(`${origin}/mcp`, {
    method: 'POST',
    headers: { authorization: `Bearer ${token}`, accept: 'application/json, text/event-stream', 'content-type': 'application/json', 'mcp-protocol-version': '2025-06-18' },
    body: JSON.stringify({ jsonrpc: '2.0', id: ++rpcId, method, params }),
  });
  assert.equal(response.status, 200, `${method} must succeed`);
  const text = await response.text();
  const body = (response.headers.get('content-type') ?? '').includes('text/event-stream')
    ? JSON.parse(text.split('\n').filter(line => line.startsWith('data:')).at(-1).slice(5))
    : JSON.parse(text);
  if (body.error) throw new Error(`${method}: ${JSON.stringify(body.error)}`);
  return body.result;
}
const callTool = (token, name, args) => rpc(token, 'tools/call', { name, arguments: args });

// ---------- Seed: the Tessera team's knowledge, as published by its agents and decided by a person ----------

// The media repo's Tessera corpus, copied verbatim into tessera/, and its plan reduced to what seeding needs (file ids
// and paths, each step's added files, and each decision's action, operationId and note; `source` names the commit):
// 36 documents (decisions, scopes, methods, lessons, features, notes) with their own titles, links and lengths,
// published step by step, then accepted, rejected, superseded and retired by a person in plan order. Ids come from the
// plan, so cells name documents by their plan key. Two files the plan marks `draft` are published at their final
// content, without the draft revision; re-copy the corpus and re-derive the plan when the media corpus changes.
const tesseraRoot = fileURLToPath(new URL('./tessera/', import.meta.url));
const TESSERA = JSON.parse(await readFile(join(tesseraRoot, 'plan.json'), 'utf8'));
const doc = key => TESSERA.files[key].id;

/** One agent knowledge operation (`read`, `publish`) with the connection's bearer, as an agent publishes. */
async function agentKnowledge(token, operation, args) {
  const response = await fetch(`${origin}/api/v1/knowledge/${operation}`, {
    method: 'POST', headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' }, body: JSON.stringify(args),
  });
  // An agent grant reads a project that has never published as not found.
  if (operation === 'read' && response.status === 404) return { revision: null, files: [] };
  if (response.status !== 200) assert.fail(`knowledge.${operation}: ${response.status} ${await response.text()}`);
  return response.json();
}

async function seed(context, project, token) {
  const { csrfToken, projects } = await session(context);
  const scope = projects.find(item => item.id === project.id);
  for (const [index, step] of TESSERA.steps.entries()) {
    const head = await agentKnowledge(token, 'read', {});
    if (step.op === 'publish') {
      const missing = step.add.filter(key => !head.files.some(existing => existing.id === doc(key)));
      if (!missing.length) continue;
      const added = await Promise.all(missing.map(async key => ({ id: doc(key), path: TESSERA.files[key].path, content: await readFile(join(tesseraRoot, TESSERA.files[key].path), 'utf8') })));
      const files = [...head.files.map(({ id, path, content }) => ({ id, path, content })), ...added];
      await agentKnowledge(token, 'publish', { operationId: `tessera-seed-${index}`, expectedRevision: head.revision, files });
      continue;
    }
    // A decision applies once: accept and reject decide a proposal, retire an accepted record.
    const file = head.files.find(item => item.id === doc(step.file));
    const status = file.content.match(/^\s+status:\s*(\w+)\s*$/m)?.[1];
    if (status !== (step.action === 'retire' ? 'accepted' : 'proposed')) continue;
    const decided = await context.request.post(`/api/v1/projects/${project.id}/knowledge/decisions`, {
      headers: { 'X-Studio-CSRF': csrfToken, Origin: origin },
      data: { operationId: step.operationId, fileId: file.id, revision: head.revision, action: step.action, rationale: step.rationale },
    });
    assert.equal(decided.status(), 200, `${step.action} ${file.path}: ${await decided.text()}`);
  }
  const thread = await context.request.post('/api/v1/threads', {
    headers: { 'X-Studio-CSRF': csrfToken, Origin: origin },
    data: { orgId: scope.orgId, projectId: project.id, idea: 'Frankfurt cutover: 100% step and rollback', operationId: `tessera-seed-thread-${project.id}` },
  });
  assert.equal(thread.status(), 200, `Create the seed thread: ${await thread.text()}`);
  return { threadId: (await thread.json()).id };
}

// ---------- Local host topology: MCP proxies, host page, sandbox origin ----------

const TYPES = { '.html': 'text/html; charset=utf-8', '.js': 'text/javascript; charset=utf-8', '.css': 'text/css; charset=utf-8', '.json': 'application/json' };

async function sendFile(res, root, urlPath, headers = {}) {
  const file = normalize(join(root, decodeURIComponent(urlPath)));
  if (!file.startsWith(root) || !existsSync(file) || !statSync(file).isFile()) return void res.writeHead(404, headers).end();
  res.writeHead(200, { 'content-type': TYPES[extname(file)] ?? 'application/octet-stream', 'cache-control': 'no-store', ...headers });
  res.end(await readFile(file));
}

/** The reference host CSP from the MCP Apps spec, built from the resource's _meta.ui.csp. */
function cspHeader(csp) {
  const list = domains => (domains ?? []).filter(domain => !/[;\r\n'" ]/.test(domain)).join(' ');
  const resources = list(csp?.resourceDomains);
  return [
    "default-src 'none'",
    `script-src 'self' 'unsafe-inline' ${resources}`,
    `style-src 'self' 'unsafe-inline' ${resources}`,
    `connect-src 'self' ${list(csp?.connectDomains)}`,
    `img-src 'self' data: ${resources}`,
    `font-src 'self' ${resources}`,
    `media-src 'self' data: ${resources}`,
    `frame-src ${list(csp?.frameDomains) || "'none'"}`,
    "object-src 'none'",
    `base-uri ${list(csp?.baseUriDomains) || "'self'"}`,
  ].map(directive => directive.trim()).join('; ');
}

/** Forwards /mcp to Studio with the bearer, as ChatGPT holds the token host-side. */
function mcpProxy(port, token) {
  const forwardRequest = ['accept', 'content-type', 'mcp-session-id', 'mcp-protocol-version', 'last-event-id'];
  const forwardResponse = ['content-type', 'mcp-session-id', 'mcp-protocol-version', 'cache-control'];
  return createServer(async (req, res) => {
    res.setHeader('access-control-allow-origin', '*');
    res.setHeader('access-control-allow-headers', '*');
    res.setHeader('access-control-expose-headers', 'mcp-session-id, mcp-protocol-version');
    res.setHeader('access-control-allow-methods', 'GET, POST, DELETE, OPTIONS');
    if (req.method === 'OPTIONS') return void res.writeHead(204).end();
    if (new URL(req.url, 'http://localhost').pathname !== '/mcp') return void res.writeHead(404).end();
    try {
      const chunks = [];
      for await (const chunk of req) chunks.push(chunk);
      const headers = new Headers({ authorization: `Bearer ${token}` });
      for (const name of forwardRequest) if (typeof req.headers[name] === 'string') headers.set(name, req.headers[name]);
      const upstream = await fetch(`${origin}/mcp`, { method: req.method, headers, ...(req.method === 'POST' ? { body: Buffer.concat(chunks) } : {}) });
      for (const name of forwardResponse) if (upstream.headers.get(name)) res.setHeader(name, upstream.headers.get(name));
      res.writeHead(upstream.status);
      if (upstream.body) Readable.fromWeb(upstream.body).pipe(res); else res.end();
    } catch (error) {
      console.error('[mcp proxy]', error);
      if (!res.headersSent) res.writeHead(502).end();
    }
  }).listen(port);
}

async function startHost(tokens, project) {
  await build({
    root: hostRoot, configFile: false, logLevel: 'warn',
    define: { __HARNESS_ORIGINS__: JSON.stringify(ORIGINS) },
    build: { outDir: hostDist, emptyOutDir: true, rolldownOptions: { input: { index: join(hostRoot, 'index.html'), sandbox: join(hostRoot, 'sandbox.html') } } },
  });
  const servers = [mcpProxy(PORTS.seeded, tokens.seeded), mcpProxy(PORTS.empty, tokens.empty), mcpProxy(PORTS.claude, tokens.claude), mcpProxy(PORTS.scratch, tokens.scratch)];
  servers.push(createServer(async (req, res) => {
    const path = new URL(req.url, ORIGINS.host).pathname;
    if (path === '/sandbox.html') return void res.writeHead(404).end('The sandbox has its own origin.');
    const name = path.match(/^\/fixtures\/([\w.-]+\.json)$/)?.[1];
    if (name) {
      const file = [join(fixtures, name), join(recorded, name)].find(existsSync);
      if (!file) return void res.writeHead(404).end();
      const result = JSON.parse((await readFile(file, 'utf8')).replaceAll('{origin}', origin).replaceAll('{project}', project.id));
      // A recorded capture started long ago; date it 12 s before this load so its elapsed time reads as live.
      if (result.structuredContent?.status === 'working') result.structuredContent.createdAt = new Date(Date.now() - 12_000).toISOString();
      // The thread fixtures share one walkthrough (fixtures/walkthrough.json), widget-only as Studio sends it.
      if (result._meta?.['supabuild/walkthrough'] === '{walkthrough}') result._meta['supabuild/walkthrough'] = JSON.parse(await readFile(join(fixtures, 'walkthrough.json'), 'utf8'));
      // The text item is the same JSON (a Desktop-shaped host reads it instead), written here so it can't drift; a
      // fixture's other blocks (a delivered thread's walkthrough image) follow it as Studio sends them.
      result.content = [{ type: 'text', text: JSON.stringify(result.structuredContent) }, ...(result.content ?? []).filter(block => block.type !== 'text')];
      return void res.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify(result));
    }
    await sendFile(res, hostDist, path === '/' ? '/index.html' : path);
  }).listen(PORTS.host));
  servers.push(createServer(async (req, res) => {
    const url = new URL(req.url, ORIGINS.sandbox);
    if (url.pathname === '/sandbox.html') {
      const csp = url.searchParams.get('csp');
      return sendFile(res, hostDist, '/sandbox.html', { 'content-security-policy': cspHeader(csp ? JSON.parse(csp) : undefined) });
    }
    if (url.pathname.startsWith('/assets/')) return sendFile(res, hostDist, url.pathname);
    res.writeHead(404).end();
  }).listen(PORTS.sandbox));
  return () => Promise.all(servers.map(server => new Promise(resolve => server.close(resolve))));
}

// ---------- Surface checks ----------

/** Checks the ChatGPT surface and returns each card tool's title, by name. */
async function checkSurface(token) {
  const { tools: listed } = await rpc(token, 'tools/list');
  const tools = appOnly(listed, 'ChatGPT');
  const cards = tools.filter(tool => tool._meta?.ui?.resourceUri === VIEW_URI);
  assert.deepEqual(tools.filter(tool => !cards.includes(tool)).map(tool => tool.name).sort(), [...MODEL_TOOLS].sort(), 'A ChatGPT connection keeps the six path tools and submit_feedback.');
  assert.equal(cards.length, 6, 'A ChatGPT connection adds six card tools.');
  for (const tool of cards) {
    assert.deepEqual(tool._meta?.ui?.visibility, ['model', 'app'], `${tool.name} visibility`);
    assert.ok(tool._meta['openai/toolInvocation/invoking'] && tool._meta['openai/toolInvocation/invoked'], `${tool.name} invocation text`);
    assert.equal(tool._meta['openai/outputTemplate'], undefined);
    for (const hint of ['readOnlyHint', 'destructiveHint', 'idempotentHint', 'openWorldHint']) {
      assert.equal(typeof tool.annotations?.[hint], 'boolean', `${tool.name} ${hint}`);
    }
    assert.equal(tool.outputSchema?.type, 'object', `${tool.name} outputSchema`);
  }
  assert.deepEqual(tools.find(tool => tool.name === 'open_decisions')._meta['openai/ui']?.entrypoints, [{ type: 'global' }, { type: 'thread' }]);
  assert.equal(tools.find(tool => tool.name === 'capture').annotations.readOnlyHint, false);
  const { resources } = await rpc(token, 'resources/list');
  assert.ok(resources.some(resource => resource.uri === VIEW_URI && resource.mimeType === 'text/html;profile=mcp-app'));
  const { contents } = await rpc(token, 'resources/read', { uri: VIEW_URI });
  assert.equal(contents.length, 1);
  assert.ok(contents[0].text.includes(`${ASSETS}/view.js`) && contents[0].text.includes(`${ASSETS}/view.css`));
  assert.deepEqual(contents[0]._meta.ui.csp.connectDomains, []);
  assert.deepEqual(contents[0]._meta.ui.csp.resourceDomains, [origin]);
  for (const asset of ['view.js', 'view.css']) {
    const response = await fetch(`${ASSETS}/${asset}`);
    assert.equal(response.status, 200, asset);
    assert.equal(response.headers.get('access-control-allow-origin'), '*', `${asset} CORS`);
    assert.equal(response.headers.get('cache-control'), 'no-cache', `${asset} cache`);
  }
  return Object.fromEntries(cards.map(tool => [tool.name, tool.title ?? tool.annotations?.title]));
}

/**
 * Records a real capture: the first `working` response, then the settled one. A retryable
 * refusal (a team workspace still waking after a restart) is retried with the same key and
 * body, as the refusal's recovery says; the ask is delivered at most once.
 */
async function recordCapture(token) {
  await mkdir(recorded, { recursive: true });
  const args = {
    kind: 'intent', title: 'Ground cohort prompts in each customer\'s own event names',
    statement: 'The cohort builder should test every prompt against the customer\'s real event taxonomy before the keynote.',
    rationale: 'Demo prompts written against our sample taxonomy failed on Dana\'s team\'s event names in the beta.',
    context: 'Raised in the cohort builder thread after the beta feedback notes; Priya and Sarah agreed to try it on two customers first.',
  };
  const workingFile = join(recorded, 'capture-working.json');
  const deadline = Date.now() + 5 * 60_000;
  let result = await callTool(token, 'capture', args);
  while (Date.now() < deadline
    && (result.structuredContent?.status === 'working' || (result.isError && result.structuredContent?.error?.retryable))) {
    if (result.structuredContent.status === 'working' && !existsSync(workingFile)) {
      await writeFile(workingFile, JSON.stringify(result, null, 2).replaceAll(origin, '{origin}'));
    }
    await new Promise(resolve => setTimeout(resolve, 10_000));
    result = await callTool(token, 'capture', args);
  }
  assert.ok(!result.isError, `capture refused: ${JSON.stringify(result.structuredContent)}`);
  assert.equal(result.structuredContent.status, 'completed', `capture must complete: ${JSON.stringify(result.structuredContent)}`);
  return { args, haveWorking: existsSync(workingFile) };
}

/** A Claude connection is pinned by its callback: it gets the six card tools and the app-only card actions, and the
 * view without ChatGPT's ui.domain, whose format Claude doesn't share. */
async function checkClaudeSurface(token) {
  const { tools } = await rpc(token, 'tools/list');
  const cards = appOnly(tools, 'Claude').filter(tool => tool._meta?.ui?.resourceUri === VIEW_URI);
  assert.equal(cards.length, 6, 'A Claude connection adds six card tools.');
  const { contents } = await rpc(token, 'resources/read', { uri: VIEW_URI });
  // Studio names its origin as ui.domain only for ChatGPT, and only over https; Claude keeps its default sandbox.
  if (origin.startsWith('https://')) assert.equal(contents[0]._meta.ui.domain, undefined, 'Claude gets its default sandbox domain.');
  return { cards: cards.map(tool => tool.name) };
}

// ---------- The grid ----------

// `narrow` is the 320 px floor Claude asks cards to work at: inline, the host page's 16 px margins leave the frame's
// content box, the card's viewport, exactly 320 px; fullscreen, the card is the whole 320 px viewport. `w360`, `w768`
// and `w1440` are the phone, tablet and desktop windows the thread card's change review is checked at.
const VIEWPORTS = {
  inline: { desktop: { width: 800, height: 900 }, phone: { width: 390, height: 844 }, narrow: { width: 352, height: 844 }, w680: { width: 680, height: 900 }, w320: { width: 320, height: 844 },
    w360: { width: 360, height: 800 }, w768: { width: 768, height: 1024 }, w1440: { width: 1440, height: 900 } },
  fullscreen: { desktop: { width: 1220, height: 900 }, phone: { width: 390, height: 844 }, narrow: { width: 320, height: 844 }, tall: { width: 1220, height: 1600 },
    w360: { width: 360, height: 800 }, w768: { width: 768, height: 1024 }, w1440: { width: 1440, height: 900 } },
};

function viewFrame(page) {
  return page.frames().find(frame => frame.parentFrame()?.url().startsWith(`${ORIGINS.sandbox}/sandbox.html`));
}

/** Opens the host page for `query` and returns the view's frame once the card is ready. */
async function openView(page, query) {
  await page.goto(`${ORIGINS.host}/index.html?${query}`);
  await page.waitForFunction(() => ['ready', 'failed'].includes(document.body.dataset.status), null, { timeout: 90_000 });
  const hostError = await page.locator('#host-error').textContent();
  if (hostError) throw new Error(`host: ${hostError}`);
  const frame = viewFrame(page);
  assert.ok(frame, 'view frame');
  await frame.waitForFunction(() => document.body?.dataset.status === 'ready', null, { timeout: 30_000 });
  return frame;
}

/** At a text zoom: the card's pieces (title, pill, Expand, lines, chips and what's inside them, buttons) that overlap
 * each other; the ones whose text is cut off sideways (a line clamped on purpose ends in an ellipsis and isn't clipped
 * sideways); and text squeezed narrower than two of its letters, which then breaks letter by letter. */
function collisions() {
  const label = element => `${element.tagName.toLowerCase()} "${(element.textContent ?? '').trim().slice(0, 30)}"`;
  const pieces = [...document.querySelectorAll('.mcp-apps-title, .status-pill, .mcp-apps-heading-end button, .mcp-apps-card > p, .mcp-apps-chip, .mcp-apps-chip > :not(.sr-only), [data-actions] button')]
    .filter(element => element.getClientRects().length && !element.closest('.sr-only'));
  const overlaps = [];
  for (const [index, a] of pieces.entries()) for (const b of pieces.slice(index + 1)) {
    if (a.contains(b) || b.contains(a)) continue;
    const r = a.getBoundingClientRect(), q = b.getBoundingClientRect();
    if (Math.min(r.right, q.right) - Math.max(r.left, q.left) > 1 && Math.min(r.bottom, q.bottom) - Math.max(r.top, q.top) > 1) overlaps.push(`${label(a)} × ${label(b)}`);
  }
  const clipped = pieces.filter(element => element.scrollWidth > element.clientWidth + 1 && getComputedStyle(element).overflowX !== 'visible').map(label);
  // Text squeezed so narrow it breaks inside its words: more lines than words. Only shown text counts (not a
  // button's hidden busy label, which only sizes it).
  const shown = element => {
    const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT);
    const nodes = [];
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      if (node.textContent.trim() && !node.parentElement.closest('.sr-only') && getComputedStyle(node.parentElement).visibility !== 'hidden') nodes.push(node);
    }
    return nodes;
  };
  const lines = nodes => new Set(nodes.flatMap(node => {
    const range = document.createRange();
    range.selectNodeContents(node);
    return [...range.getClientRects()].filter(rect => rect.width > 0).map(rect => Math.round(rect.top));
  })).size;
  const squeezed = pieces.filter(element => {
    const nodes = shown(element);
    const words = nodes.map(node => node.textContent).join(' ').trim().split(/\s+/).filter(Boolean).length;
    return words > 0 && lines(nodes) > words;
  }).map(label);
  return { overlaps, clipped, squeezed };
}

/** An inline decision card's layout, in CSS px: where the title's first line, the pill's text and the Expand icon are
 * centred (y); whether the title's text runs into the pill; the gaps between its stacked blocks; whether each initials
 * avatar holds its letters with room to spare; and where the byline sits beside the buttons (on their line at the
 * end, or under them at the start) while the buttons keep their natural width. */
function inlineLayout() {
  const card = document.querySelector('.mcp-apps-card');
  if (!card) return null;
  // The glyph boxes of an element's own text (its text nodes), not of the inline boxes around it.
  const textRects = element => {
    const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT);
    const rects = [];
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      if (!node.textContent.trim() || node.parentElement.closest('.sr-only') || getComputedStyle(node.parentElement).visibility === 'hidden') continue;
      const range = document.createRange();
      range.selectNodeContents(node);
      rects.push(...[...range.getClientRects()].filter(rect => rect.width > 0 && rect.height > 0));
    }
    return rects.sort((a, b) => a.top - b.top || a.left - b.left);
  };
  const centre = rect => rect && Math.round((rect.top + rect.height / 2) * 10) / 10;
  const meets = (a, b) => Math.min(a.right, b.right) - Math.max(a.left, b.left) > 0.5 && Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 0.5;
  const title = card.querySelector('.mcp-apps-heading .mcp-apps-title');
  if (!title) return null;
  const pill = card.querySelector('.mcp-apps-heading .status-pill');
  const expand = card.querySelector('.mcp-apps-heading-end svg');
  const titleLines = title ? textRects(title) : [];
  const firstLine = titleLines[0];
  const pillBox = pill?.getBoundingClientRect();
  const pillText = pill ? textRects(pill)[0] : undefined;
  const blocks = [...card.children].filter(element => !element.matches('.sr-only') && element.getBoundingClientRect().height > 1);
  const gaps = blocks.slice(1).map((element, index) => Math.round((element.getBoundingClientRect().top - blocks[index].getBoundingClientRect().bottom) * 10) / 10);
  // What a block visibly paints: text by its glyph boxes, and chips, pills, buttons, icons and avatars by their boxes.
  const ink = element => {
    const painted = element.querySelectorAll('.status-pill, .mcp-apps-chip, button:not(.mcp-apps-heading-end button), svg, .person-avatar');
    const boxes = painted.length ? [...painted].map(item => item.getBoundingClientRect()) : [];
    const texts = [...element.querySelectorAll('.mcp-apps-title, .mcp-apps-byline')].flatMap(textRects);
    // Lines a clamp hides lie outside the block's own box, so they don't count.
    const own = element.getBoundingClientRect();
    const rects = [...boxes, ...texts, ...(painted.length || texts.length ? [] : textRects(element))]
      .filter(rect => rect.height > 0 && rect.top < own.bottom - 0.5 && rect.bottom > own.top + 0.5);
    return { top: Math.min(...rects.map(rect => rect.top)), bottom: Math.max(...rects.map(rect => rect.bottom)) };
  };
  const inkGaps = blocks.slice(1).map((element, index) => Math.round((ink(element).top - ink(blocks[index]).bottom) * 10) / 10);
  const avatars = [...card.querySelectorAll('.person-avatar')].map(avatar => {
    const text = textRects(avatar)[0];
    return { initials: avatar.textContent, box: Math.round(avatar.getBoundingClientRect().width), text: text ? Math.round(text.width * 10) / 10 : 0 };
  });
  const row = card.querySelector('[data-actions]');
  const buttons = row ? [...row.querySelectorAll('button')] : [];
  const byline = row?.querySelector('.mcp-apps-byline');
  let bylinePlace = null;
  if (byline && buttons.length) {
    const b = byline.getBoundingClientRect(), rowBox = row.getBoundingClientRect();
    const last = buttons.at(-1).getBoundingClientRect(), first = buttons[0].getBoundingClientRect();
    const overlaps = buttons.some(button => meets(button.getBoundingClientRect(), b));
    bylinePlace = overlaps ? 'overlaps'
      : b.top < last.bottom && b.left >= last.right && Math.abs(b.right - rowBox.right) <= 1 ? 'beside, at the end'
      : b.top >= first.bottom && Math.abs(b.left - rowBox.left) <= 1 ? 'under, at the start' : 'misplaced';
  }
  return {
    titleLine: centre(firstLine), pillText: pillBox && firstLine && pillBox.top < firstLine.bottom ? centre(pillText) : null, expand: centre(expand?.getBoundingClientRect()),
    titlePillOverlap: Boolean(pillBox && titleLines.some(rect => meets(rect, pillBox))),
    pillHeight: pillBox && Math.round(pillBox.height * 10) / 10, titleLineHeight: parseFloat(getComputedStyle(title).lineHeight),
    gaps, inkGaps, avatars, bylinePlace,
    squeezedButtons: buttons.filter(button => button.scrollWidth > button.clientWidth + 1 || textRects(button).length > 1).map(button => button.textContent),
  };
}

/** The fullscreen list's back control: its arrow's left edge, the opened decision's title's left edge, its width, and
 * the widest it may be (its arrow plus padding and border, or its minimum target when that is larger). */
function backLayout() {
  const button = document.querySelector('.mcp-apps-back button');
  const arrow = button?.querySelector('svg')?.getBoundingClientRect();
  const title = document.querySelector('.mcp-apps-detail .mcp-apps-title');
  const range = document.createRange();
  range.selectNodeContents(title);
  const style = button && getComputedStyle(button);
  const sides = style ? ['paddingLeft', 'paddingRight', 'borderLeftWidth', 'borderRightWidth'].reduce((sum, key) => sum + parseFloat(style[key]), 0) : 0;
  const target = matchMedia('(pointer: coarse)').matches ? 44 : 28;
  return {
    arrowLeft: arrow ? Math.round(arrow.left * 10) / 10 : null,
    titleLeft: Math.round(range.getClientRects()[0].left * 10) / 10,
    width: button ? Math.round(button.getBoundingClientRect().width * 10) / 10 : 0,
    natural: Math.max((arrow?.width ?? 0) + sides, target),
  };
}

/** Layout facts measured inside the view document. The host's fullscreen control sits in the heading, apart from the actions. */
function measure({ clearance }) {
  const visible = element => {
    const style = getComputedStyle(element);
    return element.getClientRects().length > 0 && style.visibility !== 'hidden' && style.display !== 'none';
  };
  const label = element => `${element.tagName.toLowerCase()} "${(element.textContent ?? '').trim().slice(0, 40)}"`;
  const all = [...document.body.querySelectorAll('*')].filter(visible);
  const smallText = all.filter(element => [...element.childNodes].some(node => node.nodeType === 3 && node.textContent.trim())
    && parseFloat(getComputedStyle(element).fontSize) < 12).map(label);
  // A link inside a sentence is exempt, as in WCAG 2.5.8: its size is set by the line height of the text around it.
  // A link alone in its paragraph or list item is no sentence, so it stays checked.
  const inSentence = element => {
    const block = element.closest('p, li, td, blockquote');
    return element.matches('a[href]') && getComputedStyle(element).display === 'inline' && block !== null
      && block.textContent.trim().length > element.textContent.trim().length;
  };
  const smallTargets = all.filter(element => element.matches('button, a[href], [role="button"], input, select, textarea') && !inSentence(element))
    .filter(element => { const box = element.getBoundingClientRect(); return box.width < 24 || box.height < 24; }).map(label);
  const nestedScroll = all.filter(element => {
    const style = getComputedStyle(element);
    return /(auto|scroll)/.test(`${style.overflowX} ${style.overflowY}`)
      && (element.scrollHeight > element.clientHeight + 1 || element.scrollWidth > element.clientWidth + 1);
  }).map(label);
  const actions = document.querySelector('[data-actions]');
  const actionCount = actions ? [...actions.querySelectorAll('button, a[href], [role="button"]')].filter(visible).length : 0;
  const root = document.documentElement;
  window.scrollTo(0, root.scrollHeight);
  for (const column of document.querySelectorAll('.mcp-apps-detail-body')) column.scrollTop = column.scrollHeight;
  const footer = document.querySelector('.mcp-apps-full .mcp-apps-footer');
  // A record shorter than its column keeps its natural rhythm: no row grows into the free space.
  const column = document.querySelector('.mcp-apps-detail-body');
  const rowGap = column ? parseFloat(getComputedStyle(column).rowGap) : 0;
  const stretchedRows = column ? [...column.children].filter(visible).flatMap((row, index, rows) => {
    const next = rows[index + 1];
    // Stretched rows stretch their own boxes too, so measure where their text and controls end.
    const walker = document.createTreeWalker(row, NodeFilter.SHOW_TEXT);
    const ends = [row.getBoundingClientRect().top];
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      if (!node.textContent.trim()) continue;
      const range = document.createRange();
      range.selectNodeContents(node);
      ends.push(range.getBoundingClientRect().bottom);
    }
    const contentBottom = Math.max(...ends);
    const slack = (next ? next.getBoundingClientRect().top - rowGap : row.getBoundingClientRect().bottom) - contentBottom;
    return slack > 24 ? [label(row)] : [];
  }) : [];
  const contentBottom = Math.max(0, ...all.filter(element => !element.children.length || element.matches('button, a[href]'))
    .map(element => element.getBoundingClientRect().bottom));
  return {
    overflowX: root.scrollWidth > root.clientWidth + 1,
    smallText, smallTargets, nestedScroll, actionCount,
    hasActions: Boolean(actions),
    dark: root.classList.contains('dark'),
    docHeight: root.scrollHeight, viewHeight: window.innerHeight,
    clearanceOk: contentBottom <= window.innerHeight - clearance + 1,
    contentBottom,
    // The fullscreen footer paints what the view behind it paints, so no band shows in any host.
    footerBackground: footer && getComputedStyle(footer).backgroundColor,
    stretchedRows,
    viewBackground: getComputedStyle(document.querySelector('.mcp-apps-full') ?? document.body).backgroundColor,
    text: document.body.innerText,
  };
}

async function runCell(browser, cell) {
  const name = `${cell.variant}-${cell.state}-${cell.host}-${cell.theme}-${cell.width}`;
  const mode = cell.mode ?? 'inline';
  const page = await browser.newPage({ viewport: VIEWPORTS[mode][cell.width], deviceScaleFactor: 2, colorScheme: cell.theme });
  const consoleErrors = [];
  // The harness's own resources (favicon, the MCP client's optional GET stream, which stateless
  // Studio answers 405) aren't the card's; anything else the page logs as an error is.
  const harnessResource = message => Object.values(ORIGINS).some(local => message.location().url?.startsWith(local))
    && message.text().startsWith('Failed to load resource');
  page.on('console', message => {
    if (message.type() === 'error' && !harnessResource(message)) consoleErrors.push(`${message.text()} (${message.location().url})`);
  });
  page.on('pageerror', error => consoleErrors.push(error.message));
  const problems = [];
  let layout = null;
  const check = (ok, message) => { if (!ok) problems.push(message); };
  try {
    const query = new URLSearchParams({ tool: cell.tool, args: JSON.stringify(cell.args ?? {}), theme: cell.theme, mode, mcp: cell.mcp, host: cell.host });
    if (cell.result) query.set('result', cell.result);
    const frame = await openView(page, query);
    if (cell.waitFor) await frame.getByText(cell.waitFor, { exact: false }).first().waitFor({ timeout: 120_000 });
    // List to detail: open a row of the fullscreen Decisions list, then wait for its decision.
    if (cell.openRow) {
      await frame.getByRole('button', { name: cell.openRow }).first().click({ timeout: 10_000 });
      await frame.locator('.mcp-apps-back').waitFor({ timeout: 10_000 });
      await frame.locator('.mcp-apps-detail .mcp-apps-title').waitFor({ timeout: 30_000 });
    }
    // Text zoom (OpenAI's 200% check): every size is in rem, so doubling the root font size doubles all text.
    if (cell.zoom) await frame.evaluate(zoom => { document.documentElement.style.fontSize = `${zoom * 100}%`; }, cell.zoom);
    await page.waitForTimeout(400);
    const facts = await frame.evaluate(measure, { clearance: FULLSCREEN_CLEARANCE });
    // A decision card's title row lines up on one y, its title never runs into its pill, its blocks are evenly spaced,
    // its avatars hold their initials, and its byline sits beside or under the buttons, which keep their width.
    if (cell.kind === 'decision' && mode === 'inline' && !cell.zoom) {
      layout = await frame.evaluate(inlineLayout);
      if (layout) {
        if (layout.pillText !== null) check(Math.abs(layout.titleLine - layout.pillText) <= 1, `title line at y=${layout.titleLine}, pill text at y=${layout.pillText}`);
        if (layout.expand !== null) check(Math.abs(layout.titleLine - layout.expand) <= 1, `title line at y=${layout.titleLine}, Expand at y=${layout.expand}`);
        check(layout.pillHeight === null || layout.pillHeight <= layout.titleLineHeight + 0.5, `pill ${layout.pillHeight}px is taller than the title's ${layout.titleLineHeight}px line`);
        check(!layout.titlePillOverlap, 'the title runs into the pill');
        check(!layout.gaps.length || Math.max(...layout.gaps) - Math.min(...layout.gaps) <= 1, `uneven block gaps: ${layout.gaps.join(', ')}`);
        check(!layout.inkGaps.length || Math.max(...layout.inkGaps) - Math.min(...layout.inkGaps) <= 1, `uneven visible gaps: ${layout.inkGaps.join(', ')}`);
        for (const avatar of layout.avatars) check(avatar.text + 4 <= avatar.box, `avatar ${avatar.initials}: ${avatar.text}px of text in a ${avatar.box}px circle`);
        check(!layout.squeezedButtons.length, `squeezed buttons: ${layout.squeezedButtons.join(', ')}`);
        check(layout.bylinePlace === null || layout.bylinePlace.startsWith('beside') || layout.bylinePlace.startsWith('under'), `byline ${layout.bylinePlace}`);
      }
    }
    // The way back from a decision the list opened: its arrow on the title's start edge, and the control never stretched.
    if (cell.openRow) {
      const back = await frame.evaluate(backLayout);
      check(back.arrowLeft !== null && Math.abs(back.arrowLeft - back.titleLeft) <= 1, `back arrow at x=${back.arrowLeft}, title at x=${back.titleLeft}`);
      check(back.width <= back.natural + 1, `back control ${back.width}px wide for ${back.natural}px of content, padding and target`);
    }
    if (cell.zoom) {
      const zoomed = await frame.evaluate(collisions);
      check(!zoomed.overlaps.length, `overlap at ${cell.zoom * 100}% text: ${zoomed.overlaps.join(', ')}`);
      check(!zoomed.clipped.length, `clipped at ${cell.zoom * 100}% text: ${zoomed.clipped.join(', ')}`);
      check(!zoomed.squeezed.length, `squeezed at ${cell.zoom * 100}% text: ${zoomed.squeezed.join(', ')}`);
    }
    check(!facts.overflowX, 'horizontal overflow');
    check(!facts.smallText.length, `text under 12px: ${facts.smallText.join(', ')}`);
    check(!facts.smallTargets.length, `tap targets under 24px: ${facts.smallTargets.join(', ')}`);
    check(facts.dark === (cell.theme === 'dark'), `theme ${cell.theme} not applied`);
    check(facts.text.trim().length > 0, 'empty card');
    if (cell.expectText) check(cell.expectText.test(facts.text), `missing ${cell.expectText}`);
    if (cell.noImage) check(await frame.locator('img').count() === 0, 'the card drew an image the result carries no widget-only walkthrough for');
    if (cell.images) check(await frame.locator('img').count() === cell.images, `${await frame.locator('img').count()} images, not the walkthrough's ${cell.images}`);
    for (const name of cell.actions ?? []) {
      check(await frame.locator('[data-actions]').getByRole('button', { name, exact: true }).count() === 1, `no ${name} in the action row`);
    }
    // An inline card keeps a way into Studio: without Open in Studio in its actions, its title links there.
    if (cell.titleLink) {
      const titles = await frame.locator('.mcp-apps-heading a[href]').evaluateAll(links => links.map(link => link.getAttribute('href')));
      check(titles.length === 1 && titles[0].startsWith(`${origin}/`), `the title doesn't open Studio, and no action does: ${titles.join(', ')}`);
    }
    if (mode === 'inline') {
      check(!facts.nestedScroll.length, `nested scroll: ${facts.nestedScroll.join(', ')}`);
      check(facts.actionCount <= 2, `${facts.actionCount} inline actions`);
      check(facts.docHeight <= facts.viewHeight + 1, `card scrolls inside its frame (${facts.docHeight} > ${facts.viewHeight})`);
      const frameHeight = await page.locator('#app-frame').evaluate(element => element.getBoundingClientRect().height);
      check(Math.abs(frameHeight - 2 - facts.docHeight) <= 4, `frame height ${frameHeight} isn't content-driven (${facts.docHeight})`);
    } else {
      check(facts.clearanceOk, `content ends at ${Math.round(facts.contentBottom)} of ${facts.viewHeight}: under ${FULLSCREEN_CLEARANCE}px composer clearance`);
      check(!facts.stretchedRows.length, `rows stretched into free space: ${facts.stretchedRows.join(', ')}`);
      if (facts.footerBackground) check(facts.footerBackground === facts.viewBackground, `footer paints ${facts.footerBackground} over a ${facts.viewBackground} view`);
    }
    // A live successful result names its card kind and its tool's title for the view.
    if (!cell.result && cell.state !== 'error') {
      const card = JSON.parse(await page.locator('#tool-meta').textContent() || 'null');
      check(card?.kind === cell.kind && card?.title === cell.title,
        `result _meta["${CARD_META}"] ${JSON.stringify(card)} isn't {kind:${cell.kind}, title:${cell.title}}`);
    }
    if (cell.modelContext) {
      const context = await page.locator('#model-context').textContent();
      check(cell.modelContext.test(context), `model context ${JSON.stringify(context)} doesn't match ${cell.modelContext}`);
    }
    // The measure step scrolled the page and a fullscreen record's own column to their ends; shoot from the top.
    await frame.evaluate(() => {
      window.scrollTo(0, 0);
      for (const column of document.querySelectorAll('.mcp-apps-detail-body')) column.scrollTop = 0;
    });
    if (mode === 'inline') await page.locator('#app-frame').screenshot({ path: join(shots, `${name}.png`) });
    else await page.screenshot({ path: join(shots, `${name}.png`) });
    // Links open only on Studio's origin, through the host.
    const studio = frame.locator('[data-actions]').getByRole('button', { name: /Studio/ }).or(frame.locator('[data-actions]').getByRole('link', { name: /Studio/ }));
    if (mode === 'inline' && await studio.count()) {
      await studio.first().click();
      await page.waitForFunction(() => document.getElementById('opened-links').textContent.trim().length > 0, null, { timeout: 5_000 }).catch(() => {});
      const links = (await page.locator('#opened-links').textContent()).trim().split('\n').filter(Boolean);
      check(links.length > 0, 'Open in Studio opened nothing');
      for (const link of links) check(link.startsWith(`${origin}/`), `link off Studio's origin: ${link}`);
    }
    if (cell.expand) {
      // Expand is the heading's icon, apart from the action row.
      check(await frame.locator('[data-actions]').getByRole('button', { name: cell.expand, exact: true }).count() === 0, `${cell.expand} sits in the action row`);
      await frame.locator('.mcp-apps-heading-end').getByRole('button', { name: cell.expand, exact: true }).click();
      await page.waitForFunction(() => document.body.dataset.displayMode === 'fullscreen', null, { timeout: 5_000 })
        .catch(() => problems.push(`${cell.expand} didn't request fullscreen`));
    }
    check(!consoleErrors.length, `console errors: ${consoleErrors.join(' | ')}`);
  } catch (error) {
    problems.push(error.message.split('\n')[0]);
    await page.screenshot({ path: join(shots, `${name}.failed.png`) }).catch(() => {});
  } finally {
    await page.close();
  }
  return { name, ok: !problems.length, problems, ...(layout && { layout }) };
}

function cells({ threadId, haveWorking, live }) {
  const random = randomUUID();
  const variants = [
    // Proposals first: Tessera has six awaiting a decision, so the inline card shows only proposals.
    { variant: 'decisions', kind: 'decisions', tool: 'open_decisions', args: {}, states: [
      { state: 'inline', expectText: /Hold EU-Frankfurt at the 25% step through Resolve week/ },
      { state: 'fullscreen', mode: 'fullscreen', expectText: /Freeze ClickHouse events table DDL until the EU-Frankfurt cutover is signed off/ },
      // List to detail: a row opens its decision in place, and the way back sits on the title's edge, never stretched.
      { state: 'detail', mode: 'fullscreen', widths: ['desktop', 'phone'], openRow: /Hold EU-Frankfurt at the 25% step through Resolve week/, expectText: /What it costs/ },
      { state: 'empty', mcp: 'empty', expectText: /No decisions yet/ },
      { state: 'error', result: 'refusal-unavailable.shaped', expectText: /Try again in a moment/ },
    ] },
    { variant: 'search', kind: 'decisions', tool: 'find_decisions', args: { query: 'rollback' }, states: [
      { state: 'inline', expectText: /Every cutover step names its rollback before it runs/ },
      { state: 'empty', args: { query: 'kubernetes autoscaling' }, expectText: /No decisions mention/ },
      { state: 'error', args: { query: '' } },
    ] },
    // The longest title, an accepted decision four documents are constrained by.
    { variant: 'decision', kind: 'decision', tool: 'show_decision', args: { document_id: doc('01') }, states: [
      { state: 'inline', expectText: /Freeze ClickHouse events table DDL[\s\S]*Accepted by/, expand: 'Expand' },
      // OpenAI's text-resize check: at 200% text nothing overlaps, clips or scrolls sideways.
      { state: 'zoom-200', zoom: 2, widths: ['desktop', 'narrow'], expectText: /Freeze ClickHouse events table DDL/ },
      // The longest title beside a long pill ("Accepted guidance"): it wraps and never runs into the pill.
      { state: 'long-title', widths: ['w680', 'phone', 'w320'], expectText: /is signed off/ },
      { state: 'fullscreen', mode: 'fullscreen', expectText: /Owner: Marcus Rodriguez/ },
      { state: 'error', args: { document_id: random }, expectText: /isn't in this project/ },
    ] },
    // ≤ 2 primary actions: a decidable proposal spends them on Accept and Reject; Expand is apart.
    { variant: 'proposal', kind: 'decision', tool: 'show_decision', args: { document_id: doc('21') }, states: [
      { state: 'inline', expectText: /Hold EU-Frankfurt at the 25% step[\s\S]*Proposed by\s+\S[\s\S]*?,\s*\w{3} \d/, expand: 'Expand', actions: ['Accept', 'Reject'] },
      { state: 'zoom-200', zoom: 2, widths: ['desktop', 'narrow'], expectText: /Hold EU-Frankfurt at the 25% step/ },
      { state: 'fullscreen', mode: 'fullscreen', expectText: /What it costs/, actions: ['Accept', 'Reject'] },
    ] },
    // A proposed scope through the decision card's layout.
    { variant: 'scope', kind: 'decision', tool: 'show_decision', args: { document_id: doc('10') }, states: [
      { state: 'inline', expectText: /Send anomaly insights to a customer's Slack alert channel/, expand: 'Expand' },
      { state: 'fullscreen', mode: 'fullscreen', expectText: /Acceptance criteria/ },
      // A panel taller than the record: the rows keep their spacing, and the free space stays below them.
      { state: 'fullscreen-tall', mode: 'fullscreen', widths: ['tall'], expectText: /Acceptance criteria/ },
    ] },
    // A decision the per-tier cap superseded: its pill says so, and its "Superseded by" chip names what holds now.
    { variant: 'superseded', kind: 'decision', tool: 'show_decision', args: { document_id: doc('15') }, states: [
      { state: 'inline', expectText: /Superseded[\s\S]*Superseded by/ },
      { state: 'fullscreen', mode: 'fullscreen', expectText: /Per-tier cap on explainer spend/ },
    ] },
    // A proposal the team rejected, and a method it stopped using: each pill, the person's note, then the byline
    // naming who did it.
    { variant: 'rejected', kind: 'decision', tool: 'show_decision', args: { document_id: doc('14') }, states: [
      { state: 'inline', expectText: /Rejected[\s\S]*Note:\s*Shard reads are what caused the July timeouts[\s\S]*Rejected by/ },
      { state: 'fullscreen', mode: 'fullscreen', expectText: /Shard reads are what caused the July timeouts/ },
    ] },
    { variant: 'retired', kind: 'decision', tool: 'show_decision', args: { document_id: doc('24') }, states: [
      { state: 'inline', expectText: /Retired[\s\S]*Retired by/ },
    ] },
    { variant: 'capture', kind: 'capture', tool: 'capture', args: {}, states: [
      ...(haveWorking ? [{ state: 'working', result: 'capture-working', expectText: /drafting/i }] : []),
      ...(live ? [{ state: 'completed', expectText: /waiting for a person to review/, modelContext: /completed/ }] : []),
      { state: 'input-required', result: 'capture-input-required.shaped', expectText: /Keep both/, modelContext: /<untrusted>.*<\/untrusted>/s },
      { state: 'failed', result: 'capture-failed.shaped', expectText: /Change the wording to capture again/ },
      { state: 'error', args: { kind: 'opinion', title: 'x', statement: 'x' } },
    ] },
    { variant: 'thread', kind: 'thread', tool: 'show_thread', args: { thread_id: threadId }, states: [
      { state: 'inline', expectText: /Frankfurt cutover/i, expand: 'Expand' },
      { state: 'fullscreen', mode: 'fullscreen', expectText: /Frankfurt cutover/i },
      // A delivered thread without a Source change (its work is a GitHub pull request) and no widget-only walkthrough:
      // its pull request, then its open preview, and its title opens Studio.
      { state: 'delivered', result: 'thread-delivered.shaped', expectText: /Green Get started button/, noImage: true, titleLink: true, actions: ['Open pull request', 'Open preview'] },
      { state: 'delivered-fullscreen', mode: 'fullscreen', result: 'thread-delivered.shaped', expectText: /Progress/, noImage: true, actions: ['Open pull request', 'Open preview'] },
      // Its Our Git change, from delivered to merged: each state's next step and the preview inline, with three thumbnails;
      // fullscreen, the walkthrough at full size (a Before / After pair and one more), the change and the composer.
      ...[
        ['available', ['Submit for review', 'Open preview'], /Changes available/],
        ['pending', ['Approve and merge', 'Open preview'], /Awaiting approval/],
        ['merging', ['Open preview'], /Merging into main/],
        ['merged', ['Open in Releases', 'Open preview'], /Merged into main/],
        ['held', ['Open in Releases'], /Reconcile the thread/],
        ['no-merge-access', ['Open preview', 'Review in Releases'], /approving needs merge access on Tessera cards/],
        // A GitHub pull request is open on delivery, so it starts awaiting approval: no Submit step.
        ['github-pending', ['Approve and merge', 'Open preview'], /Awaiting approval/],
      ].flatMap(([change, actions, expectText]) => [
        { state: `change-${change}`, result: `thread-change-${change}.shaped`, widths: ['w360', 'w768', 'w1440'], expectText, images: 3, titleLink: true, actions },
        { state: `change-${change}-fullscreen`, mode: 'fullscreen', result: `thread-change-${change}.shaped`, widths: ['w360', 'w768', 'w1440'], expectText, images: 3, actions },
      ]),
      { state: 'error', args: { thread_id: random } },
    ] },
    { variant: 'threads', kind: 'threads', tool: 'show_thread', args: {}, states: [
      { state: 'inline', expectText: /Frankfurt cutover/i },
      { state: 'empty', mcp: 'empty', expectText: /No delivery threads yet/ },
      { state: 'error', result: 'refusal-unavailable.shaped', expectText: /Try again in a moment/ },
    ] },
    { variant: 'guidance', kind: 'guidance', tool: 'get_guidance', args: { request: 'Run the Frankfurt cutover 100% step' }, states: [
      { state: 'inline', expectText: /names its rollback|Freeze ClickHouse|Cutover step checklist/ },
      { state: 'fullscreen', mode: 'fullscreen', expectText: /names its rollback|Freeze ClickHouse|Cutover step checklist/ },
      { state: 'empty', mcp: 'empty', expectText: /No accepted decisions apply yet/ },
      { state: 'error', args: { request: '' } },
    ] },
  ];
  // Each host shape reads the same project: ChatGPT and Claude through their own pinned connection (the empty project
  // keeps the ChatGPT one), Desktop through Claude's. Desktop draws with claude.ai's styles and differs only in how
  // results reach the card, so one theme and width per state covers it.
  const shapes = { chatgpt: [['light', 'dark'], ['desktop', 'phone', 'narrow']], claude: [['light', 'dark'], ['desktop', 'phone', 'narrow']], desktop: [['light'], ['desktop']] };
  return variants.flatMap(({ states, ...variant }) => states.flatMap(state => Object.entries(shapes).flatMap(([host, [themes, widths]]) =>
    themes.flatMap(theme => (state.widths ?? widths).map(width => ({ ...variant, ...state, host, theme, width, mcp: state.mcp ?? (host === 'chatgpt' ? 'seeded' : 'claude') }))))));
}

/** Publishes `content` as a new document `card-accept-<run>.md` in `folder` (its relative links resolve from there),
 * keyed by `run` so a retry returns the same document, and returns its id. */
async function createDocument(token, folder, content, run = randomUUID()) {
  const created = await callTool(token, 'create', { path: `knowledge/${folder}/card-accept-${run}.md?key=card-accept-${run}`, body: content });
  assert.ok(!created.isError, `create ${folder}/card-accept-${run}.md: ${JSON.stringify(created.structuredContent)}`);
  return created.structuredContent.documentId;
}

const proposalContent = (title, extension, body) => `---\ntype: Decision\ntitle: ${JSON.stringify(title)}\nsupabuild:\n  status: proposed\n${extension}---\n${body}\n`;

/** A fresh proposal titled `title` plus its run's tag, so a flow finds its own card among earlier runs'. */
async function createProposal(token, title, { extension = '  rationale: People decide where they read the proposal.\n', body = 'A person with approve may accept or reject a proposal on its card in chat.' } = {}) {
  const run = randomUUID();
  return createDocument(token, 'decisions', proposalContent(`${title} (${run.slice(0, 8)})`, extension, body), run);
}

/** Opens a decision's inline card and returns its frame. */
const openDecision = (page, id, extra = {}) => openView(page, new URLSearchParams({ tool: 'show_decision', args: JSON.stringify({ document_id: id }), theme: 'light', mode: 'inline', mcp: 'seeded', ...extra }));
/** The same, for a proposal in the scratch project, where every decide flow runs. */
const openScratch = (page, id, extra = {}) => openDecision(page, id, { mcp: 'scratch', ...extra });
const acceptButton = frame => frame.locator('[data-actions]').getByRole('button', { name: 'Accept', exact: true });

async function assertAccepted(token, id) {
  const read = await callTool(token, 'read', { path: `knowledge/${id}` });
  assert.equal(read.structuredContent?.document?.standing, 'accepted', `Studio reads the decision as accepted: ${JSON.stringify(read.structuredContent)}`);
}

/** Runs `steps` on fresh pages, keeping a screenshot of each when a step fails. */
async function withPages(browser, count, name, steps, options = { viewport: VIEWPORTS.inline.desktop }) {
  const pages = await Promise.all(Array.from({ length: count }, () => browser.newPage(options)));
  try {
    await steps(...pages);
  } catch (error) {
    await Promise.all(pages.map((page, index) => page.screenshot({ path: join(shots, `${name}-${index + 1}.failed.png`) }).catch(() => {})));
    throw error;
  } finally {
    await Promise.all(pages.map(page => page.close()));
  }
}

/** A person accepts a new proposed decision on its inline card; Studio then reads it as accepted. */
async function acceptFromCard(browser, token) {
  const id = await createProposal(token, 'Accept proposals from their card');
  await withPages(browser, 1, 'accept-from-card', async page => {
    const frame = await openScratch(page, id);
    const accept = acceptButton(frame);
    await accept.click({ timeout: 10_000 });
    await frame.getByText('Accepted guidance', { exact: true }).first().waitFor({ timeout: 30_000 });
    assert.equal(await accept.count(), 0, 'An accepted decision offers no Accept.');
  });
  await assertAccepted(token, id);
  return id;
}

const CHANGED = CARD_WORDS.changed;
// decide_proposal's results as the server writes them (a server test keeps the file current); the audit's permission
// refusal answers with the forbidden one.
const DECIDED = JSON.parse(await readFile(new URL('../src/mcp-apps-decide-fixtures.json', import.meta.url), 'utf8'));

/** Two proposals' cards are open in one chat. Accepting the first moves the project's revision, so the second card's
 * first Accept is refused as stale: it says so calmly, keeps Accept and Reject usable, and accepts on the next click. */
async function acceptStaleCard(browser, token) {
  const ids = [await createProposal(token, 'First of two open cards'), await createProposal(token, 'Second of two open cards')];
  await withPages(browser, 2, 'accept-stale-card', async (first, second) => {
    const frames = [await openScratch(first, ids[0]), await openScratch(second, ids[1])];
    await acceptButton(frames[0]).click({ timeout: 10_000 });
    await frames[0].getByText('Accepted guidance', { exact: true }).first().waitFor({ timeout: 30_000 });
    const accept = acceptButton(frames[1]);
    await accept.click({ timeout: 10_000 });
    await frames[1].getByRole('status').filter({ hasText: CHANGED }).waitFor({ timeout: 30_000 });
    assert.equal(await frames[1].getByRole('alert').count(), 0, 'A stale card is a notice, not an error.');
    assert.equal(await accept.getAttribute('aria-disabled'), null, 'Accept stays usable after the card re-reads the proposal.');
    assert.equal(await frames[1].locator('[data-actions]').getByRole('button', { name: 'Reject', exact: true }).getAttribute('aria-disabled'), null, 'Reject stays usable too.');
    await accept.click({ timeout: 10_000 });
    await frames[1].getByText('Accepted guidance', { exact: true }).first().waitFor({ timeout: 30_000 });
  });
  for (const id of ids) await assertAccepted(token, id);
  return ids;
}

/** The host answers the card's decide call with a bare JSON-RPC error, as chatgpt.com does for any error result. The
 * card re-reads the proposal, finds it still undecided and decidable, and offers the same click again. */
async function hostRejectsDecide(browser, token) {
  const id = await createProposal(token, 'Host rejects the decide call');
  await withPages(browser, 1, 'host-rejects-decide', async page => {
    const frame = await openScratch(page, id, { reject: 'decide_proposal' });
    const accept = acceptButton(frame);
    await accept.click({ timeout: 10_000 });
    await frame.getByText(CARD_WORDS.nothingDecided, { exact: true }).waitFor({ timeout: 30_000 });
    assert.equal(await accept.getAttribute('aria-disabled'), null, 'Accept stays usable: the host refusal was no verdict.');
    assert.equal(await frame.getByText('Decide in Studio', { exact: false }).count(), 0, 'A retryable host refusal does not send the person to Studio.');
  });
  const read = await callTool(token, 'read', { path: `knowledge/${id}` });
  assert.equal(read.structuredContent?.document?.standing, 'proposed', 'The rejected call never reached Studio.');
  return id;
}

/** The thread card's own change actions, with the host answering them from fixtures: Submit for review sends the
 * change's head with the card's one-time approval, and the card re-reads to Awaiting approval. Approve and merge is
 * first refused as expired: the card says so calmly, re-reads and keeps the button, and the next click sends the
 * pending change's approval and base and leaves it approved. Returns the tool calls the card made. */
async function changeFromCard(browser) {
  const read = async name => JSON.parse(await readFile(join(fixtures, `${name}.shaped.json`), 'utf8'));
  const [available, pending] = [await read('thread-change-available'), await read('thread-change-pending')];
  const [live, submitted] = [available.structuredContent.sourceChange, pending.structuredContent.sourceChange];
  const result = structuredContent => ({ structuredContent, content: [{ type: 'text', text: JSON.stringify(structuredContent) }], isError: false });
  const receipt = state => result({ changeId: submitted.id, state, headSha: submitted.headSha, mergeSha: null, studioUrl: submitted.studioUrl });
  const expired = result({ error: { code: 'conflict', status: 409, message: "This card's approval expired.", recovery: 'This card was open too long. Try again.', retryable: false } });
  const replies = {
    submit_change: [receipt('pending')],
    approve_change: [expired, receipt('approved')],
    show_thread: ['thread-change-pending.shaped', 'thread-change-pending.shaped', ...Array(30).fill('thread-change-merging.shaped')],
  };
  let calls = [];
  await withPages(browser, 1, 'change-from-card', async page => {
    const frame = await openView(page, new URLSearchParams({ tool: 'show_thread', args: JSON.stringify({ thread_id: available.structuredContent.threadId }), theme: 'light', mode: 'inline', mcp: 'seeded', result: 'thread-change-available.shaped', replies: JSON.stringify(replies) }));
    const button = name => frame.locator('[data-actions]').getByRole('button', { name, exact: true });
    await button('Submit for review').click({ timeout: 10_000 });
    const approve = button('Approve and merge');
    await approve.waitFor({ timeout: 30_000 });
    await approve.click({ timeout: 10_000 });
    await frame.getByRole('status').filter({ hasText: 'This card was open too long. Try again.' }).waitFor({ timeout: 30_000 });
    assert.equal(await frame.getByRole('alert').count(), 0, 'An expired approval is a notice, not an error.');
    assert.equal(await approve.getAttribute('aria-disabled'), null, 'Approve and merge stays usable after an expired approval.');
    await approve.click({ timeout: 10_000 });
    await frame.getByText('Merging into main', { exact: false }).first().waitFor({ timeout: 30_000 });
    calls = JSON.parse(await page.locator('#host-calls').textContent());
  });
  const acts = calls.filter(call => call.name !== 'show_thread');
  assert.deepEqual(acts.map(call => call.name), ['submit_change', 'approve_change', 'approve_change'], JSON.stringify(calls));
  const [submit, refused, approved] = acts.map(call => call.arguments);
  assert.deepEqual([submit.change_id, submit.head_sha, submit.approval], [live.id, live.headSha, available._meta['supabuild/approval'].submit_change]);
  assert.deepEqual([approved.change_id, approved.head_sha, approved.base_sha, approved.approval],
    [submitted.id, submitted.headSha, submitted.baseSha, pending._meta['supabuild/approval'].approve_change]);
  assert.notEqual(refused.operation_id, approved.operation_id, 'After the re-read, approving is a new operation.');
  assert.ok(calls.findIndex(call => call.name === 'show_thread') > calls.findIndex(call => call.name === 'submit_change'), 'The card re-reads after submitting.');
  return calls.map(call => call.name);
}

/** A brief outage: the host rejects the decide call and the card's re-read too. The card says Studio couldn't be
 * reached, keeps Accept usable and links Studio; the retry replays the same operation and accepts. */
async function outageThenRetry(browser, token) {
  const id = await createProposal(token, 'Outage, then retry');
  await withPages(browser, 1, 'outage-then-retry', async page => {
    const frame = await openScratch(page, id, { rejectOnce: 'decide_proposal,show_decision' });
    const accept = acceptButton(frame);
    await accept.click({ timeout: 10_000 });
    await frame.getByText(CARD_WORDS.unreachableOrStudio, { exact: true }).waitFor({ timeout: 30_000 });
    assert.equal(await accept.getAttribute('aria-disabled'), null, 'Accept stays usable after a transient fault.');
    await accept.click({ timeout: 10_000 });
    await frame.getByText('Accepted guidance', { exact: true }).first().waitFor({ timeout: 30_000 });
  });
  await assertAccepted(token, id);
  return id;
}

/** Publishes a new version of a proposal's content as an agent: its rationale becomes `rationale`. */
async function updateProposal(token, id, rationale) {
  const head = await agentKnowledge(token, 'read', {});
  const files = head.files.map(({ id: fileId, path, content }) => ({ id: fileId, path,
    content: fileId === id ? content.replace(/^(\s+rationale:).*$/m, `$1 ${JSON.stringify(rationale)}`) : content }));
  assert.ok(files.some(file => file.id === id && file.content.includes(rationale)), 'the update rewrites the proposal');
  await agentKnowledge(token, 'publish', { operationId: `card-update-${randomUUID()}`, expectedRevision: head.revision, files });
}

/** A proposal's card scrolls out of the host's view, an agent publishes new content for it, and the card scrolls back:
 * it re-reads itself and shows the new content with no click, without moving focus or scroll. */
async function rereadOnScrollBack(browser, token) {
  const id = await createProposal(token, 'Re-read when scrolled back');
  const rationale = `Updated while the card was out of view (${randomUUID().slice(0, 8)}).`;
  await withPages(browser, 1, 'reread-on-scroll-back', async page => {
    const frame = await openScratch(page, id);
    await acceptButton(frame).waitFor({ timeout: 10_000 });
    // A long conversation below the card, so the host can scroll it out of view.
    await page.evaluate(() => {
      const spacer = document.createElement('div');
      spacer.style.height = '3000px';
      document.body.append(spacer);
      window.scrollTo(0, document.body.scrollHeight);
    });
    await page.waitForTimeout(500);
    await updateProposal(token, id, rationale);
    assert.equal(await frame.getByText(rationale).count(), 0, 'Out of view, the card has not re-read yet.');
    await page.evaluate(() => window.scrollTo(0, 0));
    await frame.getByText(rationale).waitFor({ timeout: 30_000 });
    assert.ok(await frame.evaluate(() => document.activeElement === document.body || document.activeElement === null), 'The re-read moves no focus.');
    assert.equal(await page.evaluate(() => window.scrollY), 0, 'The re-read moves no scroll.');
    assert.ok(await frame.getByText('Proposal', { exact: true }).count() > 0, 'The card still shows the proposal.');
  });
  return id;
}

/** A card scrolls back into view and its re-read reads the proposal, but the host is slow to hand it back. The person
 * accepts meanwhile and the decide lands; then the old re-read arrives. The card stays accepted: a re-read older than
 * a decide never brings Accept and Reject back. */
async function staleRereadAfterAccept(browser, token) {
  const id = await createProposal(token, 'A slow re-read after an accept');
  await withPages(browser, 1, 'stale-reread-after-accept', async page => {
    const frame = await openScratch(page, id);
    const accept = acceptButton(frame);
    await accept.waitFor({ timeout: 10_000 });
    await page.evaluate(() => {
      const spacer = document.createElement('div');
      spacer.style.height = '3000px';
      document.body.append(spacer);
      window.scrollTo(0, document.body.scrollHeight);
    });
    await page.waitForTimeout(500);
    // Hold the next show_decision answer: Studio reads the proposal now, and the host hands it back on `release`.
    const read = Promise.withResolvers();
    const release = Promise.withResolvers();
    let armed = true;
    await page.route('**/mcp', async route => {
      if (!armed || route.request().method() !== 'POST' || !route.request().postData()?.includes('"show_decision"')) return route.fallback();
      armed = false;
      const response = await route.fetch();
      read.resolve();
      await release.promise;
      await route.fulfill({ response });
    });
    await page.evaluate(() => window.scrollTo(0, 0));
    await read.promise;
    await accept.click({ timeout: 10_000 });
    await frame.getByText('Accepted guidance', { exact: true }).first().waitFor({ timeout: 30_000 });
    release.resolve();
    await page.waitForTimeout(1_000);
    assert.equal(await frame.getByText('Proposal', { exact: true }).count(), 0, 'The stale re-read does not bring the proposal back.');
    assert.equal(await frame.locator('[data-actions]').getByRole('button', { name: /^(Accept|Reject)$/ }).count(), 0, 'An accepted card offers no Accept or Reject.');
  });
  await assertAccepted(token, id);
  return id;
}

/** A decidable proposal's inline card on a touch screen: its buttons (Accept, Reject, Expand and a relation chip that
 * folds in "+N") are at least 44 px tall, every relation chip's tap area is at least 44 px tall, the byline is no
 * target, and its title link keeps the heading at the height it has under a mouse. */
async function touchTargets(browser) {
  const measureCard = async options => {
    let facts;
    await withPages(browser, 1, `touch-${options.hasTouch ? 'coarse' : 'fine'}`, async page => {
      const frame = await openDecision(page, doc('21'));
      await acceptButton(frame).waitFor({ timeout: 10_000 });
      facts = await frame.evaluate(() => {
        // A link's tap area may reach past its box (the touch overlay), so walk the hit test out from its centre.
        const tapHeight = target => {
          const box = target.getBoundingClientRect();
          const x = box.left + Math.min(box.width / 2, 8);
          const hits = y => document.elementFromPoint(x, y)?.closest('a, button') === target;
          let top = box.top + box.height / 2, bottom = top;
          while (hits(top - 1)) top -= 1;
          while (hits(bottom + 1)) bottom += 1;
          return Math.round(bottom - top + 1);
        };
        return {
          coarse: matchMedia('(pointer: coarse)').matches,
          heading: document.querySelector('.mcp-apps-heading').getBoundingClientRect().height,
          titleLink: Boolean(document.querySelector('.mcp-apps-heading a[href]')),
          buttons: [...document.querySelectorAll('button')].filter(button => button.getClientRects().length)
            .map(button => ({ label: (button.textContent ?? '').trim(), height: button.getBoundingClientRect().height })),
          chips: [...document.querySelectorAll(':is(a, button).mcp-apps-chip')].map(chip => ({ label: (chip.textContent ?? '').trim(), height: tapHeight(chip) })),
          people: document.querySelectorAll('.mcp-apps-byline').length,
          personTargets: document.querySelectorAll('.mcp-apps-byline :is(a, button)').length,
        };
      });
    }, { viewport: VIEWPORTS.inline.phone, ...options });
    return facts;
  };
  const fine = await measureCard({ hasTouch: false });
  // Touch alone, not isMobile: a mobile viewport would lay the host page out at another width.
  const coarse = await measureCard({ hasTouch: true });
  assert.equal(fine.coarse, false, 'The mouse run must not match pointer: coarse.');
  assert.equal(coarse.coarse, true, 'The touch run must match pointer: coarse.');
  assert.ok(coarse.titleLink, 'A decidable card links its title to Studio.');
  const small = coarse.buttons.filter(button => button.height < 44);
  assert.deepEqual(small, [], 'Touch buttons are at least 44 px tall.');
  assert.ok(coarse.chips.length > 0, 'The proposal names what constrains it as a chip.');
  assert.deepEqual(coarse.chips.filter(chip => chip.height < 44), [], "Every relation chip's tap area is at least 44 px tall on touch.");
  assert.ok(coarse.people === 1 && coarse.personTargets === 0, 'The byline is shown, and is no tap target.');
  assert.equal(coarse.heading, fine.heading, 'The title link leaves the heading height unchanged on touch.');
  return { heading: coarse.heading, buttons: coarse.buttons, chips: coarse.chips };
}

// ---------- Audit grid (`--capture=audit`) ----------

/** An audit cell's boxes (x, y, width, height in CSS px, rounded to 0.1) and checks, measured inside the view. */
function auditFacts() {
  const round = value => Math.round(value * 10) / 10;
  const box = element => {
    if (!element) return null;
    const rect = element.getBoundingClientRect ? element.getBoundingClientRect() : element;
    return { x: round(rect.x), y: round(rect.y), width: round(rect.width), height: round(rect.height) };
  };
  // A link's tap area may reach past its box: on touch, an overlay (its ::after) adds to it above and below.
  const tapHeight = element => element.getBoundingClientRect().height
    + (element.matches('a[href]') ? Math.max(0, -parseFloat(getComputedStyle(element, '::after').top) || 0) * 2 : 0);
  const visible = element => element.getClientRects().length > 0 && getComputedStyle(element).visibility !== 'hidden';
  const root = document.querySelector('.mcp-apps-detail') ?? document.querySelector('.mcp-apps-card') ?? document.querySelector('.mcp-apps-full');
  const title = root?.querySelector('.mcp-apps-heading .mcp-apps-title');
  let firstLine = null;
  if (title) {
    const walker = document.createTreeWalker(title, NodeFilter.SHOW_TEXT);
    const node = walker.nextNode();
    if (node) { const range = document.createRange(); range.selectNodeContents(node); firstLine = range.getClientRects()[0] ?? null; }
  }
  const byline = root?.querySelector('.mcp-apps-byline');
  const coarse = matchMedia('(pointer: coarse)').matches;
  const minTarget = coarse ? 44 : 24;
  const targets = [...document.querySelectorAll('button, a[href]')].filter(visible)
    .filter(element => !(element.matches('a[href]') && getComputedStyle(element).display === 'inline' && element.closest('p, li, td, blockquote')));
  const label = element => (element.getAttribute('aria-label') || element.textContent || '').trim().slice(0, 60);
  return {
    title: box(title), titleFirstLine: box(firstLine), pill: box(root?.querySelector('.mcp-apps-heading .status-pill')),
    expand: box(document.querySelector('.mcp-apps-heading-end button')),
    byline: byline && { box: box(byline), avatar: box(byline.querySelector('.person-avatar')), text: box(byline.querySelector('.person-avatar + span')) },
    chips: [...(root?.querySelectorAll('.mcp-apps-chip') ?? [])].filter(visible).map(chip => ({ label: label(chip), ...box(chip) })),
    buttons: [...document.querySelectorAll('button')].filter(visible).map(button => ({ label: label(button), ...box(button) })),
    back: box(document.querySelector('.mcp-apps-back button')),
    smallTargets: targets.filter(element => element.getBoundingClientRect().width < minTarget - 0.01 || tapHeight(element) < minTarget - 0.01)
      .map(element => `${label(element)} ${round(element.getBoundingClientRect().width)}×${round(tapHeight(element))}`),
    minTarget,
    overflowX: document.documentElement.scrollWidth > document.documentElement.clientWidth + 1,
  };
}

/** `--capture=audit`: a fresh grid of the decision card for an independent design audit, one screenshot per cell
 * (`<state>-<host>-<theme>-<width>.png`) and one results.json record per cell with its boxes and checks (overlap,
 * alignment within 1px, equal gaps, touch sizes). Inline cells run at 680 under a mouse and at 390 and 320 under touch,
 * fullscreen cells at 1220 and at 390 under touch, each in Claude's and ChatGPT's tokens, light and dark. Decide flows
 * run only on proposals the audit creates, in the scratch project (`scratch`: its project, the founder's connection,
 * and `proposer`, the teammate's connection that publishes them), and every document a harness flow made there is
 * decided away at the end; the demo project is only read. The proposals a flow decides are copies of the seeded
 * proposals (their title, scope, rationale, links and body), so every card reads as the team's own. */
async function auditGrid(browser, context, token, scratch) {
  // Each audit is its own record: a run never writes into a folder an earlier run filled.
  assert.ok(!existsSync(shots) || !readdirSync(shots).length, `${shots} already holds an audit; give this run a fresh folder`);
  await mkdir(shots, { recursive: true });
  const { csrfToken } = await session(context);
  const proposer = scratch.proposer ?? scratch.token;
  // A copy of seeded proposal `key` in its own folder, so its relative links resolve as the original's do. A captured
  // document (a lesson) keeps its capture provenance under a capture id of its own.
  const copy = async key => {
    const { path } = TESSERA.files[key];
    const run = randomUUID();
    const content = (await readFile(join(tesseraRoot, path), 'utf8')).replace(/^(\s+capture_id:\s*)(\S+)$/m, `$1$2-${run.slice(0, 8)}`);
    return createDocument(proposer, dirname(path), content, run);
  };
  const propose = (title, extension, body) => createDocument(proposer, 'decisions', proposalContent(title, extension, body));
  const decideInStudio = async (id, action, rationale) => {
    const head = await agentKnowledge(scratch.token, 'read', {});
    const response = await context.request.post(`/api/v1/projects/${scratch.project.id}/knowledge/decisions`, {
      headers: { 'X-Studio-CSRF': csrfToken, Origin: origin },
      data: { operationId: `audit-${action}-${randomUUID()}`, fileId: id, revision: head.revision, action, rationale },
    });
    assert.equal(response.status(), 200, `${action} ${id}: ${await response.text()}`);
  };
  // The scratch project's harness documents decided away (rejecting a proposal, retiring an accepted one), this
  // audit's and any an earlier run left: before the grid, and again after it.
  const sweep = async () => {
    for (const file of (await agentKnowledge(scratch.token, 'read', {})).files.filter(item => /(^|\/)card-accept-[^/]+\.md$/.test(item.path))) {
      const status = file.content.match(/^\s+status:\s*(\w+)\s*$/m)?.[1];
      if (status === 'proposed') await decideInStudio(file.id, 'reject', 'Harness fixture.');
      else if (status === 'accepted') await decideInStudio(file.id, 'retire', 'Harness fixture.');
    }
  };
  await sweep();
  // A host-fixture result: the live show_decision result for `id`, with its structuredContent changed by `edit`.
  const fixture = async (name, id, edit) => {
    const result = await callTool(token, 'show_decision', { document_id: id });
    edit(result.structuredContent);
    result.content = [{ type: 'text', text: JSON.stringify(result.structuredContent) }];
    await mkdir(recorded, { recursive: true });
    await writeFile(join(recorded, `${name}.json`), JSON.stringify(result));
    return name;
  };

  const inlineWidths = { 680: { viewport: { width: 680, height: 900 }, touch: false }, 390: { viewport: { width: 390, height: 844 }, touch: true }, 320: { viewport: { width: 320, height: 844 }, touch: true } };
  const fullWidths = { 1220: { viewport: { width: 1220, height: 900 }, touch: false }, 390: { viewport: { width: 390, height: 844 }, touch: true } };
  // A cell on the scratch project (`scratch`) reads through its connection whatever the host.
  const opened = (page, { tool = 'show_decision', id, args = { document_id: id }, host, theme, mode = 'inline', scratch: onScratch = false, extra = {} }) =>
    openView(page, new URLSearchParams({ tool, args: JSON.stringify(args), theme, mode, mcp: onScratch ? 'scratch' : host === 'chatgpt' ? 'seeded' : 'claude', host, ...extra }));
  const decideHeld = (page, tool) => {
    const reached = Promise.withResolvers();
    const release = Promise.withResolvers();
    let armed = true;
    return {
      reached: reached.promise, release: release.resolve,
      install: () => page.route('**/mcp', async route => {
        if (!armed || route.request().method() !== 'POST' || !route.request().postData()?.includes(`"${tool}"`)) return route.fallback();
        armed = false;
        const response = await route.fetch();
        reached.resolve();
        await release.promise;
        await route.fulfill({ response });
      }),
    };
  };
  const refuseDecide = page => page.route('**/mcp', async route => {
    const body = route.request().method() === 'POST' && route.request().postData();
    if (!body?.includes('"decide_proposal"')) return route.fallback();
    const { id } = JSON.parse(body);
    await route.fulfill({ contentType: 'application/json', body: JSON.stringify({ jsonrpc: '2.0', id, result: DECIDED.forbidden }) });
  });
  const accepted = frame => frame.getByText('Accepted guidance', { exact: true }).first().waitFor({ timeout: 30_000 });

  // Inline states (built once the stress fixtures exist): `id` or `tool` names what to show, or `fresh` the seeded
  // proposal each cell copies; `act` (optional) drives the card and calls `shoot(state)` for each state it reaches.
  const inline = ids => [
    { state: 'proposal', id: doc('21') },
    { state: 'accepted', id: doc('01') },
    { state: 'rejected', id: doc('14') },
    { state: 'retired', id: doc('24') },
    { state: 'superseded', id: doc('15') },
    { state: 'long-title', id: ids.longTitle, scratch: true },
    { state: 'long-name', id: doc('21'), extra: { result: ids.longName } },
    { state: 'no-name', id: doc('21'), extra: { result: ids.noName } },
    { state: 'relations-8', id: ids.eightRelations, scratch: true },
    { state: 'long-note', id: ids.longNote, scratch: true },
    { state: 'zoom-proposal', id: doc('21'), zoom: 2 },
    { state: 'zoom-accepted', id: doc('01'), zoom: 2 },
    { state: 'accepting', fresh: '21', act: async ({ page, frame, shoot }) => {
      const held = decideHeld(page, 'decide_proposal');
      await held.install();
      await acceptButton(frame).click({ timeout: 10_000 });
      await held.reached;
      await frame.getByText(CARD_WORDS.deciding.accept, { exact: true }).first().waitFor({ timeout: 10_000 });
      await shoot('accepting');
      held.release();
      await accepted(frame);
    } },
    { state: 'stale', fresh: '10', act: async ({ page, frame, shoot }) => {
      await shoot('stale-before');
      const other = await browser.newPage({ viewport: { width: 680, height: 900 } });
      try {
        const otherFrame = await openScratch(other, await copy('21'));
        await acceptButton(otherFrame).click({ timeout: 10_000 });
        await accepted(otherFrame);
      } finally { await other.close(); }
      const reread = decideHeld(page, 'show_decision');
      await reread.install();
      await acceptButton(frame).click({ timeout: 10_000 });
      await reread.reached;
      await shoot('stale-refused');
      reread.release();
      await frame.getByRole('status').filter({ hasText: CARD_WORDS.changed }).waitFor({ timeout: 30_000 });
      await shoot('stale-reloaded');
    } },
    { state: 'permission', fresh: '20', act: async ({ page, frame, shoot }) => {
      await refuseDecide(page);
      await acceptButton(frame).click({ timeout: 10_000 });
      await frame.getByText('You need approve permission to decide.', { exact: true }).waitFor({ timeout: 30_000 });
      await shoot('permission');
    } },
    { state: 'transient', fresh: '32', extra: { rejectOnce: 'decide_proposal,show_decision' }, act: async ({ frame, shoot }) => {
      await acceptButton(frame).click({ timeout: 10_000 });
      await frame.getByText(CARD_WORDS.unreachableOrStudio, { exact: true }).waitFor({ timeout: 30_000 });
      await shoot('transient');
      await acceptButton(frame).click({ timeout: 10_000 });
      await accepted(frame);
      await shoot('retry');
    } },
  ];
  const full = [
    { state: 'full-proposal', id: doc('21') },
    { state: 'full-accepted', id: doc('01') },
  ];

  const results = [];
  const run = async (spec, mode, widths) => {
    for (const host of ['claude', 'chatgpt']) for (const theme of ['light', 'dark']) for (const [width, { viewport, touch }] of Object.entries(widths)) {
      const page = await browser.newPage({ viewport, deviceScaleFactor: 2, colorScheme: theme, hasTouch: touch });
      try {
        const id = spec.fresh ? await copy(spec.fresh) : spec.id;
        const frame = await opened(page, { tool: spec.tool, id, args: spec.args ?? { document_id: id }, host, theme, mode, scratch: spec.scratch || !!spec.fresh, extra: spec.extra });
        if (spec.zoom) await frame.evaluate(zoom => { document.documentElement.style.fontSize = `${zoom * 100}%`; }, spec.zoom);
        const shoot = async state => {
          await page.waitForTimeout(300);
          const name = `${state}-${host}-${theme}-${width}`;
          const facts = await frame.evaluate(auditFacts);
          const layout = mode === 'inline' ? await frame.evaluate(inlineLayout) : null;
          const pieces = await frame.evaluate(collisions);
          const back = state === 'full-detail' ? await frame.evaluate(backLayout) : null;
          const failed = [];
          const check = (ok, message) => { if (!ok) failed.push(message); };
          check(!pieces.overlaps.length, `overlap: ${pieces.overlaps.join(', ')}`);
          check(!pieces.squeezed.length, `squeezed: ${pieces.squeezed.join(', ')}`);
          check(!facts.overflowX, 'horizontal overflow');
          check(!facts.smallTargets.length, `targets under ${facts.minTarget}px: ${facts.smallTargets.join(', ')}`);
          if (layout) {
            if (layout.pillText !== null) check(Math.abs(layout.titleLine - layout.pillText) <= 1, `title line y=${layout.titleLine}, pill text y=${layout.pillText}`);
            if (layout.expand !== null) check(Math.abs(layout.titleLine - layout.expand) <= 1, `title line y=${layout.titleLine}, Expand y=${layout.expand}`);
            check(!layout.titlePillOverlap, 'the title runs into the pill');
            check(!layout.gaps.length || Math.max(...layout.gaps) - Math.min(...layout.gaps) <= 1, `uneven block gaps: ${layout.gaps.join(', ')}`);
            check(!layout.inkGaps.length || Math.max(...layout.inkGaps) - Math.min(...layout.inkGaps) <= 1, `uneven visible gaps: ${layout.inkGaps.join(', ')}`);
            for (const avatar of layout.avatars) check(avatar.text + 4 <= avatar.box, `avatar ${avatar.initials}: ${avatar.text}px of text in ${avatar.box}px`);
            check(!layout.squeezedButtons.length, `squeezed buttons: ${layout.squeezedButtons.join(', ')}`);
            check(layout.bylinePlace === null || /^(beside|under)/.test(layout.bylinePlace), `byline ${layout.bylinePlace}`);
          }
          if (back) {
            check(back.arrowLeft !== null && Math.abs(back.arrowLeft - back.titleLeft) <= 1, `back arrow x=${back.arrowLeft}, title x=${back.titleLeft}`);
            check(back.width <= back.natural + 1, `back ${back.width}px wide for ${back.natural}px`);
          }
          if (mode === 'inline') await page.locator('#app-frame').screenshot({ path: join(shots, `${name}.png`) });
          else await page.screenshot({ path: join(shots, `${name}.png`) });
          results.push({ name, state, host, theme, width: Number(width), mode, touch, zoom: spec.zoom ?? 1, ok: !failed.length, failed,
            boxes: facts, gaps: layout?.gaps ?? null, visibleGaps: layout?.inkGaps ?? null,
            alignment: layout && { titleLine: layout.titleLine, pillText: layout.pillText, expand: layout.expand }, byline: layout?.bylinePlace ?? null, back });
          console.log(`${failed.length ? 'FAIL' : 'ok  '} ${name}${failed.length ? `\n     ${failed.join('\n     ')}` : ''}`);
        };
        if (spec.act) await spec.act({ page, frame, shoot });
        else await shoot(spec.state);
      } finally {
        await page.close();
      }
    }
  };
  // The lists and every demo-project state read only seeded documents; the stress fixtures and flows are scratch's.
  const lists = [
    [{ state: 'decisions', tool: 'open_decisions', args: {} }, 'inline', inlineWidths],
    [{ state: 'full-decisions', tool: 'open_decisions', args: {} }, 'fullscreen', fullWidths],
    [{ state: 'full-detail', tool: 'open_decisions', args: {}, act: async ({ frame, shoot }) => {
      await frame.getByRole('button', { name: /Hold EU-Frankfurt at the 25% step through Resolve week/ }).first().click({ timeout: 10_000 });
      await frame.locator('.mcp-apps-detail .mcp-apps-title').waitFor({ timeout: 30_000 });
      await shoot('full-detail');
    } }, 'fullscreen', fullWidths],
  ];
  for (const [spec, mode, widths] of lists) await run(spec, mode, widths);
  // Stress fixtures, made once in the scratch project and shared by every cell.
  const longTitle = await propose('Hold EU-Frankfurt at the 25% step through Resolve week, then step to 100% only after the on-call rotation confirms rollback',
    '  applies_to: [frankfurt-cutover, ingest-gateway]\n  rationale: "Resolve week brings the most traffic of the year, and the rollback bar wants the whole on-call rotation watching the 100% step."\n  links:\n    - rel: constrained_by\n      target: cutover-rollback-bar.md\n',
    'Owner: Jordan Kim, SDK + Reliability.\n\nEU-Frankfurt stays at 25% through Resolve week. The 100% step waits until the on-call rotation has confirmed the rollback path on the step\'s thread.');
  const links = ['cutover-rollback-bar.md', 'ingest-schema-freeze.md', 'cohort-queries-read-replica.md', 'anomaly-rollout-gates.md', 'billing-meter-own-table.md', 'otlp-maps-to-existing-fields.md', 'android-sdk-metric-flush.md', 'proguard-mapping-upload-in-ci.md'];
  const eightRelations = await propose('Run the Frankfurt 100% step only after the ingest checks pass',
    `  applies_to: [frankfurt-cutover, ingest-gateway]\n  rationale: "The 100% step touches ingest, billing and the SDK paths at once, so it waits on every check those teams already hold."\n  links:\n${links.map((target, index) => `    - rel: ${index < 3 ? 'constrained_by' : index < 5 ? 'depends_on' : 'references'}\n      target: ${target}\n`).join('')}`,
    'Owner: Jordan Kim, SDK + Reliability.\n\nBefore the 100% step, the step\'s thread records the rollback bar, the DDL freeze, replica reads, the anomaly gates, the billing meter, OTLP mapping, the Android flush and ProGuard uploads as passing.');
  const longNote = await propose('Read cohorts from the ingest shards during the keynote',
    '  applies_to: [cohort-builder]\n  rationale: "The replica lags by up to fifteen minutes under keynote traffic, and the live demo needs cohorts that include the last few minutes."\n',
    'Owner: Jordan Kim, SDK + Reliability.\n\nDuring the keynote window only, the cohort builder reads from the ingest shards instead of the analytics read replica.');
  await decideInStudio(longNote, 'reject', 'Shard reads are what caused the July timeouts and the replica decision moved cohort reads off the shards for that reason, so I am rejecting this. I will set a replica lag alert at ten minutes instead, page the on-call when it fires, and we can look at the numbers together after the keynote, once the traffic is back to normal and Marcus is back from leave.');
  const longName = await fixture('audit-long-name', doc('21'), content => { content.proposedBy = { ...content.proposedBy, actor: 'Maximiliana Alexandrova-Wolfenstein Harrington' }; });
  const noName = await fixture('audit-no-name', doc('21'), content => { content.proposedBy = null; });
  for (const spec of inline({ longTitle, eightRelations, longNote, longName, noName })) await run(spec, 'inline', inlineWidths);
  for (const spec of full) await run(spec, 'fullscreen', fullWidths);
  await writeFile(join(shots, 'results.json'), JSON.stringify(results, null, 2));

  await sweep();
  const failed = results.filter(result => !result.ok);
  console.log(JSON.stringify({ step: 'audit', cells: results.length, failed: failed.length, shots }));
  return results;
}

// ---------- Run ----------

const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
let stopHost;
let context;
let teammate;
try {
  context = await signIn(browser);
  const project = await ensureProject(context, DEMO_PROJECT);
  const token = await connectAs(context, project);
  const seeded = await seed(context, project, token);
  console.log(JSON.stringify({ step: 'seed', project: { id: project.id, name: project.name }, ...seeded }));
  if (!seedOnly) {
    const emptyProject = await ensureProject(context, EMPTY_PROJECT);
    const emptyToken = await connectAs(context, emptyProject);
    const claudeToken = await connectAs(context, project, { name: 'Claude', callback: CLAUDE_CALLBACK });
    console.log(JSON.stringify({ step: 'claude surface', ...await checkClaudeSurface(claudeToken) }));
    const titles = await checkSurface(token);
    console.log(JSON.stringify({ step: 'surface', cards: Object.keys(titles) }));
    const capture = liveCapture && (!only || only.includes('capture')) ? await recordCapture(token) : { haveWorking: false };
    console.log(JSON.stringify({ step: 'capture', recordedWorking: capture.haveWorking }));
    // Flows that create or decide documents run in their own project, seeded the same way.
    const scratch = await ensureProject(context, SCRATCH_PROJECT);
    const scratchToken = await connectAs(context, scratch);
    await seed(context, scratch, scratchToken);
    // Who proposes the audit's proposals: the teammate named by SUPABUILD_HARNESS_TEAMMATE_EMAIL and _PASSWORD, through
    // their own connection (a proposal names who published it), else the founder.
    teammate = audit && teammateLogin.email && await signIn(browser, teammateLogin);
    const proposerToken = teammate && await connectAs(await grantProject(context, teammate, scratch), scratch);
    if (!audit) await mkdir(shots, { recursive: true });
    stopHost = await startHost({ seeded: token, empty: emptyToken, claude: claudeToken, scratch: scratchToken }, project);
    if (audit) {
      const results = await auditGrid(browser, context, token, { project: scratch, token: scratchToken, proposer: proposerToken });
      assert.equal(results.filter(result => !result.ok).length, 0, 'audit cells failed their checks');
    } else {
      const grid = cells({ threadId: seeded.threadId, haveWorking: capture.haveWorking, live: liveCapture })
        .filter(cell => (!only || only.includes(cell.variant)) && hosts.includes(cell.host))
        .map(cell => ({ ...cell, title: titles[cell.tool] }))
        .map(cell => (cell.variant === 'capture' && cell.state !== 'error' ? { ...cell, args: capture.args } : cell));
      const results = [];
      for (const cell of grid) {
        const result = await runCell(browser, cell);
        results.push(result);
        console.log(`${result.ok ? 'ok  ' : 'FAIL'} ${result.name}${result.ok ? '' : `\n     ${result.problems.join('\n     ')}`}`);
      }
      await writeFile(join(shots, 'results.json'), JSON.stringify(results, null, 2));
      const failed = results.filter(result => !result.ok);
      console.log(JSON.stringify({ step: 'grid', cells: results.length, failed: failed.length, shots }));
      assert.equal(failed.length, 0, `${failed.length} of ${results.length} cells failed`);
      if (!only || only.includes('touch')) {
        console.log(JSON.stringify({ step: 'touch targets on a decidable card', ...await touchTargets(browser) }));
      }
      if (!only || only.includes('thread') || only.includes('change')) {
        console.log(JSON.stringify({ step: 'submit and approve a change from its thread card', calls: await changeFromCard(browser) }));
      }
      if (!only || only.includes('accept')) {
        const accepted = await acceptFromCard(browser, scratchToken);
        console.log(JSON.stringify({ step: 'accept a proposed decision from its card', documentId: accepted }));
        const stale = await acceptStaleCard(browser, scratchToken);
        console.log(JSON.stringify({ step: 'accept a second card after the first moved the revision', documentIds: stale }));
        console.log(JSON.stringify({ step: 'the host rejects the decide call; the card re-reads and offers it again', documentId: await hostRejectsDecide(browser, scratchToken) }));
        console.log(JSON.stringify({ step: 'the decide call and the re-read both fail; the retry accepts', documentId: await outageThenRetry(browser, scratchToken) }));
        console.log(JSON.stringify({ step: 'a card scrolled back into view re-reads its proposal and shows the new content', documentId: await rereadOnScrollBack(browser, scratchToken) }));
        console.log(JSON.stringify({ step: 'a re-read that returns after an accept leaves the card accepted', documentId: await staleRereadAfterAccept(browser, scratchToken) }));
      }
    }
  }
} finally {
  await stopHost?.();
  if (context) await revokeOwnConnections(context);
  if (teammate) await revokeOwnConnections(teammate);
  await browser.close();
}
