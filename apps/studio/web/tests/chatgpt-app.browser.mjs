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
import { existsSync, statSync } from 'node:fs';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { extname, join, normalize } from 'node:path';
import { Readable } from 'node:stream';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { build } from 'vite';
import { CARD_WORDS } from '../src/mcp-apps-cards.mjs';

const origin = process.env.STUDIO_PUBLIC_ORIGIN?.replace(/\/+$/, '');
const email = process.env.STUDIO_LOGIN_EMAIL;
const password = process.env.STUDIO_LOGIN_PASSWORD;
assert.ok(origin && email && password,
  'Set STUDIO_PUBLIC_ORIGIN and STUDIO_LOGIN_EMAIL/STUDIO_LOGIN_PASSWORD.');
const seedOnly = process.argv.includes('--seed-only');
// `--only=decision,thread` runs just those card variants of the grid; `accept` runs the accept-from-card steps and
// `touch` the touch-target check. `--hosts=claude,desktop` runs the grid in just those host shapes.
const only = process.argv.find(arg => arg.startsWith('--only='))?.slice(7).split(',');
const hosts = process.argv.find(arg => arg.startsWith('--hosts='))?.slice(8).split(',') ?? ['chatgpt', 'claude', 'desktop'];
// `--capture=fixtures` skips recording a live capture (it needs the stack's model access): capture's completed state is
// left out, and its other states draw from fixtures and a refused call.
const liveCapture = !process.argv.includes('--capture=fixtures');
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
const DECIDE_TOOL = 'decide_proposal';
const CARD_META = 'supabuild/card';
const PORTS = { seeded: 4171, host: 4172, sandbox: 4173, empty: 4174, claude: 4175 };
const ORIGINS = Object.fromEntries(Object.entries(PORTS).map(([name, port]) => [name, `http://localhost:${port}`]));
const DEMO_PROJECT = 'Tessera cards';
const EMPTY_PROJECT = 'Tessera cards (empty)';
const FULLSCREEN_CLEARANCE = 184;

// ---------- Studio session, projects and the ChatGPT- and Claude-shaped OAuth connections ----------

async function signIn(browser) {
  const context = await browser.newContext({ baseURL: origin });
  const page = await context.newPage();
  await page.goto('/');
  await page.getByLabel('Email', { exact: true }).fill(email);
  await page.getByLabel('Password', { exact: true }).fill(password);
  const response = page.waitForResponse(r => new URL(r.url()).pathname === '/auth/password');
  await page.getByRole('button', { name: 'Sign in', exact: true }).click();
  assert.equal((await response).status(), 200, 'Password sign-in must succeed.');
  await page.getByRole('button', { name: /^Account menu for / }).waitFor();
  await page.close();
  return context;
}

