// The real App's thread page tells the thread's story: its messages with what happened around
// them, by time. Four threads: Chief-started with a delivery sandbox and several changes (as on
// Foundry, 22 November 2026), knowledge only, an outside change raised from a person's branch,
// and a fresh thread with nothing yet. Screenshots of each, light and dark, with
// `--evidence-dir=<dir>`.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceThemes, threadId, threadSnapshot } from './thread-activity-fixture.mjs';

const fixture = await createActivityFixture({ chief: true });
let browser;
const errors = [];
let version = 0;
let eventIndex = 0;
const members = [{ id: 'owner', name: 'Jeremiah Harvey', role: 'owner' }, { id: 'max', name: 'Max Tuzzolino', role: 'member' }];
const opening = { id: 'opening', authorId: 'owner', author: 'Jeremiah Harvey', text: 'Bind gethamster/oss-system checkout for the prepared hosted feedback receiver correction (checkout only)', at: '2026-11-21T00:17:00.000Z' };
const thread = (options, fields = {}) => ({ ...threadSnapshot({ version: ++version, ...options }), title: 'Hosted feedback receiver correction', members, messages: [opening], ...fields });
const event = (type, data) => ({ type, meta: { id: `origin-event-${++eventIndex}` }, data });
const progress = 'gethamster/oss-system (repository ID b7aee483-5fff-4c8d-a441-552a65b39a80) is checked out on Delivery thread 8969c4dc-6277-44c4-8856-cf45e1119ec2 on branch threads/8969c4dc-6277-44c4-8856-cf45e1119ec2. Base branch main resolves to 68d0e372313a2ae5f3021a73a6cb3b3e3d951ef2, which is the commit the prepared correction sits on. The worktree is clean against it. No code, commit, test, build, configuration change or Source submission was made, and no prepared commit was applied.';
const change = (id, branch, subject, minutes) => ({
  id, repository: 'gethamster/oss-system', state: 'merged', sourceBranch: branch, raisedBy: 'Jeremiah Harvey', approvedBy: 'Max Tuzzolino',
  raisedAt: `2026-11-21T01:${String(minutes).padStart(2, '0')}:00.000Z`, approvedAt: `2026-11-21T02:${String(minutes).padStart(2, '0')}:00.000Z`, subject,
});

