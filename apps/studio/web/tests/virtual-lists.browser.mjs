import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({
  root: fileURLToPath(new URL('..', import.meta.url)),
  server: { host: '127.0.0.1', port: 0 },
  logLevel: 'silent',
});
await server.listen();
const origin = server.resolvedUrls.local[0];
const browser = await chromium.launch({
  executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true,
});

const settle = (page, frames = 6) =>
  page.evaluate(
    count =>
      new Promise(res => {
        let i = 0;
        const step = () => (++i >= count ? res() : requestAnimationFrame(step));
        requestAnimationFrame(step);
      }),
    frames,
  );

const errors = [];

try {
  // 1. ThreadTable (>50 rows): no scroll-anchoring runaway jump, sticky headers + row selection intact.
  {
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    page.setDefaultTimeout(15000);
    page.on('pageerror', err => errors.push(`threads: ${err.message}`));

    const baseTime = Date.parse('2026-12-04T12:00:00Z');
    const threads = Array.from({ length: 300 }, (_, idx) => {
      const i = idx + 1;
      const num = String(i).padStart(3, '0');
      const updatedAt = new Date(baseTime - i * 180_000).toISOString();
      return {
        id: `thread-${num}`,
        orgId: 'org-1',
        projectId: 'project-1',
        project: 'Studio',
        version: 1,
        runId: null,
        title: `[#${num}] Reduce Studio polling bandwidth and virtualize large lists`,
        brief: `Work item ${num}`,
        summary: '',
        phase: 'building',
        revision: 1,
        stage: 'Building',
        state: 'Working',
        pinned: false,
        viewerId: 'owner',
        creator: 'Edwin Chow',
        creatorId: 'owner',
        updatedAt,
        closure: { canClose: true },
        teamWork: {
          state: 'running',
          progress: 'Running verification suite',
          questions: [],
          deliveries: [],
          sourceChanges: [],
          attention: {
            stage: 'Working',
            state: 'Working',
            waitingFor: null,
            status: { key: 'in_progress', label: 'In progress', detail: `Active on branch perf/item-${num}`, action: null, waitingOn: null },
          },
          activity: { kind: 'none', reason: 'no_delegated_work', execution: null, observedAt: updatedAt },
        },
        messages: [{ id: `msg-${num}`, authorId: 'owner', author: 'Edwin Chow', text: `Opened thread #${num}`, at: updatedAt }],
        members: [{ id: 'owner', name: 'Edwin Chow' }],
        permissions: { comment: true, execute: true },
        records: { artifacts: [], prototypes: [], releases: [], approvals: [] },
        discussions: [],
        knowledgeProposals: [],
        acceptedKnowledge: [],
        conversationId: null,
      };
    });

    const reply = (route, data) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(data) });
    await page.route('**/api/**', route => reply(route, []));
    await page.route('**/auth/session', route =>
      reply(route, {
        user: { id: 'owner', name: 'Edwin Chow' },
        csrfToken: 'fixture',
        organizations: [{ id: 'org-1', name: 'Hamster' }],
        projects: [{ id: 'project-1', orgId: 'org-1', name: 'Studio', telemetryConfigured: true }],
      }),
    );
    await page.route('**/api/v1/intelligence/presentation', route => reply(route, {}));
    await page.route('**/outbound-connections', route => reply(route, { requests: [] }));
    await page.route('**/api/v1/threads**', route => {
      const url = new URL(route.request().url());
      if (url.pathname === '/api/v1/threads') {
        return reply(route, {
          threads: threads.map(({ messages, members, permissions, knowledgeProposals, acceptedKnowledge, conversationId, ...s }) => ({ ...s, lastMessage: null })),
          nextCursor: null,
        });
      }
      const id = url.pathname.split('/').pop();
      return reply(route, threads.find(t => t.id === id) || threads[0]);
    });

    await page.goto(origin);
    await page.locator('table tbody tr.list-row').first().waitFor();
    await settle(page);

    const result = await page.evaluate(async () => {
      const tbody = document.querySelector('table tbody');
      let node = tbody;
      let scroller = null;
      while (node) {
        const s = getComputedStyle(node);
        if ((s.overflowY === 'auto' || s.overflowY === 'scroll') && node.scrollHeight > node.clientHeight) {
          scroller = node;
          break;
        }
        node = node.parentElement;
      }
      scroller.scrollTop = 6720;
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r)))));
      const thead = document.querySelector('table thead').getBoundingClientRect();
      const rows = [...document.querySelectorAll('table tbody tr.list-row')];
      const visible = rows
        .map(r => ({ text: r.querySelector('.list-row-title')?.textContent?.trim() || '', rect: r.getBoundingClientRect() }))
        .filter(r => r.rect.top >= thead.bottom && r.rect.bottom <= window.innerHeight);
      return {
        scrollTop: scroller.scrollTop,
        domRowCount: rows.length,
        theadTop: thead.top,
        theadHeight: thead.height,
        firstVisible: visible[0]?.text || '',
        lastVisible: visible[visible.length - 1]?.text || '',
      };
    });

    assert.equal(result.scrollTop, 6720, 'scrollTop must not suffer a scroll-anchoring runaway jump');
    assert.ok(result.domRowCount < 60, `ThreadTable should stay virtualized (got ${result.domRowCount} rows)`);
    assert.ok(result.theadTop >= 0 && result.theadHeight > 20, 'Sticky table header must remain visible');
    assert.match(result.firstVisible, /^\[#1(1[5-9]|2[0-5])\]/, `Expected mid-list row ~#119, got ${result.firstVisible}`);

    // Row click opens the selected thread cleanly.
    await page.getByRole('button', { name: result.firstVisible, exact: true }).click();
    await page.getByText('Opened thread #', { exact: false }).waitFor();
    await page.close();
  }

  // 2. ReleaseDiff (>300 lines) mounted inside hidden Diff tab renders lines when scrolled after switching tabs.
  {
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    page.setDefaultTimeout(15000);
    page.on('pageerror', err => errors.push(`diff: ${err.message}`));

    const lines = [];
    for (let i = 1; i <= 800; i++) {
      if (i % 40 === 1) lines.push(`@@ -${i},40 +${i},40 @@ fn batch_${i}()`);
      else if (i % 5 === 0) lines.push(`+    let updated_value_${i} = compute_etag(${i}); // line ${String(i).padStart(4, '0')}`);
      else if (i % 5 === 1) lines.push(`-    let legacy_value_${i} = fetch_all(${i}); // line ${String(i).padStart(4, '0')}`);
      else lines.push(`     let context_line_${i} = ${i}; // line ${String(i).padStart(4, '0')}`);
    }
    const change = {
      id: 'submission:virtual-diff-test',
      provider: 'our_git',
      title: 'Large diff virtualization check',
      repositoryId: '42',
      repository: 'gethamster/oss-system',
      branch: 'test-diff',
      baseBranch: 'main',
      headSha: 'a'.repeat(40),
      baseSha: 'b'.repeat(40),
      author: 'Edwin Chow',
      state: 'pending',
      blockers: [],
      canReview: true,
      canApprove: true,
      checks: [],
      files: [{ path: 'src/large.rs', status: 'modified', additions: 160, deletions: 160, patch: lines.join('\n') }],
    };

    const reply = (route, data) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(data) });
    await page.route('**/api/**', route => reply(route, []));
    await page.route('**/projects/*/media**', route => reply(route, { media: [], canAdd: false }));
    await page.route('**/auth/session', route =>
      reply(route, {
        user: { id: 'owner', name: 'Edwin Chow' },
        csrfToken: 'fixture',
        canManageInstance: true,
        organizations: [{ id: 'org-1', name: 'Hamster', canManageOrganization: true }],
        projects: [{ id: 'project-1', orgId: 'org-1', name: 'Studio', canReadGit: true }],
      }),
    );
    await page.route('**/projects/*/source', route => reply(route, { provider: 'our_git' }));
    await page.route('**/projects/*/releases**', route => {
      const path = decodeURIComponent(new URL(route.request().url()).pathname);
      if (path.endsWith('/changes')) return reply(route, { changes: [change] });
      if (path.includes('/changes/')) return reply(route, change);
      return reply(route, { available: true, configuration: null, builds: [] });
    });
    await page.route('**/api/v1/system/releases', route => reply(route, { available: false, installed: null }));

    await page.goto(`${origin}tests/managed-releases.html#releases?project=project-1`);
    await page.getByRole('button', { name: /Large diff virtualization check/ }).click();
    // ReleaseDiff mounted hidden under Overview; switch to Diff tab and scroll past initial window.
    await page.getByRole('button', { name: 'Diff', exact: true }).click();
    const diffPre = page.locator('pre[aria-label="Diff for src/large.rs"]');
    const diffScroller = page.locator('[data-diff-scroller]');
    await diffPre.waitFor();
    await settle(page);

    await diffScroller.evaluate(el => {
      el.scrollTop = 7000;
    });
    await settle(page);

    const diffState = await diffScroller.evaluate(scroller => {
      const scrollerRect = scroller.getBoundingClientRect();
      const pre = scroller.querySelector('pre[aria-label="Diff for src/large.rs"]');
      const realLines = [...pre.querySelectorAll('code > span')].filter(s => s.getAttribute('aria-hidden') !== 'true');
      const visible = realLines
        .filter(s => {
          const r = s.getBoundingClientRect();
          return r.bottom > scrollerRect.top && r.top < scrollerRect.bottom;
        })
        .map(s => s.textContent?.trim());
      return { renderedLineCount: realLines.length, visibleCount: visible.length, firstVisible: visible[0] || '' };
    });

    assert.ok(diffState.renderedLineCount < 150, `ReleaseDiff should stay virtualized (got ${diffState.renderedLineCount})`);
    assert.ok(diffState.visibleCount >= 15, `Scrolled ReleaseDiff must not render blank (visible=${diffState.visibleCount})`);
    assert.match(diffState.firstVisible, /line 03[4-8]\d/, `Expected line around 360 at scrollTop=7000, got ${diffState.firstVisible}`);
    await page.close();
  }

  // 3. SignalTraceDetail (>100 wrapped spans): accurate scrollHeight and scroll position without drift.
  {
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    page.setDefaultTimeout(15000);
    page.on('pageerror', err => errors.push(`waterfall: ${err.message}`));

    const traceId = '1'.repeat(32);
    const originMs = Date.parse('2026-12-04T12:00:00.000Z');
    const rootId = '1000000000000000';
    const spans = [
      {
        trace_id: traceId,
        span_id: rootId,
        timestamp: new Date(originMs).toISOString(),
        operation: 'POST /api/v1/threads/sync',
        service: 'studio',
        status: 'ok',
        duration_ms: 1420,
        scope: 'product',
        environment: 'qa',
        attributes: {},
      },
    ];
    for (let i = 1; i < 240; i++) {
      const spanId = (0x1000000000000000n + BigInt(i)).toString(16);
      spans.push({
        trace_id: traceId,
        span_id: spanId,
        parent_span_id: rootId,
        timestamp: new Date(originMs + i * 5).toISOString(),
        operation: `span-${String(i).padStart(3, '0')} cache.lookup_thread_summary_with_long_name`,
        service: 'sandbox-proxy',
        status: 'ok',
        duration_ms: 25,
        scope: 'product',
        environment: 'qa',
        attributes: { 'span.index': String(i) },
      });
    }

    const base = '/api/v1/organizations/org-1/projects/11111111-1111-4111-8111-111111111111/telemetry';
    const reply = (route, data) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(data) });
    await page.route('**/api/**', route => reply(route, []));
    await page.route('**/auth/session', route =>
      reply(route, {
        user: { id: 'owner', name: 'Edwin Chow' },
        csrfToken: 'fixture',
        organizations: [{ id: 'org-1', name: 'Hamster' }],
        projects: [{ id: '11111111-1111-4111-8111-111111111111', orgId: 'org-1', name: 'Studio', telemetryConfigured: true }],
      }),
    );
    await page.route(url => url.pathname.startsWith(base), route => {
      const path = new URL(route.request().url()).pathname.slice(base.length);
      if (path === '/sources') return reply(route, { items: [{ scope: 'product', environment: 'qa' }] });
      if (path === '/traces') return reply(route, { items: [spans[0]], next_cursor: null });
      if (path === `/traces/${traceId}`) return reply(route, { trace_id: traceId, spans });
      return reply(route, { items: [] });
    });

    await page.goto(`${origin}#signals`);
    await page.getByRole('button', { name: 'Open POST /api/v1/threads/sync' }).click();
    await page.locator('ol.signal-waterfall').waitFor();
    await settle(page);

    const wfState = await page.evaluate(async () => {
      const ol = document.querySelector('ol.signal-waterfall');
      let node = ol;
      let scroller = null;
      while (node) {
        const s = getComputedStyle(node);
        if ((s.overflowY === 'auto' || s.overflowY === 'scroll') && node.scrollHeight > node.clientHeight) {
          scroller = node;
          break;
        }
        node = node.parentElement;
      }
      scroller.scrollTop = 4840;
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r)))));
      const lis = [...ol.querySelectorAll(':scope > li')].filter(li => li.getAttribute('aria-hidden') !== 'true');
      const visible = [...ol.querySelectorAll('li > button')]
        .map(b => ({ text: b.textContent?.trim() || '', rect: b.getBoundingClientRect() }))
        .filter(x => x.rect.top >= 80 && x.rect.bottom <= window.innerHeight - 40);
      return {
        scrollHeight: scroller.scrollHeight,
        renderedSpanCount: lis.length,
        midVisible: visible[Math.floor(visible.length / 2)]?.text || '',
      };
    });

    assert.ok(wfState.renderedSpanCount < 60, `Waterfall should stay virtualized (got ${wfState.renderedSpanCount})`);
    assert.ok(wfState.scrollHeight > 18000, `Wrapped span scrollHeight must reflect real heights (got ${wfState.scrollHeight})`);
    assert.match(wfState.midVisible, /^span-0[3-6]\d/, `Expected span ~040-060 at scrollTop=4840 (no 2.3x drift), got ${wfState.midVisible}`);
    await page.close();
  }

  assert.deepEqual(errors, []);
  console.log('PASS virtual lists: ThreadTable scroll accuracy + sticky header + selection, hidden-tab ReleaseDiff scrolling, and wrapped SignalTraceDetail waterfall height accuracy.');
} finally {
  await browser.close();
  await server.close();
}