const session = async context => (await context.request.get('/auth/session')).json();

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
const okf = (type, title, extension, body) => `---\ntype: ${type}\ntitle: ${JSON.stringify(title)}\nsupabuild:\n  status: proposed\n${extension}---\n${body}\n`;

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
  const knowledge = (operation, args) => agentKnowledge(token, operation, args);
  const { csrfToken, projects } = await session(context);
  const scope = projects.find(item => item.id === project.id);
  for (const [index, step] of TESSERA.steps.entries()) {
    const head = await knowledge('read', {});
    if (step.op === 'publish') {
      const missing = step.add.filter(key => !head.files.some(existing => existing.id === doc(key)));
      if (!missing.length) continue;
      const added = await Promise.all(missing.map(async key => ({ id: doc(key), path: TESSERA.files[key].path, content: await readFile(join(tesseraRoot, TESSERA.files[key].path), 'utf8') })));
      const files = [...head.files.map(({ id, path, content }) => ({ id, path, content })), ...added];
      await knowledge('publish', { operationId: `tessera-seed-${index}`, expectedRevision: head.revision, files });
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
  const servers = [mcpProxy(PORTS.seeded, tokens.seeded), mcpProxy(PORTS.empty, tokens.empty), mcpProxy(PORTS.claude, tokens.claude)];
  servers.push(createServer(async (req, res) => {
    const path = new URL(req.url, ORIGINS.host).pathname;
    if (path === '/sandbox.html') return void res.writeHead(404).end('The sandbox has its own origin.');
    const name = path.match(/^\/fixtures\/([\w.-]+\.json)$/)?.[1];
    if (name) {
      const file = [join(fixtures, name), join(recorded, name)].find(existsSync);
      if (!file) return void res.writeHead(404).end();
      const result = JSON.parse((await readFile(file, 'utf8')).replaceAll('{origin}', origin).replaceAll('{project}', project.id));
      // A recorded capture started long ago; date it 12 s before this load so its elapsed time reads as live.
      // The text item is the same JSON (a Desktop-shaped host reads it instead), so it changes with it.
      if (result.structuredContent?.status === 'working') {
        result.structuredContent.createdAt = new Date(Date.now() - 12_000).toISOString();
        result.content[0].text = JSON.stringify(result.structuredContent);
      }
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
  const { tools } = await rpc(token, 'tools/list');
  const decide = tools.find(tool => tool.name === DECIDE_TOOL);
  assert.deepEqual(decide?._meta?.ui?.visibility, ['app'], `${DECIDE_TOOL} is app-only.`);
  const cards = tools.filter(tool => tool !== decide && tool._meta?.ui?.resourceUri === VIEW_URI);
  assert.deepEqual(tools.filter(tool => tool !== decide && !cards.includes(tool)).map(tool => tool.name).sort(), [...PATH_TOOLS].sort(), 'A ChatGPT connection keeps the six path tools.');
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

/** A Claude connection is pinned by its callback: it gets the six card tools and the app-only decide tool, and the
 * view without ChatGPT's ui.domain, whose format Claude doesn't share. */
async function checkClaudeSurface(token) {
  const { tools } = await rpc(token, 'tools/list');
  const cards = tools.filter(tool => tool._meta?.ui?.resourceUri === VIEW_URI && tool.name !== DECIDE_TOOL);
  assert.equal(cards.length, 6, 'A Claude connection adds six card tools.');
  assert.deepEqual(tools.find(tool => tool.name === DECIDE_TOOL)?._meta?.ui?.visibility, ['app'], `${DECIDE_TOOL} is app-only for Claude.`);
  const { contents } = await rpc(token, 'resources/read', { uri: VIEW_URI });
  // Studio names its origin as ui.domain only for ChatGPT, and only over https; Claude keeps its default sandbox.
  if (origin.startsWith('https://')) assert.equal(contents[0]._meta.ui.domain, undefined, 'Claude gets its default sandbox domain.');
  return { cards: cards.map(tool => tool.name) };
}

// ---------- The grid ----------

// `narrow` is the 320 px floor Claude asks cards to work at: inline, the host page's 16 px margins leave the frame's
// content box, the card's viewport, exactly 320 px; fullscreen, the card is the whole 320 px viewport.
const VIEWPORTS = {
  inline: { desktop: { width: 800, height: 900 }, phone: { width: 390, height: 844 }, narrow: { width: 352, height: 844 } },
  fullscreen: { desktop: { width: 1220, height: 900 }, phone: { width: 390, height: 844 }, narrow: { width: 320, height: 844 }, tall: { width: 1220, height: 1600 } },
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
    .filter(element => element.getClientRects().length);
  const overlaps = [];
  for (const [index, a] of pieces.entries()) for (const b of pieces.slice(index + 1)) {
    if (a.contains(b) || b.contains(a)) continue;
    const r = a.getBoundingClientRect(), q = b.getBoundingClientRect();
    if (Math.min(r.right, q.right) - Math.max(r.left, q.left) > 1 && Math.min(r.bottom, q.bottom) - Math.max(r.top, q.top) > 1) overlaps.push(`${label(a)} × ${label(b)}`);
  }
  const clipped = pieces.filter(element => element.scrollWidth > element.clientWidth + 1 && getComputedStyle(element).overflowX !== 'visible').map(label);
  const squeezed = pieces.filter(element => (element.textContent ?? '').trim().length > 2
    && element.getBoundingClientRect().width < 2 * parseFloat(getComputedStyle(element).fontSize)).map(label);
  return { overlaps, clipped, squeezed };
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
  const check = (ok, message) => { if (!ok) problems.push(message); };
  try {
    const query = new URLSearchParams({ tool: cell.tool, args: JSON.stringify(cell.args ?? {}), theme: cell.theme, mode, mcp: cell.mcp, host: cell.host });
    if (cell.result) query.set('result', cell.result);
    const frame = await openView(page, query);
    if (cell.waitFor) await frame.getByText(cell.waitFor, { exact: false }).first().waitFor({ timeout: 120_000 });
    // Text zoom (OpenAI's 200% check): every size is in rem, so doubling the root font size doubles all text.
    if (cell.zoom) await frame.evaluate(zoom => { document.documentElement.style.fontSize = `${zoom * 100}%`; }, cell.zoom);
    await page.waitForTimeout(400);
    const facts = await frame.evaluate(measure, { clearance: FULLSCREEN_CLEARANCE });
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
    for (const name of cell.actions ?? []) {
      check(await frame.locator('[data-actions]').getByRole('button', { name, exact: true }).count() === 1, `no ${name} in the action row`);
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
    await frame.evaluate(() => window.scrollTo(0, 0));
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
  return { name, ok: !problems.length, problems };
}

function cells({ threadId, haveWorking, live }) {
  const random = randomUUID();
  const variants = [
    // Proposals first: Tessera has six awaiting a decision, so the inline card shows only proposals.
    { variant: 'decisions', kind: 'decisions', tool: 'open_decisions', args: {}, states: [
      { state: 'inline', expectText: /Hold EU-Frankfurt at the 25% step through Resolve week/ },
      { state: 'fullscreen', mode: 'fullscreen', expectText: /Freeze ClickHouse events table DDL until the EU-Frankfurt cutover is signed off/ },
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
    // A proposal the team rejected, and a method it stopped using: each pill, then the sentence naming who did it.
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

/** Publishes a new proposed decision as an agent and returns its id. */
async function createProposal(token, title) {
  const run = randomUUID();
  const created = await callTool(token, 'create', {
    path: `knowledge/decisions/card-accept-${run}.md?key=card-accept-${run}`,
    body: okf('Decision', `${title} (${run.slice(0, 8)})`, '  rationale: People decide where they read the proposal.\n',
      'A person with approve may accept or reject a proposal on its card in chat.'),
  });
  assert.ok(!created.isError, `create the proposal: ${JSON.stringify(created.structuredContent)}`);
  return created.structuredContent.documentId;
}

/** Opens a decision's inline card and returns its frame. */
const openDecision = (page, id, extra = {}) => openView(page, new URLSearchParams({ tool: 'show_decision', args: JSON.stringify({ document_id: id }), theme: 'light', mode: 'inline', mcp: 'seeded', ...extra }));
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
    const frame = await openDecision(page, id);
    const accept = acceptButton(frame);
    await accept.click({ timeout: 10_000 });
    await frame.getByText('Accepted guidance', { exact: true }).first().waitFor({ timeout: 30_000 });
    assert.equal(await accept.count(), 0, 'An accepted decision offers no Accept.');
  });
  await assertAccepted(token, id);
  return id;
}

const CHANGED = CARD_WORDS.changed;

/** Two proposals' cards are open in one chat. Accepting the first moves the project's revision, so the second card's
 * first Accept is refused as stale: it says so calmly, keeps Accept and Reject usable, and accepts on the next click. */
async function acceptStaleCard(browser, token) {
  const ids = [await createProposal(token, 'First of two open cards'), await createProposal(token, 'Second of two open cards')];
  await withPages(browser, 2, 'accept-stale-card', async (first, second) => {
    const frames = [await openDecision(first, ids[0]), await openDecision(second, ids[1])];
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
    const frame = await openDecision(page, id, { reject: 'decide_proposal' });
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

/** A brief outage: the host rejects the decide call and the card's re-read too. The card says Studio couldn't be
 * reached, keeps Accept usable and links Studio; the retry replays the same operation and accepts. */
async function outageThenRetry(browser, token) {
  const id = await createProposal(token, 'Outage, then retry');
  await withPages(browser, 1, 'outage-then-retry', async page => {
    const frame = await openDecision(page, id, { rejectOnce: 'decide_proposal,show_decision' });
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
    const frame = await openDecision(page, id);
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
    const frame = await openDecision(page, id);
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
 * folds in "+N") are at least 44 px tall, every relation chip's tap area is at least 44 px tall, the person chip is no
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
          people: document.querySelectorAll('.mcp-apps-person').length,
          personTargets: document.querySelectorAll(':is(a, button).mcp-apps-person, .mcp-apps-person :is(a, button)').length,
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
  assert.ok(coarse.people === 1 && coarse.personTargets === 0, 'The person chip is shown, and is no tap target.');
  assert.equal(coarse.heading, fine.heading, 'The title link leaves the heading height unchanged on touch.');
  return { heading: coarse.heading, buttons: coarse.buttons, chips: coarse.chips };
}

// ---------- Run ----------

const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
let stopHost;
let context;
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
    await mkdir(shots, { recursive: true });
    stopHost = await startHost({ seeded: token, empty: emptyToken, claude: claudeToken }, project);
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
    if (!only || only.includes('accept')) {
      const accepted = await acceptFromCard(browser, token);
      console.log(JSON.stringify({ step: 'accept a proposed decision from its card', documentId: accepted }));
      const stale = await acceptStaleCard(browser, token);
      console.log(JSON.stringify({ step: 'accept a second card after the first moved the revision', documentIds: stale }));
      console.log(JSON.stringify({ step: 'the host rejects the decide call; the card re-reads and offers it again', documentId: await hostRejectsDecide(browser, token) }));
      console.log(JSON.stringify({ step: 'the decide call and the re-read both fail; the retry accepts', documentId: await outageThenRetry(browser, token) }));
      console.log(JSON.stringify({ step: 'a card scrolled back into view re-reads its proposal and shows the new content', documentId: await rereadOnScrollBack(browser, token) }));
      console.log(JSON.stringify({ step: 'a re-read that returns after an accept leaves the card accepted', documentId: await staleRereadAfterAccept(browser, token) }));
    }
  }
} finally {
  await stopHost?.();
  if (context) await revokeOwnConnections(context);
  await browser.close();
}
