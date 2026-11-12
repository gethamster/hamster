import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';

const at = '2026-11-12T12:00:00.000Z';
export const threadId = 'activity-thread';
export const title = 'Activity observation';
export const activeLabel = 'Execution in progress · Editing files';
export const staleSuffix = ' · Status may be out of date';

export function threadSnapshot({ kind = 'active', reason = 'execution_running', generation = 1, version = 1, stage = 'Execution in progress', progress = 'Editing files', state = 'running', workspace } = {}) {
  return {
    id: threadId, orgId: 'org', projectId: 'project', project: 'Studio', version,
    runId: null, threadKind: 'work', parentThreadIds: [], title, brief: 'Observe execution activity', summary: '',
    phase: 'building', revision: 0, stage, state: 'Working', pinned: false, viewerId: 'owner',
    teamWork: {
      state, progress, questions: [], deliveries: [], sourceChanges: [],
      attention: { stage, state: state === 'completed' ? 'Done' : 'Working', waitingFor: null },
      ...(workspace ? { workspace } : {}),
      activity: {
        kind, reason, observedAt: new Date(Date.parse(at) + version * 1000).toISOString(),
        execution: { conversationId: 'activity-conversation', sessionId: `execution-${generation}`, retryId: generation > 1 ? `retry-${generation}` : null, generation },
      },
    },
    messages: [{ id: 'loaded-message', authorId: 'owner', author: 'Owner', text: 'Thread detail loaded', at }],
    members: [{ id: 'owner', name: 'Owner' }], permissions: {},
    records: { artifacts: [], prototypes: [], releases: [], approvals: [] }, discussions: [],
    knowledgeProposals: [], acceptedKnowledge: [], conversationId: null,
  };
}

export async function createActivityFixture() {
  const sockets = new Set();
  const pending = new Set();
  const reads = { detail: 0, commands: 0, list: 0 };
  const commands = [];
  let snapshot = threadSnapshot();
  let failure = null;
  let held = false;
  let commandSnapshot = null;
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
  const server = await createServer({
    root: process.env.STUDIO_WEB_ROOT || fileURLToPath(new URL('..', import.meta.url)),
    server: { host: '127.0.0.1', port: 0 },
    plugins: [{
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
          if (path === '/api/v1/threads') {
            reads.list++;
            const { messages, members, permissions, knowledgeProposals, acceptedKnowledge, conversationId, ...summary } = snapshot;
            return json(response, [{ ...summary, lastMessage: null }]);
          }
          if (path === `/api/v1/threads/${threadId}/commands`) {
            reads.commands++;
            let body = '';
            for await (const chunk of request) body += chunk;
            commands.push(JSON.parse(body));
            assert.ok(commandSnapshot, 'A command response must be explicitly configured');
            snapshot = commandSnapshot;
            commandSnapshot = null;
            return json(response, snapshot);
          }
          if (path === `/api/v1/threads/${threadId}`) {
            reads.detail++;
            if (!held) return answer(response);
            pending.add(response);
            response.on('close', () => pending.delete(response));
            return;
          }
          return json(response, []);
        });
      },
    }],
  });
  try {
    await server.listen();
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
    set(next) { snapshot = next; failure = null; },
    fail(status) { failure = status; },
    command(next) { commandSnapshot = next; },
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
