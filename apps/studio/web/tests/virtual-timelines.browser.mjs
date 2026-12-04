import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const webRoot = fileURLToPath(new URL('..', import.meta.url));
const baseTime = Date.parse('2026-12-04T10:00:00Z');

const makeBody = (idx, isAssistant) => {
  const num = String(idx + 1).padStart(3, '0');
  if (idx % 7 === 0) {
    return `Message #${num}: Detailed markdown breakdown.\n\n\`\`\`ts\nexport const n = ${idx + 1};\n\`\`\``;
  }
  if (idx % 5 === 0) {
    return `Message #${num}: Longer paragraph verifying dynamic row height measurement and zero scroll drift across variable-height messages.`;
  }
  return isAssistant
    ? `Message #${num}: **Chief update** — checked item ${num}.`
    : `Message #${num}: Follow-up note on step ${num}.`;
};

const threadMessages = Array.from({ length: 200 }, (_, idx) => {
  const num = String(idx + 1).padStart(3, '0');
  const isOwner = idx % 2 === 0;
  return {
    id: `tmsg-${num}`,
    authorId: isOwner ? 'owner' : 'teammate',
    author: isOwner ? 'Edwin Chow' : 'Max Tuzzolino',
    text: makeBody(idx, !isOwner),
    at: new Date(baseTime + idx * 60_000).toISOString(),
  };
});

const chatEvents = [
  { type: 'session.started', meta: { id: 'ev-start', at: new Date(baseTime - 10_000).toISOString() }, data: { sessionId: 'sess-1' } },
];
for (let i = 0; i < 100; i++) {
  const userNum = i * 2;
  const asstNum = i * 2 + 1;
  const turnId = `turn-${i + 1}`;
  const tUser = new Date(baseTime + userNum * 60_000).toISOString();
  const tAsst = new Date(baseTime + asstNum * 60_000).toISOString();
  chatEvents.push(
    { type: 'turn.started', meta: { id: `ev-ts-${i}`, at: tUser }, data: { turnId, sequence: i + 1 } },
    { type: 'message.received', meta: { id: `ev-mr-${i}`, at: tUser }, data: { turnId, message: makeBody(userNum, false) } },
    { type: 'message.completed', meta: { id: `ev-mc-${i}`, at: tAsst }, data: { turnId, stepIndex: 0, message: makeBody(asstNum, true) } },
    { type: 'turn.completed', meta: { id: `ev-tc-${i}`, at: tAsst }, data: { turnId } },
  );
}

const threadFixture = {
  id: 'thread-virtual-200',
  orgId: 'org-1',
  projectId: 'project-1',
  project: 'Studio',
  version: 1,
  runId: null,
  title: 'Long timeline virtualization check',
  brief: '200 variable-height messages',
  summary: '',
  phase: 'building',
  revision: 1,
  stage: 'Building',
  state: 'Working',
  pinned: false,
  viewerId: 'owner',
  creator: 'Edwin Chow',
  creatorId: 'owner',
  updatedAt: threadMessages.at(-1).at,
  closure: { canClose: true },
  teamWork: {
    state: 'running',
    progress: 'Running timeline check',
    questions: [],
    deliveries: [],
    sourceChanges: [],
    attention: {
      stage: 'Working',
      state: 'Working',
      waitingFor: null,
      status: { key: 'in_progress', label: 'In progress', detail: 'Active', action: null, waitingOn: null },
    },
    activity: { kind: 'none', reason: 'no_delegated_work', execution: null, observedAt: threadMessages.at(-1).at },
  },
  messages: threadMessages,
  members: [
    { id: 'owner', name: 'Edwin Chow', role: 'owner' },
    { id: 'teammate', name: 'Max Tuzzolino', role: 'member' },
  ],
  permissions: { comment: true, execute: true },
  records: { artifacts: [], prototypes: [], releases: [], approvals: [] },
  discussions: [],
  knowledgeProposals: [],
  acceptedKnowledge: [],
  conversationId: null,
};

const session = {
  user: { id: 'owner', name: 'Edwin Chow', email: 'edwin@tryhamster.com' },
  csrfToken: 'fixture',
  organizations: [{ id: 'org-1', name: 'Hamster' }],
  projects: [{ id: 'project-1', orgId: 'org-1', name: 'Studio', telemetryConfigured: true }],
};

let streamRes = null;
const sockets = new Set();

const json = (res, body, status = 200) => {
  res.statusCode = status;
  res.setHeader('Content-Type', 'application/json');
  res.end(JSON.stringify(body));
};

