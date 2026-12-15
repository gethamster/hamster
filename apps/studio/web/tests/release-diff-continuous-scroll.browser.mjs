import assert from 'node:assert/strict';
import { existsSync, mkdirSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { preview } from 'vite';

const webRoot = fileURLToPath(new URL('..', import.meta.url));
const distIndex = path.join(webRoot, 'dist', 'index.html');
assert.ok(
  existsSync(distIndex),
  `Missing built production bundle at ${distIndex}. Run "npm --prefix apps/studio/web run build" first.`,
);

const argValue = flag => {
  const idx = process.argv.indexOf(flag);
  return idx >= 0 ? process.argv[idx + 1] : null;
};
const captureBeforeDir = argValue('--capture-before');
const captureAfterDir = argValue('--capture-after');
const captureDir = captureBeforeDir || captureAfterDir;
if (captureDir) mkdirSync(captureDir, { recursive: true });

const TOO_LARGE = 'Diff too large to show here. Read this file in your Git client.';

function makeLines(prefix, count, includeWide = false) {
  const out = [`@@ -1,${count} +1,${count + 4} @@ fn ${prefix}()`];
  for (let i = 1; i <= count; i++) {
    if (includeWide && i === 6) {
      out.push(`+  const wideLine_${i} = "${'continuous_scroll_horizontal_isolation_'.repeat(6)}";`);
    } else if (i % 6 === 0) {
      out.push(`+  const next_${i} = calc(${i});`);
    } else if (i % 6 === 1) {
      out.push(`-  const old_${i} = prev(${i});`);
    } else {
      out.push(`   const ctx_${i} = ${i};`);
    }
  }
  return out.join('\n');
}

const change = {
  id: 'submission:continuous-diff-review',
  provider: 'our_git',
  title: 'Continuous multi-file scroll in Change Review diff',
  repositoryId: '42',
  repository: 'gethamster/oss-system',
  branch: 'chowed/release-diff-continuous-scroll',
  baseBranch: 'main',
  headSha: 'a'.repeat(40),
  baseSha: 'b'.repeat(40),
  author: 'Edwin Chow',
  state: 'pending',
  blockers: [],
  canReview: true,
  canApprove: true,
  checks: [{ name: 'Browser checks', state: 'passed' }],
  files: [
    {
      path: 'src/components/DiffToolbar.tsx',
      status: 'modified',
      additions: 12,
      deletions: 6,
      patch: makeLines('DiffToolbar', 34, true),
    },
    {
      path: 'src/ReleaseDiff.tsx',
      status: 'modified',
      additions: 24,
      deletions: 8,
      patch: makeLines('ReleaseDiff', 38, false),
    },
    {
      path: 'vendor/maps/regions.json',
      status: 'modified',
      additions: 1420,
      deletions: 0,
      patch: `diff --git a/vendor/maps/regions.json b/vendor/maps/regions.json\n${TOO_LARGE}`,
    },
    {
      path: 'src/hooks/useScrollSpy.ts',
      status: 'added',
      additions: 28,
      deletions: 4,
      patch: makeLines('useScrollSpy', 32, false),
    },
    {
      path: 'src/large-virtual.rs',
      status: 'modified',
      additions: 160,
      deletions: 160,
      patch: Array.from({ length: 800 }, (_, idx) => {
        const i = idx + 1;
        if (i % 40 === 1) return `@@ -${i},40 +${i},40 @@ fn batch_${i}()`;
        if (i % 5 === 0) return `+  let updated_${i} = ${i}; // line ${String(i).padStart(4, '0')}`;
        if (i % 5 === 1) return `-  let legacy_${i} = ${i}; // line ${String(i).padStart(4, '0')}`;
        return `   let ctx_${i} = ${i}; // line ${String(i).padStart(4, '0')}`;
      }).join('\n'),
    },
    {
      path: 'src/short-near-bottom.ts',
      status: 'modified',
      additions: 1,
      deletions: 1,
      patch: '@@ -1,2 +1,2 @@\n-export const nearBottom = false;\n+export const nearBottom = true;',
    },
    {
      path: 'src/short-last.ts',
      status: 'added',
      additions: 2,
      deletions: 0,
      patch: '@@ -0,0 +1,2 @@\n+export const tail = true;\n+export const shortFile = true;',
    },
  ],
};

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

async function openDiffPage(browser, origin, { width, height, theme }) {
  const page = await browser.newPage({ viewport: { width, height } });
  page.setDefaultTimeout(15000);
  const consoleErrors = [];
  const pageErrors = [];
  page.on('console', msg => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });
  page.on('pageerror', err => pageErrors.push(err.message));

  await page.emulateMedia({ colorScheme: theme });

  const reply = (route, data, status = 200) =>
    route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(data) });

  await page.route('**/api/**', route => reply(route, []));
  await page.route('**/projects/*/media**', route => reply(route, { media: [], canAdd: false }));
  await page.route('**/outbound-connections', route => reply(route, { requests: [] }));
  await page.route('**/api/v1/intelligence/presentation', route => reply(route, {}));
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
    const pathname = decodeURIComponent(new URL(route.request().url()).pathname);
    if (pathname.endsWith('/changes')) return reply(route, { changes: [change] });
    if (pathname.includes('/changes/')) return reply(route, change);
    return reply(route, { available: true, configuration: null, builds: [] });
  });
  await page.route('**/api/v1/system/releases', route => reply(route, { available: false, installed: null }));

  await page.goto(`${origin}#releases?project=project-1&change=${encodeURIComponent(change.id)}`);
  await page.waitForFunction(
    isDark => document.documentElement.classList.contains('dark') === isDark,
    theme === 'dark',
  );
  await page.getByRole('button', { name: 'Diff', exact: true }).click();
  await page.getByRole('region', { name: 'Changed files', exact: true }).waitFor();
  await settle(page);

  return { page, consoleErrors, pageErrors };
}

