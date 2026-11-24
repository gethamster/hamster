// The real App's thread page is built around what the thread produced: the idea and its
// conversation, then its Changes, then its Artifacts (knowledge, delivery sandboxes), then who is
// involved. Four threads: nothing produced, one delivery sandbox with its change, knowledge only,
// and a change raised from a person's branch with a local session working on it.
// Screenshots of each, in light and dark, with `--evidence-dir=<dir>`.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceThemes, threadId, threadSnapshot } from './thread-activity-fixture.mjs';

const fixture = await createActivityFixture();
let browser;
const errors = [];
let version = 0;
const members = [{ id: 'owner', name: 'Owner', role: 'owner' }, { id: 'grace', name: 'Grace Hopper', role: 'member' }];
const idea = [{ id: 'idea', authorId: 'owner', author: 'Owner', text: 'Retry a failed checkout payment once before showing an error.', at: '2026-11-12T12:00:00.000Z' }];
/** A thread with the idea as its opening message and `fields` over the fixture's own. */
const thread = (options, fields = {}) => ({ ...threadSnapshot({ version: ++version, ...options }), members, messages: idea, ...fields });
const decision = status => `---\ntype: decision\ntitle: Retry checkout payments once\nsupabuild:\n  status: ${status}\n---\n\n# Retry checkout payments once\n\nA failed payment is retried once.\n`;
const artifact = { id: 'artifact-1', documentId: 'artifact-1', fileId: 'file-1', threadId, kind: 'decision', title: 'Retry checkout payments once', path: 'decisions/retry-checkout.md', status: 'draft', reviews: [], pinned: false, revision: 0, version: 1, knowledgeRevision: 'rev-1', sequence: 1, body: 'A failed payment is retried once.', content: decision('proposed'), permissions: { read: true }, at: '2026-11-12T12:01:00.000Z', messages: [], producer: 'Studio', versions: [], reviewEvents: [], conversationId: null };