const server = await createServer({
  root: webRoot,
  server: { host: '127.0.0.1', port: 0 },
  logLevel: 'silent',
  plugins: [{
    name: 'virtual-timelines-fixture',
    configureServer(srv) {
      srv.middlewares.use((req, res, next) => {
        const url = new URL(req.url, 'http://fixture');
        const p = url.pathname;
        if (p === '/auth/session') return json(res, session);
        if (!p.startsWith('/api/v1/')) return next();
        if (p === '/api/v1/threads') {
          const { messages, members, permissions, knowledgeProposals, acceptedKnowledge, conversationId, ...summary } = threadFixture;
          return json(res, { threads: [{ ...summary, lastMessage: null }], nextCursor: null });
        }
        if (p === '/api/v1/threads/thread-virtual-200') return json(res, threadFixture);
        if (p === '/api/v1/conversations') {
          return json(res, [{ id: 'conv-virtual-200', orgId: 'org-1', projectId: 'project-1', scope: 'personal', title: 'Chief virtualized chat', agentSessionId: 'sess-1', updatedAt: threadMessages.at(-1).at, waiting: 0 }]);
        }
        if (p === '/api/v1/conversations/conv-virtual-200') {
          return json(res, { id: 'conv-virtual-200', orgId: 'org-1', projectId: 'project-1', scope: 'personal', title: 'Chief virtualized chat', agentSessionId: 'sess-1', events: chatEvents, pendingMessages: [] });
        }
        if (p === '/api/v1/conversations/conv-virtual-200/stream') {
          res.setHeader('Content-Type', 'application/x-ndjson');
          res.flushHeaders();
          streamRes = res;
          res.write('\n');
          return;
        }
        if (p === '/api/v1/intelligence/presentation') return json(res, { inputs: [], records: [] });
        if (p.endsWith('/outbound-connections')) return json(res, { requests: [] });
        if (p.endsWith('/ended-questions')) return json(res, { questions: [] });
        return json(res, {});
      });
    },
  }],
});

await server.listen();
server.httpServer.on('connection', s => { sockets.add(s); s.on('close', () => sockets.delete(s)); });
const origin = server.resolvedUrls.local[0];
const browser = await chromium.launch({
  executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true,
});

const settle = (page, frames = 8) =>
  page.evaluate(
    count => new Promise(res => {
      let i = 0;
      const step = () => (++i >= count ? res() : requestAnimationFrame(step));
      requestAnimationFrame(step);
    }),
    frames,
  );

const errors = [];

// Scrolls up in wheel-sized steps and checks the message at the top of the viewport stays put
// once rows above it are measured and the window shifts (no scroll drift).
const scrollUpWithoutDrift = (page, selector) =>
  page.evaluate(async selector => {
    const frames = n => new Promise(r => { const step = () => (--n <= 0 ? r() : requestAnimationFrame(step)); requestAnimationFrame(step); });
    const scroller = document.querySelector(selector);
    const anchor = () => {
      const top = scroller.getBoundingClientRect().top;
      const row = [...scroller.querySelectorAll('[data-virtual-index]')].find(el => el.getBoundingClientRect().bottom > top + 1);
      return row && { index: row.dataset.virtualIndex, offset: Math.round(row.getBoundingClientRect().top - top) };
    };
    let worst = 0;
    for (let step = 0; step < 25; step++) {
      scroller.scrollTop -= 400;
      await frames(1);
      const before = anchor();
      await frames(6);
      const row = scroller.querySelector(`[data-virtual-index="${before.index}"]`);
      const after = row ? Math.round(row.getBoundingClientRect().top - scroller.getBoundingClientRect().top) : Infinity;
      worst = Math.max(worst, Math.abs(after - before.offset));
    }
    return worst;
  }, selector);

