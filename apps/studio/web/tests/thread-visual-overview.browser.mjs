// End-to-end browser verification for Thread Visual Overview v2 against the built `dist/` bundle.
// Covers Active + Heavy settled scenarios, Light & Dark themes, 1440px desktop & 390px narrow,
// cohesive "Where we're at" with latest visual aids, Before/Split/After comparator, ImageLightbox,
// inline expandable milestone artifacts, inline human Discussion comments, and milestone jump to Full timeline.
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { mkdir, readFile } from 'node:fs/promises';
import { extname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';

const ROOT = fileURLToPath(new URL('..', import.meta.url));
const DIST = join(ROOT, 'dist');
const EVIDENCE_DIR = (() => {
  const flag = process.argv.find(arg => arg.startsWith('--evidence-dir='))?.slice('--evidence-dir='.length);
  return flag ? resolve(flag) : null;
})();

const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.woff2': 'font/woff2',
  '.json': 'application/json; charset=utf-8',
};

const uuid = n => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const t = minutes => new Date(Date.parse('2026-12-15T10:00:00Z') + minutes * 60_000).toISOString();

const THREAD_ID = 'visual-overview-thread';
const PROTO_ID = uuid(1);
const BEFORE_ID = uuid(2);
const AFTER_ID = uuid(3);
const EVIDENCE_ID = uuid(4);
const REVIEW_SHOT_ID = uuid(5);

const svgImage = (title, accent, rows) => Buffer.from(`
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 400" width="640" height="400">
  <rect width="640" height="400" fill="#fafafa"/>
  <rect x="24" y="20" width="592" height="360" rx="12" fill="#ffffff" stroke="#e4e4e7" stroke-width="2"/>
  <rect x="44" y="42" width="210" height="14" rx="4" fill="#18181b" opacity="0.88"/>
  <rect x="476" y="38" width="120" height="22" rx="11" fill="${accent}" opacity="0.16"/>
  <text x="488" y="53" font-family="system-ui, sans-serif" font-size="12" font-weight="600" fill="${accent}">${title}</text>
  <line x1="24" y1="74" x2="616" y2="74" stroke="#e4e4e7" stroke-width="1"/>
  ${rows.map((w, i) => `<rect x="44" y="${96 + i * 38}" width="${w}" height="18" rx="6" fill="${i === 0 ? accent : '#71717a'}" opacity="${i === 0 ? '0.28' : '0.18'}"/>`).join('')}
</svg>
`);

const PROTO_HTML = Buffer.from(`<!doctype html>
<html lang="en"><head><meta charset="utf-8"><style>
body{margin:0;padding:18px;font-family:system-ui,-apple-system,sans-serif;background:#fafafa;color:#18181b}
.card{border:1px solid #e4e4e7;border-radius:10px;padding:14px;background:#fff}
.kicker{font-size:11px;font-weight:600;letter-spacing:.06em;text-transform:uppercase;color:#71717a}
h3{margin:6px 0 4px;font-size:15px}
p{margin:0;font-size:13px;color:#52525b}
</style></head><body>
<div class="card">
  <div class="kicker">Proposed UX Prototype</div>
  <h3>Visual-first Thread Overview</h3>
  <p>Inline context, status with latest visual proof, borderless Remaining/Done, and inline human Discussion.</p>
</div>
<script>window.parent.postMessage({ type: 'studio:html-media:height', height: 180 }, '*');</script>
</body></html>`);

const MEDIA_PAYLOADS = new Map([
  [PROTO_ID, { contentType: 'text/html; charset=utf-8', body: PROTO_HTML }],
  [BEFORE_ID, { contentType: 'image/svg+xml', body: svgImage('Before · Timeline', '#71717a', [440, 380, 490, 320, 410, 360]) }],
  [AFTER_ID, { contentType: 'image/svg+xml', body: svgImage('After · Overview', '#10b981', [520, 260, 260, 460, 340]) }],
  [EVIDENCE_ID, { contentType: 'text/html; charset=utf-8', body: Buffer.from('<html><body>evidence.html</body></html>') }],
  [REVIEW_SHOT_ID, { contentType: 'image/svg+xml', body: svgImage('Dark Theme Check', '#3b82f6', [320, 480, 390, 280]) }],
]);

