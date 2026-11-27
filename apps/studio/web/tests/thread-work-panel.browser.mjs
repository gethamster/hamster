// The thread keeps work beside the conversation on desktop and in a shared inset mobile Sheet.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceThemes, threadId, threadSnapshot } from './thread-activity-fixture.mjs';

const fixture = await createActivityFixture();
let browser;
const errors = [];
const title = 'Retry checkout payments once';
const artifact = { id: 'artifact-1', documentId: 'artifact-1', fileId: 'file-1', threadId, kind: 'decision', title,
  path: 'decisions/retry-checkout.md', status: 'draft', reviews: [], pinned: false, revision: 0, version: 1,
  knowledgeRevision: 'rev-1', sequence: 1, body: 'A failed payment is retried once.',
  content: `---\ntype: decision\ntitle: ${title}\n---\n\n# ${title}\n\nA failed payment is retried once.`,
  permissions: { read: true }, at: '2026-11-12T12:01:00.000Z', messages: [], producer: 'Studio', versions: [], reviewEvents: [], conversationId: null };
const snapshot = { ...threadSnapshot({ delegated: false }), members: [{ id: 'owner', name: 'Owner', role: 'owner' }, { id: 'grace', name: 'Grace Hopper', role: 'member' }],
  records: { events: [], artifacts: [artifact], prototypes: [], releases: [], approvals: [] } };
fixture.set(snapshot);

