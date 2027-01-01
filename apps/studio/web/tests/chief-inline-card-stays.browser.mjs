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
let scenario = scenarios[0], githubReads = 0, currentGithub = github, freshGithub = null, streamHandler = null, memberAccount = null, canManageOrg = true, linkAccountCalls = 0;
const send = (res, body, status = 200) => { res.statusCode = status; res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(body)); };
const api = (req, res, next) => {
  const url = new URL(req.url, 'http://studio.test');
  const path = url.pathname;
  if (path === '/auth/session') return send(res, { user: { id: 'card-user', name: 'Card test', email: null }, csrfToken: 'test', organizations: [{ id: 'org', name: 'Org', canManageOrganization: canManageOrg && !memberAccount }], projects: [{ id: 'project', orgId: 'org', name: 'Project' }] });
  if (!path.startsWith('/api/v1/')) return next();
  // The full app: setup is finished, so Chief shows no guide with a GitHub card of its own.
  if (path.endsWith('/first-run')) return send(res, { sourceConnected: true, localAgentConnected: true, codingSubscription: false, hostedCoding: true, ourGitAvailable: false, ourGitCreationAvailable: false });
  if (path.endsWith('/outbound-connections')) return send(res, { requests: [] });
  if (path === '/api/v1/intelligence/presentation') return send(res, { inputs: [], records: [] });
  if (path.endsWith('/chief/source-hint')) return send(res, { card: scenario.hint ? { kind: 'github', projectId: 'project' } : null });
  if (path.endsWith('/projects/project/github')) {
    githubReads++;
    if (memberAccount) return send(res, { error: { code: 'forbidden', message: 'Forbidden' } }, 403);
    // Like the server's GitHub cache: a repository created since the last read shows only on a forced refresh.
    if (freshGithub && url.searchParams.get('refresh') === '1') currentGithub = freshGithub;
    return send(res, currentGithub);
  }
  if (path === '/api/v1/github/account') return send(res, memberAccount || { configured: true, account: null });
  if (path === '/api/v1/github/account/link' && req.method === 'POST') { linkAccountCalls++; return send(res, { redirectUrl: 'https://github.example.test/oauth/link' }); }
  if (path.endsWith('/projects/project/repositories') && req.method === 'PUT') {
    let raw = '';
    req.on('data', chunk => { raw += chunk; });
    req.on('end', () => {
      const parsed = JSON.parse(raw || '{}');
      const repos = (parsed.repositories || []).map(r => {
        const match = currentGithub.repositories.find(x => x.id === r.repositoryId);
        return { ...match, projectId: 'project', baseBranch: r.baseBranch || 'main' };
      });
      currentGithub = { ...currentGithub, projectRepositories: repos };
      send(res, { projectId: 'project', repositories: repos.map(r => r.fullName) });
    });
    return;
  }
  if (path.endsWith('/github/installations') && req.method === 'POST') return send(res, { installUrl: github.installUrl, connectUrl: `${github.installUrl}?state=flow-1`, redirectUrl: 'https://github.example.test/oauth/connect?state=flow-1' });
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
  // A decision card on a phone: its title shows beside its status, its buttons go under them, and a long path
  // ends in an ellipsis.
  {
    const title = 'Checkout keeps the saved cart when a customer signs in on a second device';
    const path = 'decisions/2026/checkout/checkout-keeps-the-saved-cart-when-a-customer-signs-in-on-a-second-device.md';
    const card = {
      kind: 'decision', title, summary: 'Support can bring a cart back.', status: { label: 'Proposed', tone: 'attention' },
      link: { url: '/#knowledge', label: 'Open in Hamster' },
      data: { id: 'doc', title, standing: 'proposed', revision: 'r1', path, projectId: 'project', rationale: 'Support can bring a cart back.' },
      actions: ['accept', 'reject'].map(action => ({
        id: action, label: action === 'accept' ? 'Accept' : 'Reject', style: action === 'accept' ? 'primary' : 'danger',
        operation: 'knowledge.decide', arguments: { documentId: 'doc', revision: 'r1', action }, allowed: true,
      })),
    };
    scenario = {
      name: 'decision card on a phone', hint: false,
      turn: [...opening, [50, { type: 'action.result', meta: { id: 'decision' }, data: at({ result: { toolName: 'context', output: { card } } }) }], ...closing.filter(([, event]) => event.type !== 'action.result')],
    };
    const page = await browser.newPage({ viewport: { width: 390, height: 844 } });
    page.setDefaultTimeout(10000);
    await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill('what was decided');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    const decision = page.locator('[data-chief-inline-card="decision"]');
    await decision.getByRole('button', { name: 'Accept', exact: true }).waitFor();
    const box = locator => locator.evaluate(element => { const { left, right, top, bottom } = element.getBoundingClientRect(); return { left, right, top, bottom }; });
    const [frame, name, status, accept] = await Promise.all([decision, decision.getByText(title, { exact: true }),
      decision.getByText('Proposed', { exact: true }), decision.getByRole('button', { name: 'Accept', exact: true })].map(box));
    assert.ok(name.right - name.left >= 120, `the title has room to be read ${JSON.stringify(name)}`);
    assert.ok(accept.top >= status.bottom || accept.left >= status.right, `Accept does not cover the status ${JSON.stringify({ status, accept })}`);
    assert.ok((await box(decision.getByText(path, { exact: true }))).right <= frame.right, 'the path ends inside the card.');
    assert.ok(frame.left >= 0 && frame.right <= 390, `the card fits the screen ${JSON.stringify(frame)}`);
    await page.close();
  }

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
    // Grouped embedded picker strips the repeated owner/ prefix under each owner heading.
    const repository = log.getByRole('checkbox', { name: 'noodler' });
    await repository.check();
    // The person is typing in the inline branch pill when Chief's reply lands.
    const branch = log.getByRole('combobox', { name: 'chowed/noodler base branch' });
    await branch.click();
    assert.equal(await repository.isChecked(), true, `${current.name}: clicking the inline branch pill does not toggle the checkbox.`);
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
    // Decluttered card: no duplicate Share more repositories band, no boilerplate notes paragraph.
    assert.equal(await log.getByText('Share more repositories or add another GitHub account').count(), 0, `${current.name}: no separate add-account band.`);
    assert.equal(await log.getByText('Repositories for one project come from one GitHub account.').count(), 0, `${current.name}: no boilerplate notes paragraph.`);
    await page.close();
  }

  // Scenario 3: Decluttered embedded RepositoryPicker — flush form (no box-in-a-box), stripped owner/ prefix
  // under owner headers with title tooltip, inline branch pill, single footer bar with utility links on left
  // and Cancel + Save on right, and zero duplicate actions or Starting fresh band.
  {
    scenario = { name: 'decluttered single-layer embedded picker', hint: false, turn: scenarios[0].turn };
    currentGithub = {
      ...github,
      installations: [
        { id: 1, account: 'chowed', accountType: 'User', organizationId: 'org', connected: true, newRepositoryUrl: 'https://github.com/new' },
        { id: 2, account: 'gethamster', accountType: 'Organization', organizationId: 'org', connected: true, newRepositoryUrl: 'https://github.com/organizations/gethamster/repositories/new' },
      ],
      repositories: [
        { installationId: 1, id: 11, fullName: 'chowed/noodler', defaultBranch: 'main' },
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
    await log.getByRole('checkbox', { name: 'noodler' }).waitFor();
    // Flush embedded form (no nested Settings card border/panel).
    const formClassAttr = await log.locator('[data-chief-github-card] form').getAttribute('class');
    assert.ok(!formClassAttr.includes('rounded-panel'), 'embedded picker omits nested Settings card box.');
    // Owner prefix stripped with fullName preserved in title attribute.
    assert.equal(await log.locator('[data-chief-github-card] span[title="chowed/noodler"]').textContent(), 'noodler');
    assert.equal(await log.locator('[data-chief-github-card] span[title="gethamster/todo-app"]').textContent(), 'todo-app');
    // Inline branch pill rendered on the selected row; no 2-column "Base branch" label.
    assert.equal(await log.getByText('Base branch', { exact: true }).count(), 0, 'no oversized 2-column Base branch field.');
    await log.getByRole('combobox', { name: 'chowed/noodler base branch' }).waitFor();
    // Single footer utility strip: + Add repos, New repo, Reconnect; no duplicate band or Starting fresh band.
    await log.getByRole('button', { name: '+ Add repos', exact: true }).waitFor();
    await log.getByRole('link', { name: 'New repo' }).waitFor();
    await log.getByRole('button', { name: 'Reconnect', exact: true }).waitFor();
    assert.equal(await log.getByText('Share more repositories or add another GitHub account').count(), 0);
    assert.equal(await log.getByText('Starting fresh?').count(), 0);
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
    const repoBox = log.getByRole('checkbox', { name: 'noodler' });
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

  // Scenario 6: openPicker: true auto-opens the picker (+ Share more repositories band) on a ready === true project.
  {
    currentGithub = {
      ...github,
      installations: [
        { id: 1, account: 'chowed', accountType: 'User', organizationId: 'org', connected: true, newRepositoryUrl: 'https://github.com/new' },
        { id: 2, account: 'gethamster', accountType: 'Organization', organizationId: 'org', connected: true, newRepositoryUrl: 'https://github.com/organizations/gethamster/repositories/new' },
      ],
      repositories: [
        { installationId: 1, id: 11, fullName: 'chowed/noodler', defaultBranch: 'main' },
        { installationId: 2, id: 12, fullName: 'gethamster/todo-app', defaultBranch: 'main' },
      ],
      projectRepositories: [
        { projectId: 'project', installationId: 1, id: 11, fullName: 'chowed/noodler', defaultBranch: 'main', baseBranch: 'main' },
      ],
    };
    scenario = {
      name: 'openPicker auto-opens on ready project',
      hint: false,
      turn: [
        ...opening,
        [50, { type: 'action.result', meta: { id: 'op-list' }, data: at({ result: { toolName: 'source_repositories_list', output: { projectId: 'project', provider: 'github', sourceReady: true, card: { kind: 'github', projectId: 'project', openPicker: true } } } }) }],
        [50, { type: 'message.completed', meta: { id: 'op-reply' }, data: at({ message: 'Use the GitHub card below to add another repository.' }) }],
        [0, { type: 'turn.completed', meta: { id: 'op-done' }, data: at({}) }],
      ],
    };
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill('add another repo');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    const log = page.getByRole('log', { name: 'Conversation', exact: true });
    // Picker opens automatically without clicking Change, with single footer actions.
    await log.getByRole('checkbox', { name: 'noodler' }).waitFor();
    await log.getByRole('button', { name: '+ Add repos', exact: true }).waitFor();
    assert.equal(await log.getByRole('button', { name: 'Change', exact: true }).count(), 0, 'Change button is hidden while picker is auto-opened.');
    // Clicking Cancel collapses the picker cleanly back to [Connected] [Change].
    await log.getByRole('button', { name: 'Cancel', exact: true }).click();
    await log.getByRole('button', { name: 'Change', exact: true }).waitFor();
    assert.deepEqual(errors, []);
    await page.close();
  }

  // A past decision opened on its own: the server calls it only "Decision", so its dot comes from its standing.
  {
    const decision = (id, standing) => ({ type: 'action.result', meta: { id }, data: at({ result: { toolName: 'chief_card', output: { card: {
      kind: 'decision', title: `A ${standing} decision`, status: { label: 'Decision', tone: 'neutral' }, data: { standing }, link: { url: `/knowledge/${id}`, label: 'Open decision' } } } } }) });
    scenario = {
      name: 'a past decision keeps its dot',
      hint: false,
      turn: [...opening, [50, decision('past', 'historical')], [50, { type: 'message.completed', meta: { id: 'past-reply' }, data: at({ message: 'Here it is.' }) }], [0, { type: 'turn.completed', meta: { id: 'past-done' }, data: at({}) }]],
    };
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill('show the old decision');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    const pill = page.locator('[data-chief-inline-card="decision"] .status-pill');
    await pill.waitFor();
    assert.deepEqual([await pill.textContent(), await pill.getAttribute('data-tone')], ['Decision', 'ended']);
    await page.close();
  }

  // Scenario 7: Post-save handoff UI ("Continue with Chief" sends follow-up message to Chief).
  {
    currentGithub = { ...github, projectRepositories: [] };
    const sentMessages = [];
    streamHandler = {
      onMessage(req, res) {
        let raw = '';
        req.on('data', chunk => { raw += chunk; });
        req.on('end', () => {
          const parsed = JSON.parse(raw || '{}');
          sentMessages.push(parsed.text);
          const op = `op-save-${sentMessages.length}`;
          send(res, { conversationId: 'chat', operationId: op, deliveryId: `runtime:${op}`, state: 'complete', result: { agentSessionId: 'session' } });
        });
      },
      onStream(url, res) {
        res.setHeader('content-type', 'application/x-ndjson');
        if (Number(url.searchParams.get('startIndex') || 0)) return;
        const batch = [
          { type: 'session.started', meta: { id: 'ps-s1' }, data: { sessionId: 'session' } },
          { type: 'message.received', meta: { id: 'ps-u1', deliveryIds: ['runtime:op-save-1'] }, data: { turnId: 'ps_t1', message: 'connect github' } },
          { type: 'turn.started', meta: { id: 'ps-ts1' }, data: { turnId: 'ps_t1' } },
          { type: 'action.result', meta: { id: 'ps-a1' }, data: { turnId: 'ps_t1', result: { toolName: 'source_readiness', output: { projectId: 'project', provider: 'github', sourceReady: false, card: { kind: 'github', projectId: 'project' } } } } },
          { type: 'message.completed', meta: { id: 'ps-m1' }, data: { turnId: 'ps_t1', message: 'Select a repository below.' } },
          { type: 'turn.completed', meta: { id: 'ps-tc1' }, data: { turnId: 'ps_t1' } },
        ];
        for (const ev of batch) res.write(`${JSON.stringify(ev)}\n`);
      },
    };
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill('connect github');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    const log = page.getByRole('log', { name: 'Conversation', exact: true });
    await log.getByRole('checkbox', { name: 'noodler' }).check();
    await log.getByRole('button', { name: 'Save', exact: true }).click();
    await log.getByText('Saved chowed/noodler.', { exact: true }).waitFor();
    const continueBtn = log.getByRole('button', { name: 'Continue with Chief', exact: true });
    await continueBtn.waitFor();
    await continueBtn.click();
    await page.waitForFunction(() => document.querySelector('[role=log]')?.textContent?.includes('Connected chowed/noodler. Please continue.'));
    assert.equal(sentMessages.at(-1), 'Connected chowed/noodler. Please continue.');
    assert.deepEqual(errors, []);
    await page.close();
    streamHandler = null;
  }

  // Scenario 8: "Try again" button on GitHub unavailable state recovers on click and keeps Built-in Git available.
  {
    currentGithub = {
      configured: false, unusable: 'GitHub is unavailable. Try again.',
      appSlug: null, installUrl: null, installations: [], repositories: [],
      repositoriesUnavailable: false, linkToListRepositories: false, projectRepositories: [],
      projects: [{ id: 'project', name: 'Project' }],
    };
    scenario = {
      name: 'github unavailable retry',
      hint: false,
      turn: [
        ...opening,
        [50, { type: 'action.result', meta: { id: 'unavail-a' }, data: at({ result: { toolName: 'source_readiness', output: { projectId: 'project', provider: 'github', sourceReady: false, ourGitCreationAvailable: true, card: { kind: 'github', projectId: 'project' } } } }) }],
        [50, { type: 'message.completed', meta: { id: 'unavail-m' }, data: at({ message: 'GitHub cannot be reached right now.' }) }],
        [0, { type: 'turn.completed', meta: { id: 'unavail-done' }, data: at({}) }],
      ],
    };
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill('connect github');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    const log = page.getByRole('log', { name: 'Conversation', exact: true });
    await log.getByText('GitHub is unavailable. Try again.', { exact: true }).waitFor();
    // Built-in Git stays available alongside the Try again button.
    assert.equal(await log.getByRole('button', { name: 'Create repository', exact: true }).count(), 1, 'Built-in Git stays available while GitHub is unavailable.');
    const retryBtn = log.getByRole('button', { name: 'Try again', exact: true });
    await retryBtn.waitFor();
    currentGithub = { ...github, projectRepositories: [] };
    await retryBtn.click();
    await log.getByRole('checkbox', { name: 'noodler' }).waitFor();
    assert.deepEqual(errors, []);
    await page.close();
  }

  // Scenario 9: One Connect action. It starts with GitHub authorization (which connects an app already installed
  // and otherwise continues to the install page), stays the only action after a silent popup close, and renders OAuth error codes inline.
  {
    currentGithub = { ...github, installations: [], repositories: [], projectRepositories: [], linkToListRepositories: true };
    scenario = {
      name: '1-click Connect GitHub, silent popup fallback, and OAuth error broadcasts',
      hint: false,
      turn: [
        ...opening,
        [50, { type: 'action.result', meta: { id: 'err-a' }, data: at({ result: { toolName: 'source_readiness', output: { projectId: 'project', provider: 'github', sourceReady: false, card: { kind: 'github', projectId: 'project' } } } }) }],
        [50, { type: 'message.completed', meta: { id: 'err-m' }, data: at({ message: 'Connect GitHub below.' }) }],
        [0, { type: 'turn.completed', meta: { id: 'err-done' }, data: at({}) }],
      ],
    };
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.addInitScript(() => {
      window.__popupUrls = [];
      window.open = () => {
        const fake = {
          location: {
            set href(value) { window.__popupUrls.push(value); },
            get href() { return window.__popupUrls.at(-1) ?? ''; },
          },
          opener: window,
          close() {},
        };
        return fake;
      };
    });
    await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill('connect github');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    const log = page.getByRole('log', { name: 'Conversation', exact: true });
    const connectBtn = log.getByRole('button', { name: 'Connect', exact: true });
    const card = log.locator('[data-chief-github-card]');
    await connectBtn.waitFor();
    await card.getByText('Install and authorize the Hamster GitHub App to share repositories.', { exact: true }).waitFor();
    const onlyConnect = async () => {
      assert.equal(await card.getByRole('button').count(), 1, 'Connect is the card\'s one action, in its header.');
      assert.equal(await card.getByRole('button', { name: 'Connect GitHub', exact: true }).count(), 0, 'No second Connect GitHub button under the header.');
      assert.equal(await card.getByText('Already installed?').count(), 0, 'No separate Already installed? Reconnect line.');
      assert.equal(await card.getByText('Installed the app? Finish connecting').count(), 0, 'No separate Finish connecting step.');
    };
    await onlyConnect();
    assert.ok((await connectBtn.getAttribute('class')).includes('bg-primary'), 'Connect is primary.');
    // Connect starts with authorization, so an app already installed connects in this one step.
    await connectBtn.click();
    await page.waitForFunction(() => window.__popupUrls.length === 1);
    assert.equal((await page.evaluate(() => window.__popupUrls))[0], 'https://github.example.test/oauth/connect?state=flow-1', 'Connect starts with authorization.');
    // The popup closes without broadcasting: the card still offers the same one action.
    await page.evaluate(() => window.dispatchEvent(new Event('focus')));
    await page.waitForTimeout(200);
    await onlyConnect();
    // The popup reports an error code: the card says what to do.
    for (const [code, expected] of [
      ['requested', 'A GitHub organization owner must approve the install. Then select Reconnect.'],
      ['not-installed', 'write access to no repository the App is installed on'],
    ]) {
      await connectBtn.click();
      await page.waitForTimeout(50);
      await page.evaluate(c => {
        const ch = new BroadcastChannel('studio-authorization');
        ch.postMessage({ type: 'error', code: c, scope: 'organization' });
        ch.close();
      }, code);
      await log.getByRole('alert').filter({ hasText: expected }).waitFor();
    }
    assert.deepEqual(errors, []);
    await page.close();
  }

  // Scenario 9a: GitHub sends the person back with no Studio flow (finish-in-studio), as after an install
  // started on GitHub. Its landing asks them to go back to where they started. From the popup, this card is
  // that place: the popup closes, the card says nothing and reads GitHub again. When the browser blocked the
  // popup, the same tab went to GitHub and came back, and the card says it.
  {
    const connectScenario = scenario, notConnected = currentGithub;
    const goBack = 'The GitHub App is installed. Go back to where you started and continue there.';
    const origin = server.resolvedUrls.local[0];
    for (const blocked of [false, true]) {
      scenario = connectScenario; currentGithub = notConnected; freshGithub = null;
      const context = await browser.newContext();
      await context.route('https://github.example.test/**', route => route.fulfill({ contentType: 'text/html',
        body: `<!doctype html><script>location.replace(${JSON.stringify(`${origin}?githubConnectionError=finish-in-studio&githubScope=organization`)})</script>` }));
      const page = await context.newPage();
      page.setDefaultTimeout(10000);
      const errors = [];
      page.on('pageerror', error => errors.push(error.message));
      if (blocked) await page.addInitScript(() => { window.open = () => null; });
      await page.goto(`${origin}#system&conversation=chat`);
      const card = page.getByRole('log', { name: 'Conversation', exact: true }).locator('[data-chief-github-card]');
      const connect = card.getByRole('button', { name: 'Connect', exact: true });
      await connect.waitFor();
      freshGithub = github; // Installed on GitHub: only a forced read shows it.
      if (blocked) {
        await connect.click();
        await card.getByRole('alert').filter({ hasText: goBack }).waitFor();
        assert.equal(new URL(page.url()).hash, '#system&conversation=chat', 'The same tab comes back to the conversation.');
        assert.equal(new URL(page.url()).search, '', 'The result leaves the address.');
      } else {
        const opened = page.waitForEvent('popup');
        await connect.click();
        const popup = await opened;
        if (!popup.isClosed()) await popup.waitForEvent('close');
        await card.getByRole('checkbox', { name: 'noodler' }).waitFor();
        assert.equal(await connect.count(), 0, 'The card shows the installation, not Connect.');
        assert.equal(await page.getByRole('alert').count(), 0, 'Nothing asks the person to go back: they are there.');
        assert.equal(await page.getByText(goBack).count(), 0);
      }
      assert.deepEqual(errors, []);
      await context.close();
    }
    freshGithub = null;
  }

  // Scenario 9b: With an installation already connected, the one header Connect opens GitHub's install and
  // configure page (connectUrl), never authorization alone, which would close at once and change nothing:
  // a project waiting on an installation that is not connected or gone, and an installation sharing no repositories.
  for (const [name, state, description] of [
    ['installation not connected', { projectRepositories: [{ installationId: 2, id: 31, fullName: 'acme/api', defaultBranch: 'main', projectId: 'project', waiting: 'installation_not_connected' }] }, 'Install and authorize the Hamster GitHub App to share repositories.'],
    ['installation gone', { projectRepositories: [{ installationId: 2, id: 31, fullName: 'acme/api', defaultBranch: 'main', projectId: 'project', waiting: 'installation_gone' }] }, 'Install and authorize the Hamster GitHub App to share repositories.'],
    ['no repositories shared', { repositories: [], projectRepositories: [] }, 'No repositories are shared with the GitHub app yet. Share some on GitHub, or install the app on another account.'],
  ]) {
    currentGithub = { ...github, ...state };
    scenario = {
      name: `existing installation: ${name}`,
      hint: false,
      turn: [
        ...opening,
        [50, { type: 'action.result', meta: { id: `ex-${name}-a` }, data: at({ result: { toolName: 'source_readiness', output: { projectId: 'project', provider: 'github', sourceReady: false, card: { kind: 'github', projectId: 'project' } } } }) }],
        [50, { type: 'message.completed', meta: { id: `ex-${name}-m` }, data: at({ message: 'Connect GitHub below.' }) }],
        [0, { type: 'turn.completed', meta: { id: `ex-${name}-done` }, data: at({}) }],
      ],
    };
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.addInitScript(() => {
      window.__popupUrls = [];
      window.open = () => ({
        location: { set href(value) { window.__popupUrls.push(value); }, get href() { return window.__popupUrls.at(-1) ?? ''; } },
        opener: window,
        close() {},
      });
    });
    await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill('connect github');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    const log = page.getByRole('log', { name: 'Conversation', exact: true });
    const card = log.locator('[data-chief-github-card]');
    await card.getByText(description, { exact: true }).waitFor();
    assert.equal(await card.getByRole('button').count(), 1, `${name}: Connect is the card's one action.`);
    await card.getByRole('button', { name: 'Connect', exact: true }).click();
    await page.waitForFunction(() => window.__popupUrls.length === 1);
    assert.equal((await page.evaluate(() => window.__popupUrls))[0], `${github.installUrl}?state=flow-1`, `${name}: Connect opens GitHub's install and configure page.`);
    assert.deepEqual(errors, []);
    await page.close();
  }

  // Scenario 10: Blocked-popup OAuth return from #system restores the Chief conversation hash instead of forcing Settings open.
  {
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.addInitScript(() => {
      if (window.location.search.includes('githubConnected=1')) {
        window.sessionStorage.setItem('studio.githubReturnHash', '#system&conversation=chat');
      }
    });
    await page.goto(`${server.resolvedUrls.local[0]}?githubConnected=1&githubScope=organization`);
    await page.waitForFunction(() => window.location.hash === '#system&conversation=chat' && !window.location.search);
    assert.equal(await page.getByRole('dialog').count(), 0, 'Settings dialog stays closed when returning to #system Chief chat.');
    assert.equal(await page.evaluate(() => window.sessionStorage.getItem('studio.githubReturnHash')), null, 'return hash is consumed once.');
    assert.deepEqual(errors, []);
    await page.close();
  }

  // Scenario 11: RepositoryPicker search (>8 repos, keeps selected repos across filter, empty-filter message),
  // org grouping (>1 org), and cross-org replace warning.
  {
    const manyRepos = [
      { installationId: 1, id: 101, fullName: 'chowed/noodler', defaultBranch: 'main' },
      { installationId: 1, id: 102, fullName: 'chowed/alpha-service', defaultBranch: 'main' },
      { installationId: 1, id: 103, fullName: 'chowed/beta-worker', defaultBranch: 'main' },
      { installationId: 1, id: 104, fullName: 'chowed/gamma-cli', defaultBranch: 'main' },
      { installationId: 1, id: 105, fullName: 'chowed/delta-docs', defaultBranch: 'main' },
      { installationId: 2, id: 201, fullName: 'gethamster/oss-system', defaultBranch: 'main' },
      { installationId: 2, id: 202, fullName: 'gethamster/oss-adam', defaultBranch: 'main' },
      { installationId: 2, id: 203, fullName: 'gethamster/oss-signals', defaultBranch: 'main' },
      { installationId: 2, id: 204, fullName: 'gethamster/oss-releases', defaultBranch: 'main' },
    ];
    currentGithub = {
      ...github,
      installations: [
        { id: 1, account: 'chowed', accountType: 'User', organizationId: 'org', connected: true, newRepositoryUrl: 'https://github.com/new' },
        { id: 2, account: 'gethamster', accountType: 'Organization', organizationId: 'org', connected: true, newRepositoryUrl: 'https://github.com/organizations/gethamster/repositories/new' },
      ],
      repositories: manyRepos,
      projectRepositories: [{ projectId: 'project', installationId: 1, id: 101, fullName: 'chowed/noodler', defaultBranch: 'main', baseBranch: 'main' }],
    };
    scenario = {
      name: 'picker search, org grouping, and cross-org replace warning',
      hint: false,
      turn: [
        ...opening,
        [50, { type: 'action.result', meta: { id: 'p11-a' }, data: at({ result: { toolName: 'source_repositories_list', output: { projectId: 'project', provider: 'github', sourceReady: true, card: { kind: 'github', projectId: 'project', openPicker: true } } } }) }],
        [50, { type: 'message.completed', meta: { id: 'p11-m' }, data: at({ message: 'Pick repositories below.' }) }],
        [0, { type: 'turn.completed', meta: { id: 'p11-done' }, data: at({}) }],
      ],
    };
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill('choose repos');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    const log = page.getByRole('log', { name: 'Conversation', exact: true });
    // Group headers rendered for >1 org.
    await log.getByRole('group', { name: 'chowed' }).waitFor();
    await log.getByRole('group', { name: 'gethamster' }).waitFor();
    // Filter input shown for >8 repos.
    const filter = log.getByRole('searchbox', { name: 'Filter repositories' });
    await filter.waitFor();
    // Filter to alpha (hiding already-selected noodler), press Enter (must not submit), select alpha, and verify noodler remains selected on clear.
    await filter.fill('ALPHA');
    await filter.press('Enter');
    assert.equal(await filter.count(), 1, 'pressing Enter in the filter input does not submit or close the picker.');
    assert.equal(await log.getByRole('checkbox', { name: 'noodler' }).count(), 0, 'non-matching repo is filtered out.');
    await log.getByRole('checkbox', { name: 'alpha-service' }).check();
    // Empty filter state.
    await filter.fill('does-not-exist-xyz');
    await log.getByText('No repositories match “does-not-exist-xyz”.').waitFor();
    // Clear filter: both noodler and alpha-service are still checked!
    await filter.fill('');
    assert.equal(await log.getByRole('checkbox', { name: 'noodler' }).isChecked(), true, 'initial selection survives filtering.');
    await filter.fill('ALPHA');
    await filter.press('Escape');
    assert.equal(await filter.inputValue(), '', 'Escape empties the search and leaves the picker open.');
    assert.equal(await log.getByRole('checkbox', { name: 'noodler' }).isChecked(), true, 'initial selection survives Escape.');
    assert.equal(await log.getByRole('checkbox', { name: 'alpha-service' }).isChecked(), true, 'new selection survives filtering.');
    // Toggling a repo from gethamster shows cross-org replace warning.
    await log.getByRole('checkbox', { name: 'oss-system' }).check();
    await log.getByText('Switching to gethamster replaces chowed/noodler, chowed/alpha-service.').waitFor();
    assert.equal(await log.getByRole('checkbox', { name: 'noodler' }).isChecked(), false, 'previous org repo unchecked on cross-org switch.');
    // Switching back clears previous notice and shows the new replace notice.
    await log.getByRole('checkbox', { name: 'noodler' }).check();
    await log.getByText('Switching to chowed replaces gethamster/oss-system.').waitFor();
    // Unchecking clears the notice.
    await log.getByRole('checkbox', { name: 'noodler' }).uncheck();
    assert.equal(await log.getByText(/Switching to/).count(), 0, 'replace notice clears on uncheck.');
    assert.deepEqual(errors, []);
    await page.close();
  }

  // Scenario 12: Named new-repo flow (active-account scoping, Create <name> on <account>, direct Share with app popup,
  // and auto-opening picker on focus return after clicking Create link).
  {
    currentGithub = {
      ...github,
      installations: [
        { id: 1, account: 'chowed', accountType: 'User', organizationId: 'org', connected: true, newRepositoryUrl: 'https://github.com/new' },
        { id: 2, account: 'gethamster', accountType: 'Organization', organizationId: 'org', connected: true, newRepositoryUrl: 'https://github.com/organizations/gethamster/repositories/new' },
      ],
      repositories: [
        { installationId: 1, id: 11, fullName: 'chowed/noodler', defaultBranch: 'main' },
        { installationId: 2, id: 12, fullName: 'gethamster/todo-app', defaultBranch: 'main' },
      ],
      projectRepositories: [
        { projectId: 'project', installationId: 1, id: 11, fullName: 'chowed/noodler', defaultBranch: 'main', baseBranch: 'main' },
      ],
    };
    scenario = {
      name: 'named new repo flow, active-account scoping, share popup, and focus-return picker',
      hint: false,
      turn: [
        ...opening,
        [50, { type: 'action.result', meta: { id: 'p12-a' }, data: at({ result: { toolName: 'source_repositories_new', output: { projectId: 'project', provider: 'github', sourceReady: true, card: { kind: 'github', projectId: 'project', newRepository: { name: 'billing-api' } } } } }) }],
        [50, { type: 'message.completed', meta: { id: 'p12-m' }, data: at({ message: 'Create a repository below.' }) }],
        [0, { type: 'turn.completed', meta: { id: 'p12-done' }, data: at({}) }],
      ],
    };
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.addInitScript(() => {
      window.__popupUrls = [];
      window.open = () => ({
        location: { set href(v) { window.__popupUrls.push(v); }, get href() { return window.__popupUrls.at(-1) ?? ''; } },
        opener: window,
        close() {},
      });
    });
    await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill('create a new repo');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    const log = page.getByRole('log', { name: 'Conversation', exact: true });
    // Active-account scoping: only chowed link is offered (not gethamster).
    const newRepoLink = log.getByRole('link', { name: 'Create billing-api on chowed' });
    await newRepoLink.waitFor();
    assert.equal(await log.getByRole('link', { name: /gethamster/ }).count(), 0, 'newRepositoryAccounts scoped to active installation.');
    // Share with app triggers 1-click connectGitHub popup directly without stacking another band.
    await log.getByRole('button', { name: 'Don’t see it? Share with app', exact: true }).click();
    await page.waitForFunction(() => window.__popupUrls.length === 1);
    assert.equal((await page.evaluate(() => window.__popupUrls))[0], `${github.installUrl}?state=flow-1`, 'Share with app opens 1-click connectUrl directly.');
    // Clicking the Create link (preventing navigation) and returning focus auto-opens the picker with fresh repo selected.
    await newRepoLink.evaluate(a => { a.addEventListener('click', e => e.preventDefault(), { once: true }); });
    await newRepoLink.click();
    assert.equal(await log.getByRole('checkbox', { name: 'noodler' }).count(), 0, 'picker is still closed before focus return.');
    freshGithub = { ...currentGithub, repositories: [...currentGithub.repositories, { installationId: 1, id: 13, fullName: 'chowed/billing-api', defaultBranch: 'main' }] };
    // Coming back from the new tab fires both events; the second reload must not drop the fresh read.
    await page.evaluate(() => { window.dispatchEvent(new Event('focus')); document.dispatchEvent(new Event('visibilitychange')); });
    await log.getByRole('checkbox', { name: 'noodler' }).waitFor();
    // The repository just created on GitHub is listed on return, past the server's cache.
    await log.getByRole('checkbox', { name: 'billing-api' }).waitFor();
    freshGithub = null;
    assert.deepEqual(errors, []);
    await page.close();
  }

  // Scenario 13: + Add repos in picker footer opens 1-click connectUrl, forces a fresh (?refresh=1) reload
  // on return/focus so newly shared repos appear immediately, and does not falsely trigger "Installed the app? Finish connecting".
  {
    currentGithub = {
      ...github,
      installations: [
        { id: 1, account: 'chowed', accountType: 'User', organizationId: 'org', connected: true, newRepositoryUrl: 'https://github.com/new' },
      ],
      repositories: [
        { installationId: 1, id: 11, fullName: 'chowed/noodler', defaultBranch: 'main' },
        { installationId: 1, id: 13, fullName: 'chowed/existing-second', defaultBranch: 'main' },
      ],
      projectRepositories: [
        { projectId: 'project', installationId: 1, id: 11, fullName: 'chowed/noodler', defaultBranch: 'main', baseBranch: 'main' },
      ],
    };
    freshGithub = null;
    scenario = {
      name: '+ Add repos fresh reload without false unfinished fallback',
      hint: false,
      turn: [
        ...opening,
        [50, { type: 'action.result', meta: { id: 'p13-a' }, data: at({ result: { toolName: 'source_repositories_list', output: { projectId: 'project', provider: 'github', sourceReady: true, card: { kind: 'github', projectId: 'project', openPicker: true } } } }) }],
        [50, { type: 'message.completed', meta: { id: 'p13-m' }, data: at({ message: 'Share more repos below.' }) }],
        [0, { type: 'turn.completed', meta: { id: 'p13-done' }, data: at({}) }],
      ],
    };
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.addInitScript(() => {
      window.__popupUrls = [];
      window.open = () => ({
        location: { set href(v) { window.__popupUrls.push(v); }, get href() { return window.__popupUrls.at(-1) ?? ''; } },
        opener: window,
        close() {},
      });
    });
    await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill('add another repo');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    const log = page.getByRole('log', { name: 'Conversation', exact: true });
    // Single-owner picker keeps fullName when not grouped.
    await log.getByRole('checkbox', { name: 'chowed/noodler' }).waitFor();
    await log.getByRole('button', { name: '+ Add repos', exact: true }).click();
    await page.waitForFunction(() => window.__popupUrls.length === 1);
    assert.equal((await page.evaluate(() => window.__popupUrls))[0], `${github.installUrl}?state=flow-1`);
    // Adding a repo on GitHub (only visible when ?refresh=1 bypasses the server cache) shows up immediately on focus,
    // and existing installation does not falsely trigger "Installed the app? Finish connecting".
    freshGithub = {
      ...currentGithub,
      repositories: [
        ...currentGithub.repositories,
        { installationId: 1, id: 12, fullName: 'chowed/brand-new', defaultBranch: 'main' },
      ],
    };
    const firstFresh = page.waitForRequest(req => req.url().includes('/projects/project/github') && new URL(req.url()).searchParams.get('refresh') === '1');
    await page.evaluate(() => window.dispatchEvent(new Event('focus')));
    await firstFresh;
    await log.getByRole('checkbox', { name: 'chowed/brand-new' }).waitFor();
    const finishBtn = log.getByRole('button', { name: 'Installed the app? Finish connecting', exact: true });
    assert.equal(await finishBtn.count(), 0, 'existing installation does not falsely trigger unfinished fallback.');
    await log.getByRole('button', { name: 'Reconnect', exact: true }).waitFor();
    // Clicking + Add repos again and returning with no new repo still must not show "Installed the app? Finish connecting",
    // and a subsequent focus without reopening must not keep spamming ?refresh=1.
    await log.getByRole('button', { name: '+ Add repos', exact: true }).click();
    await page.waitForFunction(() => window.__popupUrls.length === 2);
    const secondFresh = page.waitForRequest(req => req.url().includes('/projects/project/github') && new URL(req.url()).searchParams.get('refresh') === '1');
    await page.evaluate(() => window.dispatchEvent(new Event('focus')));
    await secondFresh;
    assert.equal(await finishBtn.count(), 0);
    const nonFreshFocus = page.waitForRequest(req => req.url().includes('/projects/project/github') && new URL(req.url()).searchParams.get('refresh') !== '1');
    await page.evaluate(() => window.dispatchEvent(new Event('focus')));
    await nonFreshFocus;
    // Reconnect in footer also forces a fresh (?refresh=1) fetch on return.
    await log.getByRole('button', { name: 'Reconnect', exact: true }).click();
    await page.waitForFunction(() => window.__popupUrls.length === 3);
    assert.equal((await page.evaluate(() => window.__popupUrls))[2], 'https://github.example.test/oauth/connect?state=flow-1');
    const reconnectFresh = page.waitForRequest(req => req.url().includes('/projects/project/github') && new URL(req.url()).searchParams.get('refresh') === '1');
    await page.evaluate(() => {
      const ch = new BroadcastChannel('studio-authorization');
      ch.postMessage('done');
      ch.close();
    });
    await reconnectFresh;
    freshGithub = null;
    assert.deepEqual(errors, []);
    await page.close();
  }

  // Scenario 14: Non-admin member with relinkToMint or relinkToList sees Reconnect button (not Connected).
  for (const flag of ['relinkToMint', 'relinkToList']) {
    linkAccountCalls = 0;
    memberAccount = {
      configured: true,
      account: { login: 'teammate-dev', linkedAt: '2026-10-01T00:00:00Z', [flag]: true },
    };
    scenario = {
      name: `non-admin member ${flag}`,
      hint: false,
      turn: [
        ...opening,
        [50, { type: 'action.result', meta: { id: `p14-${flag}-a` }, data: at({ result: { toolName: 'source_readiness', output: { projectId: 'project', provider: 'github', sourceReady: false, card: { kind: 'github', projectId: 'project' } } } }) }],
        [50, { type: 'message.completed', meta: { id: `p14-${flag}-m` }, data: at({ message: 'Check your GitHub account below.' }) }],
        [0, { type: 'turn.completed', meta: { id: `p14-${flag}-done` }, data: at({}) }],
      ],
    };
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.addInitScript(() => {
      window.open = () => ({ location: { href: '' }, opener: window, close() {} });
    });
    await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill('connect github');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    const log = page.getByRole('log', { name: 'Conversation', exact: true });
    await log.getByText('GitHub account teammate-dev', { exact: true }).waitFor();
    assert.equal(await log.getByText('Connected', { exact: true }).count(), 0, `${flag}: does not show green Connected.`);
    const reconnectBtn = log.getByRole('button', { name: 'Reconnect', exact: true });
    await reconnectBtn.waitFor();
    await reconnectBtn.click();
    await page.waitForTimeout(100);
    assert.equal(linkAccountCalls, 1, `${flag}: Reconnect calls linkAccount.`);
    assert.deepEqual(errors, []);
    await page.close();
  }
  memberAccount = null;

  // Scenario 15: repositoriesUnavailable renders a working Try again button next to the warning,
  // and keeps Change / the repository picker available when choices.length > 0.
  {
    githubReads = 0;
    currentGithub = {
      ...github,
      installations: [
        { id: 1, account: 'chowed', accountType: 'User', organizationId: 'org', connected: true, newRepositoryUrl: 'https://github.com/new' },
        { id: 2, account: 'gethamster', accountType: 'Organization', organizationId: 'org', connected: true, newRepositoryUrl: 'https://github.com/organizations/gethamster/repositories/new' },
      ],
      repositories: [
        { installationId: 1, id: 11, fullName: 'chowed/noodler', defaultBranch: 'main' },
        { installationId: 1, id: 12, fullName: 'chowed/second', defaultBranch: 'main' },
      ],
      repositoriesUnavailable: true,
      projectRepositories: [
        { projectId: 'project', installationId: 1, id: 11, fullName: 'chowed/noodler', defaultBranch: 'main', baseBranch: 'main' },
      ],
    };
    scenario = {
      name: 'repositoriesUnavailable retry and Change available',
      hint: false,
      turn: [
        ...opening,
        [50, { type: 'action.result', meta: { id: 'p15-a' }, data: at({ result: { toolName: 'source_readiness', output: { projectId: 'project', provider: 'github', sourceReady: true, card: { kind: 'github', projectId: 'project' } } } }) }],
        [50, { type: 'message.completed', meta: { id: 'p15-m' }, data: at({ message: 'Check your repositories below.' }) }],
        [0, { type: 'turn.completed', meta: { id: 'p15-done' }, data: at({}) }],
      ],
    };
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill('check github');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    const log = page.getByRole('log', { name: 'Conversation', exact: true });
    await log.getByText('Some installations’ repositories couldn’t be loaded from GitHub.', { exact: true }).waitFor();
    const tryAgainBtn = log.getByRole('button', { name: 'Try again', exact: true });
    await tryAgainBtn.waitFor();
    // Change button remains available when choices.length > 0 even while repositoriesUnavailable is true.
    const changeBtn = log.getByRole('button', { name: 'Change', exact: true });
    await changeBtn.waitFor();
    await changeBtn.click();
    await log.getByRole('checkbox', { name: 'chowed/second' }).waitFor();
    await log.getByRole('button', { name: 'Cancel', exact: true }).click();
    // Clicking Try again calls refresh() and clears the warning once GitHub recovers.
    const readsBeforeRetry = githubReads;
    currentGithub = { ...currentGithub, repositoriesUnavailable: false };
    await tryAgainBtn.click();
    await page.waitForFunction(() => !document.body.textContent.includes('Some installations’ repositories couldn’t be loaded from GitHub.'));
    assert.ok(githubReads > readsBeforeRetry, 'Try again triggers a GitHub refresh.');
    assert.equal(await tryAgainBtn.count(), 0, 'Try again button disappears once repositoriesUnavailable clears.');
    assert.deepEqual(errors, []);
    await page.close();
  }

  // Scenario 16: 0-repo picker omits Cancel; >0-repo picker renders Cancel and collapses on click; non-admin sees admin note in Step 2.
  {
    // 16a: 0 repos selected — picker is forced open with Save only (no dead Cancel button).
    currentGithub = { ...github, projectRepositories: [] };
    scenario = {
      name: '0-repo picker hides Cancel',
      hint: false,
      turn: [
        ...opening,
        [50, { type: 'action.result', meta: { id: 'p16a-a' }, data: at({ result: { toolName: 'source_readiness', output: { projectId: 'project', provider: 'github', sourceReady: false, card: { kind: 'github', projectId: 'project' } } } }) }],
        [50, { type: 'message.completed', meta: { id: 'p16a-m' }, data: at({ message: 'Select a repository below.' }) }],
        [0, { type: 'turn.completed', meta: { id: 'p16a-done' }, data: at({}) }],
      ],
    };
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill('pick repo');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    const log = page.getByRole('log', { name: 'Conversation', exact: true });
    await log.getByRole('button', { name: 'Save', exact: true }).waitFor();
    assert.equal(await log.getByRole('button', { name: 'Cancel', exact: true }).count(), 0, 'Cancel button is hidden when 0 repositories are selected.');
    assert.deepEqual(errors, []);
    await page.close();
  }
  {
    // 16b: >0 repos selected — clicking Change shows Cancel and clicking Cancel collapses the picker cleanly.
    currentGithub = {
      ...github,
      projectRepositories: [{ projectId: 'project', installationId: 1, id: 11, fullName: 'chowed/noodler', defaultBranch: 'main', baseBranch: 'main' }],
    };
    scenario = {
      name: '>0-repo picker keeps Cancel and collapses',
      hint: false,
      turn: [
        ...opening,
        [50, { type: 'action.result', meta: { id: 'p16b-a' }, data: at({ result: { toolName: 'source_readiness', output: { projectId: 'project', provider: 'github', sourceReady: true, card: { kind: 'github', projectId: 'project' } } } }) }],
        [50, { type: 'message.completed', meta: { id: 'p16b-m' }, data: at({ message: 'GitHub is connected.' }) }],
        [0, { type: 'turn.completed', meta: { id: 'p16b-done' }, data: at({}) }],
      ],
    };
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill('change repos');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    const log = page.getByRole('log', { name: 'Conversation', exact: true });
    await log.getByRole('button', { name: 'Change', exact: true }).click();
    const cancelBtn = log.getByRole('button', { name: 'Cancel', exact: true });
    await cancelBtn.waitFor();
    await cancelBtn.click();
    await log.getByRole('button', { name: 'Change', exact: true }).waitFor();
    assert.equal(await log.getByRole('button', { name: 'Save', exact: true }).count(), 0, 'Picker collapses cleanly on Cancel when >0 repositories are selected.');
    assert.deepEqual(errors, []);
    await page.close();
  }
  {
    // 16c: Non-admin sees admin-only message in Step 2 instead of Connect GitHub button.
    canManageOrg = false;
    currentGithub = { ...github, installations: [], repositories: [], projectRepositories: [] };
    scenario = {
      name: 'non-admin Step 2 message',
      hint: false,
      turn: [
        ...opening,
        [50, { type: 'action.result', meta: { id: 'p16c-a' }, data: at({ result: { toolName: 'source_readiness', output: { projectId: 'project', provider: 'github', sourceReady: false, card: { kind: 'github', projectId: 'project' } } } }) }],
        [50, { type: 'message.completed', meta: { id: 'p16c-m' }, data: at({ message: 'Install GitHub below.' }) }],
        [0, { type: 'turn.completed', meta: { id: 'p16c-done' }, data: at({}) }],
      ],
    };
    const page = await browser.newPage();
    try {
      page.setDefaultTimeout(10000);
      const errors = [];
      page.on('pageerror', error => errors.push(error.message));
      await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
      await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill('connect github');
      await page.getByRole('button', { name: 'Send message', exact: true }).click();
      const log = page.getByRole('log', { name: 'Conversation', exact: true });
      await log.getByText('An organization admin connects GitHub installations.', { exact: true }).waitFor();
      assert.equal(await log.getByRole('button', { name: 'Connect GitHub', exact: true }).count(), 0, 'Non-admin does not see Connect GitHub button.');
      assert.deepEqual(errors, []);
    } finally {
      await page.close();
      canManageOrg = true;
    }
  }
  {
    // 17: Named newRepository alongside openPicker (including when followed by source_repositories_list in the same turn)
    // preserves ?name=chief-qa-demo on the GitHub new-repository link.
    currentGithub = {
      ...github,
      installations: [
        { id: 1, account: 'chowed', accountType: 'User', organizationId: 'org', connected: true, newRepositoryUrl: 'https://github.com/new' },
      ],
      repositories: [
        { installationId: 1, id: 11, fullName: 'chowed/noodler', defaultBranch: 'main' },
      ],
      projectRepositories: [],
    };
    scenario = {
      name: 'named newRepository preserves name= alongside open picker',
      hint: false,
      turn: [
        ...opening,
        [50, { type: 'action.result', meta: { id: 'p17-a1' }, data: at({ result: { toolName: 'source_repositories_new', output: { projectId: 'project', provider: 'github', sourceReady: false, card: { kind: 'github', projectId: 'project', newRepository: { name: 'chief-qa-demo' } } } } }) }],
        [50, { type: 'action.result', meta: { id: 'p17-a2' }, data: at({ result: { toolName: 'source_repositories_list', output: { projectId: 'project', provider: 'github', sourceReady: false, card: { kind: 'github', projectId: 'project', openPicker: true } } } }) }],
        [50, { type: 'message.completed', meta: { id: 'p17-m' }, data: at({ message: 'Create chief-qa-demo below.' }) }],
        [0, { type: 'turn.completed', meta: { id: 'p17-done' }, data: at({}) }],
      ],
    };
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(`${server.resolvedUrls.local[0]}tests/chief-inline-card-stays.html`);
    await page.getByRole('textbox', { name: 'Message Chief', exact: true }).fill('create chief-qa-demo');
    await page.getByRole('button', { name: 'Send message', exact: true }).click();
    const log = page.getByRole('log', { name: 'Conversation', exact: true });
    await log.getByRole('checkbox', { name: 'noodler' }).waitFor();
    const createLink = log.getByRole('link', { name: /Create chief-qa-demo on chowed/ });
    await createLink.waitFor();
    assert.equal(await createLink.getAttribute('href'), 'https://github.com/new?name=chief-qa-demo', 'New repository link preserves name=chief-qa-demo while picker is open.');
    assert.deepEqual(errors, []);
    await page.close();
  }

  console.log('the GitHub card stays one mounted card, auto-surfaces Share more repositories when needed, supports openPicker, post-save handoff, retry on unavailable, safe installUrl, one-action Connect GitHub flow, OAuth error broadcast, picker search/grouping/replace warning, 0-repo Cancel omission, offerNew scoping/share/focus-return, same-account repo growth, member relink, and repositoriesUnavailable retry with Change');
} finally {
  await browser.close();
  for (const socket of sockets) socket.destroy();
  await server.close();
}