try {
  // 1. ThreadDetail (>50 messages): opens at bottom virtualized, scrolls mid-timeline without drift,
  // keeps sticky header & composer visible, and JumpToLatest returns cleanly to message #200.
  {
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    page.setDefaultTimeout(15000);
    page.on('pageerror', err => errors.push(`thread: ${err.message}`));

    await page.goto(`${origin}#thread=thread-virtual-200`);
    await page.locator('.detail-pane .messages .chat-message').first().waitFor();
    await settle(page, 10);

    const atBottom = await page.evaluate(() => {
      const scroller = document.querySelector('.detail-pane .messages');
      const bubbles = [...scroller.querySelectorAll('.chat-message')];
      const distance = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight;
      return {
        domCount: bubbles.length,
        distance,
        lastText: bubbles.at(-1)?.textContent || '',
        overflowAnchor: getComputedStyle(scroller).overflowAnchor,
      };
    });
    assert.ok(atBottom.domCount < 60, `ThreadDetail should stay virtualized (got ${atBottom.domCount})`);
    assert.ok(atBottom.distance <= 2, `ThreadDetail should open at bottom (distance=${atBottom.distance})`);
    assert.match(atBottom.lastText, /Message #200/, 'Latest message #200 should be rendered at bottom');
    assert.equal(atBottom.overflowAnchor, 'none', 'overflow-anchor: none must be applied on scroll container');

    // Scroll partway down and verify zero drift + sticky header/composer + JumpToLatest button.
    const mid = await page.evaluate(async () => {
      const scroller = document.querySelector('.detail-pane .messages');
      const target = Math.round(scroller.scrollHeight * 0.45);
      scroller.scrollTop = target;
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r)))));
      const bubbles = [...scroller.querySelectorAll('.chat-message')];
      const header = document.querySelector('.detail-pane .page-header')?.getBoundingClientRect();
      const composer = document.querySelector('.detail-pane .conversation-composer')?.getBoundingClientRect();
      return {
        target,
        scrollTop: Math.round(scroller.scrollTop),
        domCount: bubbles.length,
        headerVisible: !!header && header.top >= 0 && header.height > 20,
        composerVisible: !!composer && composer.bottom <= window.innerHeight + 1 && composer.height > 30,
      };
    });
    assert.equal(mid.scrollTop, mid.target, 'ThreadDetail mid-timeline scrollTop must not drift');
    assert.ok(mid.domCount < 60, `ThreadDetail mid-timeline should stay virtualized (got ${mid.domCount})`);
    assert.ok(mid.headerVisible, 'ThreadDetail header must stay visible when scrolled');
    assert.ok(mid.composerVisible, 'ThreadDetail composer must stay visible when scrolled');

    const threadDrift = await scrollUpWithoutDrift(page, '.detail-pane .messages');
    assert.ok(threadDrift <= 1, `ThreadDetail must not drift while scrolling up (worst ${threadDrift}px)`);

    // Click Jump to latest and verify it returns to bottom with Message #200 visible.
    const jump = page.getByRole('button', { name: /Jump to latest/i });
    await jump.waitFor();
    await jump.click();
    await page.waitForFunction(() => {
      const scroller = document.querySelector('.detail-pane .messages');
      return scroller && scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight <= 4;
    });
    const afterJump = await page.locator('.detail-pane .messages .chat-message').last().textContent();
    assert.match(afterJump || '', /Message #200/, 'Jump to latest should land on Message #200');

    // Leave for Chief and come back: the thread reopens at its latest with rows in view, as it did unvirtualized.
    await page.evaluate(() => { location.hash = '#system'; });
    await settle(page, 10);
    await page.evaluate(() => { location.hash = '#thread=thread-virtual-200'; });
    await page.locator('.detail-pane .messages .chat-message').first().waitFor();
    await settle(page, 10);
    const back = await page.evaluate(() => {
      const scroller = document.querySelector('.detail-pane .messages');
      const box = scroller.getBoundingClientRect();
      const inView = [...scroller.querySelectorAll('.chat-message')].filter(el => {
        const r = el.getBoundingClientRect();
        return r.bottom > box.top && r.top < box.bottom;
      });
      return { distance: scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight, inView: inView.length };
    });
    assert.ok(back.inView > 0, 'ThreadDetail must not be blank after returning to it');
    assert.ok(back.distance <= 2, `ThreadDetail reopens at the latest message (distance=${back.distance})`);
    await page.close();
  }

  // 2. SystemConversation (>50 messages): opens at bottom virtualized, scrolls mid-timeline without drift,
  // and auto-sticks to bottom when streaming new tokens/messages!
  {
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    page.setDefaultTimeout(15000);
    page.on('pageerror', err => errors.push(`chat: ${err.message}`));

    await page.goto(`${origin}#system&conversation=conv-virtual-200`);
    await page.locator('.messages .chat-message').first().waitFor();
    await settle(page, 10);

    const atBottom = await page.evaluate(() => {
      const scroller = document.querySelector('.messages[role="log"]');
      const bubbles = [...scroller.querySelectorAll('.chat-message')];
      const distance = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight;
      return {
        domCount: bubbles.length,
        distance,
        lastText: bubbles.at(-1)?.textContent || '',
        overflowAnchor: getComputedStyle(scroller).overflowAnchor,
      };
    });
    assert.ok(atBottom.domCount < 60, `SystemConversation should stay virtualized (got ${atBottom.domCount})`);
    assert.ok(atBottom.distance <= 2, `SystemConversation should open at bottom (distance=${atBottom.distance})`);
    assert.match(atBottom.lastText, /Message #200/, 'Latest Chief message #200 should be rendered at bottom');
    assert.equal(atBottom.overflowAnchor, 'none', 'overflow-anchor: none must be applied on Chief scroll container');

    // Stream a new turn while pinned at the bottom and verify auto-stick to bottom.
    assert.ok(streamRes, 'NDJSON stream must be connected');
    const now = new Date(baseTime + 201 * 60_000).toISOString();
    streamRes.write(JSON.stringify({ type: 'turn.started', meta: { id: 'ev-stream-ts', at: now }, data: { turnId: 'turn-stream', sequence: 101 } }) + '\n');
    streamRes.write(JSON.stringify({ type: 'message.received', meta: { id: 'ev-stream-mr', at: now }, data: { turnId: 'turn-stream', message: 'Message #201: Streaming verification prompt.' } }) + '\n');
    // Stream the reply token by token; every growth of the last row must keep the view at the bottom.
    const deltas = ['Message #202: **Streamed Chief reply** ', 'confirming auto-stick ', 'at bottom.\n\n', 'Line two of the streamed reply.\n\n', 'Line three of the streamed reply.'];
    for (const [n, messageDelta] of deltas.entries()) {
      streamRes.write(JSON.stringify({ type: 'message.appended', meta: { id: `ev-stream-ma-${n}`, at: now }, data: { turnId: 'turn-stream', stepIndex: 0, sequence: n + 1, messageDelta } }) + '\n');
      await page.waitForFunction(text => document.querySelector('.messages[role="log"]').textContent.includes(text), messageDelta.trim().split('\n')[0].replace(/\*\*/g, ''));
      await settle(page, 4);
      const distance = await page.evaluate(() => { const sc = document.querySelector('.messages[role="log"]'); return sc.scrollHeight - sc.scrollTop - sc.clientHeight; });
      assert.ok(distance <= 4, `SystemConversation stays at the bottom while tokens stream (delta ${n}, distance=${distance})`);
    }
    streamRes.write(JSON.stringify({ type: 'message.completed', meta: { id: 'ev-stream-mc', at: now }, data: { turnId: 'turn-stream', stepIndex: 0, message: deltas.join('') + '\n\n```ts\nconst ok = true;\n```' } }) + '\n');
    streamRes.write(JSON.stringify({ type: 'turn.completed', meta: { id: 'ev-stream-tc', at: now }, data: { turnId: 'turn-stream' } }) + '\n');

    await page.getByText('Streamed Chief reply', { exact: false }).waitFor();
    await settle(page, 8);

    const afterStream = await page.evaluate(() => {
      const scroller = document.querySelector('.messages[role="log"]');
      const bubbles = [...scroller.querySelectorAll('.chat-message')];
      const distance = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight;
      return { domCount: bubbles.length, distance };
    });
    assert.ok(afterStream.domCount < 60, `SystemConversation stays virtualized after streaming (got ${afterStream.domCount})`);
    assert.ok(afterStream.distance <= 4, `SystemConversation must auto-stick to bottom on streaming (distance=${afterStream.distance})`);

    const chatDrift = await scrollUpWithoutDrift(page, '.messages[role="log"]');
    assert.ok(chatDrift <= 1, `SystemConversation must not drift while scrolling up (worst ${chatDrift}px)`);

    // Scroll mid-timeline and verify zero drift + sticky header & composer.
    const mid = await page.evaluate(async () => {
      const scroller = document.querySelector('.messages[role="log"]');
      const target = Math.round(scroller.scrollHeight * 0.45);
      scroller.scrollTop = target;
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r)))));
      const bubbles = [...scroller.querySelectorAll('.chat-message')];
      const header = document.querySelector('.conversation-header')?.getBoundingClientRect();
      const composer = document.querySelector('.conversation-composer')?.getBoundingClientRect();
      return {
        target,
        scrollTop: Math.round(scroller.scrollTop),
        domCount: bubbles.length,
        headerVisible: !!header && header.top >= 0 && header.height > 20,
        composerVisible: !!composer && composer.bottom <= window.innerHeight + 1 && composer.height > 30,
      };
    });
    assert.equal(mid.scrollTop, mid.target, 'SystemConversation mid-timeline scrollTop must not drift');
    assert.ok(mid.domCount < 60, `SystemConversation mid-timeline should stay virtualized (got ${mid.domCount})`);
    assert.ok(mid.headerVisible, 'SystemConversation header must stay visible when scrolled');
    assert.ok(mid.composerVisible, 'SystemConversation composer must stay visible when scrolled');
    await page.close();
  }

  assert.deepEqual(errors, [], `Unexpected page errors: ${errors.join('; ')}`);
  console.log('virtual-timelines.browser.mjs passed');
} finally {
  streamRes?.end();
  for (const s of sockets) s.destroy();
  await browser.close();
  await server.close();
}
