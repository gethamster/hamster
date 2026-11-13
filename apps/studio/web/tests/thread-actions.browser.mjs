// The thread's own no-form actions, through the real app: a failure toasts under the action's own
// id and only that action's next success dismisses it; an outcome not known (503) shows one line
// under the thread's header, never a toast, until the next good read of the thread or the next
// action; the line is never covered, at five widths.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceThemes, settle, threadId, threadSnapshot } from './thread-activity-fixture.mjs';
import { noToast, toastWith } from './toasts.mjs';

const fixture = await createActivityFixture();
let version = 0;
const errors = [];
const proposal = { fileId: 'guide', revision: 2, file: { path: 'docs/guide.md', content: 'Use the shared toast helper.' }, applicability: null, current: true };
const snapshot = (options = {}, extra = {}) => ({ ...threadSnapshot({ version: ++version, ...options }), knowledgeProposals: [proposal],
  members: [{ id: 'owner', name: 'Owner', role: 'owner' }], ...extra });
const until = async (predicate, message) => {
  const deadline = Date.now() + 15000;
  while (!predicate() && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve, 20));
  assert.ok(predicate(), message);
};
const unavailable = 'Studio is temporarily unavailable (503). Try again in a few minutes.';
const live = (page, text) => page.waitForFunction(text => [...document.querySelectorAll('li[data-sonner-toast]')]
  .some(item => item.textContent.includes(text) && item.dataset.removed !== 'true'), text, { timeout: 2000 });
const gone = (page, text) => page.waitForFunction(text => ![...document.querySelectorAll('li[data-sonner-toast]')]
  .some(item => item.textContent.includes(text) && item.dataset.removed !== 'true'), text, { timeout: 2000 });

