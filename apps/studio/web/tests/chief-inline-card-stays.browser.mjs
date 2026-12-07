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
let scenario = scenarios[0], githubReads = 0, currentGithub = github, streamHandler = null;
const send = (res, body, status = 200) => { res.statusCode = status; res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(body)); };
const api = (req, res, next) => {
  const url = new URL(req.url, 'http://studio.test');
  const path = url.pathname;
  if (path === '/auth/session') return send(res, { user: { id: 'card-user', name: 'Card test', email: null }, csrfToken: 'test', organizations: [{ id: 'org', name: 'Org', canManageOrganization: true }], projects: [{ id: 'project', orgId: 'org', name: 'Project' }] });
  if (!path.startsWith('/api/v1/')) return next();
  if (path.endsWith('/outbound-connections')) return send(res, { requests: [] });
  if (path === '/api/v1/intelligence/presentation') return send(res, { inputs: [], records: [] });
  if (path.endsWith('/chief/source-hint')) return send(res, { card: scenario.hint ? { kind: 'github', projectId: 'project' } : null });
  if (path.endsWith('/projects/project/github')) { githubReads++; return send(res, currentGithub); }
  if (path === '/api/v1/conversations') return send(res, req.method === 'POST' ? conversation : []);
  if (path === '/api/v1/conversations/chat') return send(res, conversation);
  if (path === '/api/v1/conversations/chat/messages') {
    if (streamHandler?.onMessage) return streamHandler.onMessage(req, res);
    return send(res, { conversationId: 'chat', operationId: 'op', deliveryId: 'runtime:op', state: 'complete', result: { agentSessionId: 'session' } });
  }
  if (path === '/api/v1/conversations/chat/stream') {
    if (streamHandler?.onStream) return streamHandler.onStream(url, res);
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
    // With no connected repos yet, the Share more repositories band stays collapsed by default.
    assert.equal(await log.getByText('Share more repositories or add another GitHub account').count(), 0, `${current.name}: band stays collapsed when no repos are connected yet.`);
    await page.close();
  }

  // Scenario 3: Auto-surface "Share more repositories or add another GitHub account" when 0 unselected
  // repos remain on the project's connected account (even when another account has repos), and keep it
  // collapsed when unselected repos ARE available on the same account.
  for (const hasMoreOnSameAccount of [false, true]) {
    scenario = { name: hasMoreOnSameAccount ? 'more repos on same account' : 'no unselected repos on connected account', hint: false, turn: scenarios[0].turn };
    currentGithub = {
      ...github,
      installations: [
        { id: 1, account: 'chowed', accountType: 'User', organizationId: 'org', connected: true, newRepositoryUrl: 'https://github.com/new' },
        { id: 2, account: 'gethamster', accountType: 'Organization', organizationId: 'org', connected: true, newRepositoryUrl: 'https://github.com/organizations/gethamster/repositories/new' },
      ],
      repositories: [
        { installationId: 1, id: 11, fullName: 'chowed/noodler', defaultBranch: 'main' },
        ...(hasMoreOnSameAccount ? [{ installationId: 1, id: 13, fullName: 'chowed/second', defaultBranch: 'main' }] : []),
        { installationId: 2, id: 12, fullName: 'gethamster/todo-app', defaultBranch: 'main' },
      ],
      projectRepositories: [
        { projectId: 'project', installationId: 1, id: 11, fullName: 'chowed/noodler', defaultBranch: 'main', baseBranch: 'main' },
      ],
    };
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill(ask);
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    const log = page.getByRole('log', { name: 'Conversation', exact: true });
    await log.getByRole('button', { name: 'Change', exact: true }).click();
    await log.getByRole('checkbox', { name: 'chowed/noodler' }).waitFor();
    const band = log.getByText('Share more repositories or add another GitHub account', { exact: true });
    if (hasMoreOnSameAccount) {
      assert.equal(await band.count(), 0, 'band stays collapsed when unselected repos exist on the connected account.');
    } else {
      await band.waitFor();
      assert.equal(await band.count(), 1, 'band opens automatically when 0 unselected repos remain on the connected account.');
      const newRepoLink = log.getByRole('link', { name: 'New repository on chowed' });
      assert.equal(await newRepoLink.count(), 1, 'Starting fresh / New repository stays visible when the band opens automatically.');
      await log.getByRole('button', { name: 'Close', exact: true }).click();
      assert.equal(await band.count(), 0, 'auto-opened band is dismissible with Close.');
      assert.equal(await newRepoLink.count(), 1, 'New repository remains visible after closing the band.');
      await log.getByRole('button', { name: 'share more repositories or add an account', exact: true }).click();
      await band.waitFor();
      assert.equal(await newRepoLink.count(), 0, 'New repository hides when the user explicitly opens the add-account band.');
    }
    assert.deepEqual(errors, []);
    await page.close();
  }

  // Scenario 4: Two turns in the same conversation ask for a GitHub card — Turn 1 shows a static receipt
  // ("GitHub card moved below") while the single live card moves to Turn 2 without remounting.
  {
    currentGithub = github;
    scenario = { name: 'two turns move live card and leave static receipt', hint: false, turn: [] };
    const turn2Ask = 'add another repo';
    const turn2Reply = 'Use the GitHub card below to choose another repository.';
    let turnIndex = 0;
    let persisted = [];
    let streams = [];
    const batch1 = [
      { type: 'session.started', meta: { id: 'm-s1' }, data: { sessionId: 'session' } },
      { type: 'message.received', meta: { id: 'm-u1', deliveryIds: ['runtime:op1'] }, data: { turnId: 'turn_1', message: ask } },
      { type: 'turn.started', meta: { id: 'm-ts1' }, data: { turnId: 'turn_1' } },
      { type: 'action.result', meta: { id: 'm-a1' }, data: { turnId: 'turn_1', result: { toolName: 'source_repositories_new', output: { projectId: 'project', provider: 'github', sourceReady: false, card: { kind: 'github', projectId: 'project' } } } } },
      { type: 'message.completed', meta: { id: 'm-r1' }, data: { turnId: 'turn_1', message: reply } },
      { type: 'turn.completed', meta: { id: 'm-tc1' }, data: { turnId: 'turn_1' } },
    ];
    const batch2 = [
      { type: 'message.received', meta: { id: 'm-u2', deliveryIds: ['runtime:op2'] }, data: { turnId: 'turn_2', message: turn2Ask } },
      { type: 'turn.started', meta: { id: 'm-ts2' }, data: { turnId: 'turn_2' } },
      { type: 'action.result', meta: { id: 'm-a2' }, data: { turnId: 'turn_2', result: { toolName: 'source_repositories_list', output: { projectId: 'project', provider: 'github', sourceReady: false, card: { kind: 'github', projectId: 'project' } } } } },
      { type: 'message.completed', meta: { id: 'm-r2' }, data: { turnId: 'turn_2', message: turn2Reply } },
      { type: 'turn.completed', meta: { id: 'm-tc2' }, data: { turnId: 'turn_2' } },
    ];
    streamHandler = {
      onMessage(_req, res) {
        turnIndex++;
        const op = `op${turnIndex}`;
        const batch = turnIndex === 1 ? batch1 : batch2;
        persisted = [...persisted, ...batch];
        setTimeout(() => {
          for (const s of streams) if (!s.writableEnded && !s.destroyed) for (const ev of batch) s.write(`${JSON.stringify(ev)}\n`);
        }, 50);
        return send(res, { conversationId: 'chat', operationId: op, deliveryId: `runtime:${op}`, state: 'complete', result: { agentSessionId: 'session' } });
      },
      onStream(url, res) {
        res.setHeader('content-type', 'application/x-ndjson');
        const start = Number(url.searchParams.get('startIndex') || 0);
        for (const ev of persisted.slice(start)) res.write(`${JSON.stringify(ev)}\n`);
        streams.push(res);
        res.on('close', () => { streams = streams.filter(s => s !== res); });
      },
    };
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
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
    const repoBox = log.getByRole('checkbox', { name: 'chowed/noodler' });
    await repoBox.check();
    await log.getByText(reply, { exact: true }).waitFor();
    assert.equal(await log.locator('[data-chief-inline-card-receipt]').count(), 0, 'no receipt on Turn 1 while it owns the live card.');

    // Send Turn 2 which also requests the GitHub card.
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill(turn2Ask);
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    await log.getByText(turn2Reply, { exact: true }).waitFor();
    await page.getByRole('button', { name: 'Send message', exact: true }).waitFor();
    await page.waitForTimeout(200);

    const receipt = log.locator('[data-chief-inline-card-receipt="github"]');
    assert.equal(await receipt.count(), 1, 'Turn 1 renders one static receipt after live card moves to Turn 2.');
    assert.equal(await receipt.textContent(), 'GitHub card moved below');
    const metrics = await page.evaluate(() => ({ cardMounts: window.cardMounts, checkingAfterLoad: window.checkingAfterLoad }));
    assert.equal(await log.locator('[data-chief-github-card]').count(), 1, 'exactly one live GitHub card stays mounted.');
    assert.equal(metrics.cardMounts, 1, 'moving the live card to Turn 2 never remounts it.');
    assert.equal(metrics.checkingAfterLoad, 0, 'moving the live card to Turn 2 never flashes Checking Source.');
    assert.equal(await repoBox.isChecked(), true, 'picker checkbox state survives moving to Turn 2.');
    // Clicking the receipt smoothly scrolls to the live card and moves keyboard focus to the card host.
    await receipt.click();
    const focusedCard = await page.evaluate(() => {
      const active = document.activeElement;
      return Boolean(active instanceof HTMLElement && active.tabIndex === -1 && active.querySelector('[data-chief-github-card]'));
    });
    assert.equal(focusedCard, true, 'clicking the receipt moves keyboard focus to the live card host.');
    assert.deepEqual(errors, []);
    await page.close();
    streamHandler = null;
  }

  // Scenario 5: Virtualized conversation (>50 messages) — clicking an old receipt when the live card
  // is outside the virtual window scrolls toward the live card, mounts it, and focuses its host.
  {
    currentGithub = github;
    const longEvents = [
      { type: 'session.started', meta: { id: 'v-s1' }, data: { sessionId: 'session' } },
      { type: 'message.received', meta: { id: 'v-u0' }, data: { turnId: 'turn_0', message: 'Check Built-in Git source' } },
      { type: 'action.result', meta: { id: 'v-a0' }, data: { turnId: 'turn_0', result: { toolName: 'source_readiness', output: { projectId: 'project', provider: 'our_git', sourceReady: true, card: { kind: 'github', projectId: 'project' } } } } },
      { type: 'message.completed', meta: { id: 'v-r0' }, data: { turnId: 'turn_0', message: 'Initial Built-in Git reply.' } },
    ];
    for (let i = 1; i <= 28; i++) {
      longEvents.push(
        { type: 'message.received', meta: { id: `v-u${i}` }, data: { turnId: `turn_${i}`, message: `Follow-up question ${i}` } },
        { type: 'message.completed', meta: { id: `v-r${i}` }, data: { turnId: `turn_${i}`, message: `Detailed response ${i} with enough content to span a conversation row cleanly.` } },
      );
    }
    longEvents.push(
      { type: 'message.received', meta: { id: 'v-u29', deliveryIds: ['runtime:op-virt'] }, data: { turnId: 'turn_29', message: 'Open source card again' } },
      { type: 'action.result', meta: { id: 'v-a29' }, data: { turnId: 'turn_29', result: { toolName: 'source_repositories_list', output: { projectId: 'project', provider: 'github', sourceReady: false, card: { kind: 'github', projectId: 'project' } } } } },
      { type: 'message.completed', meta: { id: 'v-r29' }, data: { turnId: 'turn_29', message: 'Latest GitHub card reply.' } },
    );
    streamHandler = {
      onMessage(_req, res) {
        return send(res, { conversationId: 'chat', operationId: 'op-virt', deliveryId: 'runtime:op-virt', state: 'complete', result: { agentSessionId: 'session' } });
      },
      onStream(url, res) {
        res.setHeader('content-type', 'application/x-ndjson');
        if (Number(url.searchParams.get('startIndex') || 0)) return;
        for (const ev of longEvents) res.write(`${JSON.stringify(ev)}\n`);
      },
    };
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    await page.setViewportSize({ width: 920, height: 640 });
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
    await page.addStyleTag({ content: 'html, body, #root { height: 100%; margin: 0; } #root { display: flex; flex-direction: column; } .workspace-panes { flex: 1; min-height: 0; }' });
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill('Open source card again');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    const log = page.getByRole('log', { name: 'Conversation', exact: true });
    await log.locator('[data-chief-github-card]').waitFor();
    // Scroll to the very top so Turn 0's receipt mounts and Turn 29's live card is unmounted by virtualization.
    await log.evaluate(el => { el.scrollTop = 0; el.dispatchEvent(new Event('scroll')); });
    const oldReceipt = log.locator('[data-chief-inline-card-receipt="github"]');
    await oldReceipt.waitFor();
    assert.equal(await oldReceipt.textContent(), 'Built-in Git card moved below', 'receipt label reflects Built-in Git provider.');
    assert.equal(await log.locator('[data-chief-github-card]').count(), 0, 'live card is unmounted while scrolled to the top of a virtualized conversation.');
    await oldReceipt.click();
    await log.locator('[data-chief-github-card]').waitFor();
    await page.waitForFunction(() => {
      const active = document.activeElement;
      return Boolean(active instanceof HTMLElement && active.tabIndex === -1 && active.querySelector('[data-chief-github-card]'));
    });
    assert.deepEqual(errors, []);
    await page.close();
    streamHandler = null;
  }
  console.log('the GitHub card stays one mounted card, auto-surfaces Share more repositories when needed, and leaves a static receipt on earlier turns');
} finally {
  await browser.close();
  for (const socket of sockets) socket.destroy();
  await server.close();
}
