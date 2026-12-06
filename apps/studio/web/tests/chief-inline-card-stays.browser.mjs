// The GitHub card stays one card while Chief's turn streams in. Whether it showed at Send (the
// early card) or came with Chief's first Source result before any reply text, Chief's reply and
// later Source results never remount it, never show "Checking Source…" again, and never reset a
// repository the person checked.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const root = fileURLToPath(new URL('..', import.meta.url));
const ask = 'create a github repo';
const reply = 'Use the GitHub card below to create a new repository and add it to this project.';
const github = {
  configured: true, appSlug: 'hamster', installUrl: 'https://github.com/apps/hamster/installations/new',
  installations: [{ id: 1, account: 'chowed', accountType: 'User', organizationId: 'org', connected: true }],
  repositories: [
    { installationId: 1, id: 11, fullName: 'chowed/noodler', defaultBranch: 'main' },
    { installationId: 1, id: 12, fullName: 'gethamster/todo-app', defaultBranch: 'main' },
  ],
  repositoriesUnavailable: false, linkToListRepositories: false, projectRepositories: [], projects: [{ id: 'project', name: 'Project' }],
};
const conversation = { id: 'chat', orgId: 'org', projectId: 'project', scope: 'personal', title: ask, events: [], agentSessionId: 'session' };
const at = data => ({ turnId: 'turn', ...data });
const source = (id, toolName) => ({ type: 'action.result', meta: { id }, data: at({ result: { toolName, output: { projectId: 'project', provider: 'github', sourceReady: false, card: { kind: 'github', projectId: 'project' } } } }) });
const text = { type: 'message.appended', meta: { id: 'reply-text' }, data: at({ messageDelta: reply }) };
// Chief's turn, streamed live: [wait in ms, event]. Each scenario ends with a second Source result.
const opening = [
  [0, { type: 'session.started', meta: { id: 'started' }, data: { sessionId: 'session' } }],
  [0, { type: 'message.received', meta: { id: 'asked', deliveryIds: ['runtime:op'] }, data: at({ message: ask }) }],
  [0, { type: 'turn.started', meta: { id: 'turn-started' }, data: at({}) }],
];
const closing = [
  [300, { type: 'message.completed', meta: { id: 'reply-done' }, data: at({ message: reply }) }],
  [1200, source('source-again', 'source_repositories_list')],
  [0, { type: 'turn.completed', meta: { id: 'turn-done' }, data: at({}) }],
];
const scenarios = [
  // As people saw it: no card at Send, Chief's Source result first, then the reply's text.
  { name: 'Source result before the reply', hint: false, turn: [...opening, [600, source('source', 'source_repositories_new')], [2500, text], ...closing] },
  // The card shown at Send, then the reply's text, then Chief's Source result.
  { name: 'card at Send, then the reply', hint: true, turn: [...opening, [2500, text], [1200, source('source', 'source_readiness')], ...closing] },
];
let scenario = scenarios[0], githubReads = 0;
const send = (res, body, status = 200) => { res.statusCode = status; res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(body)); };
const api = (req, res, next) => {
  const url = new URL(req.url, 'http://studio.test');
  const path = url.pathname;
  if (path === '/auth/session') return send(res, { user: { id: 'card-user', name: 'Card test', email: null }, csrfToken: 'test', organizations: [{ id: 'org', name: 'Org', canManageOrganization: true }], projects: [{ id: 'project', orgId: 'org', name: 'Project' }] });
  if (!path.startsWith('/api/v1/')) return next();
  if (path.endsWith('/outbound-connections')) return send(res, { requests: [] });
  if (path === '/api/v1/intelligence/presentation') return send(res, { inputs: [], records: [] });
  if (path.endsWith('/chief/source-hint')) return send(res, { card: scenario.hint ? { kind: 'github', projectId: 'project' } : null });
  if (path.endsWith('/projects/project/github')) { githubReads++; return send(res, github); }
  if (path === '/api/v1/conversations') return send(res, req.method === 'POST' ? conversation : []);
  if (path === '/api/v1/conversations/chat') return send(res, conversation);
  if (path === '/api/v1/conversations/chat/messages') return send(res, { conversationId: 'chat', operationId: 'op', deliveryId: 'runtime:op', state: 'complete', result: { agentSessionId: 'session' } });
  if (path === '/api/v1/conversations/chat/stream') {
    res.setHeader('content-type', 'application/x-ndjson');
    if (Number(url.searchParams.get('startIndex') || 0)) return; // A later read waits: the turn is over.
    void (async () => {
      for (const [wait, event] of scenario.turn) {
        await new Promise(resolve => setTimeout(resolve, wait));
        if (res.writableEnded || res.destroyed) return;
        res.write(`${JSON.stringify(event)}\n`);
      }
    })();
    return;
  }
  return send(res, {});
};
const server = await createServer({ root, server: { host: '127.0.0.1', port: 0 }, plugins: [{ name: 'chief-api', configureServer: vite => { vite.middlewares.use(api); } }] });
const sockets = new Set();
server.httpServer.on('connection', socket => { sockets.add(socket); socket.on('close', () => sockets.delete(socket)); });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
try {
  for (const current of scenarios) {
    scenario = current; githubReads = 0;
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    // Each card root the page ever adds (a new one is a remount), and each "Checking…" frame once a card had loaded.
    await page.addInitScript(() => {
      const seen = new WeakSet();
      Object.assign(window, { cardMounts: 0, checkingAfterLoad: 0, cardLoaded: false });
      new MutationObserver(() => {
        for (const card of document.querySelectorAll('[data-chief-github-card]')) if (!seen.has(card)) { seen.add(card); window.cardMounts++; }
        const checking = /Checking (Source|GitHub)…/.test(document.querySelector('[role=log]')?.textContent ?? '');
        if (checking && window.cardLoaded) window.checkingAfterLoad++;
        if (document.querySelector('[data-chief-github-card] fieldset')) window.cardLoaded = true;
      }).observe(document, { subtree: true, childList: true, characterData: true });
    });
    await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill(ask);
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    const log = page.getByRole('log', { name: 'Conversation', exact: true });
    const repository = log.getByRole('checkbox', { name: 'chowed/noodler' });
    await repository.check();
    // The person is typing in the card when Chief's reply lands.
    const branch = log.locator('[data-chief-github-card] input[type=text], [data-chief-github-card] input:not([type])').first();
    await branch.fill('develop');
    await log.getByText(reply, { exact: true }).waitFor();
    await page.getByRole('button', { name: 'Send message', exact: true }).waitFor(); // The turn is over.
    await page.waitForTimeout(500);
    const result = { scenario: current.name, ...await page.evaluate(() => ({ cardMounts: window.cardMounts, checkingAfterLoad: window.checkingAfterLoad })),
      cards: await log.locator('[data-chief-github-card]').count(), checked: await repository.isChecked(), githubReads,
      branch: await branch.inputValue(), typing: await branch.evaluate(input => document.activeElement === input) };
    console.log(JSON.stringify(result));
    assert.equal(result.cards, 1, `${current.name}: one GitHub card is on screen.`);
    assert.equal(result.cardMounts, 1, `${current.name}: the card is never remounted.`);
    assert.equal(result.checkingAfterLoad, 0, `${current.name}: "Checking Source…" never shows again once the card loaded.`);
    assert.equal(result.checked, true, `${current.name}: the repository the person checked stays checked.`);
    assert.equal(result.branch, 'develop', `${current.name}: what the person typed stays.`);
    assert.equal(result.typing, true, `${current.name}: the field the person was typing in keeps focus.`);
    assert.ok(githubReads >= 2, `${current.name}: a later Source result reads GitHub again, in place.`);
    assert.deepEqual(errors, []);
    await page.close();
  }
  console.log('the GitHub card stays one mounted card, with its choice, through Chief\'s turn');
} finally {
  await browser.close();
  for (const socket of sockets) socket.destroy();
  await server.close();
}
