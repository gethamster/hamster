import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer, preview } from 'vite';
import { BROWSER, SURFACES, fillBot, flowCast, indexHash, lane, parseIndexHash, seen, splice } from '../src/mcp-apps-index.mjs';
import { parseEvalCatalog } from '../src/eval-catalog.mjs';
import { JOURNEY_PARTS, getJourneyPart, MAP_STATE_NAMES, OPERATION_KINDS, PROOF_STATES } from '../src/MapLanguage.mjs';
import { buildToolIndex } from '../src/mcp-surface-index.mjs';
import { buildJourneyFlow, MATRIX_CALL_MARKS } from '../src/journey-flow.mjs';

// The flow files, in the page's order, and our journey's words as the page reads them with no platform selected.
const flowsDir = new URL('../src/flows/', import.meta.url);
const FLOW_FILES = Object.fromEntries(readdirSync(flowsDir).filter(name => /^\d+-.+\.json$/.test(name))
  .sort((a, b) => a.localeCompare(b, undefined, { numeric: true })).map(name => [name, JSON.parse(readFileSync(new URL(name, flowsDir), 'utf8'))]));
const FLOWS = Object.values(FLOW_FILES);
const BOTS = JSON.parse(readFileSync(new URL('bots.json', flowsDir), 'utf8'));
const MCP_SURFACE = JSON.parse(readFileSync(new URL('mcp-surface.json', flowsDir), 'utf8'));
const OVERVIEW = JSON.parse(readFileSync(new URL('overview.json', flowsDir), 'utf8'));
const OVERVIEW_BOXES = OVERVIEW.strips.flatMap(strip => strip.boxes);
const OVERVIEW_LINKS = Object.fromEntries(OVERVIEW_BOXES.map(box => [box.id,
  indexHash({ tab: 'flows', sub: 'web', artboard: 'overview', flow: '', step: 1, platform: '', splices: false, overviewStep: box.id }),
]));
const INVITES = parseEvalCatalog(
  readFileSync(new URL('../../docs/invite-eval-contracts.md', import.meta.url), 'utf8'),
  readFileSync(new URL('../../evals/invite/results.md', import.meta.url), 'utf8'));
const LEARNING = parseEvalCatalog(
  readFileSync(new URL('../../docs/learning-eval-contracts.md', import.meta.url), 'utf8'),
  readFileSync(new URL('../../evals/learning/results.md', import.meta.url), 'utf8'));
const TEAM = parseEvalCatalog(
  readFileSync(new URL('../../docs/team-eval-contracts.md', import.meta.url), 'utf8'),
  readFileSync(new URL('../../evals/team/results.md', import.meta.url), 'utf8'));
const JOURNEY_FLOW = buildJourneyFlow({
  map: MCP_SURFACE.flowMap, actions: OVERVIEW_BOXES, actors: OVERVIEW.actors,
  groups: OVERVIEW.strips.map(group => ({ id: group.id, name: group.name ?? group.id, side: Boolean(group.optional), actions: group.boxes.map(box => box.id) })),
  catalog: MCP_SURFACE, flowFiles: FLOW_FILES,
});
const STEP_PANELS = JOURNEY_FLOW.byId;
const emptyPane = action => action.conversation.length === 0 && !action.moves.some(move => move.kind === 'call');
const TOOL_INDEX = buildToolIndex(MCP_SURFACE, FLOW_FILES, JOURNEY_FLOW.byStep);
const PERMISSION = parseEvalCatalog(
  readFileSync(new URL('../../docs/permission-eval-contracts.md', import.meta.url), 'utf8'),
  readFileSync(new URL('../../evals/permission/results.md', import.meta.url), 'utf8'));
const COLLABORATION = parseEvalCatalog(
  readFileSync(new URL('../../docs/collaboration-eval-contracts.md', import.meta.url), 'utf8'),
  readFileSync(new URL('../../evals/collaboration/results.md', import.meta.url), 'utf8'),
  JSON.parse(readFileSync(new URL('../src/collaboration-evidence.json', import.meta.url), 'utf8')));
const ours = (flow, text, step, platform) => fillBot(text, BOTS.platforms, { cast: step?.cast ?? flowCast(flow), selected: platform });
const operationKey = operation => `${operation.server}:${operation.name}`;
const canonicalLabel = operation => operation.surface === 'path'
  ? `${operation.verb} ${operation.path.split(/[?\[]/, 1)[0]}` : operation.name;
const expectedException = operation => {
  if (operation.availability[0]) return MAP_STATE_NAMES[operation.availability[0]];
  return ['destructive', 'handoff'].includes(operation.kind) ? OPERATION_KINDS[operation.kind] : null;
};
const callsForStep = (flow, step) => TOOL_INDEX.byStep[`${flow.id}#${step.id}`];
const callsForFlow = flow => TOOL_INDEX.byFlow[flow.id];
const assertFlowCalls = (id, action, context) => {
  const authored = MCP_SURFACE.flowMap.actions[id];
  assert.deepEqual(action.calls.tools.map(operationKey),
    [...new Set(authored.moves.filter(move => move.kind === 'call').map(move => move.call.operation))],
    `${context}: only authored calls appear, never broader inventory associations`);
};
const assertMissingDetails = async (rows, expected, context) => {
  assert.equal(await rows.count(), expected.length, context);
  for (const [index, item] of expected.entries()) {
    const row = rows.nth(index);
    const summary = row.locator('summary');
    if (!item.description) {
      assert.equal(await summary.count(), 0, `${context}: no invented missing-call explanation`);
      continue;
    }
    assert.equal(await summary.count(), 1, `${context}: missing tool call explains its limitation`);
    assert.equal(await row.evaluate(element => (element.matches('details') ? element : element.querySelector('details')).open),
      false, `${context}: explanation is closed on arrival`);
    const description = row.getByText(item.description, { exact: true });
    assert.equal(await description.isVisible(), false, context);
    await summary.focus();
    await page.keyboard.press('Enter');
    await description.waitFor();
    assert.equal(await description.textContent(), item.description, `${context}: keyboard reveals the canonical explanation`);
    await page.keyboard.press('Enter');
    assert.equal(await description.isVisible(), false, `${context}: keyboard closes the explanation`);
    await summary.evaluate(element => element.blur());
  }
};
const assertToolCalls = async (scope, expected, context) => {
  const block = scope.locator('[data-tool-calls]');
  const hasCalls = Boolean(expected.tools.length || expected.missing.length || expected.unresolved?.length || expected.groups?.length);
  assert.equal(await block.count(), Number(hasCalls), `${context}: one Tool calls display`);
  assert.equal(await scope.locator('.mcp-index-chat-calls').count(), 0, `${context}: no old per-turn calls disclosure`);
  if (!hasCalls) return;
  await block.getByRole('heading', { name: 'Tool calls', exact: true }).waitFor();
  assert.deepEqual(await block.locator('[data-operation]').evaluateAll(items => items.map(item => ({
    key: `${item.dataset.server}:${item.dataset.operation}`,
    label: item.querySelector('code').textContent,
    exception: item.querySelector('.mcp-tool-call-exception')?.textContent ?? null,
    card: item.hasAttribute('data-tool-card'), unmapped: item.hasAttribute('data-unmapped'),
    journeyMarks: item.querySelectorAll('.map-journey-tag, .map-proof-scale').length,
  }))), expected.tools.map(operation => ({
    key: operationKey(operation), label: canonicalLabel(operation), exception: expectedException(operation),
    card: false, unmapped: false, journeyMarks: 0,
  })), context);
  assert.equal(await block.locator('a[data-operation], a[data-capability-group]').count(), 0, `${context}: calls retain the step context instead of navigating to a catalog`);
  assert.deepEqual(await block.locator('.mcp-tool-call-missing').evaluateAll(items => items.map(item => ({
    name: item.querySelector('[data-missing-name]').textContent,
    built: item.dataset.built,
    border: getComputedStyle(item).borderTopStyle,
    state: [...item.querySelectorAll('.mcp-tool-call-exception')].map(signal => signal.textContent).join(' · '),
  }))), expected.missing.map(item => ({ name: item.name, built: 'false', border: 'dashed', state: MAP_STATE_NAMES.notBuilt })), context);
  await assertMissingDetails(block.locator('.mcp-tool-call-missing'), expected.missing, context);
  for (const call of expected.unresolved ?? []) await block.getByText(call, { exact: true }).waitFor();
  for (const group of expected.groups ?? []) {
    await block.getByText(group.name, { exact: true }).first().waitFor();
  }
};

const root = fileURLToPath(new URL('..', import.meta.url));
const previewMode = process.argv.includes('--preview');
const mode = previewMode ? 'production preview' : 'dev server';
const config = { root, cacheDir: process.env.STUDIO_DEV_COMPONENTS_CACHE_DIR,
  build: { outDir: process.env.STUDIO_DEV_COMPONENTS_PREVIEW_OUT_DIR || 'dist' } };
const server = previewMode
  ? await preview({ ...config, preview: { host: '127.0.0.1', port: 0 } })
  : await createServer({ ...config, server: { host: '127.0.0.1', port: 0 } });
if (!previewMode) await server.listen();
console.log(`Testing dev components with ${mode} at ${server.resolvedUrls.local[0]}`);
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage();
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(body) });
await page.context().route('**/api/**', route => reply(route, []));
await page.context().route('**/auth/session', route => reply(route, {
  user: { id: 'user-1', name: 'Local test' }, csrfToken: 'fixture',
  organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: false }],
  projects: [], canManageInstance: false,
}));

