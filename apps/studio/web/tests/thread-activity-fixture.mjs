import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { mkdir } from 'node:fs/promises';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createServer, preview } from 'vite';

/**
 * Where a person asked for screenshots: `--evidence-dir=<dir>` or `THREAD_ACTIVITY_EVIDENCE_DIR`.
 * Without either, the suites take none, so a run writes nothing into the checkout.
 */
export const evidenceDirectory = (() => {
  const flag = process.argv.find(argument => argument.startsWith('--evidence-dir='))?.slice('--evidence-dir='.length);
  const directory = flag || process.env.THREAD_ACTIVITY_EVIDENCE_DIR;
  return directory ? resolve(directory) : null;
})();

/** A screenshot named `name` (of the whole page, or with `fullPage: false` of the viewport), only when
 * evidence was asked for. */
export async function evidence(page, name, { fullPage = true } = {}) {
  if (!evidenceDirectory) return;
  await mkdir(evidenceDirectory, { recursive: true });
  await page.screenshot({ path: resolve(evidenceDirectory, name), fullPage });
}

/** `<state>-light.png` and `<state>-dark.png` of `page` once each theme's colour transitions end,
 * then light again; only when evidence was asked for. `fullPage` is as for `evidence`. */
export async function evidenceThemes(page, state, { fullPage = true } = {}) {
  if (!evidenceDirectory) return;
  const appearance = async theme => {
    await page.evaluate(async theme => (await import('/src/appearance.mjs')).setAppearance(theme, window, document), theme);
    await settle(page);
    await page.waitForFunction(() => !document.getAnimations().some(animation => animation instanceof CSSTransition && animation.playState === 'running'));
  };
  for (const theme of ['light', 'dark']) {
    await appearance(theme);
    await evidence(page, `${state}-${theme}.png`, { fullPage });
  }
  await appearance('light');
}

/** Two animation frames: every render a just-dispatched event caused has painted. */
export const settle = page => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));

/** Waits (polling every 20 ms, up to `timeout`) until `predicate()` holds, then asserts it with `message`. */
export async function until(predicate, message, timeout = 15000) {
  const deadline = Date.now() + timeout;
  while (!predicate() && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve, 20));
  assert.ok(predicate(), message);
}

/**
 * Lets `ms` of browser time pass on the page's installed clock (`page.clock.install()`), without
 * waiting that long. With `answeredPath`, it goes one 3-second poll at a time and waits for each
 * poll of that path to be answered, as real time would; without it, timers due in the span fire
 * in order and nothing waits for the network (for a hidden tab or a held read).
 */
export async function elapse(page, ms, answeredPath) {
  if (!answeredPath) return page.clock.runFor(ms);
  for (let left = ms; left > 0; left -= 3000) {
    const answered = page.waitForResponse(response => new URL(response.url()).pathname === answeredPath);
    await page.clock.runFor(Math.min(3000, left));
    if (left >= 3000) await answered;
    else answered.catch(() => {});
    await settle(page);
  }
}

const at = '2026-11-12T12:00:00.000Z';
export const threadId = 'activity-thread';
export const title = 'Activity observation';
export const activeLabel = 'Execution in progress · Editing files';
export const staleSuffix = ' · Status may be out of date';

export function threadSnapshot({ kind = 'active', reason = 'running', generation = 1, version = 1, stage = 'Execution in progress', progress = 'Editing files', state = 'running', workspace, attentionState: attentionOverride, permissions = { comment: true, execute: true }, delegated = true, discussions = [] } = {}) {
  let attentionState = 'Working';
  if (kind === 'terminal') {
    attentionState = reason === 'failed' ? 'Needs you' : 'Done';
  } else if (kind === 'waiting') {
    attentionState = 'Needs you';
  }
  attentionState = attentionOverride ?? attentionState;
  return {
    id: threadId, orgId: 'org', projectId: 'project', project: 'Studio', version,
    runId: null, title, brief: 'Observe execution activity', summary: '',
    phase: 'building', revision: 0, stage, state: attentionState, pinned: false, viewerId: 'owner',
    // Without delegated work (or for a viewer without source access) the server reports no execution.
    teamWork: delegated ? {
      state, progress, questions: [], deliveries: [], sourceChanges: [],
      attention: { stage, state: attentionState, waitingFor: kind === 'waiting' ? { kind: 'question', message: stage, actionRequired: true } : null },
      ...(workspace ? { workspace } : {}),
      activity: {
        kind, reason, observedAt: new Date(Date.parse(at) + version * 1000).toISOString(),
        execution: ['none', 'restricted'].includes(kind) ? null : { conversationId: 'activity-conversation', sessionId: `execution-${generation}`, retryId: generation > 1 ? `retry-${generation}` : null, generation },
      },
    } : {
      state: null, progress: null, questions: [], deliveries: [], sourceChanges: [],
      attention: { stage, state: attentionState, waitingFor: null },
      activity: { kind: 'none', reason: 'no_delegated_work', execution: null, observedAt: new Date(Date.parse(at) + version * 1000).toISOString() },
    },
    messages: [
      { id: 'loaded-message', authorId: 'owner', author: 'Owner', text: 'Thread detail loaded', at },
      { id: `response-${version}`, authorId: 'owner', author: 'Owner', text: `Detail response version ${version}`, at },
    ],
    members: [{ id: 'owner', name: 'Owner' }], permissions,
    records: { artifacts: [], prototypes: [], releases: [], approvals: [] }, discussions,
    knowledgeProposals: [], acceptedKnowledge: [], conversationId: null,
  };
}