try {
  browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
  const context = await browser.newContext({ viewport: { width: 1440, height: 1000 } });
  const page = await context.newPage();
  page.setDefaultTimeout(10000);
  page.on('pageerror', error => errors.push(error.message));
  await page.route('**/api/v1/projects/*/knowledge/documents/*', route => route.fulfill({ contentType: 'application/json', body: JSON.stringify({ revision: 'rev-1', head: 'rev-1', canDecide: false, canEdit: false, document: { id: 'artifact-1', revision: 'rev-1', path: artifact.path, title, type: 'decision', standing: 'reference', content: artifact.content }, proposedBy: { actor: 'Owner', actorId: 'owner', at: artifact.at }, history: [], receipts: [], links: { outgoing: [], backlinks: [], unresolved: [] }, sharedWith: [] }) }));
  const capture = name => evidenceThemes(page, `thread-work-${name}`, { fullPage: false });
  const chat = page.locator('[data-panel-id="chat"]');
  const work = page.locator('[data-panel-id="page"]');
  const composer = chat.getByRole('combobox');
  const noInlineWork = async () => {
    assert.equal(await chat.getByRole('region', { name: 'Artifacts', exact: true }).count(), 0, 'Artifacts stay out of the conversation');
    assert.equal(await chat.getByRole('region', { name: 'People', exact: true }).count(), 0, 'People stay out of the conversation');
  };
  await page.goto(`${fixture.base}#thread=${threadId}`);
  await work.getByRole('region', { name: 'Artifacts', exact: true }).waitFor();
  await work.getByRole('region', { name: 'Artifacts', exact: true }).waitFor();
  await noInlineWork();
  assert.equal(await work.locator('.pane-content').evaluate(el => getComputedStyle(el).paddingLeft), '12px', 'Work uses the shared compact panel inset');
  assert.equal(await chat.getByRole('button', { name: 'Pin to menu', exact: true }).count(), 0, 'The pin belongs inside work, not the conversation header');
  const desktopPin = work.getByRole('button', { name: 'Pin to menu', exact: true });
  fixture.command({ ...snapshot, version: 2, pinned: true });
  await desktopPin.click();
  await page.waitForFunction(() => document.querySelector('[data-panel-id="page"] [aria-label="Pin to menu"]')?.getAttribute('aria-pressed') === 'true');
  fixture.command({ ...snapshot, version: 3, pinned: false });
  await desktopPin.click();
  await page.waitForFunction(() => document.querySelector('[data-panel-id="page"] [aria-label="Pin to menu"]')?.getAttribute('aria-pressed') === 'false');
  await composer.fill('Keep this draft while reading work.');
  const openHeading = await chat.getByRole('heading', { level: 1 }).boundingBox();
  await capture('desktop-open');
  await work.getByRole('button', { name: 'Close page', exact: true }).click();
  await page.getByRole('button', { name: 'Open work panel', exact: true }).waitFor();
  const closedHeading = await chat.getByRole('heading', { level: 1 }).boundingBox();
  assert.ok(Math.abs(openHeading.x - closedHeading.x) < 1 && Math.abs(openHeading.y - closedHeading.y) < 1,
    `The header stays anchored when work closes: ${JSON.stringify({ openHeading, closedHeading })}`);
  await noInlineWork();
  await capture('desktop-closed');
  await page.reload();
  await page.getByRole('button', { name: 'Open work panel', exact: true }).waitFor();
  assert.equal(await work.isVisible(), false, 'An explicitly closed desktop panel stays closed');
  await page.getByRole('button', { name: 'Open work panel', exact: true }).click();
  const desktopArtifact = work.getByRole('region', { name: 'Artifacts', exact: true }).getByRole('button', { name: `${title} Reference`, exact: true });
  assert.equal(await work.getByRole('button', { name: 'Open', exact: true }).count(), 0, 'Artifact rows need no separate Open button');
  await desktopArtifact.focus();
  await page.keyboard.press('Enter');
  await work.getByText('A failed payment is retried once.', { exact: true }).waitFor();
  const toolbar = work.locator('.knowledge-document-toolbar');
  const toolbarBounds = await toolbar.evaluate(element => ({ tabs: element.querySelector('.page-tabs').getBoundingClientRect().right, actions: element.querySelector('.panel-content-actions').getBoundingClientRect().left }));
  assert.ok(toolbarBounds.tabs <= toolbarBounds.actions, `Document tabs reserve room for actions: ${JSON.stringify(toolbarBounds)}`);
  await toolbar.getByRole('button', { name: 'Versions', exact: true }).focus();
  await page.keyboard.press('Enter');
  assert.equal(await toolbar.getByRole('button', { name: 'Versions', exact: true }).getAttribute('aria-pressed'), 'true');
  await toolbar.getByRole('button', { name: 'Document', exact: true }).click();
  assert.equal(await work.getByRole('button', { name: 'Back', exact: true }).count(), 0);
  assert.equal(await work.getByRole('button', { name: 'More document actions', exact: true }).count(), 0);
  const insets = await work.locator('.knowledge-document').evaluate(element => { const byline = element.querySelector('[data-testid=document-byline]'); return { title: element.querySelector('.inline-document-title').getBoundingClientRect().x, byline: byline.getBoundingClientRect().x + parseFloat(getComputedStyle(byline).paddingLeft), body: element.querySelector('.inline-document-body').getBoundingClientRect().x }; });
  assert.ok(Math.abs(insets.title - insets.byline) < 1 && Math.abs(insets.body - insets.byline) < 1, `Shared document title/byline/body align: ${JSON.stringify(insets)}`);
  assert.match(await work.getByTestId('document-byline').textContent(), /Proposed by you/, 'The byline names the viewer as you');
  await capture('desktop-document');
  await work.getByRole('button', { name: 'Close knowledge', exact: true }).click();
  await work.getByRole('tab', { name: 'People', exact: true }).click();
  await work.getByRole('region', { name: 'People', exact: true }).waitFor();
  assert.equal(await work.getByRole('heading', { name: 'People', exact: true }).count(), 0);
  assert.equal(await work.locator('.thread-work-body .page-content').evaluate(el => getComputedStyle(el).paddingLeft), '0px', 'People has no extra nested page padding');
  assert.equal(await work.getByRole('button', { name: 'Add person', exact: true }).innerText(), '');
  assert.equal(await composer.inputValue(), 'Keep this draft while reading work.');
  await capture('desktop-returned-from-document');

  // A fresh mobile visit leaves the conversation visible even with desktop's remembered open state.
  await page.setViewportSize({ width: 390, height: 844 });
  await page.reload();
  await page.getByRole('button', { name: 'Open work panel', exact: true }).waitFor();
  await page.getByRole('dialog', { name: 'Thread work', exact: true }).waitFor({ state: 'hidden' });
  await noInlineWork();
  await capture('mobile-closed');
  await page.getByRole('button', { name: 'Open work panel', exact: true }).click();
  const drawer = page.getByRole('dialog', { name: 'Thread work', exact: true });
  await drawer.waitFor();
  await page.waitForFunction(() => Math.abs((document.querySelector('.work-drawer')?.getBoundingClientRect().x ?? Infinity) - 8) < 1);
  const box = await drawer.boundingBox();
  assert.ok(Math.abs(box.x - 8) < 1 && Math.abs(box.y - 48) < 1 && Math.abs(box.width - 374) < 1, `The work drawer shares the inset frame below navigation: ${JSON.stringify(box)}`);
  await drawer.getByRole('region', { name: 'Artifacts', exact: true }).waitFor();
  assert.equal(await drawer.getByRole('button', { name: 'Pin to menu', exact: true }).count(), 1, 'The same pin control is inside the mobile work drawer');
  assert.equal(await drawer.getByRole('heading', { name: 'Artifacts', exact: true }).count(), 0);
  assert.equal(await drawer.getByText(artifact.path, { exact: true }).count(), 0);
  assert.equal(await drawer.evaluate(element => element.contains(document.activeElement)), true, 'Opening work moves keyboard focus into the drawer');
  await capture('mobile-open');
  await drawer.getByRole('region', { name: 'Artifacts', exact: true }).getByRole('button', { name: `${title} Reference`, exact: true }).click();
  await drawer.getByText('A failed payment is retried once.', { exact: true }).waitFor();
  await capture('mobile-document');
  await drawer.getByRole('button', { name: 'Close knowledge', exact: true }).click();
  await drawer.getByRole('tab', { name: 'People', exact: true }).click();
  await drawer.getByRole('region', { name: 'People', exact: true }).waitFor();
  await capture('mobile-returned-from-document');
  await drawer.getByRole('button', { name: 'Add person', exact: true }).click();
  const peopleSearch = page.getByRole('combobox', { name: 'Add teammates…', exact: true });
  await peopleSearch.waitFor();
  await page.waitForFunction(element => element === document.activeElement, await peopleSearch.elementHandle());
  assert.equal(await peopleSearch.evaluate(element => element === document.activeElement), true, 'The People picker focuses its search inside the work drawer');
  await page.keyboard.press('Escape');
  await peopleSearch.waitFor({ state: 'hidden' });
  assert.equal(await drawer.isVisible(), true, 'Escape closes the nested picker before the work drawer');
  await drawer.getByRole('tab', { name: 'Links', exact: true }).click();
  assert.equal(await drawer.getByRole('heading', { name: 'Links', exact: true }).count(), 0);
  assert.equal(await drawer.getByRole('button', { name: 'Add link', exact: true }).innerText(), '');
  await drawer.getByRole('button', { name: 'Add link', exact: true }).click();
  await drawer.getByRole('textbox', { name: 'Link URL' }).waitFor();
  await drawer.getByRole('button', { name: 'Cancel', exact: true }).click();
  await capture('mobile-links');
  await drawer.getByRole('tab', { name: 'Activity', exact: true }).click();
  assert.equal(await drawer.getByRole('heading', { name: 'Activity', exact: true }).count(), 0);
  await capture('mobile-history');
  await page.keyboard.press('Tab');
  await page.keyboard.press('Shift+Tab');
  assert.equal(await drawer.evaluate(element => element.contains(document.activeElement)), true, 'Keyboard focus stays inside work');
  await page.keyboard.press('Escape');
  await drawer.waitFor({ state: 'hidden' });
  await page.getByRole('button', { name: 'Open work panel', exact: true }).waitFor();
  assert.equal(await page.evaluate(() => document.activeElement?.getAttribute('aria-label')), 'Open work panel', 'Closing work returns focus to its opener');
  assert.equal(await composer.inputValue(), 'Keep this draft while reading work.');
  await noInlineWork();
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  await page.getByRole('button', { name: 'Open work panel', exact: true }).click();
  await drawer.getByRole('button', { name: 'Close page', exact: true }).click();
  await drawer.waitFor({ state: 'hidden' });
  assert.equal(await composer.inputValue(), 'Keep this draft while reading work.');
  // A current-main revision line still opens its exact version diff, with the shared close interaction.
  await page.route(url => url.pathname.endsWith('/knowledge/documents/artifact-1') && url.searchParams.has('revision'), route => {
    const before = new URL(route.request().url()).searchParams.get('revision') === 'rev-before';
    return route.fulfill({ json: { document: { content: before ? 'Never retry a payment.' : 'Retry a payment once.' } } });
  });
  fixture.set({ ...snapshot, version: 4, conversation: [{ entryId: 'revision-1', kind: 'revision', at: '2026-11-12T12:02:00Z',
    summary: 'Grace revised the payment policy', by: { memberId: 'grace', name: 'Grace Hopper' }, to: [],
    about: { kind: 'document', id: artifact.id, title }, data: { revision: 'rev-after', documentId: artifact.id, previousRevision: 'rev-before', previousDocumentId: artifact.id } }] });
  await page.reload();
  await page.getByText('Grace revised the payment policy', { exact: true }).waitFor();
  await page.getByText('View changes', { exact: true }).click();
  await drawer.getByLabel('Changes from the previous version').waitFor();
  await drawer.getByLabel('Changes from the previous version').getByText('Never retry a payment.', { exact: false }).waitFor();
  await drawer.getByRole('button', { name: 'Current version', exact: true }).click();
  await drawer.getByText('A failed payment is retried once.', { exact: true }).waitFor();
  await drawer.getByRole('button', { name: 'Close knowledge', exact: true }).click();
  await drawer.getByRole('region', { name: 'Artifacts', exact: true }).waitFor();
  // A real populated mobile drawer must scroll its list, without moving the toolbar or frame.
  const denseArtifacts = Array.from({ length: 36 }, (_, index) => ({ ...artifact,
    id: `dense-${index + 1}`, documentId: `dense-${index + 1}`, fileId: `dense-file-${index + 1}`,
    title: `Payment policy ${String(index + 1).padStart(2, '0')}`,
  }));
  await page.route('**/api/v1/projects/*/knowledge/documents/dense-*', route => {
    const document = denseArtifacts.find(item => item.id === new URL(route.request().url()).pathname.split('/').at(-1));
    return route.fulfill({ json: { revision: 'rev-1', head: 'rev-1', canDecide: false, canEdit: false,
      document: { id: document.id, revision: 'rev-1', path: document.path, title: document.title, type: 'decision', standing: 'reference', content: `# ${document.title}\n\nDense policy document opens correctly.` },
      history: [], receipts: [], links: { outgoing: [], backlinks: [], unresolved: [] }, sharedWith: [] } });
  });
  fixture.set({ ...snapshot, version: 5, records: { ...snapshot.records, artifacts: denseArtifacts } });
  await page.goto('about:blank');
  await page.goto(`${fixture.base}#thread=${threadId}`);
  if (!await drawer.isVisible()) await page.getByRole('button', { name: 'Open work panel', exact: true }).click();
  await drawer.getByRole('region', { name: 'Artifacts', exact: true }).waitFor();
  await page.waitForFunction(() => { const frame = document.querySelector('.work-drawer')?.getBoundingClientRect(); return frame && Math.abs(frame.x - 8) < 1 && Math.abs(frame.y - 48) < 1; });
  const denseList = drawer.getByRole('list', { name: 'Artifacts', exact: true });
  assert.equal(await denseList.getByRole('listitem').count(), denseArtifacts.length);
  const scrollOwner = drawer.locator('.thread-work-body');
  const beforeScroll = await scrollOwner.evaluate(element => ({ client: element.clientHeight, height: element.scrollHeight, top: element.scrollTop }));
  assert.ok(beforeScroll.height > beforeScroll.client + 500, `The shared list scroll owner receives dense content: ${JSON.stringify(beforeScroll)}`);
  const fixedControls = [drawer, drawer.getByRole('tablist'), drawer.getByRole('button', { name: 'Pin to menu', exact: true }), drawer.getByRole('button', { name: 'Close page', exact: true }), chat.locator('h1')];
  const fixedBefore = await Promise.all(fixedControls.map(control => control.boundingBox()));
  const viewport = await scrollOwner.boundingBox();
  await page.mouse.move(viewport.x + viewport.width / 2, viewport.y + viewport.height / 2);
  await page.mouse.wheel(0, 2500);
  await page.waitForFunction(element => element.scrollTop > 500, await scrollOwner.elementHandle());
  const lastRow = denseList.getByRole('button', { name: 'Payment policy 36 Reference', exact: true });
  await page.waitForFunction(([row, owner]) => { const r = row.getBoundingClientRect(); const v = owner.getBoundingClientRect(); return r.top >= v.top && r.bottom <= v.bottom; }, [await lastRow.elementHandle(), await scrollOwner.elementHandle()]);
  const fixedAfter = await Promise.all(fixedControls.map(control => control.boundingBox()));
  fixedBefore.forEach((before, index) => assert.ok(Math.abs(before.x - fixedAfter[index].x) < 1 && Math.abs(before.y - fixedAfter[index].y) < 1, `Dense list scrolling keeps toolbar/frame/title anchored: ${index} ${JSON.stringify({ before, after: fixedAfter[index] })}`));
  await capture('mobile-dense-list-scrolled');
  await lastRow.click();
  await drawer.getByText('Dense policy document opens correctly.', { exact: true }).waitFor();
  await drawer.getByRole('button', { name: 'Close knowledge', exact: true }).click();
  await denseList.getByRole('button', { name: 'Payment policy 01 Reference', exact: true }).waitFor();
  assert.equal(await denseList.getByRole('listitem').count(), denseArtifacts.length, 'Closing the document returns the complete dense list');
  assert.deepEqual(errors, []);
  console.log('thread work panel desktop/mobile checks passed');
} finally {
  await browser?.close();
  await fixture.close();
}