function makeActiveThread() {
  return {
    id: THREAD_ID,
    orgId: 'org-1',
    projectId: 'proj-sys',
    project: 'System',
    version: 1,
    runId: null,
    title: 'Visual-first thread overview in Studio',
    summary: '',
    brief: 'Visual-first thread overview in Studio',
    executionBrief: 'Replace the chronological agent timeline as the default thread view with an inline visual summary so teammates see context, status, latest visuals, milestones, and discussion immediately.',
    phase: 'building',
    revision: 0,
    stage: 'Review',
    state: 'Needs you',
    pinned: false,
    viewerId: 'u-max',
    origin: { conversationId: 'chief-origin', at: t(0), by: 'Max Tuzzolino' },
    members: [
      { id: 'u-max', name: 'Max Tuzzolino', role: 'owner' },
      { id: 'u-jordan', name: 'Jordan Lee', role: 'member' },
    ],
    permissions: { comment: true, execute: true },
    messages: [
      { id: 'msg-open', authorId: 'u-max', author: 'Max Tuzzolino', text: 'Replace the chronological agent timeline as the default thread view with an inline visual summary so teammates see context, status, latest visuals, milestones, and discussion immediately.', at: t(1) },
      { id: 'msg-jordan', authorId: 'u-jordan', author: 'Jordan Lee', text: 'Keeping the composer pinned at the bottom makes steering work seamless.', at: t(12) },
    ],
    conversation: [
      {
        entryId: 'e-proto',
        kind: 'comment',
        at: t(5),
        by: { memberId: 'u-max', name: 'Max Tuzzolino' },
        body: `Sharing the interactive v2 layout prototype for review. [media:${PROTO_ID}]`,
        data: { milestone: 'proposed_ux', mediaIds: [PROTO_ID] },
      },
      {
        entryId: 'e-sandbox',
        kind: 'comment',
        at: t(15),
        by: { memberId: 'u-jordan', name: 'Jordan Lee' },
        body: 'Synced branch checkpoint #1 and ran typecheck.',
        data: { agent: 'delivery-sandbox' },
      },
      {
        entryId: 'e-review',
        kind: 'comment',
        at: t(25),
        by: { memberId: 'u-max', name: 'Max Tuzzolino' },
        about: { kind: 'change', id: 'chg-3', title: 'Wire inline visual overview & lightbox' },
        body: `Much nicer — verified dark theme contrast and narrow layout. [media:${REVIEW_SHOT_ID}]`,
        data: { mediaIds: [REVIEW_SHOT_ID] },
      },
    ],
    media: [
      { id: PROTO_ID, kind: 'html', mediaType: 'text/html', caption: 'Interactive prototype: Thread Visual Overview v2', by: 'Max Tuzzolino', byId: 'u-max', at: t(5) },
      { id: BEFORE_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'before', pair: 'pair-overview', caption: 'Thread Overview layout', by: 'Jordan Lee', byId: 'u-jordan', at: t(20), width: 640, height: 400 },
      { id: AFTER_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'after', pair: 'pair-overview', caption: 'Thread Overview layout', by: 'Jordan Lee', byId: 'u-jordan', at: t(21), width: 640, height: 400 },
      { id: EVIDENCE_ID, kind: 'html', mediaType: 'text/html', caption: 'evidence.html — verification report', by: 'Jordan Lee', byId: 'u-jordan', at: t(22) },
      { id: REVIEW_SHOT_ID, kind: 'image', mediaType: 'image/svg+xml', caption: 'Dark theme contrast check', by: 'Max Tuzzolino', byId: 'u-max', at: t(25), width: 640, height: 400 },
    ],
    teamWork: {
      state: 'completed',
      progress: 'Ready for review',
      updatedAt: t(25),
      attention: { stage: 'Review', state: 'Needs you', waitingFor: null },
      activity: { kind: 'none', reason: 'completed', execution: null, observedAt: t(25) },
      sourceChanges: [
        { id: 'chg-1', repository: 'gethamster/oss-system', state: 'merged', title: 'Add inline Context & Where we are at', raisedBy: 'Jordan Lee', approvedBy: 'Max Tuzzolino', raisedAt: t(6), approvedAt: t(10) },
        { id: 'chg-2', repository: 'gethamster/oss-system', state: 'merged', title: 'Move raw feed behind Full timeline tab', raisedBy: 'Jordan Lee', approvedBy: 'Max Tuzzolino', raisedAt: t(11), approvedAt: t(14) },
        { id: 'chg-4', repository: 'gethamster/oss-system', state: 'pending', title: 'Polish milestone change links', raisedBy: 'Jordan Lee', raisedAt: t(3), updatedAt: t(3) },
        { id: 'chg-3', repository: 'gethamster/oss-system', state: 'pending', title: 'Wire inline visual overview & lightbox', raisedBy: 'Jordan Lee', raisedAt: t(19), updatedAt: t(25) },
      ],
      questions: [
        { id: 'q-1', question: 'Auto-pin latest Before/After pair on UI changes?', respondentId: 'u-max', answer: null, answeredBy: null, answeredAt: null },
      ],
      deliveries: [],
      recovery: null,
      workspace: null,
      scopeBinding: null,
      startImages: [],
      previews: [],
      screenshots: [],
    },
    records: { artifacts: [], prototypes: [], releases: [], approvals: [] },
    discussions: [],
    knowledgeProposals: [],
    acceptedKnowledge: [],
    conversationId: null,
    closure: { canClose: true },
  };
}