/**
 * `built` serves the built page (`npm run build` first) and not the development one. Its
 * StrictMode starts every effect twice, so only the built page asks as often as a person's does.
 */
export async function createActivityFixture({ chief = false, built = false } = {}) {
  const root = process.env.STUDIO_WEB_ROOT || fileURLToPath(new URL('..', import.meta.url));
  if (built) assert.ok(existsSync(resolve(root, 'dist', 'index.html')), 'Missing the built page. Run "npm --prefix apps/studio/web run build" first.');
  const sockets = new Set();
  const pending = new Set();
  const pendingList = new Map();
  const reads = { detail: 0, commands: 0, list: 0 };
  const commands = [];
  let snapshot = threadSnapshot();
  let failure = null;
  let held = false;
  let commandSnapshot = null;
  let commandHeld = false;
  let commandStatus = 200;
  let commandError = null;
  const pendingCommands = new Set();
  let uploadsHeld = false;
  const pendingUploads = new Set();
  let listed = null;
  let listFailure = null;
  let listHeld = false;
  let paginateList = false;
  let chiefSnapshot = { id: 'activity-chief', orgId: 'org', projectId: 'project', scope: 'personal', title: 'Chief activity', events: [], agentSessionId: 'chief-session' };
  const chiefStreams = new Set();
  const streamReads = [];
  const chiefReads = { snapshot: 0, list: 0 };
  const json = (response, body, status = 200) => {
    response.statusCode = status;
    response.setHeader('Content-Type', 'application/json');
    response.end(JSON.stringify(body));
  };
  function answer(response) {
    if (response.destroyed) return;
    if (failure === 'network') return response.destroy();
    if (failure) return json(response, { error: `Activity refresh failed (${failure})` }, failure);
    json(response, snapshot);
  }
  function answerList(response, search = '') {
    if (response.destroyed) return;
    if (listFailure === 'network') return response.destroy();
    if (listFailure) return json(response, { error: `List refresh failed (${listFailure})` }, listFailure);
    const rows = listed ?? [snapshot];
    const query = new URLSearchParams(search);
    const offset = paginateList ? Number(query.get('cursor') || 0) : 0;
    const limit = paginateList ? Number(query.get('limit') || 50) : rows.length;
    const summaries = rows.slice(offset, offset + limit)
      .map(({ messages, members, permissions, knowledgeProposals, acceptedKnowledge, conversationId, ...summary }) =>
        ({ ...summary, lastMessage: summary.lastMessage ?? null }));
    json(response, paginateList ? {
      threads: summaries,
      nextCursor: offset + limit < rows.length ? String(offset + limit) : null,
    } : summaries);
  }
  const answers = {
    name: 'thread-activity-http-fixture',
    configureServer(vite) {
      vite.middlewares.use(async (request, response, next) => {
        const path = new URL(request.url, 'http://fixture').pathname;
        if (path === '/auth/session') return json(response, {
          user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture',
          organizations: [{ id: 'org', name: 'Fixture' }],
          projects: [{ id: 'project', orgId: 'org', name: 'Studio' }],
        });
        if (!path.startsWith('/api/')) return next();
        if (path === '/api/v1/intelligence/presentation') return json(response, {});
        if (path.endsWith('/outbound-connections')) return json(response, { requests: [] });
        if (chief && path === '/api/v1/conversations') {
          chiefReads.list++;
          return json(response, [chiefSnapshot]);
        }
        if (chief && path === '/api/v1/conversations/activity-chief') {
          chiefReads.snapshot++;
          return json(response, chiefSnapshot);
        }
        if (chief && path.endsWith('/stream')) {
          streamReads.push(path);
          response.setHeader('Content-Type', 'application/x-ndjson');
          response.flushHeaders();
          chiefStreams.add(response);
          response.on('close', () => chiefStreams.delete(response));
          return;
        }
        if (path === '/api/v1/threads') {
          reads.list++;
          const search = new URL(request.url, 'http://fixture').search;
          if (!listHeld) return answerList(response, search);
          pendingList.set(response, search);
          response.on('close', () => pendingList.delete(response));
          return;
        }
        if (path === '/api/v1/attachments' && request.method === 'POST') {
          const name = new URL(request.url, 'http://fixture').searchParams.get('name');
          let size = 0;
          for await (const chunk of request) size += chunk.length;
          const answerUpload = () => json(response, { id: `upload-${name}`, name, mediaType: request.headers['content-type'], size });
          if (!uploadsHeld) return answerUpload();
          pendingUploads.add(answerUpload);
          response.on('close', () => pendingUploads.delete(answerUpload));
          return;
        }
        if (path === `/api/v1/threads/${threadId}/commands`) {
          reads.commands++;
          let body = '';
          for await (const chunk of request) body += chunk;
          const received = JSON.parse(body);
          commands.push(received);
          assert.ok(commandSnapshot, 'A command response must be explicitly configured');
          // A function builds the response from the command, as the server's includes the stored message.
          const next = typeof commandSnapshot === 'function' ? commandSnapshot(received) : commandSnapshot;
          const status = commandStatus;
          const error = commandError;
          commandSnapshot = null;
          const answerCommand = () => {
            if (response.destroyed) return;
            if (status >= 400) return json(response, error ?? { error: 'The work could not be stopped. Refresh the page.' }, status);
            snapshot = next;
            json(response, snapshot);
          };
          if (!commandHeld) return answerCommand();
          pendingCommands.add(answerCommand);
          response.on('close', () => pendingCommands.delete(answerCommand));
          return;
        }
        if (path === `/api/v1/threads/${threadId}`) {
          reads.detail++;
          if (!held) return answer(response);
          pending.add(response);
          response.on('close', () => pending.delete(response));
          return;
        }
        // Any other id names no thread, such as a discussion's before the list says whose it is.
        if (/^\/api\/v1\/threads\/[^/]+$/.test(path)) return json(response, { error: 'Thread not found.' }, 404);
        return json(response, []);
      });
    },
  };
  const address = { host: '127.0.0.1', port: 0 };
  const server = built
    ? await preview({ root, preview: { ...address, proxy: {} }, plugins: [{ name: answers.name, configurePreviewServer: answers.configureServer }] })
    : await createServer({ root, server: address, plugins: [answers] });
  try {
    // A preview already listens.
    await server.listen?.();
  } catch (error) {
    await server.close();
    throw error;
  }
  server.httpServer.on('connection', socket => {
    sockets.add(socket);
    socket.on('close', () => sockets.delete(socket));
  });
  return {
    base: server.resolvedUrls.local[0], reads, commands,
    chiefReads, streamReads,
    setChief(events) { chiefSnapshot = { ...chiefSnapshot, events }; },
    emitChief(events) {
      chiefSnapshot = { ...chiefSnapshot, events: [...chiefSnapshot.events, ...events] };
      for (const response of chiefStreams) {
        for (const event of events) response.write(JSON.stringify(event) + '\n');
      }
    },
    get chiefStreamCount() { return chiefStreams.size; },
    set(next) { snapshot = next; failure = null; },
    fail(status) { failure = status; },
    setList(rows, { paginate = false } = {}) { listed = rows; listFailure = null; paginateList = paginate; },
    failList(status) { listFailure = status; },
    holdList() { listHeld = true; },
    get pendingListSearches() { return [...pendingList.values()]; },
    releaseList({ cursor, keepHeld = false } = {}) {
      listHeld = keepHeld;
      for (const [response, search] of pendingList) {
        if (cursor !== undefined && new URLSearchParams(search).get('cursor') !== cursor) continue;
        answerList(response, search);
        pendingList.delete(response);
      }
    },
    /** `error` replaces the error body of a failed command, e.g. `{ error, stored: true }`. */
    command(next, { hold = false, status = 200, error = null } = {}) {
      commandSnapshot = next;
      commandHeld = hold;
      commandStatus = status;
      commandError = error;
    },
    holdUploads() { uploadsHeld = true; },
    releaseUploads() {
      uploadsHeld = false;
      for (const answerUpload of pendingUploads) answerUpload();
      pendingUploads.clear();
    },
    releaseCommands() {
      commandHeld = false;
      for (const answerCommand of pendingCommands) answerCommand();
      pendingCommands.clear();
    },
    hold() { held = true; },
    release() {
      held = false;
      for (const response of pending) answer(response);
      pending.clear();
    },
    async close() {
      for (const socket of sockets) socket.destroy();
      await server.close();
    },
  };
}