try {
  const viewVersion = readFileSync(new URL('../chatgpt-view-version', import.meta.url), 'utf8').trim();
  for (const [file, contentType] of [['view.js', 'text/javascript'], ['view.css', 'text/css']]) {
    const response = await fetch(new URL(`chatgpt/${viewVersion}/${file}`, server.resolvedUrls.local[0]));
    assert.equal(response.status, 200, `${mode}: ${file}`);
    assert.ok(response.headers.get('content-type')?.startsWith(contentType), `${mode}: ${file} content type`);
    assert.equal(response.headers.get('access-control-allow-origin'), '*', `${mode}: ${file} CORS`);
    assert.ok((await response.text()).trim(), `${mode}: ${file} is not empty`);
  }
  console.log(`PASS: ${mode} serves MCP card script and stylesheet with HTTP 200`);
  await page.goto(`${server.resolvedUrls.local[0]}#dev/components`);
  await page.getByRole('heading', { name: 'User journeys', exact: true }).waitFor();
  assert.equal(await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Journeys', exact: true }).getAttribute('aria-current'), 'page');
  const index = page.getByRole('navigation', { name: 'Artboards' });
  const overview = page.locator('[data-artboard="overview"]');
  await overview.waitFor();
  assert.equal(await index.locator('.nav-row').count(), FLOWS.length + 1);
  assert.equal(await index.locator('.nav-row').first().getAttribute('aria-current'), 'page');
  await index.locator('.nav-row').first().getByText(OVERVIEW.entryName, { exact: true }).waitFor();
  await overview.getByRole('heading', { name: OVERVIEW.title, exact: true }).waitFor();
  const overviewBoxes = OVERVIEW_BOXES;
  assert.equal(overviewBoxes.length, Object.keys(MCP_SURFACE.flowMap.actions).length, 'all mapped actions retain their cards');
  assert.ok(JOURNEY_FLOW.actions.every(action => action.opens), 'every mapped action opens, including narrator-only actions');
  const overviewStrips = overview.locator('.overview-strips');
  for (const box of overviewBoxes) {
    const places = STEP_PANELS[box.id].exitPlaces;
    const visiblePlaces = places.length > 3 ? places.slice(0, 2) : places;
    assert.deepEqual(await overview.locator(`[data-overview-box="${box.id}"] .journey-exit-place`).evaluateAll(marks =>
      marks.map(mark => ({ group: mark.dataset.group, place: mark.textContent.trim(), icon: mark.querySelector('svg')?.classList.contains(mark.dataset.group === 'off-platform' ? 'lucide-external-link' : 'lucide-app-window') }))),
    visiblePlaces.map(place => ({ group: place.group, place: place.label, icon: true })),
    `${box.id}: quiet place labels use only verified ownership exits`);
  }
  assert.equal(await overview.locator('.journey-out-of-bot-mark').count(), 0, 'classification markers are retired');
  assert.deepEqual(await overview.locator('.overview-exit-chip').evaluateAll(chips => chips.map(chip => ({
    group: chip.dataset.group, text: chip.textContent, pressed: chip.getAttribute('aria-pressed'),
  }))), JOURNEY_FLOW.exitChips.map(chip => ({ group: chip.id, text: `${chip.label}${chip.count}`, pressed: 'false' })));
  assert.deepEqual(await overview.locator('.overview-catches li').allTextContents(), OVERVIEW.catches);
  assert.equal(OVERVIEW.catches.filter(line => /deploy/i.test(line)).length, 1, 'one deployment catch, not duplicated per presentation');
  assert.equal(await overviewStrips.locator('[data-overview-box]').count(), overviewBoxes.length);
  assert.equal(await overview.locator('[data-overview-box]').count(), overviewBoxes.length,
    'only authored strip cards appear; there is no legacy top row');
  assert.deepEqual(await overviewStrips.locator('.overview-box-label').allTextContents(), overviewBoxes.map(box => box.label));
  const chartLabelFont = await overviewStrips.locator('.overview-box-label').evaluateAll(items =>
    Math.min(...items.map(item => parseFloat(getComputedStyle(item).fontSize))));
  const chartHrefs = new Map(await overviewStrips.locator('[data-overview-box]').evaluateAll(items =>
    items.map(item => [item.dataset.overviewBox, item.getAttribute('href')])));
  assert.deepEqual(await overviewStrips.locator('[data-overview-box]').evaluateAll(boxes => boxes.map(box => ({
    id: box.dataset.overviewBox, accessibleId: box.querySelector('.overview-box-meta .sr-only').textContent,
  }))), overviewBoxes.map(box => ({ id: box.id, accessibleId: box.id })));
  assert.deepEqual(await overview.locator('.overview-strips > section h3').evaluateAll(headings => headings.map(heading => heading.id)),
    OVERVIEW.strips.map(strip => `overview-strip-${strip.id}`));
  for (const strip of OVERVIEW.strips) {
    const section = overview.locator(`section[aria-labelledby="overview-strip-${strip.id}"]`);
    assert.equal(await section.locator('h3').getAttribute('id'), `overview-strip-${strip.id}`);
    assert.equal(await section.locator('h3').textContent(), getJourneyPart(strip.part).name);
    assert.equal(await section.getByRole('list', { name: getJourneyPart(strip.part).name, exact: true }).count(), 1);
    assert.deepEqual(await section.locator('[data-overview-box]').evaluateAll(boxes => boxes.map(box => box.dataset.overviewBox)),
      strip.boxes.map(box => box.id));
    assert.deepEqual(await section.locator('[data-overview-strip-optional]').allTextContents(), strip.optional ? [MAP_STATE_NAMES.optional] : []);
  }
  const usedProof = PROOF_STATES.filter(proof => overviewBoxes.some(box => box.built && box.proof === proof.id));
  assert.equal(await overview.locator('.map-legend').count(), 1);
  assert.deepEqual(await overview.locator('.map-legend-entry').allTextContents(),
    [...usedProof.map(proof => proof.label), ...(overviewBoxes.some(box => !box.built) ? [MAP_STATE_NAMES.notBuilt] : [])]);
  assert.equal(await overview.locator('.map-legend time').count(), 0);
  assert.equal(await overview.locator('.overview-zoom').count(), 0);
  assert.equal(await overview.locator('.overview-loop').count(), 0);
  const overviewRows = OVERVIEW.strips.map(strip => strip.boxes);
  assert.deepEqual(await overview.locator('.overview-row > li').evaluateAll(items => items.map(item => ({
    connector: !['none', 'normal'].includes(getComputedStyle(item, '::after').content),
    // A box off the path is set apart by a gap; one that breaks the path starts a new line of its strip.
    separated: parseFloat(getComputedStyle(item).marginInlineStart) > 0 || getComputedStyle(item).gridColumnStart === '1',
  }))), overviewRows.flatMap(row => row.map((box, index) => {
    const next = row[index + 1];
    return {
      connector: Boolean(next && !box.optional && !box.outsidePath && !next.optional && !next.outsidePath && !next.breakBefore),
      separated: Boolean(box.breakBefore || box.outsidePath),
    };
  })));
  assert.deepEqual(await overviewStrips.locator('[data-overview-box]').evaluateAll(items => items.map(item => {
    const actor = item.querySelector('.overview-box-actor');
    return {
      id: item.dataset.overviewBox,
      descendantAnchors: item.querySelectorAll('a').length,
      actor: actor.firstChild.textContent,
      actorTitle: actor.getAttribute('title'),
      accessibleActor: actor.querySelector('.sr-only')?.textContent ?? null,
      proof: [...item.querySelectorAll('.map-proof-scale')].map(scale => ({
        state: scale.dataset.proof,
        label: scale.getAttribute('aria-label'),
        cells: [...scale.querySelectorAll('.map-proof-cell')].map(cell => cell.dataset.filled),
      })),
    };
  })), overviewBoxes.map(box => {
    const actor = OVERVIEW.actors.find(actor => actor.id === box.actor).label;
    const proof = PROOF_STATES.find(proof => proof.id === box.proof);
    const word = box.optional ? MAP_STATE_NAMES.optional : undefined;
    return {
      id: box.id,
      descendantAnchors: 0,
      actor: word ?? actor,
      actorTitle: word ? actor : null,
      accessibleActor: word ? ` · ${actor}` : null,
      proof: box.built ? [{
        state: proof.id,
        label: proof.label,
        cells: [0, 1].map(index => String(index < proof.filled)),
      }] : [],
    };
  }));
  assert.equal(await overviewStrips.locator('.overview-box-actor').evaluateAll(words =>
    new Set(words.map(word => getComputedStyle(word).color)).size), 1,
    'actor and Optional words share the same muted ink');
  const initialViewport = page.viewportSize();
  const initiallyDark = await page.evaluate(() => document.documentElement.classList.contains('dark'));
  for (const theme of ['light', 'dark']) {
    await page.evaluate(dark => document.documentElement.classList.toggle('dark', dark), theme === 'dark');
    for (const viewport of [{ width: 1440, height: 900 }, { width: 1568, height: 1000 }]) {
      await page.setViewportSize(viewport);
      await page.getByRole('button', { name: 'Fit journey', exact: true }).click();
      await page.waitForFunction(() => {
        const viewport = document.querySelector('.journey-canvas-viewport').getBoundingClientRect();
        const board = document.querySelector('[data-artboard="overview"]').getBoundingClientRect();
        return board.left >= viewport.left - 1 && board.right <= viewport.right + 1
          && board.top >= viewport.top - 1 && board.bottom <= viewport.bottom + 1;
      });
      const geometry = await overview.evaluate(board => {
        const contains = (outer, inner) => inner.left >= outer.left - 1 && inner.right <= outer.right + 1
          && inner.top >= outer.top - 1 && inner.bottom <= outer.bottom + 1;
        return {
          rowsFit: [...board.querySelectorAll('.overview-row-scroll')].every(row => row.scrollWidth <= row.clientWidth + 1),
          labels: [...board.querySelectorAll('.overview-box-label')].map(label => {
            const range = document.createRange();
            range.selectNodeContents(label);
            const rects = [...range.getClientRects()].filter(rect => rect.width > 0 && rect.height > 0);
            const bounds = label.getBoundingClientRect();
            const card = label.closest('[data-overview-box]');
            return {
              id: card.dataset.overviewBox,
              fontSize: getComputedStyle(label).fontSize,
              horizontalOverflow: label.scrollWidth > label.clientWidth + 1,
              unclipped: label.scrollHeight <= label.clientHeight + 1 && label.scrollWidth <= label.clientWidth + 1
                && contains(card.getBoundingClientRect(), bounds) && rects.every(rect => contains(bounds, rect)),
            };
          }),
          exits: [...board.querySelectorAll('.journey-exit-place > span')].map(label => {
            const range = document.createRange();
            range.selectNodeContents(label);
            const tops = [];
            for (const rect of range.getClientRects()) if (rect.width > 0 && rect.height > 0 && !tops.some(top => Math.abs(top - rect.top) < 1)) tops.push(rect.top);
            return { text: label.textContent, lines: tops.length, horizontalOverflow: label.scrollWidth > label.clientWidth + 1 };
          }),
        };
      });
      const context = `${theme} ${viewport.width}x${viewport.height}`;
      assert.ok(geometry.rowsFit, `${context}: all overview rows fit without horizontal clipping`);
      for (const label of geometry.labels) {
        assert.equal(label.fontSize, '14px', `${context} ${label.id}: unchanged label font`);
        assert.equal(label.horizontalOverflow, false, `${context} ${label.id}: no horizontal title overflow`);
        assert.ok(label.unclipped, `${context} ${label.id}: full label fits inside its card`);
      }
      for (const exit of geometry.exits) {
        assert.ok(exit.lines >= 1 && exit.lines <= 2, `${context} ${exit.text}: at most two ownership-label lines`);
        assert.equal(exit.horizontalOverflow, false, `${context} ${exit.text}: no horizontal ownership-label overflow`);
      }
    }
  }
  await page.evaluate(dark => document.documentElement.classList.toggle('dark', dark), initiallyDark);
  await page.setViewportSize({ width: 1440, height: 900 });
  console.log('PASS: light and dark overview fits at 1440x900 and 1568x1000 with full unclipped 14px titles and ownership labels of at most two lines');
  const linkedBoxes = overviewBoxes.filter(box => box.link);
  assert.ok(linkedBoxes.length, 'overview has authored journey links');
  assert.deepEqual([...chartHrefs], overviewBoxes.filter(box => STEP_PANELS[box.id].opens).map(box => [box.id, OVERVIEW_LINKS[box.id]]),
    'each opening card has the exact step-selection deep link');
  for (const box of linkedBoxes) {
    await page.getByRole('button', { name: 'Fit journey', exact: true }).click();
    const linkedFlow = JSON.parse(readFileSync(new URL(box.link.file, flowsDir), 'utf8'));
    const linkedStepIndex = linkedFlow.steps.findIndex(step => step.id === box.link.step);
    const linkedStep = linkedFlow.steps[linkedStepIndex];
    const originalHref = OVERVIEW_LINKS[box.id];
    assert.equal(chartHrefs.get(box.id), originalHref, `${box.id}: chart anchor deep-links to the action panel`);
    await overviewStrips.locator(`[data-overview-box="${box.id}"]`).click();
    const panel = page.locator(`[data-overview-step-panel="${box.id}"]`);
    await panel.waitFor();
    assert.equal(await panel.getAttribute('role'), 'dialog');
    await page.getByRole('dialog', { name: box.label, exact: true }).waitFor();
    assert.equal(parseIndexHash(new URL(page.url()).hash).overviewStep, box.id);
    assert.equal(parseIndexHash(new URL(page.url()).hash).flow, '');
    const model = STEP_PANELS[box.id];
    assertFlowCalls(box.id, model, `${box.id}: panel`);
    assert.equal(await panel.locator('.journey-step-outcome, .journey-scenario').count(), 0,
      `${box.id}: the talk panel never renders evaluator Then or scenario prose`);
    const journeyLink = panel.getByRole('link', { name: 'Open the journey', exact: true });
    assert.equal(await journeyLink.getAttribute('href'), model.journey?.href ?? null,
      `${box.id}: the action retains its exact journey destination`);
    await journeyLink.click();
    const linkedView = parseIndexHash(new URL(page.url()).hash);
    assert.equal(linkedView.flow, linkedFlow.id, `${box.id}: linked journey`);
    assert.equal(linkedView.step, linkedStepIndex + 1, `${box.id}: linked step`);
    const article = page.getByRole('region', { name: ours(linkedFlow, linkedFlow.title), exact: true })
      .getByRole('article', { name: ours(linkedFlow, linkedStep.title, linkedStep), exact: true });
    await article.waitFor();
    const calls = callsForStep(linkedFlow, linkedStep);
    if (calls.tools.length || calls.missing.length || calls.unresolved?.length) {
      await page.evaluate(() => document.fonts.ready);
      const firstScreen = await article.locator('[data-tool-calls]').evaluate(block => {
        const bounds = block.getBoundingClientRect();
        let left = 0, top = 0, right = window.innerWidth, bottom = window.innerHeight;
        for (let parent = block.parentElement; parent; parent = parent.parentElement) {
          const style = getComputedStyle(parent);
          const frame = parent.getBoundingClientRect();
          if (/(auto|scroll|hidden|clip)/.test(style.overflowX)) {
            left = Math.max(left, frame.left);
            right = Math.min(right, frame.right);
          }
          if (/(auto|scroll|hidden|clip)/.test(style.overflowY)) {
            top = Math.max(top, frame.top);
            bottom = Math.min(bottom, frame.bottom);
          }
        }
        return {
          fullyVisible: bounds.left >= left - 1 && bounds.right <= right + 1 &&
            bounds.top >= top - 1 && bounds.bottom <= bottom + 1,
          followsThen: block.previousElementSibling?.tagName === 'P',
          precedesDetails: block.nextElementSibling?.matches('.journey-step-details') ?? false,
          missingClosed: !block.querySelector('.mcp-tool-call-missing[open], .mcp-tool-call-missing details[open]'),
        };
      });
      assert.deepEqual(firstScreen, { fullyVisible: true, followsThen: true, precedesDetails: true, missingClosed: true },
        `${box.id}: the whole Tool calls block is on the first 1440×900 screen, immediately after Then and before details, without scrolling`);
    }
    await assertToolCalls(article.locator('.mcp-index-step-text'), calls, `${box.id}: linked step`);
    await index.locator('.nav-row').first().click();
    await overview.waitFor();
  }
  await page.setViewportSize({ width: 1568, height: 1000 });
  const initialTheme = await page.evaluate(() => ({
    dark: document.documentElement.classList.contains('dark'), colorScheme: document.documentElement.style.colorScheme,
  }));
  const panelFor = id => page.locator(`[data-overview-step-panel="${id}"]`);
  const cardFor = id => overviewStrips.locator(`[data-overview-box="${id}"]`);
  const assertStepPanel = async id => {
    const model = STEP_PANELS[id];
    assertFlowCalls(id, model, `${id}: strip panel`);
    const box = overviewBoxes.find(box => box.id === id);
    const panel = panelFor(id);
    await page.getByRole('dialog', { name: box.label, exact: true }).waitFor();
    assert.equal(await page.locator('[data-overview-step-panel]').count(), 1, `${id}: swaps use one panel`);
    assert.equal(parseIndexHash(new URL(page.url()).hash).overviewStep, id);
    assert.equal(parseIndexHash(new URL(page.url()).hash).flow, '');
    const context = id;
    const empty = emptyPane(model);
    const emptyLine = panel.locator('[data-action-empty]');
    assert.equal(await emptyLine.count(), Number(empty && !model.journey), `${context}: only empty panes without a journey show the muted line`);
    if (empty && !model.journey) assert.equal(await emptyLine.textContent(), 'The journey has nothing for this step yet.');
    if (['D3', 'D7'].includes(id)) assert.equal(empty, true, `${id}: the genuinely empty pane is covered`);
    assert.equal(await panel.locator('.overview-step-actor, .mcp-talk-cost, [data-action-paths], [data-other-paths], [data-action-narrator], .mcp-talk-evals, .mcp-talk-kinds, .mcp-talk-again, [data-hole]').count(), 0,
      `${context}: pane has no actor, cost, path, narrator, eval, classification, repeated-call or gap widgets`);
    assert.equal(await panel.locator('.journey-step-outcome, .journey-scenario').count(), 0,
      `${context}: evaluator Then is absent from the root talk panel`);
    assert.deepEqual(await panel.locator('[data-operation][data-server]').evaluateAll(rows =>
      rows.map(row => `${row.dataset.server}:${row.dataset.operation}`)),
    model.moves.filter(move => move.kind === 'call').map(move => move.call.operation),
    `${context}: compact calls retain authored chronological order`);
    const journeyLink = panel.getByRole('link', { name: 'Open the journey', exact: true });
    assert.equal(await journeyLink.count(), Number(Boolean(model.journey)),
      `${context}: every linked action retains its journey destination, including empty panes`);
    if (model.journey) assert.equal(await journeyLink.getAttribute('href'), model.journey.href);
    const screens = model.conversation.flatMap(exchange => JSON.parse(fillBot(JSON.stringify(exchange.screens), BOTS.platforms,
      { cast: exchange.cast ?? flowCast(exchange.flow) })));
    for (const exchange of model.conversation) {
      if (exchange.source.kind === 'recorded') {
        const recording = exchange.flow.observed[exchange.source.platform][exchange.source.index];
        assert.ok(!recording.blocked && !recording.setup && !recording.departs,
          `${context}: only an eligible recording is borrowed, even with a platform hint`);
      }
      if (!exchange.screens.some(screen => screen.conversation)) {
        const captions = await panel.locator('.journey-frame-person').allTextContents();
        assert.ok(captions.includes(exchange.who), `${context}: the selected conversation retains its actual speaker`);
        const bot = BOTS.platforms.find(platform => platform.id === exchange.cast)?.bot;
        if (bot) assert.ok((await panel.locator('.journey-frame-header').allTextContents()).some(text => text.includes(bot)),
          `${context}: the frame names the selected recording's actual client`);
      }
    }
    const flatScreens = screens => screens.flatMap(screen =>
      screen.conversation ? flatScreens(screen.conversation.screens) : [screen]);
    const authoredScreens = flatScreens(screens);
    const turns = authoredScreens.flatMap(screen => screen.chat ?? []);
    // A Studio page drawn as a web screen (the thread timeline) has its own messages.
    const bubbles = panel.locator('.chat-message:not(.mcp-index-web-screen .chat-message)');
    assert.equal(await bubbles.count(), turns.length, `${context}: no invented or dropped authored bubbles`);
    const plainInline = text => text.replace(/\*\*([^]+?)\*\*|`([^`]+)`|\[((?:[^[\]]|\[[^\]]*\])+)\]\([^)]*\)/g,
      (_, bold, code, link) => bold ?? code ?? link);
    for (const [at, turn] of turns.entries()) {
      const bubble = bubbles.nth(at);
      assert.equal(await bubble.evaluate(element => element.classList.contains('chat-message-outgoing')),
        turn.from === 'person', `${context}: authored speaker ${at}`);
      const blocks = [];
      for (const line of turn.text.split('\n')) {
        const match = /^(\d+\.\s+|-\s+)(.*)$/.exec(line);
        const kind = match ? match[1].startsWith('-') ? 'ul' : 'ol' : 'text';
        if (blocks.at(-1)?.kind === kind) blocks.at(-1).lines.push(match?.[2] ?? line);
        else blocks.push({ kind, lines: [match?.[2] ?? line] });
      }
      const expectedText = blocks.map(block => plainInline(block.lines.join(block.kind === 'text' ? '\n' : ''))).join('');
      assert.equal(await bubble.locator('.chat-message-body').evaluate(body =>
        [...body.childNodes].filter(node => !node.classList?.contains('mcp-index-chat-options'))
          .map(node => node.textContent).join('')), expectedText, `${context}: complete authored message ${at} verbatim`);
      assert.deepEqual(await bubble.locator('.mcp-index-wireframe-button').allTextContents(), turn.options ?? []);
    }
    const callMoves = model.moves.filter(move => move.kind === 'call');
    const cardActions = new Set(callMoves.filter(move => move.call.anchor?.kind === 'cardaction').map(move => move.call.anchor.screen));
    const productCards = authoredScreens.filter(screen => screen.card);
    assert.equal(await panel.locator('iframe').count(), productCards.length + cardActions.size,
      `${context}: product cards survive, with initial and result states around card-action calls`);
    for (let at = 0; at < productCards.length + cardActions.size; at++) {
      const card = panel.frameLocator('iframe').nth(at);
      await card.locator('body[data-status="ready"] #root > *').first().waitFor();
      assert.ok((await card.locator('#root').innerText()).trim(), `${context}: real product card ${at}`);
    }
    const sourcePiece = panel.locator('[data-action-conversation]');
    assert.equal(await sourcePiece.count(), Number(!empty), `${context}: empty panes have no frame wrapper`);
    assert.equal(await panel.locator('.mcp-index-surface[data-agent]').count(), Number(!empty),
      `${context}: each nonempty pane uses one Invite-style agent frame`);
    const callsPiece = panel.locator('[data-action-calls]');
    const placements = new Set(callMoves.map(move => move.call.anchor
      ? `${move.call.anchor.screen}:${move.call.anchor.turn ?? move.call.anchor.kind}` : 'unordered'));
    assert.equal(await callsPiece.count(), placements.size, `${context}: calls group only at their supported event or after the conversation`);
    assert.deepEqual(await panel.locator('[data-call-move]').evaluateAll(rows => rows.map(row => ({
      id: row.dataset.callMove, caller: row.dataset.caller,
    }))), callMoves.map(move => ({ id: move.id, caller: move.call.caller })), `${context}: each call preserves its actual caller`);
    for (const move of callMoves) {
      const row = panel.locator(`[data-call-move="${move.id}"]`);
      const anchor = move.call.anchor;
      assert.equal(await row.locator('.mcp-talk-call').count(), 1, `${context}/${move.id}: call appears exactly once`);
      if (!anchor) {
        assert.ok(await row.evaluate(row => {
          const group = row.closest('[data-action-calls]');
          const body = group?.closest('.mcp-index-surface[data-agent]')?.querySelector('.mcp-index-surface-body');
          return Boolean(body && body.lastElementChild === group);
        }), `${context}/${move.id}: unknown ordering stays after the conversation inside the same frame`);
      } else if (anchor.kind === 'personmessage') {
        const turnIndex = authoredScreens.slice(0, anchor.screen).reduce((count, screen) => count + (screen.chat?.length ?? 0), 0) + anchor.turn;
        assert.equal(turns[turnIndex].from, 'person', `${context}/${move.id}: the anchor names a person’s message`);
        assert.ok(await row.evaluate((row, turnIndex) => {
          const group = row.closest('[data-action-calls]');
          const bubble = row.closest('.mcp-index-surface').querySelectorAll('.chat-message')[turnIndex];
          return group.previousElementSibling === bubble;
        }, turnIndex), `${context}/${move.id}: calls follow their exact person message, not the first request by inference`);
      } else if (anchor.kind === 'cardaction') {
        assert.ok(await row.evaluate(row => {
          const group = row.closest('[data-action-calls]');
          return group.previousElementSibling?.dataset.cardStage === 'before'
            && group.nextElementSibling?.dataset.cardStage === 'after';
        }), `${context}/${move.id}: the reviewed card precedes its calls and the resulting card follows them`);
      } else {
        const cardIndex = authoredScreens.slice(0, anchor.screen).filter(screen => screen.card).length
          + [...cardActions].filter(screen => screen < anchor.screen).length;
        assert.ok(await row.evaluate((row, cardIndex) => {
          const group = row.closest('[data-action-calls]');
          const card = row.closest('.mcp-index-surface').querySelectorAll('iframe')[cardIndex];
          return group.previousElementSibling === card;
        }, cardIndex), `${context}/${move.id}: the call follows its evidenced card`);
      }
    }
    if (id === 'C1') {
      assert.ok(callMoves.every(move => move.call.caller === 'bot' && move.call.anchor?.kind === 'personmessage'),
        'C1: bot calls are anchored to the evidenced person request');
    }
    if (id === 'C7') {
      assert.equal(model.conversation[0].source.kind, 'authored', 'C7 does not borrow a substituted-person recording');
      assert.ok(callMoves.every(move => move.call.caller === 'bot' && !move.call.anchor),
        'C7: the mismatched recording anchor stays unresolved and the bot call appends');
    }
    if (id === 'E8') {
      assert.equal(model.conversation[0].source.kind, 'authored', 'E8 uses the authored card rather than the substituted-person recording');
      assert.deepEqual(callMoves.map(move => move.call.caller), ['card', 'card'], 'accept and refresh belong to the card, not the bot');
      assert.ok(callMoves.every(move => move.call.anchor?.kind === 'cardaction' && move.call.anchor.screen === 0));
      await panel.frameLocator('[data-card-stage="before"] iframe').getByRole('button', { name: 'Accept', exact: true }).waitFor();
      await panel.frameLocator('[data-card-stage="after"] iframe').getByText('Accepted', { exact: true }).waitFor();
    }
    for (const payload of await panel.locator('.mcp-talk-payload dd').allTextContents()) {
      assert.ok(payload.trim(), `${context}: no empty payload label`);
      assert.doesNotMatch(payload, /\b(?:unrecorded|unspecified|not established|unknown)\b/i,
        `${context}: payload labels contain values, not analysis notes`);
    }
    for (const row of await panel.locator('.mcp-talk-payload > div').evaluateAll(rows => rows.map(row => {
      const label = row.querySelector('dt')?.getClientRects()[0];
      const walker = document.createTreeWalker(row.querySelector('dd'), NodeFilter.SHOW_TEXT);
      let text = walker.nextNode();
      while (text && !text.textContent.trim()) text = walker.nextNode();
      const range = document.createRange();
      if (text) {
        const start = text.textContent.search(/\S/);
        range.setStart(text, start);
        range.setEnd(text, start + 1);
      }
      const value = range.getClientRects()[0];
      return { sameLine: Boolean(label && value && Math.abs(label.top - value.top) <= 4 && value.left >= label.right) };
    }))) assert.equal(row.sameLine, true, `${context}: payload label and value share one line`);
    assert.notEqual(await panel.getAttribute('aria-modal'), 'true', `${id}: nonmodal dialog`);
    assert.deepEqual(await panel.locator('[data-action-calls]').evaluateAll(roots => roots.flatMap(root => [...root.querySelectorAll('*')].flatMap(item => {
      if (item.closest('.sr-only') || !item.checkVisibility() || ![...item.childNodes].some(node => node.nodeType === Node.TEXT_NODE && node.textContent.trim())) return [];
      return parseFloat(getComputedStyle(item).fontSize) < 14 ? [item.textContent] : [];
    }))), [], `${id}: call text is at least 14px`);
    assert.equal(await overview.evaluate(root => Boolean(root.closest('[inert], [aria-hidden="true"]'))), false,
      `${id}: chart is neither inert nor hidden from accessibility`);
    assert.equal(await page.locator('[inert]').count(), 0, `${id}: no background inerting`);
    assert.equal(await page.locator('[class*="backdrop"]:visible, [data-slot="dialog-overlay"]:visible').count(), 0,
      `${id}: no modal backdrop`);
    const selection = await cardFor(id).evaluate(card => {
      const bounds = card.getBoundingClientRect();
      const viewport = card.closest('.journey-canvas-viewport').getBoundingClientRect();
      const panel = document.querySelector('[data-overview-step-panel]').getBoundingClientRect();
      const left = Math.max(viewport.left, 0), right = Math.min(viewport.right, panel.left, innerWidth);
      const top = Math.max(viewport.top, 0), bottom = Math.min(viewport.bottom, innerHeight);
      const x = (Math.max(bounds.left, left) + Math.min(bounds.right, right)) / 2;
      const y = (Math.max(bounds.top, top) + Math.min(bounds.bottom, bottom)) / 2;
      const hit = document.elementFromPoint(x, y);
      return { visible: bounds.left >= left - 1 && bounds.right <= right + 1 && bounds.top >= top - 1 && bounds.bottom <= bottom + 1 &&
        card.contains(hit), bounds: bounds.toJSON(), viewport: viewport.toJSON(), panel: panel.toJSON(), hit: hit?.tagName };
    });
    assert.ok(selection.visible, `${id}: selected card stays visible and pointer-interactive beside panel: ${JSON.stringify(selection)}`);
    assert.equal(await cardFor(id).evaluate(card => getComputedStyle(card).textDecorationLine), 'none', `${id}: selected card text is not underlined`);
    return panel;
  };
  for (const theme of ['light', 'dark']) {
    await page.goto(`${server.resolvedUrls.local[0]}#dev/components`);
    await overview.waitFor();
    await page.evaluate(theme => {
      document.documentElement.classList.toggle('dark', theme === 'dark');
      document.documentElement.style.colorScheme = theme;
    }, theme);
    assert.equal(await overviewStrips.evaluate(root => {
      const backgrounds = [...root.querySelectorAll('.overview-strip')].slice(0, 2).map(strip =>
        getComputedStyle(strip.querySelector('.overview-box')).backgroundColor);
      const panel = getComputedStyle(root.closest('.journey-artboard')).backgroundColor;
      const offPlatform = getComputedStyle(root.querySelector('.overview-box .journey-exit-place[data-group="off-platform"]')).color;
      const legend = getComputedStyle(root.closest('.journeys-overview').querySelector('.overview-exit-chip[data-group="off-platform"]')).color;
      return backgrounds[0] !== backgrounds[1] && backgrounds.every(background => background !== panel) && offPlatform !== legend;
    }), true, `${theme}: stages have distinct tinted card fills and off-platform card labels differ from the muted legend`);
    for (const { id } of overviewBoxes.filter(box => STEP_PANELS[box.id].opens)) {
      assert.equal(await cardFor(id).getAttribute('href'), OVERVIEW_LINKS[id], `${theme} ${id}: exact pane deep link`);
      await cardFor(id).hover();
      assert.equal(await cardFor(id).evaluate(card => getComputedStyle(card).textDecorationLine), 'none', `${theme} ${id}: hovered card text is not underlined`);
      await cardFor(id).click();
      await assertStepPanel(id);
      assert.equal(new URL(page.url()).hash, OVERVIEW_LINKS[id], `${theme} ${id}: clicking selects the exact pane URL`);
      if (id === 'D5') assert.deepEqual(STEP_PANELS[id].calls.tools, [], 'merge is a person action, not a fabricated call');
      if (id === 'B8') assert.ok(STEP_PANELS[id].calls.tools.every(operation =>
        !['read source/repositories', 'update source/repositories'].includes(operation.name)),
      'GitHub connection does not inherit later repository-selection calls');

      if (id === 'C1') {
        const { calls, moves } = STEP_PANELS[id];
        assert.deepEqual(calls.tools.map(operationKey), [
          'instance:read invitations', 'instance:create invitations?email=<address>',
        ]);
        assert.deepEqual(moves.filter(move => move.kind === 'call').map(({ call }) => [
          call.operation, call.arguments, call.payload.inputFields,
        ]), [
          ['instance:read invitations', { path: 'invitations' }, []],
          ['instance:create invitations?email=<address>',
            { path: 'invitations?email=people-one@example.com', body: 'People One' }, ['body']],
          ['instance:create invitations?email=<address>',
            { path: 'invitations?email=people-two@example.com', body: 'People Two' }, ['body']],
        ]);
      }

      if (id === 'E1' && !STEP_PANELS[id].conversation.length) {
        assert.equal(await panelFor(id).locator('.chat-message').count(), 0, 'an unexplained request does not acquire an invented conversation');
      }
      await page.keyboard.press('Escape');
      await panelFor(id).waitFor({ state: 'detached' });
      assert.ok(await cardFor(id).evaluate(card => card === document.activeElement), `${theme} ${id}: Escape returns focus`);
      assert.equal(parseIndexHash(new URL(page.url()).hash).overviewStep, undefined);
      await cardFor(id).focus();
      assert.ok(await cardFor(id).evaluate(card => {
        const style = getComputedStyle(card);
        return card.matches(':focus-visible') && style.outlineStyle !== 'none' && parseFloat(style.outlineWidth) >= 2 && style.textDecorationLine === 'none';
      }), `${theme} ${id}: keyboard focus has a visible outline without underlining text`);
      await page.keyboard.press('Enter');
      await page.getByRole('dialog', { name: STEP_PANELS[id].label, exact: true }).waitFor();
      assert.equal(await page.locator('[data-overview-step-panel]').count(), 1, `${theme} ${id}: Enter opens one pane`);
      await panelFor(id).waitFor();
      assert.equal(new URL(page.url()).hash, OVERVIEW_LINKS[id], `${theme} ${id}: Enter selects the exact pane URL`);
      await page.goBack();
      await panelFor(id).waitFor({ state: 'detached' });
      assert.equal(parseIndexHash(new URL(page.url()).hash).overviewStep, undefined, `${theme} ${id}: Back closes the pane`);
    }
    for (const key of ['Enter', 'Space']) {
      await cardFor('B1').focus();
      await page.keyboard.press(key);
      await assertStepPanel('B1');
      const openedHistoryLength = await page.evaluate(() => history.length);
      await cardFor('C1').click();
      await assertStepPanel('C1');
      assert.equal(await panelFor('B1').count(), 0, `${theme}: content swaps in place`);
      assert.equal(await page.evaluate(() => history.length), openedHistoryLength, `${theme}: swapping replaces one history entry`);
      await page.keyboard.press('Escape');
      await panelFor('C1').waitFor({ state: 'detached' });
      assert.ok(await cardFor('C1').evaluate(card => card === document.activeElement), `${theme} ${key}: focus returns to latest card`);
    }
    await cardFor('D1').click();
    await assertStepPanel('D1');
    await page.goBack();
    await panelFor('D1').waitFor({ state: 'detached' });
    assert.equal(parseIndexHash(new URL(page.url()).hash).overviewStep, undefined, `${theme}: Back closes panel`);
    await page.goForward();
    await assertStepPanel('D1');
    assert.equal(parseIndexHash(new URL(page.url()).hash).overviewStep, 'D1', `${theme}: Forward restores the action`);
    await page.keyboard.press('Escape');
    await panelFor('D1').waitFor({ state: 'detached' });
    await page.goto(`${server.resolvedUrls.local[0]}#dev/components?overviewStep=C1`);
    await assertStepPanel('C1');
    await page.reload();
    await assertStepPanel('C1');
    await page.goBack();
    await panelFor('C1').waitFor({ state: 'detached' });
    await overview.waitFor();
    assert.equal(parseIndexHash(new URL(page.url()).hash).overviewStep, undefined, `${theme}: deep-link Back stays on overview`);
  }
  const matrixHash = id => indexHash({ ...parseIndexHash('#dev/components'), artboard: 'overview', mapView: 'matrix', ...(id ? { overviewStep: id } : {}) });
  const presentation = page.getByRole('group', { name: 'Overview presentation', exact: true });
  const matrix = overview.getByRole('table', { name: 'Actions by calls and places', exact: true });
  const matrixRow = id => matrix.locator(`[data-overview-box="${id}"]`);
  const matrixKey = overview.getByRole('group', { name: 'Matrix call marks', exact: true });
  for (const theme of ['light', 'dark']) {
    await page.goto(`${server.resolvedUrls.local[0]}${matrixHash()}`);
    await matrix.waitFor();
    await page.evaluate(theme => document.documentElement.classList.toggle('dark', theme === 'dark'), theme);
    assert.equal(await presentation.getByRole('button', { name: 'Matrix', exact: true }).getAttribute('aria-pressed'), 'true');
    assert.equal(await overview.locator('.overview-legends').getByRole('group', { name: 'Overview presentation', exact: true }).count(), 1, 'presentation toggle stays at the upper-left beside the legends');
    assert.deepEqual(await matrixKey.locator('.overview-matrix-key-item > span:last-child').allTextContents(), MATRIX_CALL_MARKS.map(mark => mark.label), 'Matrix key uses the shared call meanings');
    const keyMarks = await matrixKey.locator('[data-call-mark]').evaluateAll(marks => marks.map(mark => {
      const style = getComputedStyle(mark.firstElementChild);
      return { id: mark.dataset.callMark, label: mark.getAttribute('aria-label'),
        style: { width: style.width, height: style.height, border: style.border, borderRadius: style.borderRadius, backgroundColor: style.backgroundColor } };
    }));
    assert.deepEqual(keyMarks.map(({ id, label }) => ({ id, label })), MATRIX_CALL_MARKS, 'key has one actual and one potential mark');
    const matrixInk = await matrix.evaluate(table => getComputedStyle(table).color);
    assert.equal(await matrixKey.locator('[data-call-mark="potential"] > span').evaluate(mark => getComputedStyle(mark).borderColor),
      matrixInk, `${theme}: hollow call marks use the full-contrast neutral ink outline`);
    assert.equal(await matrix.locator('caption').count(), 0, 'no explanatory how-to-read copy');
    assert.equal(await matrix.locator('tfoot th').textContent(), 'Actions');
    assert.deepEqual(await matrix.locator('[data-matrix-column]').evaluateAll(columns => columns.map(column => ({
      id: column.dataset.matrixColumn, label: column.textContent, kind: column.dataset.kind, group: column.dataset.group,
      mono: column.dataset.kind === 'call' ? /mono/i.test(getComputedStyle(column.querySelector('button')).fontFamily) : undefined,
      orientation: getComputedStyle(column.querySelector('button > span')).textOrientation,
    }))), JOURNEY_FLOW.matrix.columns.map(column => ({ id: column.id, label: column.label, kind: column.kind, group: column.exitGroup, mono: column.kind === 'call' ? true : undefined, orientation: 'sideways' })), 'full canonical labels rotate punctuation with the rest of the text');
    assert.ok(JOURNEY_FLOW.matrix.columns.some(column => column.label.includes('’')), 'rotated canonical place labels retain their curly apostrophes');
    assert.deepEqual(await matrix.locator('[data-matrix-row]').evaluateAll(rows => rows.map(row => row.dataset.matrixRow)), overviewBoxes.map(box => box.id));
    assert.deepEqual(await matrix.locator('[data-matrix-total]').allTextContents(), JOURNEY_FLOW.matrix.columns.map(column => String(column.count)));
    for (const row of JOURNEY_FLOW.matrix.rows) {
      assert.equal(await matrixRow(row.id).getAttribute('href'), matrixHash(row.id), `${theme} ${row.id}: matrix action deep link`);
      const states = await matrix.locator(`[data-matrix-row="${row.id}"] [data-matrix-cell]`).evaluateAll(cells =>
        cells.map(cell => ({ id: cell.dataset.matrixCell, state: cell.dataset.state, title: cell.title,
          count: cell.querySelector('[data-count="true"]')?.textContent ?? '',
          marks: [...cell.querySelectorAll('[data-call-mark]')].map(mark => {
            const style = getComputedStyle(mark.firstElementChild);
            return { id: mark.dataset.callMark, label: mark.getAttribute('aria-label'), counted: mark.firstElementChild.dataset.count === 'true',
              style: { width: style.width, height: style.height, border: style.border, borderRadius: style.borderRadius, backgroundColor: style.backgroundColor } };
          }) })));
      for (const [id, cell] of Object.entries(row.cells)) {
        const actual = states.find(candidate => candidate.id === id);
        assert.equal(actual?.state, cell.state, `${theme} ${row.id}/${id}: real versus potential state`);
        assert.equal(actual.title, cell.title, 'cell uses the precomputed canonical path tooltip');
        assert.equal(actual.count, JOURNEY_FLOW.matrix.columns.find(column => column.id === id).kind === 'call' && cell.count > 1 ? String(cell.count) : '', 'repeated actual calls show their computed occurrence count');
        const isCall = JOURNEY_FLOW.matrix.columns.find(column => column.id === id).kind === 'call';
        const expectedMarks = MATRIX_CALL_MARKS.filter(mark => isCall && (
          (mark.id === 'actual' && cell.count > 0) || (mark.id === 'potential' && cell.potentialRefs.length > 0)));
        assert.deepEqual(actual.marks.map(({ id, label }) => ({ id, label })), expectedMarks, `${theme} ${row.id}/${id}: actual and available marks coexist, including calls made only on another path`);
        for (const mark of actual.marks) {
          if (mark.id === 'actual') assert.notEqual(mark.style.backgroundColor, 'rgba(0, 0, 0, 0)', 'every actual call stays filled, regardless of path');
          else assert.equal(mark.style.backgroundColor, 'rgba(0, 0, 0, 0)', 'only an available equivalent is hollow');
          if (!mark.counted) assert.deepEqual(mark.style, keyMarks.find(key => key.id === mark.id).style, 'grid and key use the same mark rendering');
        }
        for (const ref of [...cell.moveRefs, ...cell.potentialRefs].filter(ref => !ref.main)) {
          assert.ok(actual.title.includes(row.action.otherPaths.find(path => path.id === ref.path).name), 'other-path presence names the canonical authored route');
        }
      }
    }
    assert.equal(await overview.locator('.map-legend').count(), 1, 'matrix keeps proof legend');
    assert.equal(await matrix.locator('[data-call-mark="potential"]').count(), JOURNEY_FLOW.matrix.rows.reduce((count, row) => count + Object.values(row.cells).filter(cell => cell.potentialRefs.length > 0).length, 0), 'every potential crossing is visible, including mixed cells');
    assert.deepEqual(await overview.locator('.overview-catches li').allTextContents(), OVERVIEW.catches, 'matrix retains the same catches once');
    const coreIds = OVERVIEW.strips.filter(strip => !strip.optional).flatMap(strip => strip.boxes.map(box => box.id));
    // The matrix grows with every action and call, so it scrolls inside the artboard instead of fitting the view: the
    // action column and the column labels stay in place, and the last core row and last column can be reached.
    const matrixGeometry = await matrix.evaluate((table, coreIds) => {
      const scroll = table.closest('.overview-matrix-scroll');
      const artboard = table.closest('.journey-artboard').getBoundingClientRect();
      const within = (inner, outer) => inner.left >= outer.left - 1 && inner.right <= outer.right + 1 && inner.top >= outer.top - 1 && inner.bottom <= outer.bottom + 1;
      const coreRows = [...table.querySelectorAll('[data-matrix-row]')].filter(row => coreIds.includes(row.dataset.matrixRow));
      const lastRow = coreRows.at(-1);
      const scrollInArtboard = scroll.getBoundingClientRect().right <= artboard.right + 1;
      scroll.scrollTo({ left: scroll.scrollWidth, top: scroll.scrollHeight });
      const box = scroll.getBoundingClientRect();
      const result = {
        scrollInArtboard,
        actionColumnStays: Math.abs(lastRow.querySelector('th').getBoundingClientRect().left - box.left) <= 1,
        labelsStay: Math.abs(table.querySelector('thead th:last-child').getBoundingClientRect().top - box.top) <= 1,
        lastCoreRowReachable: lastRow.getBoundingClientRect().bottom <= box.bottom + 1,
        lastColumnReachable: within(table.querySelector('thead th:last-child').getBoundingClientRect(), box),
      };
      scroll.scrollTo({ left: 0, top: 0 });
      return result;
    }, coreIds);
    assert.deepEqual(matrixGeometry, { scrollInArtboard: true, actionColumnStays: true, labelsStay: true, lastCoreRowReachable: true, lastColumnReachable: true },
      `${theme}: the matrix scrolls inside the artboard with its action column and column labels in place`);
    const newTab = page.context().waitForEvent('page');
    await matrixRow('C1').click({ button: 'middle' });
    const modifiedPage = await newTab;
    await modifiedPage.waitForURL(url => url.hash === matrixHash('C1'));
    await modifiedPage.locator('[data-overview-step-panel="C1"]').waitFor();
    assert.equal(parseIndexHash(new URL(modifiedPage.url()).hash).mapView, 'matrix', 'native modified click keeps matrix and opens the real action pane');
    await modifiedPage.close();
    const column = JOURNEY_FLOW.matrix.columns.find(column => column.kind === 'call');
    const columnButton = matrix.locator('[data-matrix-column]').filter({ has: page.getByRole('button', { name: column.label, exact: true }) }).getByRole('button');
    await columnButton.click();
    assert.deepEqual(await matrix.locator('[data-matrix-row]').evaluateAll(rows => rows.map(row => ({
      id: row.dataset.matrixRow, match: row.dataset.filterMatch,
    }))), JOURNEY_FLOW.matrix.rows.map(row => ({ id: row.id, match: String(Boolean(row.cells[column.id])) })));
    await columnButton.click();
    assert.equal(await matrix.locator('[data-filter-match]').count(), 0, 'second column click clears');
    await columnButton.click();
    await page.keyboard.press('Escape');
    assert.equal(await columnButton.getAttribute('aria-pressed'), 'false', 'Escape clears column selection');
    for (const chip of JOURNEY_FLOW.exitChips) {
      const button = overview.locator(`.overview-exit-chip[data-group="${chip.id}"]`);
      await columnButton.click();
      await button.click();
      assert.equal(await columnButton.getAttribute('aria-pressed'), 'false', 'ownership selection clears the previous column filter');
      assert.deepEqual(await matrix.locator('[data-matrix-row]').evaluateAll(rows => rows.map(row => ({
        id: row.dataset.matrixRow, match: row.dataset.filterMatch,
      }))), overviewBoxes.map(box => ({ id: box.id, match: String(chip.actionIds.includes(box.id)) })));
      await presentation.getByRole('button', { name: 'Path', exact: true }).click();
      assert.equal(await button.getAttribute('aria-pressed'), 'true', 'same ownership filter survives view switching');
      assert.equal(await matrixKey.count(), 0, 'call-mark key is Matrix-only');
      assert.deepEqual(await overviewStrips.locator('[data-overview-box]').evaluateAll(rows => rows.map(row => ({
        id: row.dataset.overviewBox, match: row.dataset.filterMatch,
      }))), overviewBoxes.map(box => ({ id: box.id, match: String(chip.actionIds.includes(box.id)) })));
      await presentation.getByRole('button', { name: 'Matrix', exact: true }).click();
      await columnButton.click();
      assert.equal(await button.getAttribute('aria-pressed'), 'false', 'column selection clears the ownership filter');
      assert.deepEqual(await matrix.locator('[data-matrix-row]').evaluateAll(rows => rows.map(row => ({
        id: row.dataset.matrixRow, match: row.dataset.filterMatch,
      }))), JOURNEY_FLOW.matrix.rows.map(row => ({ id: row.id, match: String(Boolean(row.cells[column.id])) })));
      await columnButton.click();
    }
    await columnButton.click();
    await presentation.getByRole('button', { name: 'Path', exact: true }).click();
    assert.equal(await overviewStrips.locator('[data-filter-match]').count(), 0, 'Path never retains an invisible matrix column filter');
    await presentation.getByRole('button', { name: 'Matrix', exact: true }).click();
    assert.equal(await columnButton.getAttribute('aria-pressed'), 'false', 'leaving Matrix clears its column selection');
    for (const key of ['Enter', 'Space']) {
      await matrixRow('B1').focus();
      await page.keyboard.press(key);
      await panelFor('B1').waitFor();
      assert.equal(new URL(page.url()).hash, matrixHash('B1'));
      const historyLength = await page.evaluate(() => history.length);
      await matrixRow('C1').click();
      await panelFor('C1').waitFor();
      assert.equal(await page.evaluate(() => history.length), historyLength, 'matrix swaps replace the panel entry');
      await presentation.getByRole('button', { name: 'Path', exact: true }).click();
      await panelFor('C1').waitFor();
      assert.equal(parseIndexHash(new URL(page.url()).hash).overviewStep, 'C1', 'view switching retains selected action');
      await presentation.getByRole('button', { name: 'Matrix', exact: true }).click();
      await page.keyboard.press('Escape');
      await panelFor('C1').waitFor({ state: 'detached' });
      assert.equal(parseIndexHash(new URL(page.url()).hash).mapView, 'matrix', 'panel-owned Back retains current presentation');
      assert.ok(await matrixRow('C1').evaluate(row => row === document.activeElement), 'focus returns to matrix row');
    }
    await matrixRow('D1').click();
    await panelFor('D1').waitFor();
    await page.goBack();
    await panelFor('D1').waitFor({ state: 'detached' });
    await page.goForward();
    await panelFor('D1').waitFor();
    assert.equal(parseIndexHash(new URL(page.url()).hash).mapView, 'matrix');
    await page.goto(`${server.resolvedUrls.local[0]}${matrixHash('C1')}`);
    await panelFor('C1').waitFor();
    await page.reload();
    await panelFor('C1').waitFor();
    await page.goBack();
    await panelFor('C1').waitFor({ state: 'detached' });
    await matrix.waitFor();
    assert.equal(parseIndexHash(new URL(page.url()).hash).mapView, 'matrix', 'direct matrix pane reload and Back stay in matrix');
  }
  await page.goto(`${server.resolvedUrls.local[0]}#dev/components`);
  await cardFor('B1').click();
  await panelFor('B1').waitFor();
  await presentation.getByRole('button', { name: 'Matrix', exact: true }).click();
  await page.reload();
  await panelFor('B1').waitFor();
  await page.goBack();
  await panelFor('B1').waitFor({ state: 'detached' });
  await matrix.waitFor();
  assert.equal(parseIndexHash(new URL(page.url()).hash).mapView, 'matrix', 'presentation change survives pane reload before panel-owned Back');
  await page.evaluate(theme => {
    document.documentElement.classList.toggle('dark', theme.dark);
    document.documentElement.style.colorScheme = theme.colorScheme;
  }, initialTheme);
  const memoryFlow = FLOW_FILES['14-private-memory.json'];
  const memoryStep = memoryFlow.steps[0];
  const canonicalCreateMemory = MCP_SURFACE.operations.find(operation =>
    operation.server === 'instance' && operation.name.startsWith('create memory'));
  assert.ok(canonicalCreateMemory, 'memory first step resolves the canonical create operation');
  assert.deepEqual(callsForStep(memoryFlow, memoryStep).tools.map(operationKey), [operationKey(canonicalCreateMemory)],
    'authored first-step calls override inventoried search/read associations and deduplicate parameter variants');
  await page.goto(`${server.resolvedUrls.local[0]}${indexHash({
    tab: 'flows', sub: 'web', flow: memoryFlow.id, step: 1, platform: '', splices: false,
  })}`);
  const memoryArticle = page.getByRole('article', { name: ours(memoryFlow, memoryStep.title, memoryStep), exact: true });
  await memoryArticle.waitFor();
  await assertToolCalls(memoryArticle, { tools: [canonicalCreateMemory], missing: [] }, 'authored memory precedence');
  await index.locator('.nav-row').first().click();
  await overview.waitFor();
  console.log(`PASS: all ${overviewBoxes.length} light/dark panes, verified chart marks, source exchanges/cards, focus, nonmodal interaction, history and authored memory calls`);
  await page.setViewportSize(initialViewport);
  const distinctLinkedSteps = [...new Map(linkedBoxes.map(box => [`${box.link.file}#${box.link.step}`, box.link])).values()];
  const linkedCounts = distinctLinkedSteps.reduce((counts, link) => {
    const flow = FLOW_FILES[link.file];
    const calls = callsForStep(flow, flow.steps.find(step => step.id === link.step));
    counts.tools += Number(calls.tools.length > 0);
    counts.missing += Number(calls.missing.length > 0);
    return counts;
  }, { tools: 0, missing: 0 });
  console.log(`PASS: ${linkedBoxes.length} chart panels preserve ${distinctLinkedSteps.length} distinct journey destinations; ${linkedCounts.tools} show tool calls, ${linkedCounts.missing} show missing tool calls`);
  await index.locator(`button[title="${FLOWS[0].id}"]`).click();
  console.log(`PASS: ${OVERVIEW.entryName} shows ${overviewBoxes.length} openable actions and preserves all ${linkedBoxes.length} authored links`);
  const journeyRowStyle = await index.locator(`button[title="${FLOWS[0].id}"]`).evaluate(row => {
    const style = getComputedStyle(row);
    return [style.padding, style.fontSize, style.lineHeight, style.gridTemplateColumns, style.gap];
  });
  const search = page.getByRole('textbox', { name: 'Search artboards' });
  await search.fill(OVERVIEW.entryName);
  assert.equal(await index.locator('.nav-row').count(), 1);
  await index.getByText(OVERVIEW.entryName, { exact: true }).waitFor();
  await search.fill('DECIDE');
  assert.equal(await index.locator('.nav-row').count(), 1);
  await search.fill('no matching journey');
  await index.getByRole('status').getByText('No matching artboards').waitFor();
  await page.getByRole('button', { name: 'Clear search', exact: true }).click();
  assert.equal(await index.locator('.nav-row').count(), FLOWS.length + 1);
  for (const flow of FLOWS) {
    await index.locator(`button[title="${flow.id}"]`).click();
    const row = page.getByRole('region', { name: ours(flow, flow.title), exact: true });
    await row.getByText(ours(flow, flow.story), { exact: true }).waitFor();
    assert.equal(await row.locator('.journey-scenario').count(), flow.steps.length + 1);
    assert.equal(await row.locator('.journey-scenario').first().locator('dd').first().textContent(), ours(flow, flow.done.given));
    assert.equal(await row.locator('.journey-artboard-content .journey-artboard-heading').count(), 0);
    const layout = await row.evaluate(board => {
      const title = board.querySelector('.journey-artboard-heading').getBoundingClientRect();
      const content = board.querySelector('.journey-artboard-content').getBoundingClientRect();
      const overall = board.querySelector('.journey-overall').getBoundingClientRect();
      const lane = board.querySelector('.mcp-index-lane').getBoundingClientRect();
      const steps = [...board.querySelectorAll('.mcp-index-lane > li')];
      return title.bottom <= content.top && overall.right < lane.left && steps.every(step => {
        const preview = step.querySelector('.journey-step-preview').getBoundingClientRect();
        const scenario = step.querySelector('.journey-scenario').getBoundingClientRect();
        return scenario.top >= preview.bottom && Math.abs(scenario.left - preview.left) < 1;
      });
    });
    assert.ok(layout, `${flow.id}: each scenario is below its own screens`);
    assert.equal(await row.getByRole('list', { name: `${ours(flow, flow.title)} steps`, exact: true }).locator(':scope > li').count(), flow.steps.length, flow.title);
    await assertToolCalls(row.locator('.journey-overall'), callsForFlow(flow), `${flow.id}: aggregate distinct first use`);
    for (const [stepIndex, step] of flow.steps.entries()) {
      await assertToolCalls(row.locator('.mcp-index-lane > li').nth(stepIndex), callsForStep(flow, step), `${flow.id}#${step.id}: canvas`);
    }
  }
  assert.equal(await page.locator('.journey-artboard').count(), 1);
  await page.getByRole('button', { name: 'Reset zoom', exact: true }).click();
  console.log('PASS: every journey occupies one artboard, with its story and steps');

  for (const width of [1568, 1024, 600]) {
    await page.setViewportSize({ width, height: 900 });
    const [scroll, inner] = await page.evaluate(() => [document.documentElement.scrollWidth, window.innerWidth]);
    assert.ok(scroll <= inner, `${width}px: the page is ${scroll}px wide`);
    assert.equal(await page.locator('.journey-artboard').count(), 1);
  }
  await page.setViewportSize({ width: 1568, height: 900 });
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  await page.getByRole('button', { name: 'Reset zoom', exact: true }).click();
  await page.getByRole('button', { name: 'Zoom out', exact: true }).click();
  await page.getByRole('button', { name: 'Reset zoom', exact: true }).getByText('70%', { exact: true }).waitFor();
  await page.getByRole('button', { name: 'Reset zoom', exact: true }).click();
  await page.getByRole('button', { name: 'Fit journey', exact: true }).click();
  const fit = await page.getByRole('button', { name: 'Reset zoom', exact: true }).textContent();
  assert.ok(parseInt(fit) < 100);
  await page.getByRole('button', { name: 'Reset zoom', exact: true }).click();
  assert.equal(await page.getByRole('button', { name: 'Pan canvas', exact: true }).getAttribute('aria-pressed'), 'true');
  const bounds = await page.locator('.journey-canvas-viewport').boundingBox();
  await page.mouse.move(bounds.x + 700, bounds.y + 200);
  await page.mouse.down();
  await page.mouse.move(bounds.x + 300, bounds.y + 100, { steps: 5 });
  await page.mouse.up();
  assert.ok(await page.locator('.journey-canvas-viewport').evaluate(el => el.scrollLeft > 0));
  assert.equal(await page.getByRole('button', { name: 'Reset zoom', exact: true }).textContent(), '80%');
  await page.getByRole('button', { name: 'Pan canvas', exact: true }).click();
  console.log('PASS: the canvas contains overflow, zooms, fits, and pans');

  const isFitted = id => {
    const viewport = document.querySelector('.journey-canvas-viewport').getBoundingClientRect();
    const board = [...document.querySelectorAll('.journey-artboard')].find(item => item.dataset.artboard === id)?.getBoundingClientRect();
    return board && board.left >= viewport.left && board.right <= viewport.right && board.top >= viewport.top && board.bottom <= viewport.bottom
      && Math.abs((board.top + board.bottom - viewport.top - viewport.bottom) / 2) < 3;
  };
  const { promise: cardScripts, resolve: releaseCardScripts } = Promise.withResolvers();
  const holdCardScript = async route => { await cardScripts; await route.continue(); };
  const cardScript = `**/chatgpt/${viewVersion}/view.js`;
  await page.route(cardScript, holdCardScript);
  try {
    await Promise.all([
      page.waitForRequest(request => new URL(request.url()).pathname === `/chatgpt/${viewVersion}/view.js`),
      index.locator('button[title="ship"]').click(),
    ]);
    const lateBoard = page.locator('.journey-artboard[data-artboard="ship"]');
    await lateBoard.waitFor();
    const initialHeight = await lateBoard.evaluate(board => board.offsetHeight);
    await page.getByRole('button', { name: 'Fit journey', exact: true }).click();
    releaseCardScripts();
    await lateBoard.frameLocator('iframe').first().locator('body[data-status="ready"] #root > *').first().waitFor();
    await page.waitForFunction(height => document.querySelector('.journey-artboard[data-artboard="ship"]').offsetHeight !== height, initialHeight);
    await page.waitForFunction(isFitted, 'ship');
    const canvasViewport = page.locator('.journey-canvas-viewport');
    await canvasViewport.focus();
    await page.keyboard.press('Home');
    await page.waitForFunction(() => document.querySelector('.journey-canvas-viewport').scrollTop === 0);
    const manualZoom = await page.getByRole('button', { name: 'Reset zoom', exact: true }).textContent();
    await page.setViewportSize({ width: 1440, height: 950 });
    await page.waitForFunction(() => Math.abs(parseFloat(document.querySelector('.journey-canvas-stage').style.height)
      - document.querySelector('.journey-canvas').getBoundingClientRect().height) < 1);
    assert.equal(await canvasViewport.evaluate(viewport => viewport.scrollTop), 0, 'resize preserves keyboard pan');
    assert.equal(await page.getByRole('button', { name: 'Reset zoom', exact: true }).textContent(), manualZoom);
    await page.getByRole('button', { name: 'Fit journey', exact: true }).click();
    await page.waitForFunction(isFitted, 'ship');
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.waitForFunction(isFitted, 'ship');
    await page.getByRole('button', { name: 'Reset zoom', exact: true }).click();
    await page.setViewportSize({ width: 1568, height: 900 });
    await page.getByRole('button', { name: 'Reset zoom', exact: true }).getByText('80%', { exact: true }).waitFor();
    console.log(`PASS: ${mode} keeps Fit centered after real late-loading MCP cards resize`);
  } finally {
    releaseCardScripts();
    await page.unroute(cardScript, holdCardScript);
  }

  for (const journey of FLOWS) {
    await index.locator(`button[title="${journey.id}"]`).click();
    assert.equal(await page.locator('.journey-artboard').count(), 1);
    await page.getByRole('button', { name: 'Reset zoom', exact: true }).getByText('80%', { exact: true }).waitFor();
    await page.evaluate(() => document.fonts.ready);
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    const expectedFit = await page.locator('.journey-canvas-viewport').evaluate(viewport => {
      const board = viewport.querySelector('.journey-artboard');
      return Math.min(1, (viewport.clientWidth - 64) / board.offsetWidth, (viewport.clientHeight - 64) / board.offsetHeight);
    });
    await page.getByRole('button', { name: 'Fit journey', exact: true }).click();
    await page.waitForFunction(isFitted, journey.id);
  }
  await page.reload();
  await index.locator('button[aria-current="page"]').waitFor();
  assert.ok(page.url().endsWith(`artboard=${FLOWS.at(-1).id}`));
  await page.goto(`${server.resolvedUrls.local[0]}#dev/components?artboard=ship`);
  console.log('PASS: each artboard opens at 80%, Fit centers it on demand, and reload restores the selection');

  const flow = FLOWS.find(item => item.id === 'ship');
  const title = step => ours(flow, flow.steps[step - 1].title, flow.steps[step - 1]);
  await page.getByRole('button', { name: `${ours(flow, flow.title)}, step 3: ${title(3)}`, exact: true }).click();
  const board = page.getByRole('region', { name: ours(flow, flow.title), exact: true });
  const at = async step => {
    await board.getByRole('article', { name: title(step), exact: true }).waitFor();
    assert.match(page.url(), step === 1 ? /\?flow=ship(?:&artboard=ship)?$/ : new RegExp(`flow=ship&step=${step}(?:&artboard=ship)?$`));
  };
  await at(3);
  await board.getByRole('button', { name: 'Next step', exact: true }).click();
  await at(4);
  await page.keyboard.press('ArrowLeft');
  await at(3);
  await board.getByRole('button', { name: 'Previous step', exact: true }).click();
  await at(2);
  await page.keyboard.press('ArrowLeft');
  await at(1);
  await board.getByText(`1 of ${flow.steps.length}`, { exact: true }).waitFor();
  console.log('PASS: a step on the canvas opens the step-through, which moves with the arrows and the keys');

  await board.getByText(ours(flow, flow.story), { exact: true }).waitFor();
  await board.getByText(ours(flow, flow.steps[0].then, flow.steps[0]), { exact: true }).first().waitFor();
  await board.getByText('Scenario details', { exact: true }).click();
  for (const part of ['given', 'when', 'then', 'falsifier']) await board.locator('.journey-step-details').getByText(ours(flow, flow.steps[0][part], flow.steps[0]), { exact: true }).waitFor();
  console.log('PASS: the step shows its outcome, with the complete scenario in details');

  // Every step of every flow as our journey: its screens render in their frames, each kind as itself, it says in words
  // that it is ours, and it shows its friction when it has one.
  const shownLine = text => text.split('\n')[0].replace(/\*\*|`/g, '').replace(/\[((?:[^[\]]|\[[^\]]*\])+)\]\([^)]*\)/g, '$1');
  const renders = async (article, screens) => {
    const rendered = article.locator(':scope > .mcp-index-screens');
    assert.equal(await rendered.count(), 1, 'the step has one rendered screen sequence');
    let cardIndex = 0;
    for (const screen of screens.flatMap(screen => screen.conversation?.screens ?? [screen])) {
      // A chat turn's first line reads as rendered: bold, code and link markup gone, a link left as its words. Its
      // paragraphs render in one block, so the first line is found within it.
      if (screen.chat) await rendered.locator('.mcp-index-chat').getByText(shownLine(screen.chat[0].text)).first().waitFor();
      if (screen.web) await rendered.locator(`[data-web="${screen.web}"]`).first().waitFor();
      if (screen.wireframe) await (screen.wireframe.title
        ? rendered.locator('.mcp-index-wireframe strong', { hasText: screen.wireframe.title })
        : rendered.locator('.mcp-index-wireframe').getByText(screen.wireframe.elements[0], { exact: true })).first().waitFor();
      if (screen.missing) await rendered.getByText(screen.missing, { exact: true }).waitFor();
      if (screen.card) {
        const card = rendered.frameLocator('iframe').nth(cardIndex++);
        await card.locator('body[data-status="ready"] #root > *').first().waitFor();
        assert.ok((await card.locator('#root').innerText()).trim(), `${screen.card}: rendered card content`);
      }
    }
  };
  const inBot = screen => !screen.web && !screen.wireframe;
  const frameCount = screens => screens.filter((screen, at) => !(at && !screen.conversation && !screens[at - 1].conversation && inBot(screen) && inBot(screens[at - 1]))).length;
  for (const each of FLOWS) {
    await page.goto(`${server.resolvedUrls.local[0]}#dev/components?flow=${each.id}`);
    const region = page.getByRole('region', { name: ours(each, each.title), exact: true });
    for (const [index, step] of each.steps.entries()) {
      if (index) await page.keyboard.press('ArrowRight');
      const article = region.getByRole('article', { name: ours(each, step.title, step), exact: true });
      await article.waitFor();
      // One frame per place the person is: a bot's chat and cards share one, a page has its own.
      // Only outermost frames: a web screen's own figures (a media card's images) sit inside its frame.
      assert.equal(await article.locator('figure:not(figure figure)').count(), frameCount(step.screens), `${each.id}: ${step.title}`);
      assert.equal(await article.locator('.mcp-index-friction').count(), step.friction ? 1 : 0, `${each.id}: ${step.title}`);
      assert.equal(await article.locator('.journey-step-details').getByText('Friction').count(), 0, `${each.id}: ${step.title}: friction inside the scenario`);
      await assertToolCalls(article.locator('.mcp-index-step-text'), callsForStep(each, step), `${each.id}#${step.id}: step-through`);
      await article.getByText(ours(each, step.then, step), { exact: true }).first().waitFor();
      const origin = await article.locator('.mcp-index-origin-mark').getAttribute('aria-label');
      if (step.evals) assert.equal(origin, step.evals.some(id => [...INVITES, ...LEARNING, ...TEAM].find(scenario => scenario.id === id)?.status === 'NOT RUN')
        ? 'Illustrated conversation · written, not yet run, not a host capture'
        : 'Illustrated conversation · linked live system evidence, not a host capture', `${each.id}: ${step.title}`);
      else {
        assert.equal(origin, 'Our journey: what we want to be true, from the code, not a recording', `${each.id}: ${step.title}`);
        await article.locator('.status-pill', { hasText: /^Our journey$/ }).waitFor();
      }
      await renders(article, JSON.parse(ours(each, JSON.stringify(step.screens), step)));
      if (each.id === 'ship' && step.id === 'ask-for-the-frankfurt-label') {
        const card = article.frameLocator('iframe').first();
        await card.getByText('Frankfurt region label and CET/CEST on the latency and crash views', { exact: true }).waitFor();
        await card.getByText('Working', { exact: true }).waitFor();
      }
      if (each.id === 'teammate' && step.id === 'marcuss-bot-already-knows-the-rules') {
        const card = article.frameLocator('iframe').first();
        await card.getByText('Must follow', { exact: true }).waitFor();
        await card.getByText('Every cutover step names its rollback before it runs', { exact: true }).waitFor();
      }
    }
  }
  console.log('PASS: our journey renders every step from the code, says so in words, with cards, Studio screens, wireframes and missing screens');
  console.log(`PASS: ${mode} renders the Frankfurt working card and Marcus's accepted guidance in full step views`);

  // A platform's ground truth: every place in its lane in order, each recording in its own words with when and where
  // it was recorded, each gap with nothing of ours, and our journey laid over it only when asked.
  for (const platform of BOTS.platforms) {
    for (const each of FLOWS.filter(item => item.observed)) {
      await page.goto(`${server.resolvedUrls.local[0]}#dev/components?flow=${each.id}&platform=${platform.id}`);
      const region = page.getByRole('region', { name: ours(each, each.title, undefined, platform), exact: true });
      const count = seen(each, platform.id);
      await region.getByText(`Seen on ${platform.label}: ${count.seen} of ${count.of} bot steps`, { exact: true }).waitFor();
      for (const [index, item] of lane(each, platform.id).entries()) {
        if (index) await page.keyboard.press('ArrowRight');
        assert.match(page.url(), new RegExp(`platform=${platform.id}$`), `${each.id} ${index + 1}: the platform stays`);
        const where = item.on === BROWSER ? 'in a browser or Studio' : `on ${platform.label}`;
        const article = region.getByRole('article', { name: item.kind === 'gap' ? `Not recorded ${where}` : item.entry.title, exact: true });
        await article.waitFor();
        // Friction is our note on the journey: a platform's ground truth shows none of it.
        assert.equal(await article.locator('.mcp-index-friction').count(), 0, `${each.id} ${index + 1}: friction in ground truth`);
        if (item.kind === 'gap') {
          await article.getByText(`This step hasn't been recorded ${where}.`, { exact: true }).waitFor();
          assert.equal(await article.getByText(ours(each, item.step.then, item.step, platform), { exact: true }).count(), 0, `${each.id} ${index + 1}: no words of ours in a gap`);
          continue;
        }
        await renders(article, item.entry.screens);
        const origin = await article.locator('.mcp-index-origin-mark').getAttribute('aria-label');
        assert.ok(origin.startsWith(item.entry.blocked ? 'Run live' : 'Seen live') && origin.includes(item.entry.ranBy) && origin.includes(`recorded ${item.entry.recorded.at}`), `${each.id} ${index + 1}: ${origin}`);
        if (item.on === BROWSER) assert.ok(origin.includes(`recorded in a browser or Studio, not on ${platform.label}`), `${each.id} ${index + 1}: a browser recording says so`);
        await article.locator('.status-pill', { hasText: `Recorded ${where}, ${item.entry.recorded.at}` }).waitFor();
      }
    }
  }
  console.log('PASS: each platform shows its own recordings, when and where they were recorded, and its gaps with nothing of ours');

  // Our journey laid over one platform: each splice says which decision it is, a departure shows ours beside it.
  const decide = FLOWS.find(item => item.id === 'decide');
  const duet = BOTS.platforms.find(item => item.id === 'claude-duet');
  await page.goto(`${server.resolvedUrls.local[0]}#dev/components?artboard=decide&platform=${duet.id}`);
  await page.getByRole('combobox', { name: 'Layers', exact: true }).click();
  await page.getByRole('option', { name: 'With our journey', exact: true }).click();
  assert.match(page.url(), /platform=claude-duet&splices=1$/);
  const spliced = page.getByRole('region', { name: ours(decide, decide.title, undefined, duet), exact: true });
  await spliced.getByText(ours(decide, decide.story, undefined, duet), { exact: true }).waitFor();
  const marks = lane(decide, duet.id).map(splice);
  const pills = await spliced.locator('.mcp-index-lane > li .journey-step-title .status-pill').allTextContents();
  assert.deepEqual(pills.filter(text => ['Expected, not observed', 'Not in our journey', 'Not a fair run', 'Differs from ours'].includes(text)), marks.filter(Boolean));
  assert.equal(await spliced.locator('section[aria-label="Ours"]').count(), marks.filter(mark => mark === 'Differs from ours' || mark === 'Not a fair run').length);
  await page.getByRole('combobox', { name: 'Client', exact: true }).click();
  await page.getByRole('option', { name: 'Our journey', exact: true }).click();
  assert.doesNotMatch(page.url(), /platform=|splices=/);
  console.log('PASS: with our journey laid over a platform, every splice is named and every departure shows ours');

  for (const platform of BOTS.platforms) {
    await page.goto(`${server.resolvedUrls.local[0]}#dev/components?flow=collaboration-start&platform=${platform.id}`);
    const article = page.getByRole('article', { name: 'A fresh client gets oriented', exact: true });
    await article.getByText('What is happening with saved carts?', { exact: true }).waitFor();
    assert.equal(await article.locator('figure').getAttribute('data-agent'), platform.bot);
    assert.equal(await article.locator('.mcp-index-origin-mark').getAttribute('aria-label'), 'Illustrated conversation · linked live system evidence, not a host capture');
    assert.equal(await page.getByRole('combobox', { name: 'Layers', exact: true }).count(), 0);
  }
  await page.goto(`${server.resolvedUrls.local[0]}#dev/components?flow=ship`);
  await page.getByRole('button', { name: 'Back to canvas', exact: true }).waitFor();
  console.log('PASS: illustrated eval conversations remain visible in every selected client frame without claiming a live capture');

  await page.getByRole('button', { name: 'Back to canvas', exact: true }).click();
  assert.equal(await page.locator('.journey-artboard').count(), 1);
  assert.match(page.url(), /#dev\/components(?:\?artboard=\w+)?$/);
  console.log('PASS: All flows returns to the canvas');

  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Components', exact: true }).click();
  await page.locator('.mcp-web-canvas figcaption', { hasText: /^Button$/ }).waitFor();
  assert.match(page.url(), /view=web$/);
  console.log('PASS: Components opens on the web canvas');
  await page.getByRole('button', { name: 'MCP', exact: true }).click();
  await page.getByRole('columnheader', { name: 'Can approve on a card', exact: true }).waitFor();
  const captions = await page.locator('.mcp-index-states figcaption').allTextContents();
  assert.deepEqual(captions, SURFACES.flatMap(surface => surface.states.map(state => `${surface.name} · ${state.label}`)));
  await page.locator('.mcp-index-vocabulary').getByText('Accepted', { exact: true }).waitFor();
  assert.match(page.url(), /view=mcp$/);
  const cardFrames = page.locator('.mcp-index-states iframe');
  assert.equal(await cardFrames.count(), captions.length);
  for (let index = 0; index < captions.length; index++) {
    const state = SURFACES.flatMap(surface => surface.states)[index];
    const frame = page.frameLocator('.mcp-index-states iframe').nth(index);
    await frame.locator(`${state.result ? 'body[data-status="ready"] ' : ''}#root > *`).first().waitFor();
    if (state.result) assert.ok((await frame.locator('#root').innerText()).trim(), `${captions[index]} renders its card`);
  }
  const stateFrame = (surface, state) => {
    const index = SURFACES.flatMap(item => item.states.map(entry => `${item.id}/${entry.id}`)).indexOf(`${surface}/${state}`);
    assert.ok(index >= 0, `${surface}/${state} is in the MCP index`);
    return page.frameLocator('.mcp-index-states iframe').nth(index);
  };
  // Rows under a standing's section carry no pill repeating it.
  const grouped = stateFrame('decisions', 'proposals');
  assert.ok(await grouped.locator('.mcp-apps-section .mcp-apps-rows > *').count() > 0, 'the decisions card groups its rows');
  assert.equal(await grouped.locator('.mcp-apps-section .status-pill').count(), 0, 'grouped rows repeat no section name');
  const verdict = stateFrame('thread', 'verdict');
  assert.equal(await verdict.locator('.status-pill').innerText(), 'In progress');
  assert.deepEqual(await verdict.locator('[data-slot="item-title"]').allTextContents(), ['Reports export offline', 'Postgres tests pass']);
  assert.equal(await verdict.getByRole('button', { name: 'Open in Studio' }).count(), 1);
  console.log('PASS: the MCP canvas shows the bots, the vocabulary and every card state');

  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Brand', exact: true }).click();
  await page.getByRole('heading', { name: 'Typography', exact: true }).waitFor();
  await page.getByRole('heading', { name: 'Spacing', exact: true }).waitFor();
  await page.getByRole('heading', { name: 'Surfaces', exact: true }).waitFor();
  assert.match(page.url(), /view=brand$/);
  await page.evaluate(() => document.fonts.ready);
  assert.ok(await page.evaluate(() => document.fonts.check('500 56px Agrandir')));
  console.log('PASS: Brand renders the loaded Agrandir face, UI type, spacing, and surface tokens');

  {
      assert.equal(await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Tools', exact: true }).count(), 0);
      await page.goto(`${server.resolvedUrls.local[0]}#dev/components?view=tools`);
      await page.getByRole('heading', { name: OVERVIEW.title, exact: true }).waitFor();
      await page.waitForFunction(expected => location.hash === expected, indexHash({
        tab: 'flows', sub: 'web', artboard: 'overview', flow: '', platform: '', splices: false,
      }));
      assert.equal(await page.locator('[data-capability-map], [data-capability-group], .mcp-surface-artboard').count(), 0);
      await page.locator('[data-overview-box="E8"]').click();
      const stepPanel = page.locator('[data-overview-step-panel="E8"]');
      await stepPanel.waitFor();
      const expectedKeys = STEP_PANELS.E8.calls.tools.map(operationKey);
      assert.deepEqual(expectedKeys, ['instance:decide_proposal', 'instance:show_decision'],
        'accepting a proposal calls only the card decision and refresh');
      assert.deepEqual(await stepPanel.locator('[data-operation][data-server]').evaluateAll(items =>
        items.map(item => `${item.dataset.server}:${item.dataset.operation}`)), expectedKeys);
      const otherKnowledge = MCP_SURFACE.capabilityGroups.find(group => group.operations.includes('instance:show_decision'))
        .operations.filter(key => !expectedKeys.includes(key));
      assert.ok(otherKnowledge.length, 'the catalog has unrelated knowledge operations to guard against');
      for (const key of otherKnowledge) {
        const operation = MCP_SURFACE.operations.find(item => operationKey(item) === key);
        assert.equal(await stepPanel.locator(`[data-server="${operation.server}"][data-operation="${operation.name}"]`).count(), 0,
          `${key}: no unrelated knowledge call leaks into E8`);
      }
      await page.keyboard.press('Escape');
      await stepPanel.waitFor({ state: 'detached' });
      console.log('PASS: Tools routes show the chart, and each step keeps only its own tool calls');
    }

  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Evals', exact: true }).click();
  const evals = page.getByRole('navigation', { name: 'Evals', exact: true });
  // Every contract in the registered families is listed.
  const scenarioCount = ['collaboration', 'invite', 'learning', 'team', 'permission'].reduce((count, family) =>
    count + [...readFileSync(new URL(`../../docs/${family}-eval-contracts.md`, import.meta.url), 'utf8').matchAll(/^### [A-Z]+-\d+ — /gm)].length, 0);
  assert.equal(await evals.locator('.nav-row').count(), scenarioCount);
  assert.deepEqual(await evals.locator('.nav-row').first().evaluate(row => {
    const style = getComputedStyle(row);
    return [style.padding, style.fontSize, style.lineHeight, style.gridTemplateColumns, style.gap];
  }), journeyRowStyle);
  await page.getByRole('heading', { name: COLLABORATION[0].title, exact: true }).waitFor();
  await page.getByRole('textbox', { name: 'Search evals' }).fill('COL-34');
  assert.equal(await evals.locator('.nav-row').count(), 1);
  await evals.locator('.nav-row').click();
  await page.getByRole('heading', { name: COLLABORATION.find(scenario => scenario.id === 'COL-34').title, exact: true }).waitFor();
  assert.equal(await page.locator('.journey-artboard[data-artboard^="COL-"]').count(), 1);
  assert.equal(await page.locator('.journey-artboard-content .journey-artboard-heading').count(), 0);
  assert.deepEqual(await page.locator('.journey-scenario').first().locator('dt').allTextContents(), ['Given', 'When', 'Then']);
  const resumeSteps = FLOWS.flatMap(flow => flow.steps.filter(step => step.evals?.includes('COL-34')));
  assert.equal(await page.locator('.journey-artboard .journey-scenario').count(), resumeSteps.length + 1);
  assert.equal(await page.locator('.journey-artboard figure').count(), resumeSteps.flatMap(step => step.screens).length);
  assert.deepEqual(await page.locator('.journey-scenario').first().locator('.journey-scenario-note h5').allTextContents(), ['Recorded evidence', 'Required evidence']);
  assert.match(page.url(), /view=evals&eval=COL-34$/);
  assert.equal(await page.getByRole('button', { name: 'Reset zoom', exact: true }).textContent(), '80%');
  console.log(`PASS: Evals lists the ${scenarioCount} BDD scenarios with recorded status and opens a searched scenario as an artboard`);

  await page.getByRole('textbox', { name: 'Search evals' }).fill('TEAM-01');
  assert.equal(await evals.locator('.nav-row').count(), 1);
  await evals.locator('.nav-row').click();
  await page.getByRole('heading', { name: TEAM[0].title, exact: true }).waitFor();
  assert.match(page.url(), /view=evals&eval=TEAM-01$/);
  console.log('PASS: Evals search opens the separate TEAM contract');

  await page.getByRole('textbox', { name: 'Search evals' }).fill('PERM-04');
  assert.equal(await evals.locator('.nav-row').count(), 1);
  await evals.locator('.nav-row').click();
  await page.getByRole('heading', { name: PERMISSION[3].title, exact: true }).waitFor();
  assert.match(page.url(), /view=evals&eval=PERM-04$/);

  for (const scenario of [...COLLABORATION, ...INVITES, ...LEARNING, ...TEAM, ...PERMISSION]) {
    await page.goto(`${server.resolvedUrls.local[0]}#dev/components?view=evals&eval=${scenario.id}`);
    const artboard = page.locator(`.journey-artboard[data-artboard="${scenario.id}"]`);
    await artboard.getByRole('heading', { name: scenario.title, exact: true }).waitFor();
    const unrun = scenario.status === 'NOT RUN';
    assert.equal(await artboard.locator('.artboard-status').getAttribute('data-status'), scenario.status);
    assert.doesNotMatch(await artboard.innerText(), /validated system behavior|recorded live evaluation evidence/);
    const ledgerLink = artboard.getByRole('link', { name: 'Read the recorded evidence ledger', exact: true });
    assert.equal(await ledgerLink.count(), unrun ? 0 : 1);
    if (!unrun) {
      const family = { COL: 'collaboration', INV: 'invite', LEARN: 'learning', TEAM: 'team', PERM: 'permission' }[scenario.id.split('-')[0]];
      assert.equal(await ledgerLink.getAttribute('href'),
        `https://github.com/gethamster/hamster/blob/main/apps/studio/evals/${family}/results.md#scenario-checklist`);
    }
    const steps = FLOWS.flatMap(flow => flow.steps.filter(step => step.evals?.includes(scenario.id)));
    const story = steps.length
      ? unrun ? 'Illustrated interaction, written and not yet run' : `Illustrated interaction · recorded status: ${scenario.status}`
      : unrun ? 'Written contract, not yet run' : `Written contract · recorded status: ${scenario.status}`;
    assert.ok((await artboard.innerText()).includes(`${scenario.id} · ${story}`), `${scenario.id}: status-aware story`);
    if (!unrun) assert.doesNotMatch(await artboard.locator('.journey-artboard-heading').innerText(), /not yet run/);
    if (scenario.id.startsWith('PERM-')) {
      assert.equal(steps.length, 0, `${scenario.id}: contract only, no authored journey`);
      assert.equal(await artboard.getByRole('heading', { name: 'Recorded evidence', exact: true }).count(), 0,
        `${scenario.id}: no scenario-specific note is inferred from its verdict`);
      assert.doesNotMatch(await artboard.innerText(), /Illustrated interaction|Conversations illustrate|Conversations are illustrations/);
      assert.equal(await artboard.getByRole('heading', { name: 'Explore the interaction', exact: true }).count(), 0);
      assert.equal(await artboard.locator(`ol[aria-label="${scenario.id} interactions"]`).count(), 0, `${scenario.id}: no empty interaction lane`);
      assert.equal(await artboard.locator('section.journey-overall[aria-label="Demonstrations and evidence"] > ul').count(), 0,
        `${scenario.id}: no empty interaction links`);
      const scenarioEvidence = artboard.locator('.journey-scenario-note').filter({ has: page.getByRole('heading', { name: 'Required evidence', exact: true }) });
      const evidenceText = await scenarioEvidence.locator('h5').evaluate(heading => heading.nextElementSibling.innerText);
      assert.equal((await page.locator('body').innerText()).split(evidenceText).length - 1, 1,
        `${scenario.id}: the scenario's evidence appears once on the page, beside its Given/When/Then`);
      const sharedRules = artboard.locator('details').filter({ has: page.locator('summary', { hasText: 'Required shared permission rules' }) });
      assert.equal(await sharedRules.count(), 1, `${scenario.id}: owning contract rules are reachable`);
      assert.equal(await sharedRules.evaluate(details => details.parentElement.matches('section.journey-overall[aria-label="Demonstrations and evidence"]')), true,
        `${scenario.id}: shared rules stay inside the existing evidence column`);
      assert.equal(await sharedRules.evaluate(details => details.open), false);
      const evidenceColumn = sharedRules.locator('..');
      assert.equal(await evidenceColumn.locator(':scope > p').count(), 0,
        `${scenario.id}: no scenario-specific note appears in the evidence column`);
      assert.equal(await evidenceColumn.locator(':scope > a').count(), unrun ? 0 : 1,
        `${scenario.id}: the closed evidence column adds only an owning-ledger link after a result`);
      assert.equal(await evidenceColumn.locator(':scope > *').count(), unrun ? 1 : 2,
        `${scenario.id}: no scenario-specific summary remains beside the closed disclosure`);
      await sharedRules.locator('summary').click();
      const preamble = readFileSync(new URL('../../docs/permission-eval-contracts.md', import.meta.url), 'utf8').split('\n## Permission-item coverage inventory\n', 1)[0];
      for (const [, heading] of preamble.matchAll(/^## (.+)$/gm)) {
        assert.ok(await sharedRules.getByRole('heading', { name: heading, exact: true }).isVisible(), `${scenario.id}: ${heading}`);
      }
      assert.equal(await sharedRules.getByRole('table').count(), 0, `${scenario.id}: the disclosure contains only common setup and evidence rules`);
      assert.equal((await page.locator('body').innerText()).split(evidenceText).length - 1, 1,
        `${scenario.id}: opening shared rules does not repeat the scenario's evidence`);
    } else {
      assert.ok(steps.length > 0, `${scenario.id}: linked interaction`);
      assert.ok((await artboard.innerText()).includes('Conversations illustrate written scenarios, not evaluated behavior or captures from the named hosts.'));
      assert.equal(await artboard.getByRole('heading', { name: 'Explore the interaction', exact: true }).count(), 1);
    }
    assert.equal(await artboard.locator('.journey-scenario').count(), steps.length + 1);
    assert.equal(await artboard.locator('figure').count(), steps.flatMap(step => step.screens).length);
    if (scenario.id.startsWith('LEARN-')) {
      assert.equal(await artboard.locator('.mcp-index-chat-calls').count(), 0, `${scenario.id}: no duplicated per-turn MCP disclosure`);
      for (const platform of BOTS.platforms.filter(item => ['grok', 'claude', 'chatgpt'].includes(item.id))) {
        await page.getByRole('combobox', { name: 'Client', exact: true }).click();
        await page.getByRole('option', { name: platform.label, exact: true }).click();
        const expected = steps.flatMap(step => step.screens.map(screen => screen.web ? null : platform.bot));
        assert.deepEqual(await artboard.locator('figure').evaluateAll(frames => frames.map(frame => frame.dataset.agent ?? null)), expected,
          `${scenario.id}: client frames switch and Studio stays in place`);
      }
    }
    console.log(`PASS: ${scenario.id} shows its ledger-owned ${scenario.status} status without illustration validation claims`);
  }

  const catalog = COLLABORATION;
  for (const scenario of catalog) {
    await page.goto(`${server.resolvedUrls.local[0]}#dev/components?view=evals&eval=${scenario.id}`);
    const artboard = page.locator(`.journey-artboard[data-artboard="${scenario.id}"]`);
    await artboard.getByRole('heading', { name: scenario.title, exact: true }).waitFor();
    await artboard.getByText(scenario.note, { exact: true }).waitFor();
    assert.equal(await artboard.locator('.artboard-status').getAttribute('data-status'), scenario.status);
    const steps = FLOWS.flatMap(flow => flow.steps.filter(step => step.evals?.includes(scenario.id)));
    assert.ok(steps.length >= 3, `${scenario.id}: has a multi-step interaction`);
    const conversations = steps.flatMap(step => step.screens);
    assert.equal(await artboard.locator('figure').count(), conversations.length);
    assert.ok(conversations.some(screen => screen.conversation?.screens.flatMap(content => content.chat ?? []).length >= 4), `${scenario.id}: shows a continuing conversation`);
    const picturedPeople = conversations.filter(screen => screen.conversation).map(screen => screen.conversation.who);
    const labels = await artboard.locator('.journey-frame-person').allTextContents();
    assert.deepEqual(labels, picturedPeople, `${scenario.id}: every perspective names its person`);
    for (const notification of await artboard.locator('.journey-notification').all()) {
      await notification.getByText('Webhook details', { exact: true }).click();
      assert.ok(await notification.locator('details').evaluate(el => el.open), `${scenario.id}: notification payload can be inspected`);
      assert.ok((await notification.locator('code').textContent()).match(/^(discovery.updated|thread.updated|decision.requested)$/));
      await notification.getByText('Webhook details', { exact: true }).click();
    }
    for (const step of steps) {
      for (const turn of step.screens.flatMap(screen => screen.conversation?.screens ?? [screen]).flatMap(screen => screen.chat ?? [])) {
        assert.ok((await artboard.locator('figure').allTextContents()).some(text => text.includes(turn.text.replace(/\*\*|`/g, ''))), `${scenario.id}: conversation turn is rendered`);
      }
    }
    const evidenceFirst = await artboard.locator('.journey-scenario').first().evaluate(el => el.firstElementChild.querySelector('h5')?.textContent);
    assert.equal(evidenceFirst, 'Recorded evidence', `${scenario.id}: checklist evidence precedes the contract`);
    await artboard.locator('.journey-evidence-records > summary').click();
    assert.equal(await artboard.locator('.journey-evidence-record').count(), scenario.records.length);
    for (const record of scenario.records) {
      const detail = artboard.locator('.journey-evidence-record').filter({ has: page.locator('summary', { hasText: record.title }) });
      await detail.locator(':scope > summary').click();
      assert.ok(await detail.evaluate(el => el.open), `${scenario.id}: original verification record opens with canvas panning enabled`);
      assert.ok((await detail.textContent()).length > record.title.length + 100, `${scenario.id}: full evidence is present`);
      await detail.locator(':scope > summary').click();
    }
    console.log(`PASS: ${scenario.id} displays ${steps.length} interaction steps, checklist evidence and ${scenario.records.length} full verification records`);
    for (const platform of BOTS.platforms.filter(item => ['grok', 'claude', 'chatgpt'].includes(item.id))) {
      await page.getByRole('combobox', { name: 'Client', exact: true }).click();
      await page.getByRole('option', { name: platform.label, exact: true }).click();
      assert.ok(page.url().includes(`eval=${scenario.id}&platform=${platform.id}`));
      assert.deepEqual(await artboard.locator('figure').evaluateAll(frames => frames.map(frame => frame.dataset.agent)), conversations.map(() => platform.bot));
      await artboard.getByText(scenario.note, { exact: true }).waitFor();
      assert.ok(await artboard.locator('.journey-evidence-records').evaluate(el => el.open), 'switching clients preserves expanded evidence');
    }
    console.log(`PASS: ${scenario.id} switches between Grok, Claude and ChatGPT without losing its evidence`);
  }

  await page.reload();
  const lastClient = BOTS.platforms.filter(item => ['grok', 'claude', 'chatgpt'].includes(item.id)).at(-1);
  await page.getByRole('combobox', { name: 'Client', exact: true }).getByText(lastClient.label, { exact: true }).waitFor();
  assert.ok(page.url().includes(`eval=${catalog.at(-1).id}&platform=${lastClient.id}`));

  await page.getByRole('button', { name: 'Back to workspace', exact: true }).click();
  await page.getByRole('heading', { name: 'No projects available', exact: true }).waitFor();
  assert.deepEqual(errors, []);
  console.log('PASS: any signed-in person opens #dev/components by its link');
} finally {
  await browser.close();
  await server.close();
}