const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
try {
  async function open(viewport = { width: 1440, height: 1000 }, seed, seedArgument) {
    const page = await browser.newPage({ viewport });
    page.setDefaultTimeout(12000);
    page.on('pageerror', error => errors.push(error.message));
    await page.route(url => url.pathname === '/api/v1/organizations/org/users', route => route.fulfill({ json: [{ id: 'owner', name: 'Owner' }, { id: 'teammate', name: 'Teammate' }] }));
    if (seed) await page.addInitScript(seed, seedArgument);
    fixture.set(snapshot());
    await page.goto(`${fixture.base}#thread=${threadId}`);
    await page.getByText('Thread detail loaded', { exact: true }).first().waitFor();
    return page;
  }
  const line = page => page.locator('.detail-pane p.thread-uncertain[role="alert"]');
  const decide = async page => {
    const disclosure = page.getByText('Review decision: guide.md');
    if (!await page.getByRole('button', { name: 'Accept this exact revision' }).isVisible()) await disclosure.click();
    await page.getByRole('button', { name: 'Accept this exact revision' }).click();
  };
  const addTeammate = async page => {
    await page.getByRole('button', { name: 'Add person' }).click();
    await page.getByRole('option', { name: /Teammate/ }).click();
  };

  // Proposal decision (A27): a 4xx toasts under work:proposal-decision and the shared work block
  // stays; the next good decision dismisses it. Add person (A11): a 4xx toasts under
  // thread:add-participant, which a good proposal decision leaves, and the next good add dismisses.
  {
    const page = await open();
    const decisionFailure = 'This revision was already decided.';
    fixture.command(snapshot(), { status: 409, error: { error: decisionFailure } });
    await decide(page);
    await live(page, decisionFailure);
    assert.equal(await page.getByRole('region', { name: 'Shared team work' }).count(), 1, 'The shared work block stays after a failed decision');
    assert.equal(await page.locator('.detail-pane [role="alert"]').filter({ hasText: decisionFailure }).count(), 0, 'The failure is not also inline');
    await evidenceThemes(page, 'proposal-decision-failed-toast');
    fixture.command(snapshot());
    await decide(page);
    await gone(page, decisionFailure);

    await page.getByRole('button', { name: 'Open work panel' }).click();
    await page.getByRole('button', { name: 'People', exact: true }).click();
    const addFailure = 'Teammate is not in this organization.';
    fixture.command(snapshot(), { status: 422, error: { error: addFailure } });
    await addTeammate(page);
    await live(page, addFailure);
    assert.equal(await page.getByRole('dialog', { name: 'Add person to thread' }).count(), 1, 'The picker stays open after a failed add');
    await page.keyboard.press('Escape');
    fixture.command(snapshot());
    await page.getByRole('button', { name: 'Close page' }).click();
    await decide(page);
    await until(() => fixture.commands.at(-1)?.action === 'accept_knowledge', 'A good decision was sent');
    await settle(page);
    await live(page, addFailure);
    await page.getByRole('button', { name: 'Open work panel' }).click();
    await page.getByRole('button', { name: 'People', exact: true }).click();
    fixture.command(snapshot({}, { members: [{ id: 'owner', name: 'Owner', role: 'owner' }, { id: 'teammate', name: 'Teammate', role: 'member' }] }));
    await addTeammate(page);
    await gone(page, addFailure);
    await page.close();
  }

  // An outcome not known (503) of a proposal decision: the line under the header says so, with no
  // toast; the next good read of the thread clears it, and so does the next action when it starts.
  {
    const page = await open();
    fixture.command(snapshot(), { status: 503, error: { error: unavailable } });
    await decide(page);
    await line(page).filter({ hasText: unavailable }).waitFor();
    await noToast(page, 'An uncertain decision does not toast');
    await evidenceThemes(page, 'thread-uncertain-line');
    const reads = fixture.reads.detail;
    await until(() => fixture.reads.detail > reads, 'A later read of the thread');
    await line(page).waitFor({ state: 'detached' });

    fixture.command(snapshot(), { status: 503, error: { error: unavailable } });
    await decide(page);
    await line(page).waitFor();
    fixture.command(snapshot(), { hold: true });
    await decide(page);
    await settle(page);
    assert.equal(await line(page).count(), 0, 'The next action clears the line when it starts');
    fixture.releaseCommands();
    await page.close();
  }

  // The line is never covered: at five widths it sits under the header, clear of the header's
  // controls, and clear of a toast lifted above the composer.
  for (const viewport of [{ width: 1440, height: 900 }, { width: 900, height: 900 }, { width: 600, height: 900 }, { width: 599, height: 900 }, { width: 390, height: 844 }]) {
    const page = await open(viewport);
    fixture.command(snapshot(), { status: 503, error: { error: unavailable } });
    await decide(page);
    await line(page).waitFor();
    await page.evaluate(async () => (await import('/src/components/ui/sonner.tsx')).toast.error('A toast while the line shows, long enough for two lines at the narrowest width.', { id: 'geometry', duration: Infinity }));
    await settle(page);
    await page.waitForFunction(() => !document.getAnimations().some(animation => animation.playState === 'running' && animation.effect?.target?.closest?.('[data-sonner-toaster]')));
    const boxes = await page.evaluate(() => {
      const box = element => element.getBoundingClientRect().toJSON();
      const line = document.querySelector('.detail-pane p.thread-uncertain');
      const { left, top, height } = line.getBoundingClientRect();
      return {
        line: box(line),
        header: box(line.previousElementSibling),
        toasts: [...document.querySelectorAll('li[data-sonner-toast]:not([data-removed="true"])')].map(box),
        topmost: !!document.elementFromPoint(left + 2, top + height / 2)?.closest('p.thread-uncertain'),
      };
    });
    const overlaps = (a, b) => a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom;
    assert.ok(boxes.line.top >= boxes.header.bottom, `At ${viewport.width} px the line sits under the header (line ${boxes.line.top}, header ${boxes.header.bottom})`);
    for (const toast of boxes.toasts) assert.equal(overlaps(boxes.line, toast), false, `At ${viewport.width} px no toast covers the line`);
    assert.ok(boxes.topmost, `At ${viewport.width} px nothing covers the line`);
    if (viewport.width === 1440 || viewport.width === 390) await evidenceThemes(page, `thread-uncertain-line-${viewport.width}`);
    await page.close();
  }

  // Copy for an assistant (A15): a refused clipboard toasts under assistant:copy; a good copy says
  // so in a toast of its own. No control in the thread opens this view today; it opens from the
  // view state the page keeps.
  {
    // The view state the page keeps, written before each load (the page itself rewrites it as it leaves).
    const page = await open(undefined, ([key, value]) => {
      sessionStorage.setItem(key, value);
      navigator.clipboard.writeText = () => Promise.reject(new DOMException('Write permission denied.', 'NotAllowedError'));
    }, [`studio-thread-view:owner:${threadId}`, JSON.stringify({ view: 'handoff', draft: '', scroll: 0 })]);
    const copy = page.getByRole('button', { name: 'Copy for ChatGPT' });
    await copy.click();
    await live(page, 'Clipboard unavailable. Select and copy the context below.');
    await evidenceThemes(page, 'copy-refused-toast');
    await page.evaluate(() => { navigator.clipboard.writeText = () => Promise.resolve(); });
    await copy.click();
    await live(page, 'Prompt copied.');
    await gone(page, 'Clipboard unavailable.');
    await page.close();
  }

  assert.deepEqual(errors, []);
  console.log('No-form thread actions toast under their own ids; an uncertain outcome shows under the header.');
} finally {
  await browser.close();
  await fixture.close?.();
}