try {
  browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
  const page = await (await browser.newContext({ viewport: { width: 1440, height: 1000 } })).newPage();
  page.setDefaultTimeout(10000);
  page.on('pageerror', error => errors.push(error.message));
  const detail = page.locator('.detail-pane');
  const artifacts = detail.getByRole('region', { name: 'Artifacts' });
  const changes = detail.getByRole('region', { name: 'Changes' });
  const involved = detail.getByRole('region', { name: 'People' });
  /** Opens the thread fresh on `snapshot` and waits for its idea. */
  async function open(snapshot) {
    fixture.setList(null);
    fixture.set(snapshot);
    await page.goto('about:blank');
    await page.goto(`${fixture.base}#thread=${threadId}`);
    await detail.getByText(idea[0].text).first().waitFor();
    await detail.getByRole('region', { name: /^(Artifacts|Changes)$/ }).first().waitFor();
  }
  /** The section headings in page order. */
  const order = () => detail.locator('section[aria-label]').evaluateAll(sections => sections.map(section => section.getAttribute('aria-label')));
  const capture = state => evidenceThemes(page, `thread-artifacts-${state}`, { fullPage: false });

  // Zero artifacts: the idea, the conversation, an empty list with its one action, then who is involved.
  {
    await open(thread({ delegated: false, stage: 'Idea', state: null }));
    await artifacts.getByText('Nothing produced yet.', { exact: true }).waitFor();
    assert.equal(await artifacts.getByRole('listitem').count(), 0, 'Nothing is listed');
    await involved.getByText('Owner', { exact: true }).waitFor();
    await involved.getByText('Thread owner', { exact: true }).waitFor();
    await involved.getByText('Grace Hopper', { exact: true }).waitFor();
    const sections = await order();
    assert.ok(sections.indexOf('Conversation') < sections.indexOf('Artifacts') && sections.indexOf('Artifacts') < sections.indexOf('People'),
      `The conversation, then the artifacts, then who is involved: ${sections}`);
    await capture('zero');
    // Delivery starts through Chief: the action asks for it in the composer and sends nothing.
    const sent = fixture.reads.commands;
    await artifacts.getByRole('button', { name: 'Start delivery' }).click();
    const composer = page.getByRole('combobox', { name: 'Message the thread' });
    await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Message the thread');
    assert.equal(await composer.inputValue(), 'Start delivery for this idea.');
    assert.equal(fixture.reads.commands, sent, 'Start delivery sends nothing by itself');
    await composer.fill('');
    console.log('PASS zero: the empty list offers Start delivery, which fills the composer; who is involved lists the members.');
  }

  // A document's own conversation: the panel shows the document, so the conversation does not repeat
  // its body; with the panel closed the body is the one copy and reads as Markdown, not as its source.
  {
    const body = '# Retry checkout payments once\n\n## Why\n\nA failed payment is retried once with `retryOnce`.\n';
    await open(thread({ delegated: false, stage: 'Idea', state: null }, {
      records: { artifacts: [{ ...artifact, body }], prototypes: [], releases: [], approvals: [] },
    }));
    await page.goto(`${fixture.base}#thread=${encodeURIComponent(`conversation:${JSON.stringify([threadId, 'artifact', 'decision'])}`)}`);
    const conversation = detail.getByRole('region', { name: 'Conversation' });
    await page.getByText('A failed payment is retried once.').first().waitFor();
    await capture('document-panel-open');
    assert.equal(await conversation.getByText('A failed payment is retried once with').count(), 0, 'The panel is the one copy of the body');
    await page.getByRole('button', { name: 'Close page' }).click();
    await conversation.getByRole('heading', { name: 'Why' }).waitFor();
    await capture('document-panel-closed');
    assert.equal(await conversation.locator('code', { hasText: 'retryOnce' }).count(), 1, 'Code spans render as code');
    assert.equal(await conversation.getByText('## Why').count(), 0, 'No Markdown source shows');
    assert.equal(await conversation.getByRole('heading', { name: 'Retry checkout payments once' }).count(), 0, 'The header carries the title; the body does not repeat it');
    console.log('PASS document: the panel shows the document alone; closed, the conversation renders its body as Markdown.');
  }

  // One delivery sandbox: its status and summary, its own change, and its question in the timeline.
  {
    await open(thread({ stage: 'Execution in progress', progress: 'Editing files', workspace: { phase: 'running', generation: 1 } }, {
      teamWork: {
        ...threadSnapshot({ workspace: { phase: 'running', generation: 1 } }).teamWork,
        sourceChanges: [{ id: 'submission:1', repository: 'system-0123456789abcdef0123456789abcdef/shop', state: 'pending', branch: `threads/${threadId}`, requestedBy: 'Owner' }],
        questions: [{ id: 'q-1', question: 'Which payment errors are worth a retry?', respondentId: 'grace', answer: null, answeredBy: null, answeredAt: null }],
      },
    }));
    const rows = artifacts.getByRole('listitem');
    assert.equal(await rows.count(), 1, 'The sandbox; its change is under Changes');
    assert.equal(await changes.getByRole('listitem').count(), 1, 'The change');
    const change = changes.getByRole('listitem').filter({ hasText: 'shop' });
    await change.getByText('Awaiting approval', { exact: true }).waitFor();
    await change.getByText('shop · From the delivery sandbox', { exact: true }).waitFor();
    assert.equal(await change.locator('a', { hasText: 'Review' }).getAttribute('href'), '#releases?project=project&change=submission%3A1');
    const sandbox = rows.filter({ has: page.getByText('Delivery sandbox', { exact: true }) });
    await sandbox.getByText('Working', { exact: true }).waitFor();
    await sandbox.getByText('Editing files', { exact: true }).waitFor();
    // The question is the thread's, in its timeline, not inside the sandbox's row.
    const question = detail.locator('.timeline-event[data-kind="question"]');
    await question.getByText('Which payment errors are worth a retry?').waitFor();
    await question.getByText('Waiting for Grace Hopper').waitFor();
    assert.equal(await sandbox.getByText('Which payment errors are worth a retry?').count(), 0, 'Questions show at the thread level');
    assert.equal(await artifacts.getByText('Nothing produced yet.').count(), 0);
    await capture('one-sandbox');
    console.log('PASS one sandbox: the change says it came from the delivery sandbox; the sandbox shows its status and summary; its question is in the timeline.');
  }

  // Knowledge only: its standing and a way to read it, with no sandbox and no change.
  {
    const proposal = { fileId: 'file-2', revision: 'rev-2', current: true, headRevision: 'rev-2', applicability: 'checkout', file: { id: 'file-2', path: 'notes/payment-errors.md', content: '---\ntype: note\ntitle: Payment errors worth a retry\nsupabuild:\n  status: proposed\n---\n\n# Payment errors worth a retry\n' } };
    await open(thread({ delegated: false, stage: 'Idea', state: null }, {
      records: { artifacts: [{ ...artifact, content: decision('accepted') }], prototypes: [], releases: [], approvals: [] },
      knowledgeProposals: [proposal],
    }));
    const rows = artifacts.getByRole('listitem');
    assert.equal(await rows.count(), 2);
    const accepted = rows.filter({ hasText: 'Retry checkout payments once' });
    await accepted.getByText('Accepted', { exact: true }).waitFor();
    const proposed = rows.filter({ hasText: 'Payment errors worth a retry' });
    await proposed.getByText('Proposed', { exact: true }).waitFor();
    assert.equal(await proposed.locator('a', { hasText: 'Open' }).getAttribute('href'), '#knowledge&project=project&doc=file-2&revision=rev-2');
    // A proposal keeps its decision on its row: Accept and Reject for its revision, and where it applies.
    const decisionGroup = proposed.getByRole('group', { name: 'Decide on payment-errors.md' });
    await decisionGroup.getByRole('button', { name: 'Accept', exact: true }).waitFor();
    await decisionGroup.getByRole('button', { name: 'Reject', exact: true }).waitFor();
    await decisionGroup.getByText('Applies to checkout', { exact: true }).waitFor();
    assert.equal(await artifacts.getByText('Delivery sandbox', { exact: true }).count(), 0, 'No delegated work, no sandbox');
    await capture('knowledge-only');
    // Open reads the document in the thread's work panel.
    await accepted.getByRole('button', { name: 'Open' }).click();
    await page.getByText('A failed payment is retried once.').first().waitFor();
    console.log('PASS knowledge only: each document shows its standing; Open reads it in the thread or on the Knowledge page.');
  }

  // An outside change: who raised it and from which branch, beside the local session working on it.
  {
    await open(thread({ delegated: false, stage: 'Idea', state: null }, {
      teamWork: { ...threadSnapshot({ delegated: false }).teamWork, sourceChanges: [{ id: 'submission:2', repository: 'system-0123456789abcdef0123456789abcdef/shop', state: 'held', branch: 'grace/retry-payments', requestedBy: 'Grace Hopper' }] },
      localSessions: [{ memberId: 'grace', name: 'Grace Hopper', repository: 'system-0123456789abcdef0123456789abcdef/shop', branch: 'grace/retry-payments' }],
    }));
    const change = changes.getByRole('listitem').filter({ hasText: 'Retry payments' });
    await change.getByText('Needs attention', { exact: true }).waitFor();
    await change.getByText('shop · Raised by Grace Hopper from grace/retry-payments', { exact: true }).waitFor();
    // With only a change, there is no Artifacts section to say nothing was produced.
    assert.equal(await artifacts.count(), 0, 'An outside change needs no sandbox, and no empty Artifacts');
    await involved.getByText('Participant · Working from a local session on shop grace/retry-payments', { exact: true }).waitFor();
    await capture('outside-change');
    // At phone width the rows wrap within the page: nothing scrolls sideways.
    await page.setViewportSize({ width: 390, height: 844 });
    await changes.scrollIntoViewIfNeeded();
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true, 'No sideways scroll at phone width');
    await capture('outside-change-narrow');
    console.log('PASS outside change: it names who raised it and from which branch; who is involved shows the local session.');
  }

  // One presentation: the side panel is the thread's work itself (Changes, Artifacts, Releases on their own card,
  // Media, Follows, People), and while it is open the timeline does not repeat it.
  {
    await open(thread({ delegated: false, stage: 'Idea', state: null }, {
      revision: 1,
      records: { artifacts: [{ ...artifact, content: decision('accepted') }], prototypes: [], approvals: [],
        releases: [{ id: 'release-1', threadId, title: 'Version 1', revision: 1, prototypeId: 'p-1', artifactIds: [], artifactVersions: null, at: '2026-11-12T13:00:00.000Z' }] },
      teamWork: { ...threadSnapshot({ delegated: false }).teamWork, sourceChanges: [{ id: 'submission:3', repository: 'system-0123456789abcdef0123456789abcdef/shop', state: 'merged', sourceBranch: 'grace/retry-payments', raisedBy: 'Grace Hopper', approvedBy: 'Owner', subject: 'feat(checkout): retry a failed payment once' }] },
      media: [{ id: '00000000-0000-4000-8000-000000000001', attachmentId: 'a-1', kind: 'image', mediaType: 'image/png', caption: 'Checkout retries once', source: 'upload', byId: 'grace', by: 'Grace Hopper', at: '2026-11-12T12:30:00.000Z' }],
      acceptedKnowledge: [{ id: 'g-1', fileId: 'guide-1', path: 'decisions/payments.md', revision: 'rev-9', type: 'decision', title: 'Payments retry at most once', status: 'accepted', appliesTo: ['checkout'] }],
    }));
    await changes.getByText('shop · Raised by Grace Hopper from grace/retry-payments · Merged by Owner', { exact: true }).waitFor();
    await page.getByRole('button', { name: 'Open work panel' }).click();
    const panel = page.locator('[data-panel-id="page"]');
    await panel.getByRole('region', { name: 'Releases' }).getByText('Version 1', { exact: true }).waitFor();
    for (const name of ['Changes', 'Artifacts', 'Media', 'Follows', 'People']) await panel.getByRole('region', { name }).waitFor();
    assert.equal(await detail.getByRole('region', { name: 'Changes' }).count(), 1, 'The open panel is the one copy of the work');
    await capture('side-panel');
    await panel.getByRole('button', { name: 'Open Checkout retries once' }).click();
    await page.getByRole('dialog', { name: 'Checkout retries once' }).waitFor();
    await page.keyboard.press('Escape');
    await page.setViewportSize({ width: 390, height: 844 });
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true, 'No sideways scroll at phone width');
    await capture('side-panel-narrow');
    await page.setViewportSize({ width: 1440, height: 1000 });
    await page.getByRole('button', { name: 'Close page' }).click();
    await detail.getByRole('region', { name: 'Changes' }).waitFor();
    // Under the timeline, which already shows its media where they were shared, the work leaves out Media and Follows.
    assert.equal(await detail.getByRole('region', { name: 'Media' }).count(), 0, 'The timeline shows its media once');
    assert.equal(await detail.getByRole('region', { name: 'Follows' }).count(), 0, 'Follows is the side panel\'s');
    console.log('PASS one presentation: the side panel shows the same work with releases apart, media and guidance; closed, the timeline shows it.');
  }

  assert.deepEqual(errors, []);
  console.log('thread artifacts checks passed');
} finally {
  await browser?.close();
  await fixture.close();
}