const server = await preview({
  root: webRoot,
  preview: { host: '127.0.0.1', port: 0, strictPort: false },
  logLevel: 'silent',
});
const origin = server.resolvedUrls.local[0];
const browser = await chromium.launch({
  executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true,
});

try {
  if (captureBeforeDir) {
    for (const theme of ['light', 'dark']) {
      for (const [label, width, height] of [
        ['desktop', 1440, 960],
        ['mobile', 390, 844],
      ]) {
        const { page } = await openDiffPage(browser, origin, { width, height, theme });
        await page.screenshot({
          path: path.join(captureBeforeDir, `before-${label}-${theme}.png`),
          fullPage: false,
          animations: 'disabled',
        });
        await page.close();
      }
    }
    console.log(`Captured BEFORE screenshots in ${captureBeforeDir}`);
  } else {
    for (const theme of ['light', 'dark']) {
      // Desktop 1440px verification (default split drawer + widened sidebar layout)
      {
        const { page, consoleErrors, pageErrors } = await openDiffPage(browser, origin, {
          width: 1440,
          height: 960,
          theme,
        });

        const diffRegion = page.getByRole('region', { name: 'Changed files', exact: true });
        const scroller = diffRegion.locator('[data-diff-scroller]');
        await scroller.waitFor();

        // 1. All 7 changed files render in one continuous scroll container.
        const sectionPaths = await scroller.evaluate(el =>
          [...el.querySelectorAll(':scope > section[data-diff-file]')].map(s => s.dataset.diffFile),
        );
        assert.deepEqual(sectionPaths, [
          'src/components/DiffToolbar.tsx',
          'src/ReleaseDiff.tsx',
          'vendor/maps/regions.json',
          'src/hooks/useScrollSpy.ts',
          'src/large-virtual.rs',
          'src/short-near-bottom.ts',
          'src/short-last.ts',
        ]);

        // 2. Sticky header stays pinned while scrolling inside file 1.
        await scroller.evaluate(el => {
          el.scrollTop = 180;
        });
        await settle(page);
        const stickyCheck = await scroller.evaluate(el => {
          const scrollerTop = el.getBoundingClientRect().top;
          const header = el.querySelector('section[data-diff-file="src/components/DiffToolbar.tsx"] > h3');
          const rect = header.getBoundingClientRect();
          return { delta: Math.abs(rect.top - scrollerTop), text: header.textContent?.trim() || '' };
        });
        assert.ok(
          stickyCheck.delta <= 2,
          `[${theme}] sticky file header should stay pinned at top of diff pane (delta=${stickyCheck.delta})`,
        );

        // 3. Scroll past file 1 into file 2 -> reveals file 2 and updates active state.
        await scroller.evaluate(el => {
          const sec2 = el.querySelector('section[data-diff-file="src/ReleaseDiff.tsx"]');
          el.scrollTop = sec2.getBoundingClientRect().top - el.getBoundingClientRect().top + el.scrollTop + 40;
        });
        await settle(page);

        const nav = diffRegion.locator('nav[aria-label="Changed files"]');
        assert.equal(
          await nav.locator('button[data-diff-nav-file="src/ReleaseDiff.tsx"]').getAttribute('aria-pressed'),
          'true',
          `[${theme}] scroll-spy should mark file 2 aria-pressed="true"`,
        );
        assert.equal(
          await nav.locator('button[data-diff-nav-file="src/components/DiffToolbar.tsx"]').getAttribute('aria-pressed'),
          'false',
          `[${theme}] scroll-spy should mark file 1 aria-pressed="false"`,
        );

        if (captureAfterDir) {
          // Scroll to show transition from file 1 into file 2 with sticky header & updated picker
          await scroller.evaluate(el => {
            const sec2 = el.querySelector('section[data-diff-file="src/ReleaseDiff.tsx"]');
            el.scrollTop = Math.max(0, sec2.getBoundingClientRect().top - el.getBoundingClientRect().top + el.scrollTop - 120);
          });
          await settle(page);
          await page.screenshot({
            path: path.join(captureAfterDir, `after-desktop-${theme}.png`),
            fullPage: false,
            animations: 'disabled',
          });
        }

        // 5. Scroll into file 3 (TOO_LARGE) -> renders plain sentence inline without breaking continuous scroll.
        await scroller.evaluate(el => {
          const sec3 = el.querySelector('section[data-diff-file="vendor/maps/regions.json"]');
          el.scrollTop = sec3.getBoundingClientRect().top - el.getBoundingClientRect().top + el.scrollTop + 2;
        });
        await settle(page);
        const tooLargeState = await scroller.evaluate(
          (el, sentinel) => {
            const sec3 = el.querySelector('section[data-diff-file="vendor/maps/regions.json"]');
            const p = sec3.querySelector('p');
            const pre = sec3.querySelector('pre');
            const sec4 = el.querySelector('section[data-diff-file="src/hooks/useScrollSpy.ts"]');
            const scrollerRect = el.getBoundingClientRect();
            const sec4Rect = sec4.getBoundingClientRect();
            return {
              text: p?.textContent?.trim() || '',
              hasPre: !!pre,
              sec4Visible: sec4Rect.top < scrollerRect.bottom,
            };
          },
          TOO_LARGE,
        );
        assert.equal(tooLargeState.text, TOO_LARGE, `[${theme}] TOO_LARGE should render as plain sentence`);
        assert.equal(tooLargeState.hasPre, false, `[${theme}] TOO_LARGE must not render inside <pre>`);
        assert.equal(tooLargeState.sec4Visible, true, `[${theme}] file 4 should follow inline below TOO_LARGE`);
        assert.equal(
          await nav.locator('button[data-diff-nav-file="vendor/maps/regions.json"]').getAttribute('aria-pressed'),
          'true',
          `[${theme}] scroll-spy should highlight TOO_LARGE file 3`,
        );

        // Per-file horizontal scroll isolation: file 1 wide line should not make file 2 pre scroll horizontally.
        const horizontalCheck = await scroller.evaluate(el => {
          const pre1 = el.querySelector('section[data-diff-file="src/components/DiffToolbar.tsx"] pre');
          const pre2 = el.querySelector('section[data-diff-file="src/ReleaseDiff.tsx"] pre');
          return {
            file1OverflowsX: pre1.scrollWidth > pre1.clientWidth,
            file2OverflowsX: pre2.scrollWidth > pre2.clientWidth,
          };
        });
        assert.equal(horizontalCheck.file1OverflowsX, true, `[${theme}] wide file 1 should scroll horizontally in its own container`);
        assert.equal(horizontalCheck.file2OverflowsX, false, `[${theme}] normal file 2 should not be forced to scroll horizontally`);

        // 4. Widen the review panel via the split separator so the left <nav> sidebar (@3xl/diff) is visible,
        // then test sidebar click-to-jump and sidebar scroll-spy directly.
        const sep = page.getByRole('separator').last();
        const sepBox = await sep.boundingBox();
        if (sepBox) {
          await page.mouse.move(sepBox.x + sepBox.width / 2, sepBox.y + sepBox.height / 2);
          await page.mouse.down();
          await page.mouse.move(sepBox.x - 360, sepBox.y + sepBox.height / 2, { steps: 6 });
          await page.mouse.up();
          await settle(page);
        }

        const navVisible = await nav.evaluate(el => el.checkVisibility());
        assert.equal(navVisible, true, `[${theme}] widened Change Review panel should show left file nav sidebar`);

        await nav.getByRole('button', { name: /useScrollSpy\.ts/ }).click();
        await settle(page);
        assert.equal(
          await nav.getByRole('button', { name: /useScrollSpy\.ts/ }).getAttribute('aria-pressed'),
          'true',
          `[${theme}] clicking file 4 in sidebar should mark it active`,
        );
        assert.match(page.url(), /file=src%2Fhooks%2FuseScrollSpy\.ts/);
        const jumpedToFile4 = await scroller.evaluate(el => {
          const sec4 = el.querySelector('section[data-diff-file="src/hooks/useScrollSpy.ts"]');
          const sRect = el.getBoundingClientRect();
          const fRect = sec4.getBoundingClientRect();
          return fRect.top >= sRect.top - 2 && fRect.top < sRect.bottom;
        });
        assert.equal(jumpedToFile4, true, `[${theme}] clicking file 4 should scroll file 4 into view`);

        // Clicking file 5 (800 lines) jumps into it and keeps line virtualization active.
        await nav.getByRole('button', { name: /large-virtual\.rs/ }).click();
        await settle(page);
        await scroller.evaluate(el => {
          el.scrollTop += 7000;
        });
        await settle(page);
        const virtualState = await scroller.evaluate(el => {
          const scrollerRect = el.getBoundingClientRect();
          const pre = el.querySelector('section[data-diff-file="src/large-virtual.rs"] pre');
          const realLines = [...pre.querySelectorAll('code > span')].filter(s => s.getAttribute('aria-hidden') !== 'true');
          const visible = realLines
            .filter(s => {
              const r = s.getBoundingClientRect();
              return r.bottom > scrollerRect.top && r.top < scrollerRect.bottom;
            })
            .map(s => s.textContent?.trim());
          return { renderedLineCount: realLines.length, visibleCount: visible.length, firstVisible: visible[0] || '' };
        });
        assert.ok(
          virtualState.renderedLineCount < 150,
          `[${theme}] large file should stay virtualized (got ${virtualState.renderedLineCount})`,
        );
        assert.ok(
          virtualState.visibleCount >= 15,
          `[${theme}] scrolled large file must render visible lines (got ${virtualState.visibleCount})`,
        );

        // Bottom scroll-spy edge case: scrolling all the way to the bottom when the last file is short
        // highlights the last file even though its header stays below the top threshold.
        await scroller.evaluate(el => {
          el.scrollTop = el.scrollHeight;
        });
        await settle(page);
        const lastHeaderBelowTop = await scroller.evaluate(el => {
          const last = el.querySelector('section[data-diff-file="src/short-last.ts"]');
          return last.getBoundingClientRect().top > el.getBoundingClientRect().top + 8;
        });
        assert.equal(
          lastHeaderBelowTop,
          true,
          `[${theme}] test fixture sanity: short last file header should remain below top threshold at bottom`,
        );
        assert.equal(
          await nav.getByRole('button', { name: /short-last\.ts/ }).getAttribute('aria-pressed'),
          'true',
          `[${theme}] scrolling to the bottom must highlight the short last file in the sidebar`,
        );

        // Clicking a short near-bottom file whose top cannot reach the viewport top preserves its highlight
        // until the user manually scrolls again.
        await nav.getByRole('button', { name: /short-near-bottom\.ts/ }).click();
        await settle(page);
        assert.equal(
          await nav.getByRole('button', { name: /short-near-bottom\.ts/ }).getAttribute('aria-pressed'),
          'true',
          `[${theme}] clicking a short near-bottom file must preserve its sidebar highlight`,
        );
        // Manual scroll back to bottom re-engages bottom scroll-spy.
        await scroller.evaluate(el => {
          el.scrollTop = el.scrollHeight - el.clientHeight - 40;
        });
        await settle(page);
        await scroller.evaluate(el => {
          el.scrollTop = el.scrollHeight;
        });
        await settle(page);
        assert.equal(
          await nav.getByRole('button', { name: /short-last\.ts/ }).getAttribute('aria-pressed'),
          'true',
          `[${theme}] manual scroll to bottom should re-engage bottom scroll-spy on last file`,
        );

        // Clicking file 1 jumps cleanly back to top.
        await nav.getByRole('button', { name: /DiffToolbar\.tsx/ }).click();
        await settle(page);
        const jumpedBack = await scroller.evaluate(el => el.scrollTop <= 2);
        assert.equal(jumpedBack, true, `[${theme}] clicking file 1 should jump back to top`);
        assert.equal(
          await nav.getByRole('button', { name: /DiffToolbar\.tsx/ }).getAttribute('aria-pressed'),
          'true',
        );

        // 6. Zero console errors, zero page errors, zero horizontal page overflow.
        const pageOverflow = await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth);
        assert.equal(pageOverflow, false, `[${theme}] 1440px must have no horizontal page overflow`);
        assert.deepEqual(consoleErrors, [], `[${theme}] 1440px console errors`);
        assert.deepEqual(pageErrors, [], `[${theme}] 1440px page errors`);
        await page.close();
      }

      // Mobile 390px verification
      {
        const { page, consoleErrors, pageErrors } = await openDiffPage(browser, origin, {
          width: 390,
          height: 844,
          theme,
        });

        const diffRegion = page.getByRole('region', { name: 'Changed files', exact: true });
        const scroller = diffRegion.locator('[data-diff-scroller]');
        const picker = page.getByRole('button', { name: /^Changed files: / });
        assert.equal(
          await picker.getAttribute('aria-label'),
          'Changed files: src/components/DiffToolbar.tsx, 1 of 7',
          `[${theme}] mobile picker starts at 1 of 7`,
        );

        // Scroll into file 2 -> mobile picker label updates to 2 of 7.
        await scroller.evaluate(el => {
          const sec2 = el.querySelector('section[data-diff-file="src/ReleaseDiff.tsx"]');
          el.scrollTop = sec2.getBoundingClientRect().top - el.getBoundingClientRect().top + el.scrollTop + 20;
        });
        await settle(page);
        assert.equal(
          await picker.getAttribute('aria-label'),
          'Changed files: src/ReleaseDiff.tsx, 2 of 7',
          `[${theme}] mobile picker should update via scroll-spy to 2 of 7`,
        );

        if (captureAfterDir) {
          await page.screenshot({
            path: path.join(captureAfterDir, `after-mobile-${theme}.png`),
            fullPage: false,
            animations: 'disabled',
          });
        }

        // Open mobile picker and click file 4 -> jumps directly and updates picker to 4 of 7.
        await picker.click();
        await page
          .getByRole('navigation', { name: 'Changed files', exact: true })
          .getByRole('button', { name: /useScrollSpy\.ts/ })
          .click();
        await settle(page);
        assert.equal(
          await picker.getAttribute('aria-label'),
          'Changed files: src/hooks/useScrollSpy.ts, 4 of 7',
          `[${theme}] mobile picker click should update to 4 of 7`,
        );

        const pageOverflow = await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth);
        assert.equal(pageOverflow, false, `[${theme}] 390px must have no horizontal page overflow`);
        assert.deepEqual(consoleErrors, [], `[${theme}] 390px console errors`);
        assert.deepEqual(pageErrors, [], `[${theme}] 390px page errors`);
        await page.close();
      }
    }
    console.log(
      'PASS release-diff-continuous-scroll: continuous multi-file scroll, sticky headers, scroll-spy, click-to-jump, TOO_LARGE inline, Light & Dark at 1440px & 390px.',
    );
  }
} finally {
  await browser.close();
  server.httpServer.close();
}