try {
  browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
  const page = await (await browser.newContext({ viewport: { width: 1440, height: 1000 } })).newPage();
  page.setDefaultTimeout(10000);
  page.on('pageerror', error => errors.push(error.message));
  const detail = page.locator('.detail-pane');
  const conversation = detail.getByRole('region', { name: 'Conversation' });
  const lines = conversation.locator('.timeline-event');
  /** Opens the thread fresh on `snapshot` and waits for `text`, its opening message by default. */
  async function open(snapshot, text = opening.text) {
    fixture.setList(null);
    fixture.set(snapshot);
    await page.goto('about:blank');
    await page.goto(`${fixture.base}#thread=${threadId}`);
    await detail.getByRole('region', { name: /^(Artifacts|Changes)$/ }).first().waitFor();
    const timelineTab = detail.locator('[data-thread-view-tab="timeline"]');
    if (await timelineTab.isVisible()) {
      await timelineTab.click();
    }
    await detail.getByText(text).first().waitFor();
  }
  /** Each line's sentence, without its time. */
  const texts = () => lines.locator('.timeline-event-line').evaluateAll(nodes => nodes.map(node => {
    const copy = node.cloneNode(true);
    copy.querySelector('time')?.remove();
    return copy.textContent.replace(/\s+/g, ' ').trim();
  }));
  const capture = async (state, fullPage = true) => {
    const close = page.getByRole('button', { name: 'Close page', exact: true });
    const wasOpen = await close.isVisible();
    if (wasOpen) await close.click();
    await evidenceThemes(page, `thread-timeline-${state}`, { fullPage });
    if (wasOpen) await page.getByRole('button', { name: 'Open work panel', exact: true }).click();
  };
  /** No sideways scroll at phone width, then back to the desktop width. */
  async function narrow(state) {
    await page.setViewportSize({ width: 390, height: 844 });
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true, `${state}: no sideways scroll at phone width`);
    await capture(`${state}-narrow`);
    await page.setViewportSize({ width: 1440, height: 1000 });
  }

  // Chief-started with a delivery sandbox and four merged changes.
  {
    fixture.setChief([
      event('session.started', { sessionId: 'origin-session' }),
      event('turn.started', { turnId: 'origin-turn' }),
      event('message.received', { turnId: 'origin-turn', message: 'Can we land the hosted feedback receiver correction?' }),
      event('message.completed', { turnId: 'origin-turn', stepIndex: 0, message: 'Yes. I opened a thread for it and bound the checkout.' }),
      event('turn.completed', { turnId: 'origin-turn' }),
    ]);
    const base = threadSnapshot({ kind: 'terminal', reason: 'completed', state: 'completed', stage: 'Execution complete', progress, workspace: { phase: 'suspended', generation: 1, observedAt: '2026-11-21T00:45:00.000Z' } }).teamWork;
    await open(thread({ kind: 'terminal', reason: 'completed', state: 'completed', stage: 'Execution complete', progress }, {
      origin: { conversationId: 'activity-chief', at: '2026-11-21T00:16:00.000Z', by: 'Jeremiah Harvey' },
      localSessions: [{ memberId: 'max', name: 'Max Tuzzolino', repository: 'gethamster/oss-system', branch: 'maxtuzz/receiver', at: '2026-11-21T03:00:00.000Z' }],
      teamWork: {
        ...base, progress, state: 'completed', updatedAt: '2026-11-21T00:40:00.000Z',
        workspace: { phase: 'suspended', generation: 1, observedAt: '2026-11-21T00:45:00.000Z' },
        startImages: [{ sandboxId: 'sb-1', source: 'thread-image', reason: 'standard-image', dependencyPreparation: { status: 'installing_normally' }, at: '2026-11-21T00:18:00.000Z' }],
        results: [{ fileId: 'r1', at: '2026-11-21T00:40:00.000Z', validationRuns: [], delivered: { title: 'Bind oss-system checkout at main for the feedback receiver correction', details: null, repositories: [{ name: 'gethamster/oss-system', branch: 'threads/8969c4dc-6277-44c4-8856-cf45e1119ec2', commit: '68d0e372313a2ae5f3021a73a6cb3b3e3d951ef2', pullRequest: null }] } }],
        questions: [{ id: 'q1', question: 'Push the thread branch so Delivery can complete?', respondentId: 'owner', answer: 'Yes, push it.', answeredBy: 'owner', answeredAt: '2026-11-21T00:30:00.000Z' }],
        sourceChanges: [
          change('submission:1', 'feat/hosted-feedback-receiver-trusts-the-manager-identity', 'The hosted feedback receiver trusts the manager identity', 1),
          change('submission:2', 'feat/instance-sends-product-reports', 'An instance sends its product reports', 2),
          change('submission:3', 'feat/relayed-reports-reach-discovery', null, 3),
          change('submission:4', 'fix/receiver-treats-omitted-about-as-tool', 'The receiver treats an omitted about as tool', 4),
        ],
      },
    }));
    // No row of "Open change in …" links: the artifacts list names each change.
    assert.equal(await detail.getByText(/^Open change in/).count(), 0, 'No change chips in the header');
    // A fold's summary ends in its time span, in the reader's time zone.
    const story = (await texts()).map(line => line.replace(/ · \w{3} \d+, .*$/, ''));
    assert.deepEqual(story, [
      "Started from Jeremiah Harvey's conversation with Chief",
      'Delivery sandbox started',
      'The delivery sandbox asked a question',
      'Delivery finished: Bind oss-system checkout at main for the feedback receiver correction',
      // One line per change at its latest move; a run of four or more system lines folds into one summary.
      'Max Tuzzolino: 4 changes merged, 1 join, 1 sandbox update',
      'Delivery sandbox paused',
      'Max Tuzzolino merged · The hosted feedback receiver trusts the manager identity',
      'Max Tuzzolino merged · An instance sends its product reports',
      'Max Tuzzolino merged · Relayed reports reach discovery',
      'Max Tuzzolino merged · The receiver treats an omitted about as tool',
      'Max Tuzzolino joined from a local session on gethamster/oss-system maxtuzz/receiver',
    ]);
    // The opening message sits after the conversation that led to it and before the sandbox started.
    const order = await conversation.locator('.timeline-event, .chat-message').evaluateAll(nodes => nodes.slice(0, 3).map(node => node.className.split(' ')[0]));
    assert.deepEqual(order, ['timeline-event', 'chat-message', 'timeline-event']);
    // The conversation with Chief opens in place.
    await conversation.getByText('Show the conversation').click();
    await conversation.getByText('Can we land the hosted feedback receiver correction?').waitFor();
    await conversation.getByText('Yes. I opened a thread for it and bound the checkout.').waitFor();
    // The question and its answer.
    await conversation.getByText('Push the thread branch so Delivery can complete?').waitFor();
    await conversation.getByText('Yes, push it.').waitFor();
    // Each change is named by its own words; the repository and branch are its detail.
    const artifacts = detail.getByRole('region', { name: 'Artifacts' });
    const row = detail.getByRole('region', { name: 'Changes' }).getByRole('listitem').filter({ hasText: 'An instance sends its product reports' });
    await row.getByText('gethamster/oss-system · Raised by Jeremiah Harvey from feat/instance-sends-product-reports · Merged by Max Tuzzolino', { exact: true }).waitFor();
    // The delivery sandbox: a short status and a plain summary; ids only behind Details.
    const sandbox = artifacts.getByRole('listitem').filter({ has: page.getByText('Delivery sandbox', { exact: true }) });
    await sandbox.getByText('Finished · paused, draft saved', { exact: true }).waitFor();
    await sandbox.getByText('Bind oss-system checkout at main for the feedback receiver correction', { exact: true }).waitFor();
    assert.equal(await sandbox.getByText(/b7aee483-5fff/).isVisible(), false, 'Ids stay closed behind Details');
    await sandbox.getByText('Details', { exact: true }).click();
    await sandbox.getByText(/repository ID b7aee483-5fff-4c8d-a441-552a65b39a80/).waitFor();
    // Ended work has no bar above the composer: the timeline says how it ended. The composer stays.
    assert.equal(await page.locator('[data-thread-activity="conversation"]').count(), 0, 'No status bar for ended work');
    await page.getByRole('combobox', { name: 'Comment on the thread' }).waitFor();
    await capture('delivery');
    await narrow('delivery');
    console.log('PASS delivery: the Chief conversation, sandbox start, question, finish, pause, changes and a local session read in time order among the messages.');
  }

  // Knowledge only: a thread whose artifact is a document.
  {
    await open(thread({ delegated: false, stage: 'Idea', state: null }, {
      origin: { conversationId: null, at: '2026-11-21T00:16:00.000Z', by: 'Jeremiah Harvey' },
      records: { artifacts: [{ id: 'artifact-1', documentId: 'artifact-1', fileId: 'file-1', threadId, kind: 'decision', title: 'Hosted feedback trusts the manager identity', path: 'decisions/feedback-identity.md', status: 'draft', reviews: [], pinned: false, revision: 0, version: 1, knowledgeRevision: 'rev-1', sequence: 1, body: 'The receiver trusts the manager identity.', content: '---\ntype: decision\ntitle: Hosted feedback trusts the manager identity\nsupabuild:\n  status: proposed\n---\n\nThe receiver trusts the manager identity.\n', permissions: { read: true }, at: '2026-11-21T00:20:00.000Z', attachedBy: 'Jeremiah Harvey', messages: [], producer: 'Studio', versions: [], reviewEvents: [], conversationId: null }], prototypes: [], releases: [], approvals: [] },
    }));
    assert.deepEqual(await texts(), [
      "Started from Jeremiah Harvey's conversation with Chief",
      'Jeremiah Harvey proposed a decision · Hosted feedback trusts the manager identity',
    ]);
    // A reader who cannot read the Chief conversation gets no way to open it.
    assert.equal(await conversation.getByText('Show the conversation').count(), 0);
    await capture('knowledge');
    console.log('PASS knowledge only: the start and who proposed the decision; no conversation link without access.');
  }

  // An outside change raised from a person's branch, held because its base moved.
  {
    await open(thread({ delegated: false, stage: 'Idea', state: null }, {
      teamWork: { ...threadSnapshot({ delegated: false }).teamWork, sourceChanges: [{ id: 'submission:9', repository: 'system-0123456789abcdef0123456789abcdef/shop', state: 'held', sourceBranch: 'grace/retry-payments', raisedBy: 'Grace Hopper', raisedAt: '2026-11-21T00:30:00.000Z', updatedAt: '2026-11-21T00:50:00.000Z' }] },
      localSessions: [{ memberId: 'grace', name: 'Grace Hopper', repository: 'system-0123456789abcdef0123456789abcdef/shop', branch: 'grace/retry-payments', at: '2026-11-21T00:25:00.000Z' }],
    }));
    // One line for the change at its latest move; the join rides on it as its detail.
    assert.deepEqual(await texts(), [
      'Grace Hopper · Retry payments · Awaiting review · conflicts with its base',
    ]);
    await conversation.getByText('Joined from a local session on shop grace/retry-payments', { exact: true }).waitFor();
    await capture('outside-change');
    await narrow('outside-change');
    console.log('PASS outside change: the session joining, the change raised and held.');
  }

  // A fresh thread: its opening message alone, and the empty list's one action.
  {
    await open(thread({ delegated: false, stage: 'Idea', state: null }));
    assert.equal(await lines.count(), 0, 'Nothing happened yet');
    await detail.getByText('Nothing produced yet.', { exact: true }).waitFor();
    await capture('fresh');
    console.log('PASS fresh: no timeline lines, the empty artifacts list.');
  }

  // The media thread on Foundry, 23 November 2026: Chief's opening line only restated the title,
  // the decision was put on the thread after it was accepted, and one change waits for a merge.
  {
    const title = 'Media on threads, changes and releases';
    const content = `---\ntype: decision\ntitle: Media is one stored item\nsupabuild:\n  status: accepted\n---\n\nMedia is one stored item.\n`;
    await open(thread({ delegated: false, stage: 'Review the change', state: null }, {
      title,
      messages: [{ ...opening, text: title, operationId: 'delegate-thread:media' }],
      origin: { conversationId: null, at: '2026-11-22T22:48:00.000Z', by: 'Max Tuzzolino' },
      records: { artifacts: [{ id: 'media', documentId: 'media', fileId: 'media', threadId, kind: 'decision', title: 'Media is one stored item', path: 'decisions/media.md', status: 'draft', reviews: [], pinned: false, revision: 0, version: 1, knowledgeRevision: 'rev-1', sequence: 1, body: 'Media is one stored item.', content, permissions: { read: true }, at: '2026-11-23T00:22:31.000Z', attachedAt: '2026-11-23T00:22:31.000Z', attachedBy: 'Max Tuzzolino', publishedAt: '2026-11-22T22:59:00.000Z', publishedBy: 'Max Tuzzolino', acceptedAt: '2026-11-23T00:00:12.000Z', acceptedBy: 'Max Tuzzolino', messages: [], producer: 'Studio', versions: [], reviewEvents: [], conversationId: null }], prototypes: [], releases: [], approvals: [] },
      teamWork: { ...threadSnapshot({ delegated: false }).teamWork, sourceChanges: [{ id: 'submission:media', repository: 'gethamster/oss-system', state: 'pending', sourceBranch: 'maxtuzz/media-1-store', raisedBy: 'Max Tuzzolino', raisedAt: '2026-11-23T00:53:23.000Z', subject: 'Media store and model' }] },
      // A screenshot shared after the decision was accepted and one after the change was raised.
      media: [
        { id: '00000000-0000-4000-8000-0000000000a1', attachmentId: 'm1', kind: 'image', mediaType: 'image/png', caption: 'The store schema', source: 'upload', byId: 'owner', by: 'Max Tuzzolino', at: '2026-11-23T00:10:00.000Z' },
        { id: '00000000-0000-4000-8000-0000000000a2', attachmentId: 'm2', kind: 'image', mediaType: 'image/png', caption: 'The change review with evidence', source: 'upload', byId: 'owner', by: 'Max Tuzzolino', at: '2026-11-23T01:00:00.000Z' },
      ],
    }), title);
    // No bubble repeating the title: the page heading already says it.
    assert.equal(await conversation.locator('.chat-message').count(), 0, 'The opening line that restates the title is gone');
    assert.deepEqual(await texts(), [
      "Started from Max Tuzzolino's conversation with Chief",
      'Max Tuzzolino proposed a decision · Media is one stored item',
      'Max Tuzzolino accepted the decision · Media is one stored item',
      'Max Tuzzolino added the decision to this thread · Media is one stored item',
      'Max Tuzzolino · Media store and model · Awaiting review',
    ]);
    assert.equal(await lines.filter({ hasText: 'added the decision' }).getAttribute('data-quiet'), 'true');
    // Each screenshot sits at the time it was shared, among the lines around it, not after all of them.
    const story = await conversation.locator('.timeline-event, .media-card').evaluateAll(nodes => nodes.map(node =>
      {
      if (node.classList.contains('media-card')) return `media: ${node.querySelector('figcaption')?.textContent}`;
      const line = node.querySelector('.timeline-event-line').cloneNode(true);
      line.querySelector('time')?.remove();
      return line.textContent.replace(/\s+/g, ' ').trim().split(' · ')[0];
    }));
    assert.deepEqual(story, [
      "Started from Max Tuzzolino's conversation with Chief",
      'Max Tuzzolino proposed a decision',
      'Max Tuzzolino accepted the decision',
      'media: The store schema',
      'Max Tuzzolino added the decision to this thread',
      'Max Tuzzolino',
      'media: The change review with evidence',
    ]);
    // The change waiting for a merge has its own section, before Artifacts.
    const changes = detail.getByRole('region', { name: 'Changes' });
    await changes.getByRole('listitem').filter({ hasText: 'Media store and model' }).getByText('Awaiting approval', { exact: true }).waitFor();
    const order = await detail.locator('section[aria-label]').evaluateAll(sections => sections.map(section => section.getAttribute('aria-label')));
    assert.ok(order.indexOf('Changes') < order.indexOf('Artifacts'), `Changes, then Artifacts: ${order}`);
    assert.equal(await detail.getByRole('region', { name: 'Artifacts' }).getByRole('list', { name: 'Artifacts', exact: true }).getByText('Media store and model', { exact: true }).count(), 0, 'Artifacts hold no change');
    await capture('media');
    await narrow('media');
    console.log('PASS media: no title-only opening message, the decision dated by its own history, the change under Changes.');
  }

  assert.deepEqual(errors, []);
  console.log('thread timeline checks passed');
} finally {
  await browser?.close();
  await fixture.close();
}