function makeHeavySettledThread() {
  const base = makeActiveThread();
  const changes = Array.from({ length: 7 }, (_, i) => ({
    id: `chg-heavy-${i + 1}`,
    repository: 'gethamster/oss-system',
    state: 'merged',
    title: `Milestone delivery change #${i + 1}`,
    raisedBy: 'Jordan Lee',
    approvedBy: 'Max Tuzzolino',
    raisedAt: t(5 + i * 10),
    approvedAt: t(8 + i * 10),
  }));
  const extraComments = Array.from({ length: 8 }, (_, i) => ({
    entryId: `e-human-${i + 1}`,
    kind: 'comment',
    at: t(10 + i * 4),
    by: { memberId: i % 2 === 0 ? 'u-max' : 'u-jordan', name: i % 2 === 0 ? 'Max Tuzzolino' : 'Jordan Lee' },
    body: `Teammate discussion note #${i + 1} on settled layout.`,
  }));
  return {
    ...base,
    version: 10,
    title: 'Multi-change virtualized thread timeline & media strip',
    executionBrief: 'Eliminate scroll jank on long-running threads by keeping Overview compact and promoting only the latest verified visuals.',
    stage: 'Done',
    state: 'Done',
    messages: [
      { id: 'msg-heavy-open', authorId: 'u-max', author: 'Max Tuzzolino', text: 'Eliminate scroll jank on long-running threads by keeping Overview compact and promoting only the latest verified visuals.', at: t(1) },
    ],
    conversation: extraComments,
    media: [
      { id: BEFORE_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'before', pair: 'pair-heavy', caption: 'Heavy thread layout', by: 'Jordan Lee', byId: 'u-jordan', at: t(60), width: 640, height: 400 },
      { id: AFTER_ID, kind: 'image', mediaType: 'image/svg+xml', side: 'after', pair: 'pair-heavy', caption: 'Heavy thread layout', by: 'Jordan Lee', byId: 'u-jordan', at: t(61), width: 640, height: 400 },
      { id: EVIDENCE_ID, kind: 'html', mediaType: 'text/html', caption: 'evidence.html — heavy verification', by: 'Jordan Lee', byId: 'u-jordan', at: t(62) },
    ],
    teamWork: {
      ...base.teamWork,
      attention: { stage: 'Done', state: 'Done', waitingFor: null },
      sourceChanges: changes,
      questions: [],
    },
  };
}

let currentThread = makeActiveThread();
const recordedCommands = [];

const server = createServer(async (req, res) => {
  const url = new URL(req.url, 'http://127.0.0.1');
  const path = url.pathname;
  const json = (body, status = 200) => {
    res.statusCode = status;
    res.setHeader('Content-Type', 'application/json');
    res.end(JSON.stringify(body));
  };

  if (path === '/auth/session') {
    return json({
      user: { id: 'u-max', name: 'Max Tuzzolino' },
      csrfToken: 'fixture',
      organizations: [{ id: 'org-1', name: 'Hamster' }],
      projects: [{ id: 'proj-sys', orgId: 'org-1', name: 'System' }],
    });
  }
  if (path === '/api/v1/intelligence/presentation') return json({});
  if (path.endsWith('/outbound-connections')) return json({ requests: [] });
  if (path === '/api/v1/threads') {
    const { messages, members, permissions, knowledgeProposals, acceptedKnowledge, conversationId, ...summary } = currentThread;
    return json([{ ...summary, lastMessage: messages.at(-1) ?? null }]);
  }
  if (path === `/api/v1/threads/${THREAD_ID}`) return json(currentThread);
  if (path === `/api/v1/threads/${THREAD_ID}/commands` && req.method === 'POST') {
    let raw = '';
    for await (const chunk of req) raw += chunk;
    const payload = JSON.parse(raw);
    const cmdType = payload.action ?? payload.type ?? payload.command;
    const cmdText = payload.payload?.text ?? payload.text ?? '';
    const cmdMilestone = payload.payload?.milestone ?? null;
    recordedCommands.push({ action: cmdType, payload: payload.payload ?? {} });
    if (cmdType === 'comment') {
      const nextEntry = {
        entryId: `e-posted-${Date.now()}`,
        kind: 'comment',
        at: t(90),
        by: { memberId: 'u-max', name: 'Max Tuzzolino' },
        body: cmdText,
        data: cmdMilestone ? { milestone: cmdMilestone } : {},
      };
      currentThread = {
        ...currentThread,
        version: currentThread.version + 1,
        conversation: [...currentThread.conversation, nextEntry],
      };
    }
    return json(currentThread);
  }
  if (path.startsWith('/api/v1/media/')) {
    const id = decodeURIComponent(path.slice('/api/v1/media/'.length).split('/')[0]);
    const media = MEDIA_PAYLOADS.get(id);
    if (media) {
      res.statusCode = 200;
      res.setHeader('Content-Type', media.contentType);
      return res.end(media.body);
    }
    res.statusCode = 404;
    return res.end('Not found');
  }
  if (path.startsWith('/api/')) return json([]);

  // Serve built `dist/` files.
  const filePath = path === '/' ? join(DIST, 'index.html') : join(DIST, path);
  try {
    const content = await readFile(filePath);
    res.statusCode = 200;
    res.setHeader('Content-Type', MIME[extname(filePath)] || 'application/octet-stream');
    res.end(content);
  } catch {
    const indexHtml = await readFile(join(DIST, 'index.html'));
    res.statusCode = 200;
    res.setHeader('Content-Type', 'text/html; charset=utf-8');
    res.end(indexHtml);
  }
});

await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const { port } = server.address();
const base = `http://127.0.0.1:${port}`;

let browser;
const consoleErrors = [];
const pageErrors = [];

async function setTheme(page, theme) {
  await page.evaluate(mode => {
    document.documentElement.classList.toggle('dark', mode === 'dark');
    document.documentElement.style.colorScheme = mode;
  }, theme);
  await page.evaluate(() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))));
  await page.waitForFunction(() => !document.getAnimations().some(a => a instanceof CSSTransition && a.playState === 'running'));
}

async function capture(page, name) {
  if (!EVIDENCE_DIR) return;
  await mkdir(EVIDENCE_DIR, { recursive: true });
  await page.screenshot({ path: resolve(EVIDENCE_DIR, name), fullPage: false });
}

try {
  browser = await chromium.launch({
    executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    headless: true,
  });
  const context = await browser.newContext({ viewport: { width: 1440, height: 1000 } });
  const page = await context.newPage();
  page.setDefaultTimeout(10000);
  page.on('console', msg => { if (msg.type() === 'error') { consoleErrors.push(msg.text()); console.error('[console.error]', msg.text()); } });
  page.on('pageerror', err => { pageErrors.push(err.message); console.error('[pageerror]', err.message); });

  // 1. Active scenario — desktop light & dark.
  currentThread = makeActiveThread();
  await page.goto(`${base}/#thread=${THREAD_ID}`);
  const overview = page.locator('[data-thread-overview]');
  await overview.waitFor();

  // Header shows Overview | Full timeline tablist (active tab = Overview) and starts scrolled to top.
  assert.equal(await page.locator('[data-thread-view-tab="overview"]').getAttribute('aria-selected'), 'true');
  assert.equal(await page.locator('[data-thread-view-tab="timeline"]').getAttribute('aria-selected'), 'false');
  assert.equal(await page.locator('.messages').evaluate(el => el.scrollTop), 0, 'Overview opens at scrollTop=0');

  // Visual aids are folded directly inside "Where we're at" (no separate visual aids section).
  const whereSection = overview.locator('[data-overview-section="where-were-at"]');
  await whereSection.locator('[data-overview-visuals]').waitFor();
  assert.equal(await whereSection.locator('[data-visual-card="proposed"]').count(), 1);
  assert.equal(await whereSection.locator('[data-visual-card="asbuilt"]').count(), 1);
  // evidence.html must NEVER appear in visuals.
  assert.equal(await overview.getByText(/evidence\.html/i).count(), 0);

  // Inline Discussion renders human comments and hides delivery-sandbox automated comment.
  const discussion = overview.locator('[data-overview-section="discussion"]');
  await discussion.waitFor();
  await discussion.getByText(/Keeping the composer pinned/i).waitFor();
  await discussion.getByText(/Much nicer — verified dark theme contrast/i).waitFor();
  assert.equal(await discussion.getByText(/Synced branch checkpoint/i).count(), 0);

  // Close side work panel for clean full-width evidence screenshots if open.
  const closeWorkBtn = page.getByRole('button', { name: 'Close page', exact: true });
  if (await closeWorkBtn.isVisible()) await closeWorkBtn.click();

  // Header column and Overview column share the same left axis on 1440px desktop.
  const axisCheck = await page.evaluate(() => {
    const header = document.querySelector('.conversation-header')?.getBoundingClientRect();
    const overviewEl = document.querySelector('[data-thread-overview]')?.getBoundingClientRect();
    if (!header || !overviewEl) return null;
    return { headerLeft: Math.round(header.left), overviewLeft: Math.round(overviewEl.left) };
  });
  assert.ok(axisCheck, 'Header and Overview bounding rects exist');
  assert.ok(
    Math.abs(axisCheck.headerLeft - axisCheck.overviewLeft) <= 2,
    `Header and Overview share left axis (${JSON.stringify(axisCheck)})`,
  );

  // Redundant CONTEXT / WHERE WE'RE AT eyebrows and desktop-only helper text are omitted.
  assert.equal(await overview.locator('[data-overview-section="context"] h2').count(), 0);
  assert.equal(await whereSection.locator('h2').count(), 0);
  assert.equal(await overview.getByText(/drag split to compare/i).count(), 0);

  await setTheme(page, 'light');
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true, 'Active desktop: no horizontal overflow');
  await capture(page, 'overview-active-light.png');

  await setTheme(page, 'dark');
  await capture(page, 'overview-active-dark.png');
  await setTheme(page, 'light');

  // Interactive Before / Split / After comparator + range slider.
  const asBuiltCard = whereSection.locator('[data-visual-card="asbuilt"]');
  assert.equal(await asBuiltCard.getAttribute('data-ba-mode'), 'split');
  await asBuiltCard.locator('[data-ba-toggle="before"]').click();
  assert.equal(await asBuiltCard.getAttribute('data-ba-mode'), 'before');
  await asBuiltCard.locator('[data-ba-toggle="after"]').click();
  assert.equal(await asBuiltCard.getAttribute('data-ba-mode'), 'after');
  await asBuiltCard.locator('[data-ba-toggle="split"]').click();
  assert.equal(await asBuiltCard.getAttribute('data-ba-mode'), 'split');
  await asBuiltCard.locator('[data-ba-slider]').fill('72');

  // Inspect buttons live in the thin card header bar above the preview stage and are always visible.
  for (const id of ['proposed', 'asbuilt']) {
    const pos = await whereSection.evaluate((root, inspectId) => {
      const card = root.querySelector(`[data-visual-card="${inspectId}"]`);
      const header = root.querySelector(`[data-visual-card-header="${inspectId}"]`);
      const btn = root.querySelector(`[data-visual-inspect="${inspectId}"]`);
      if (!card || !header || !btn) return null;
      const cardRect = card.getBoundingClientRect();
      const headerRect = header.getBoundingClientRect();
      const btnRect = btn.getBoundingClientRect();
      const style = getComputedStyle(btn);
      return {
        opacity: style.opacity,
        insideHeader: header.contains(btn),
        topOffset: btnRect.top - cardRect.top,
        rightOffset: cardRect.right - btnRect.right,
        headerHeight: headerRect.height,
        duplicateHtmlExpand: card.querySelectorAll('.html-frame-expand').length,
      };
    }, id);
    assert.ok(pos, `Inspect button and header bar exist for ${id}`);
    assert.equal(pos.insideHeader, true, `${id} inspect button sits inside card header bar`);
    assert.equal(pos.opacity, '1', `${id} inspect button is always visible`);
    assert.ok(pos.topOffset >= 0 && pos.topOffset <= 32, `${id} inspect button sits in top-right header (topOffset=${pos.topOffset})`);
    assert.ok(pos.rightOffset >= 0 && pos.rightOffset <= 32, `${id} inspect button sits in top-right header (rightOffset=${pos.rightOffset})`);
    assert.equal(pos.duplicateHtmlExpand, 0, `${id} card does not render duplicate HtmlFrame expand buttons`);
  }

  // Inspect opens ImageLightbox for As-built UX pair and Proposed UX HTML prototype.
  await asBuiltCard.locator('[data-visual-inspect="asbuilt"]').click();
  const dialog = page.getByRole('dialog');
  await dialog.waitFor();
  await dialog.getByText('2 of 2').waitFor();
  await page.keyboard.press('Escape');
  await dialog.waitFor({ state: 'hidden' });

  await whereSection.locator('[data-visual-inspect="proposed"]').click();
  await dialog.waitFor();
  await dialog.locator('[data-html-modal-frame]').waitFor();
  await page.keyboard.press('Escape');
  await dialog.waitFor({ state: 'hidden' });

  // Inline expandable milestone artifacts: clicking a change row with artifacts expands drawer beneath it.
  const visualChangeRow = overview.locator('[data-overview-milestone-key="change:chg-3"][data-overview-group="remaining"]');
  assert.equal(await visualChangeRow.evaluate(el => el.tagName), 'BUTTON', 'Change row with artifacts stays a drawer toggle button');
  const visualChangeLink = overview.locator('a[data-overview-change-link="change:chg-3"]');
  assert.equal(await visualChangeLink.getAttribute('href'), '#releases?project=proj-sys&change=chg-3');
  assert.equal((await visualChangeLink.textContent())?.trim(), 'Review');
  await visualChangeRow.click();
  const drawer = overview.locator('[data-milestone-drawer="change:chg-3"]');
  await drawer.waitFor();
  assert.ok((await drawer.locator('[data-artifact-thumb]').count()) >= 2, 'Drawer renders compact artifact thumbnails');
  await capture(page, 'overview-milestone-expanded-light.png');

  // Clicking inside the expanded drawer keeps it open; clicking outside closes it; Escape closes it.
  await drawer.click({ position: { x: 8, y: 8 } });
  assert.equal(await drawer.isVisible(), true, 'Clicking inside expanded drawer keeps it open');
  await overview.locator('[data-overview-status]').click();
  await drawer.waitFor({ state: 'hidden' });

  await visualChangeRow.click();
  await drawer.waitFor();
  await page.keyboard.press('Escape');
  await drawer.waitFor({ state: 'hidden' });

  // Re-open drawer to verify "Jump to timeline" inside the drawer switches to Full timeline with Back to Overview + All|Key events.
  await visualChangeRow.click();
  await drawer.waitFor();
  await drawer.locator('[data-milestone-jump]').click();
  await page.locator('[data-timeline-bar]').waitFor();
  assert.equal(await page.locator('[data-thread-view-tab="timeline"]').getAttribute('aria-selected'), 'true');
  await page.locator('[data-conversation-filter]').waitFor();
  await page.locator('[data-back-to-overview]').click();
  await overview.waitFor();

  // Clicking the Review link on a change row with artifacts navigates straight to the change without toggling the drawer.
  await visualChangeLink.click();
  await page.waitForFunction(() => window.location.hash === '#releases?project=proj-sys&change=chg-3');
  await page.goto(`${base}/#thread=${THREAD_ID}`);
  await overview.waitFor();
  if (await closeWorkBtn.isVisible()) await closeWorkBtn.click();

  // Remaining change row WITHOUT visual artifacts renders directly as <a href="#releases?..."> and navigates to the change.
  const plainRemainingChange = overview.locator('a[data-overview-milestone-key="change:chg-4"][data-overview-group="remaining"]');
  assert.equal(await plainRemainingChange.getAttribute('href'), '#releases?project=proj-sys&change=chg-4');
  await plainRemainingChange.click();
  await page.waitForFunction(() => window.location.hash === '#releases?project=proj-sys&change=chg-4');
  await page.goto(`${base}/#thread=${THREAD_ID}`);
  await overview.waitFor();
  if (await closeWorkBtn.isVisible()) await closeWorkBtn.click();

  // Done change row WITHOUT visual artifacts renders directly as <a href="#releases?..."> with consistent "Open" action label.
  const doneChange = overview.locator('a[data-overview-milestone-key="change:chg-1"][data-overview-group="done"]');
  assert.equal(await doneChange.getAttribute('href'), '#releases?project=proj-sys&change=chg-1');
  assert.equal(await doneChange.getByText('Open', { exact: true }).count(), 1);
  await doneChange.click();
  await page.waitForFunction(() => window.location.hash === '#releases?project=proj-sys&change=chg-1');
  await page.goto(`${base}/#thread=${THREAD_ID}`);
  await overview.waitFor();
  if (await closeWorkBtn.isVisible()) await closeWorkBtn.click();

  // Non-change Remaining row (question) still jumps to Full timeline cleanly.
  const questionRow = overview.locator('button[data-overview-milestone="question"][data-overview-group="remaining"]').first();
  await questionRow.click();
  await page.locator('[data-timeline-bar]').waitFor();
  assert.equal(await page.locator('[data-thread-view-tab="timeline"]').getAttribute('aria-selected'), 'true');
  await page.locator('[data-back-to-overview]').click();
  await overview.waitFor();

  // Pinned composer in Overview posts a comment and shows it immediately in Discussion.
  const composer = page.getByRole('combobox', { name: 'Comment on the thread' });
  await composer.fill('Ship this inline discussion view!');
  await page.getByRole('button', { name: 'Post comment' }).click();
  await overview.locator('[data-overview-section="discussion"]').getByText('Ship this inline discussion view!').waitFor();
  assert.equal(recordedCommands.at(-1)?.payload?.milestone, undefined, 'Routine comment omits milestone');

  // Optional composer milestone chip: select Decision, verify payload sends milestone, resets to None, and renders immediately in Overview.
  const picker = page.locator('[data-milestone-picker]');
  await picker.waitFor();
  assert.equal(await picker.getAttribute('data-milestone-value'), 'none');
  await picker.click();
  await page.locator('[data-milestone-option="decision"]').click();
  assert.equal(await picker.getAttribute('data-milestone-value'), 'decision');
  await composer.fill('Adopt explicit milestone tags for key thread events');
  await setTheme(page, 'light');
  await page.setViewportSize({ width: 1440, height: 900 });
  await capture(page, 'composer-milestone-selected-light.png');
  await page.getByRole('button', { name: 'Post comment' }).click();
  await overview.locator('[data-overview-milestone="decision"]').getByText('Adopt explicit milestone tags for key thread events').waitFor();
  assert.equal(recordedCommands.at(-1)?.payload?.milestone, 'decision', 'Tagged comment sends milestone in payload');
  assert.equal(await picker.getAttribute('data-milestone-value'), 'none', 'Milestone picker resets to none after send');
  await capture(page, 'composer-milestone-posted-light.png');
  await setTheme(page, 'dark');
  await capture(page, 'composer-milestone-posted-dark.png');
  await setTheme(page, 'light');
  await page.setViewportSize({ width: 1440, height: 1000 });

  // 390px narrow mobile viewport check (0 horizontal overflow, light & dark).
  await page.setViewportSize({ width: 390, height: 844 });
  await page.waitForFunction(() => document.documentElement.scrollWidth <= window.innerWidth, null, { timeout: 5000 });
  const narrowCheck = await page.evaluate(() => {
    const offenders = [...document.querySelectorAll('*')]
      .map(el => {
        const r = el.getBoundingClientRect();
        return { tag: el.tagName, cls: String(el.className).slice(0, 50), left: Math.round(r.left), width: Math.round(r.width), right: Math.round(r.right) };
      })
      .filter(item => item.right > window.innerWidth + 1)
      .slice(0, 6);
    return { scrollWidth: document.documentElement.scrollWidth, innerWidth: window.innerWidth, offenders };
  });
  assert.equal(narrowCheck.scrollWidth <= narrowCheck.innerWidth, true, `Active narrow 390px: no horizontal overflow (${JSON.stringify(narrowCheck)})`);
  await setTheme(page, 'light');
  await capture(page, 'overview-active-narrow-light.png');
  await setTheme(page, 'dark');
  await capture(page, 'overview-active-narrow-dark.png');
  await setTheme(page, 'light');
  await page.setViewportSize({ width: 1440, height: 1000 });

  // 2. Heavy settled scenario — Needs attention collapses completely when remaining === 0, >6 Completed overflow, >6 Discussion earlier disclosure.
  currentThread = makeHeavySettledThread();
  await page.goto('about:blank');
  await page.goto(`${base}/#thread=${THREAD_ID}`);
  await overview.waitFor();
  if (await closeWorkBtn.isVisible()) await closeWorkBtn.click();

  assert.equal(await overview.locator('[data-overview-column="remaining"]').count(), 0, 'Needs attention collapses completely when remaining === 0');
  await overview.locator('[data-overview-overflow="done"]').waitFor();
  await overview.locator('[data-overview-overflow="done"]').click();
  assert.equal(await overview.locator('[data-overview-column="done"] [data-overview-milestone]').count(), 8);

  const earlierBtn = overview.locator('[data-discussion-earlier]');
  await earlierBtn.waitFor();
  await earlierBtn.click();
  assert.equal(await overview.locator('[data-overview-comment]').count(), 8);

  await setTheme(page, 'light');
  await capture(page, 'overview-heavy-light.png');
  await setTheme(page, 'dark');
  await capture(page, 'overview-heavy-dark.png');

  assert.deepEqual(pageErrors, [], `Unexpected page errors: ${pageErrors.join('; ')}`);
  assert.deepEqual(consoleErrors, [], `Unexpected console errors: ${consoleErrors.join('; ')}`);
  console.log('PASS thread-visual-overview: Active & Heavy settled, Light & Dark, 1440px & 390px, cohesive visuals, Before/Split/After, Lightbox, expandable milestone artifacts, inline Discussion, and Jump to timeline.');
} finally {
  await browser?.close();
  server.close();
}
