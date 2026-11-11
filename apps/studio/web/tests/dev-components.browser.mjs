import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer, preview } from 'vite';
import { BROWSER, SURFACES, fillBot, flowCast, indexHash, lane, parseIndexHash, seen, splice } from '../src/mcp-apps-index.mjs';
import { parseEvalCatalog } from '../src/eval-catalog.mjs';
import { JOURNEY_PARTS, getJourneyPart, MAP_STATE_NAMES, OPERATION_KINDS, PROOF_STATES } from '../src/MapLanguage.mjs';
import { buildToolIndex } from '../src/mcp-surface-index.mjs';
import { buildChartStepPanels } from '../src/mcp-chart-steps.mjs';

// The flow files, in the page's order, and our journey's words as the page reads them with no platform selected.
const flowsDir = new URL('../src/flows/', import.meta.url);
const FLOW_FILES = Object.fromEntries(readdirSync(flowsDir).filter(name => /^\d+-.+\.json$/.test(name))
  .sort((a, b) => a.localeCompare(b, undefined, { numeric: true })).map(name => [name, JSON.parse(readFileSync(new URL(name, flowsDir), 'utf8'))]));
const FLOWS = Object.values(FLOW_FILES);
const BOTS = JSON.parse(readFileSync(new URL('bots.json', flowsDir), 'utf8'));
const MCP_SURFACE = JSON.parse(readFileSync(new URL('mcp-surface.json', flowsDir), 'utf8'));
const OVERVIEW = JSON.parse(readFileSync(new URL('overview.json', flowsDir), 'utf8'));
const TOOL_INDEX = buildToolIndex(MCP_SURFACE, FLOW_FILES);
const OVERVIEW_BOXES = OVERVIEW.strips.flatMap(strip => strip.boxes);
const OVERVIEW_LINKS = Object.fromEntries(OVERVIEW_BOXES.filter(box => box.link).map(box => {
  const flow = FLOW_FILES[box.link.file];
  return [box.id, indexHash({ tab: 'flows', sub: 'web', artboard: flow.id, flow: flow.id,
    step: flow.steps.findIndex(step => step.id === box.link.step) + 1, platform: '', splices: false })];
}));
const STEP_PANELS = buildChartStepPanels({
  overview: OVERVIEW, catalog: MCP_SURFACE, flowFiles: FLOW_FILES, toolIndex: TOOL_INDEX, links: OVERVIEW_LINKS,
});
const INVITES = parseEvalCatalog(
  readFileSync(new URL('../../docs/invite-eval-contracts.md', import.meta.url), 'utf8'),
  readFileSync(new URL('../../evals/invite/results.md', import.meta.url), 'utf8'));
const LEARNING = parseEvalCatalog(
  readFileSync(new URL('../../docs/learning-eval-contracts.md', import.meta.url), 'utf8'),
  readFileSync(new URL('../../evals/learning/results.md', import.meta.url), 'utf8'));
const TEAM = parseEvalCatalog(
  readFileSync(new URL('../../docs/team-eval-contracts.md', import.meta.url), 'utf8'),
  readFileSync(new URL('../../evals/team/results.md', import.meta.url), 'utf8'));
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
const assertChartCalls = (id, context) => {
  const wires = MCP_SURFACE.chartWires.filter(wire => wire.card === id);
  const model = STEP_PANELS[id];
  if (wires.length) {
    assert.deepEqual(model.calls.tools.map(operationKey),
      [...new Set(wires.flatMap(wire => wire.evidence.flatMap(item => item.operation ? [item.operation] : [])))],
      `${context}: explicit card wires, not the broader linked step, define calls`);
  } else if (model.journey) {
    assert.deepEqual(model.calls, TOOL_INDEX.byStep[`${model.journey.flow}#${model.journey.step}`],
      `${context}: unwired cards use the exact linked step's effective calls`);
  }
};
const chatScreens = screens => screens.flatMap(screen => screen.conversation ? chatScreens(screen.conversation.screens) : screen.chat ? [screen] : []);
const assertMissingDetails = async (rows, expected, context) => {
  assert.equal(await rows.count(), expected.length, context);
  for (const [index, item] of expected.entries()) {
    const row = rows.nth(index);
    const summary = row.locator('summary');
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
  assert.deepEqual(await block.locator('a[data-operation]').evaluateAll(items => items.map(item => ({
    key: `${item.dataset.server}:${item.dataset.operation}`,
    label: item.querySelector('code').textContent,
    exception: item.querySelector('.mcp-tool-call-exception')?.textContent ?? null,
    card: item.hasAttribute('data-tool-card'), unmapped: item.hasAttribute('data-unmapped'),
    journeyMarks: item.querySelectorAll('.map-journey-tag, .map-proof-scale').length,
  }))), expected.tools.map(operation => ({
    key: operationKey(operation), label: canonicalLabel(operation), exception: expectedException(operation),
    card: false, unmapped: false, journeyMarks: 0,
  })), context);
  for (const [index, operation] of expected.tools.entries()) {
    const href = await block.locator('a[data-operation]').nth(index).getAttribute('href');
    const view = parseIndexHash(href);
    assert.equal(view.tab, 'tools', context);
    assert.equal(view.tool, operationKey(operation), context);
  }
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
await page.route('**/api/**', route => reply(route, []));
await page.route('**/auth/session', route => reply(route, {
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
  const overviewStrips = overview.locator('.overview-strips');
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
    separated: parseFloat(getComputedStyle(item).marginInlineStart) > 0,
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
      tag: item.tagName,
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
      tag: box.link ? 'A' : STEP_PANELS[box.id].opens ? 'BUTTON' : 'DIV',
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
            const lineTops = [];
            for (const rect of rects) if (!lineTops.some(top => Math.abs(top - rect.top) < 1)) lineTops.push(rect.top);
            const bounds = label.getBoundingClientRect();
            const card = label.closest('[data-overview-box]');
            return {
              id: card.dataset.overviewBox,
              fontSize: getComputedStyle(label).fontSize,
              lines: lineTops.length,
              unclipped: label.scrollHeight <= label.clientHeight + 1 && label.scrollWidth <= label.clientWidth + 1
                && contains(card.getBoundingClientRect(), bounds) && rects.every(rect => contains(bounds, rect)),
            };
          }),
        };
      });
      const context = `${theme} ${viewport.width}x${viewport.height}`;
      assert.ok(geometry.rowsFit, `${context}: all overview rows fit without horizontal clipping`);
      for (const label of geometry.labels) {
        assert.equal(label.fontSize, '14px', `${context} ${label.id}: unchanged label font`);
        assert.ok(label.lines >= 1 && label.lines <= 3, `${context} ${label.id}: ${label.lines} label lines`);
        assert.ok(label.unclipped, `${context} ${label.id}: full label fits inside its card`);
      }
    }
  }
  await page.evaluate(dark => document.documentElement.classList.toggle('dark', dark), initiallyDark);
  await page.setViewportSize({ width: 1440, height: 900 });
  console.log('PASS: light and dark overview fits at 1440x900 and 1568x1000 with unclipped 14px labels of at most three lines');
  const linkedBoxes = overviewBoxes.filter(box => box.link);
  assert.ok(linkedBoxes.length, 'overview has authored journey links');
  assert.equal(await overview.locator('a[data-overview-box]').count(), linkedBoxes.length);
  for (const box of linkedBoxes) {
    await page.getByRole('button', { name: 'Fit journey', exact: true }).click();
    const linkedFlow = JSON.parse(readFileSync(new URL(box.link.file, flowsDir), 'utf8'));
    const linkedStepIndex = linkedFlow.steps.findIndex(step => step.id === box.link.step);
    const linkedStep = linkedFlow.steps[linkedStepIndex];
    const originalHref = OVERVIEW_LINKS[box.id];
    assert.equal(chartHrefs.get(box.id), originalHref, `${box.id}: chart anchor retains the exact old destination`);
    await overviewStrips.locator(`[data-overview-box="${box.id}"]`).click();
    const panel = page.locator(`[data-overview-step-panel="${box.id}"]`);
    await panel.waitFor();
    assert.equal(await panel.getAttribute('role'), 'dialog');
    await page.getByRole('dialog', { name: box.label, exact: true }).waitFor();
    assert.equal(parseIndexHash(new URL(page.url()).hash).overviewStep, box.id);
    assert.equal(parseIndexHash(new URL(page.url()).hash).flow, '');
    const model = STEP_PANELS[box.id];
    assertChartCalls(box.id, `${box.id}: panel`);
    await panel.getByText(model.actor, { exact: true }).first().waitFor();
    assert.equal(await panel.locator('.mcp-index-chat').count(), chatScreens(linkedStep.screens).length,
      `${box.id}: existing authored conversations appear without non-chat substitutes`);
    await panel.getByText(ours(linkedFlow, linkedStep.then, linkedStep), { exact: true }).first().waitFor();
    await assertToolCalls(panel, { ...model.calls, groups: model.tieLevel === 'groups' ? model.groups : [] }, `${box.id}: panel`);
    const journeyLink = panel.getByRole('link', { name: 'Open the journey', exact: true });
    assert.equal(await journeyLink.getAttribute('href'), originalHref, `${box.id}: panel preserves exact old journey destination`);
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
    assertChartCalls(id, `${id}: strip panel`);
    const box = overviewBoxes.find(box => box.id === id);
    const panel = panelFor(id);
    await page.getByRole('dialog', { name: box.label, exact: true }).waitFor();
    assert.equal(await page.locator('[data-overview-step-panel]').count(), 1, `${id}: swaps use one panel`);
    assert.equal(parseIndexHash(new URL(page.url()).hash).overviewStep, id);
    assert.equal(parseIndexHash(new URL(page.url()).hash).flow, '');
    await panel.getByText(model.actor, { exact: true }).first().waitFor();
    await assertToolCalls(panel, { ...model.calls, groups: model.tieLevel === 'groups' ? model.groups : [] }, `${id}: strip panel`);
    for (const operation of model.calls.tools) {
      const group = MCP_SURFACE.capabilityGroups.find(group => group.operations.includes(operationKey(operation)));
      if (group) await panel.getByText(group.name, { exact: true }).first().waitFor();
    }
    assert.equal(await panel.getByRole('link', { name: 'Open the journey', exact: true }).count(),
      Number(Boolean(box.link)), `${id}: only authored journey links appear`);
    assert.notEqual(await panel.getAttribute('aria-modal'), 'true', `${id}: nonmodal dialog`);
    assert.deepEqual(await panel.evaluate(root => [...root.querySelectorAll('*')].flatMap(item => {
      if (item.closest('.sr-only') || !item.checkVisibility() || ![...item.childNodes].some(node => node.nodeType === Node.TEXT_NODE && node.textContent.trim())) return [];
      return parseFloat(getComputedStyle(item).fontSize) < 14 ? [item.textContent] : [];
    })), [], `${id}: all panel text is at least 14px`);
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
    return panel;
  };
  for (const theme of ['light', 'dark']) {
    await page.goto(`${server.resolvedUrls.local[0]}#dev/components`);
    await overview.waitFor();
    await page.evaluate(theme => {
      document.documentElement.classList.toggle('dark', theme === 'dark');
      document.documentElement.style.colorScheme = theme;
    }, theme);
    for (const id of ['B1', 'B3', 'B4', 'B8', 'B9', 'B10', 'B11', 'C1', 'D1', 'D7', 'D8', 'E7', 'E8', 'E9']) {
      await cardFor(id).click();
      await assertStepPanel(id);
      if (id === 'D7') {
        assert.ok(STEP_PANELS[id].calls.missing.length, 'D7 has canonical missing calls');
        await panelFor(id).getByText(MAP_STATE_NAMES.notBuilt, { exact: true }).first().waitFor();
      }
      if (id === 'B3') {
        assert.equal(STEP_PANELS[id].calls.tools.length, 0, 'person-only approval invents no tool calls');
        assert.equal(await panelFor(id).locator('[data-tool-calls]').count(), 0, 'person-only approval has no calls block');
      }
      await page.keyboard.press('Escape');
      await panelFor(id).waitFor({ state: 'detached' });
      assert.ok(await cardFor(id).evaluate(card => card === document.activeElement), `${theme} ${id}: Escape returns focus`);
      assert.equal(parseIndexHash(new URL(page.url()).hash).overviewStep, undefined);
    }
    const plainCard = overviewBoxes.find(box => box.id === 'D3');
    assert.equal(STEP_PANELS[plainCard.id].opens, false, 'D3 has no invented tie');
    assert.equal(await cardFor(plainCard.id).evaluate(card => card.matches('a,button,[role="button"],[tabindex]')), false,
      `${theme}: truly plain D3 is noninteractive`);
    const plainHash = new URL(page.url()).hash;
    await cardFor(plainCard.id).click();
    assert.equal(new URL(page.url()).hash, plainHash);
    assert.equal(await page.locator('[data-overview-step-panel]').count(), 0);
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
    await page.goto(`${server.resolvedUrls.local[0]}#dev/components?overviewStep=C1`);
    await assertStepPanel('C1');
    await page.goBack();
    await panelFor('C1').waitFor({ state: 'detached' });
    await overview.waitFor();
    assert.equal(parseIndexHash(new URL(page.url()).hash).overviewStep, undefined, `${theme}: deep-link Back stays on overview`);
  }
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
  console.log('PASS: light/dark strip panels, missing/plain cards, keyboard focus, nonmodal chart interaction, history and authored memory calls');
  await page.setViewportSize(initialViewport);
  const distinctLinkedSteps = [...new Map(linkedBoxes.map(box => [`${box.link.file}#${box.link.step}`, box.link])).values()];
  const linkedCounts = distinctLinkedSteps.reduce((counts, link) => {
    const flow = FLOW_FILES[link.file];
    const calls = callsForStep(flow, flow.steps.find(step => step.id === link.step));
    counts.tools += Number(calls.tools.length > 0);
    counts.missing += Number(calls.missing.length > 0);
    counts.personOnly += Number(MCP_SURFACE.stepCoverage[`${link.file}#${link.step}`]?.kind === 'person-only');
    return counts;
  }, { tools: 0, missing: 0, personOnly: 0 });
  console.log(`PASS: ${linkedBoxes.length} chart panels preserve ${distinctLinkedSteps.length} distinct journey destinations; ${linkedCounts.tools} show tool calls, ${linkedCounts.missing} show missing tool calls, ${linkedCounts.personOnly} are person-only`);
  await index.locator(`button[title="${FLOWS[0].id}"]`).click();
  console.log(`PASS: ${OVERVIEW.entryName} shows ${overviewBoxes.length} boxes, ${overviewBoxes.filter(box => !STEP_PANELS[box.id].opens).length} plain cards, and preserves all ${linkedBoxes.length} authored links`);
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
      if (screen.web) await rendered.locator(`[data-web="${screen.web}"]`).waitFor();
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
      assert.equal(await article.locator('figure').count(), frameCount(step.screens), `${each.id}: ${step.title}`);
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
  await page.locator('.mcp-index-vocabulary').getByText('Accepted guidance', { exact: true }).waitFor();
  assert.match(page.url(), /view=mcp$/);
  const cardFrames = page.locator('.mcp-index-states iframe');
  assert.equal(await cardFrames.count(), captions.length);
  for (let index = 0; index < captions.length; index++) {
    const state = SURFACES.flatMap(surface => surface.states)[index];
    const frame = page.frameLocator('.mcp-index-states iframe').nth(index);
    await frame.locator(`${state.result ? 'body[data-status="ready"] ' : ''}#root > *`).first().waitFor();
    if (state.result) assert.ok((await frame.locator('#root').innerText()).trim(), `${captions[index]} renders its card`);
  }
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
    await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Tools', exact: true }).click();
    const tools = page.locator('.journey-artboard[data-artboard="mcp-surface"]');
    const map = tools.locator('[data-capability-map]');
    await map.waitFor();
    assert.equal(parseIndexHash(new URL(page.url()).hash).tab, 'tools');
    const provenance = tools.locator('.mcp-surface-provenance');
    assert.equal(await provenance.locator('time').count(), 0);
    const sourceText = await provenance.textContent();
    assert.ok(sourceText.startsWith('Source · ') && !sourceText.includes('as of'));
    for (const source of MCP_SURFACE.sources) {
      assert.ok(sourceText.includes(source.server) && sourceText.includes(source.commit.slice(0, 8)),
        `${source.server}: source pin remains accessible`);
    }
    const accountSource = MCP_SURFACE.sources.find(source => source.server === 'account');
    const hostedPin = MCP_SURFACE.hostedAccountBuild.commit;
    assert.ok(sourceText.includes('hosted') && sourceText.includes(hostedPin.slice(0, 8)), 'hosted build remains identified');
    if (accountSource.commit === hostedPin) {
      assert.ok(sourceText.includes('account and hosted build'), 'one label identifies both matching account facts');
      assert.equal(sourceText.split(hostedPin.slice(0, 8)).length - 1, 1, 'the matching account and hosted pin is stated once');
    }
    assert.equal(await map.locator('a[data-operation], code, .map-legend, input, select, svg').count(), 0,
      'Level 1 has tool call groups, not global tools, arrows, a legend or filters');
    for (const href of await map.locator('a[href]').evaluateAll(items => items.map(item => item.getAttribute('href')))) {
      assert.equal(parseIndexHash(href)?.tool, undefined, 'Level 1 never links directly to a global tool detail');
    }
    const leafText = new Set(await map.locator('*').evaluateAll(items => items.filter(item => !item.children.length).map(item => item.textContent.trim())));
    assert.deepEqual(MCP_SURFACE.operations.map(canonicalLabel).filter(label => leafText.has(label)), [], 'tool names stay in Level 2');
    const groups = new Map(MCP_SURFACE.capabilityGroups.map(group => [group.id, group]));
    const operations = new Map(MCP_SURFACE.operations.map(operation => [operationKey(operation), operation]));
    const unreferenced = operation => !operation.journeySteps.length;
    const chartCards = OVERVIEW_BOXES;
    const chartPart = new Map(OVERVIEW.strips.flatMap(strip => strip.boxes.map(card => [card.id, strip.part])));
    const chartedGroups = new Set(MCP_SURFACE.chartWires.map(wire => `${chartPart.get(wire.card)}:${wire.group}`));
    const visiblePartWires = MCP_SURFACE.partWires.filter(wire => !chartedGroups.has(`${wire.part}:${wire.group}`));
    assert.deepEqual(await map.locator('[data-capability-step]').evaluateAll(items => items.map(item => ({
      id: item.dataset.capabilityStep, label: item.querySelector(':scope > h4').textContent,
    }))), chartCards.map(card => ({ id: card.id, label: card.label })), 'strips preserve every authored chart step and label');
    assert.deepEqual(await map.locator('[data-capability-step]').evaluateAll(items => items.map(item => ({
      id: item.dataset.capabilityStep,
      href: item.querySelector(':scope > h4 a')?.getAttribute('href') ?? null,
      links: item.querySelectorAll(':scope > h4 a').length,
    }))), chartCards.map(card => ({
      id: card.id, href: chartHrefs.get(card.id), links: card.link ? 1 : 0,
    })), 'quiet step headings retain exactly the original chart routes; plain cards gain no invented links');
    assert.deepEqual((await map.locator('[data-capability-group][data-chart-card]').evaluateAll(items => items.map(item =>
      `${item.dataset.chartCard}:${item.closest('[data-capability-step]')?.dataset.capabilityStep}:${item.dataset.capabilityGroup}`))).sort(),
    MCP_SURFACE.chartWires.map(wire => `${wire.card}:${wire.card}:${wire.group}`).sort(), 'all evidence-backed wires appear under their own card');
    assert.deepEqual((await map.locator('[data-capability-part-wires] a[data-capability-group]').evaluateAll(items => items.map(item => ({
      part: item.closest('[data-capability-part]').dataset.capabilityPart,
      group: item.dataset.capabilityGroup,
      chartCard: item.dataset.chartCard ?? null,
    })))).sort((a, b) => JSON.stringify(a).localeCompare(JSON.stringify(b))),
    visiblePartWires.map(wire => ({ part: wire.part, group: wire.group, chartCard: null }))
      .sort((a, b) => JSON.stringify(a).localeCompare(JSON.stringify(b))), 'part bands omit groups already charted in that same strip');
    const mapParts = [...OVERVIEW.strips.map(strip => getJourneyPart(strip.part)),
      ...JOURNEY_PARTS.filter(part => !OVERVIEW.strips.some(strip => strip.part === part.id) &&
        MCP_SURFACE.partWires.some(wire => wire.part === part.id))];
    assert.deepEqual(await map.locator('[data-capability-part]').evaluateAll(parts => parts.map(part => ({
      id: part.dataset.capabilityPart, heading: part.querySelector(':scope > header h3').textContent,
    }))), mapParts.map(part => ({ id: part.id, heading: part.name })), 'chart strip order and canonical journey-part names agree');
    assert.deepEqual((await map.locator('[data-capability-missing]').evaluateAll(items => items.map(item => ({
      card: item.closest('[data-capability-step]').dataset.capabilityStep,
      name: item.dataset.capabilityMissing, built: item.dataset.built,
    })))).sort((a, b) => JSON.stringify(a).localeCompare(JSON.stringify(b))),
    MCP_SURFACE.chartMissing.map(item => ({ card: item.card, name: item.name, built: 'false' }))
      .sort((a, b) => JSON.stringify(a).localeCompare(JSON.stringify(b))), 'missing chart calls use canonical coverage, never inferred gaps');
    const groupLinks = await map.locator('a[data-capability-group]').evaluateAll(items => items.map(item => ({
      id: item.dataset.capabilityGroup, card: item.dataset.chartCard ?? null,
      scope: item.dataset.groupScope, href: item.getAttribute('href'),
      counts: [...item.querySelectorAll('[data-capability-count]')].map(count => count.textContent),
      exception: item.querySelector('[data-capability-exception]')?.textContent ?? null,
    })));
    const counted = new Set();
    for (const link of groupLinks) {
      const group = groups.get(link.id);
      assert.ok(group, link.id);
      const target = parseIndexHash(link.href);
      assert.equal(target.tab, 'tools');
      assert.equal(target.group, group.id);
      assert.equal(target.groupScope, link.scope);
      assert.equal(target.tool, undefined);
      if (link.scope === 'unreferenced') {
        assert.equal(link.card, null, 'neutral tool call group is not a chart wire');
        assert.equal(link.counts.length, 1, `${link.id}: neutral subset has its own count`);
        assert.equal(Number(link.counts[0].match(/\d+/)?.[0]), group.operations.filter(key => unreferenced(operations.get(key))).length);
        assert.match(link.counts[0], /^\d+ tools?$/, `${link.id}: counts name tools`);
      } else {
        assert.equal(link.counts.length, counted.has(link.id) ? 0 : 1, `${link.id}: full-group count appears only at first appearance`);
        if (!counted.has(link.id)) assert.equal(Number(link.counts[0].match(/\d+/)?.[0]), group.operations.length);
        if (link.counts.length) assert.match(link.counts[0], /^\d+ tools?$/, `${link.id}: counts name tools`);
        counted.add(link.id);
      }
      const members = group.operations.map(key => operations.get(key)).filter(operation => link.scope !== 'unreferenced' || unreferenced(operation));
      const notLiveCount = members.filter(operation => operation.availability.includes('notLiveYet')).length;
      const handoffCount = members.filter(operation => operation.kind === 'handoff').length;
      const groupException = notLiveCount ? `${notLiveCount} ${MAP_STATE_NAMES.notLiveYet}`
        : handoffCount ? `${handoffCount} hand-off${handoffCount === 1 ? '' : 's'}` : null;
      assert.equal(link.exception, link.counts.length ? groupException : null,
        `${group.id}: Level 1 signals only not-live or hand-off counts at the counted appearance`);
    }
    assert.deepEqual([...new Set(groupLinks.map(link => link.id))].sort(), [...groups.keys()].sort(), 'all fourteen tool groups are reachable, including those only in the closed neutral row');
    const neutral = groupLinks.filter(link => link.scope === 'unreferenced');
    assert.deepEqual(neutral.map(link => link.id).sort(), [...groups.values()]
      .filter(group => group.operations.some(key => unreferenced(operations.get(key)))).map(group => group.id).sort());
    assert.equal(neutral.reduce((count, link) => count + Number(link.counts[0].match(/\d+/)[0]), 0),
      MCP_SURFACE.operations.filter(unreferenced).length, 'neutral totals count only unreferenced tool calls');
    const neutralDisclosure = map.locator('details.mcp-surface-neutral');
    assert.equal(await neutralDisclosure.count(), 1, 'neutral groups use one native disclosure');
    assert.equal(await neutralDisclosure.evaluate(item => item.open), false, 'neutral groups are closed on arrival');
    assert.match(await neutralDisclosure.locator(':scope > summary').textContent(),
      new RegExp(`\\b${MCP_SURFACE.operations.filter(unreferenced).length} operations?\\b.*\\b${neutral.length} groups?\\b`),
      'neutral summary reports aggregate operation and group counts');
    for (const entry of neutral) {
      assert.equal(await map.locator(`a[data-capability-group="${entry.id}"][data-group-scope="unreferenced"]`).isVisible(), false,
        `${entry.id}: neutral group is hidden until its disclosure opens`);
    }
    for (const { width, height } of [{ width: 1440, height: 900 }, { width: 1568, height: 1000 }]) {
      await page.setViewportSize({ width, height });
      await page.goto(`${server.resolvedUrls.local[0]}#dev/components?view=tools`);
      await map.waitFor();
      await page.evaluate(() => document.fonts.ready);
      assert.equal(await page.getByRole('button', { name: 'Reset zoom', exact: true }).textContent(), '80%');
      const arrivalBoxes = await map.locator('a[data-capability-group], [data-capability-missing]').evaluateAll(items =>
        items.filter(item => {
          if (!item.checkVisibility()) return false;
          const style = getComputedStyle(item);
          return ['Top', 'Right', 'Bottom', 'Left'].some(side =>
            parseFloat(style[`border${side}Width`]) > 0 && !['none', 'hidden'].includes(style[`border${side}Style`]));
        }).length);
      console.log(`PASS: ${mode} ${width}×${height}: ${arrivalBoxes} visible bordered group/missing boxes on arrival`);
      assert.deepEqual(await map.locator('[data-capability-step] > h4').evaluateAll(items => items.flatMap(item =>
        [item, ...item.querySelectorAll('a')].filter(node => {
          const style = getComputedStyle(node);
          return ['Top', 'Right', 'Bottom', 'Left'].some(side =>
            parseFloat(style[`border${side}Width`]) > 0 && !['none', 'hidden'].includes(style[`border${side}Style`]));
        }).map(() => item.textContent))), [], 'quiet step headings are not bordered boxes');
      const failures = await map.evaluate((root, { stripParts, chartLabelFont }) => {
        const failures = [];
        const frame = root.closest('.journey-artboard').getBoundingClientRect();
        const inside = (inner, outer) => inner.left >= outer.left - 1 && inner.right <= outer.right + 1 &&
          inner.top >= outer.top - 1 && inner.bottom <= outer.bottom + 1;
        const overlap = (a, b) => Math.min(a.right, b.right) - Math.max(a.left, b.left) > 1 &&
          Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 1;
        const firstRows = [...root.querySelectorAll('[data-capability-step]')];
        for (const part of stripParts) {
          const section = root.querySelector(`[data-capability-part="${part}"]`);
          if (!section || !inside(section.getBoundingClientRect(), frame)) failures.push(`${part}: strip outside artboard`);
        }
        const bandGroups = stripParts.flatMap(part => [...root.querySelectorAll(`[data-capability-part="${part}"] [data-capability-part-wires] a[data-capability-group]`)]);
        for (const anchor of bandGroups) {
          const band = anchor.closest('[data-capability-part-wires]');
          const section = anchor.closest('[data-capability-part]');
          const bounds = anchor.getBoundingClientRect();
          const label = anchor.querySelector('.overview-box-label');
          if (!inside(bounds, band.getBoundingClientRect()) || !inside(bounds, frame) ||
            anchor.scrollWidth > anchor.clientWidth + 1) failures.push(`${anchor.dataset.capabilityGroup}: clipped part band`);
          if (parseFloat(getComputedStyle(label).fontSize) < Math.max(14, chartLabelFont)) failures.push(`${anchor.dataset.capabilityGroup}: group label smaller than chart`);
          if (band.querySelector('h3,h4,[data-capability-step]')) failures.push('invented part-band heading/step');
          const steps = [...section.querySelectorAll('[data-capability-step]')];
          if (band.getBoundingClientRect().top <= Math.max(...steps.map(step => step.getBoundingClientRect().bottom))) failures.push('part band lacks separation from chart steps');
          for (const child of anchor.querySelectorAll('.overview-box-label, .mcp-capability-meta')) {
            const range = document.createRange();
            range.selectNodeContents(child);
            if (!inside(range.getBoundingClientRect(), bounds)) failures.push(`${anchor.dataset.capabilityGroup}: clipped band text`);
            if (parseFloat(getComputedStyle(child).fontSize) < 12) failures.push(`${anchor.dataset.capabilityGroup}: band metadata below 12px`);
          }
        }
        for (const step of firstRows) {
          const heading = step.querySelector(':scope > h4');
          const column = step.getBoundingClientRect();
          if (!inside(column, frame)) failures.push(`${step.dataset.capabilityStep}: card outside artboard`);
          if (parseFloat(getComputedStyle(heading).fontSize) < Math.max(14, chartLabelFont)) failures.push(`${step.dataset.capabilityStep}: label smaller than chart`);
          for (const label of step.querySelectorAll('.overview-box-label')) {
            if (parseFloat(getComputedStyle(label).fontSize) < Math.max(14, chartLabelFont)) failures.push(`${step.dataset.capabilityStep}: group label smaller than chart`);
          }
          const children = [heading, ...step.querySelectorAll('[data-capability-group], [data-capability-missing]')];
          for (const [index, child] of children.entries()) {
            const bounds = child.getBoundingClientRect();
            if (!inside(bounds, column) || child.scrollWidth > child.clientWidth + 1) failures.push(`${step.dataset.capabilityStep}: clipped/outside column`);
            if (index && bounds.top < heading.getBoundingClientRect().bottom - 1) failures.push(`${step.dataset.capabilityStep}: group above step`);
            for (const previous of children.slice(0, index)) {
              if (overlap(bounds, previous.getBoundingClientRect())) failures.push(`${step.dataset.capabilityStep}: overlapping content`);
            }
            const walker = document.createTreeWalker(child, NodeFilter.SHOW_TEXT);
            while (walker.nextNode()) {
              const node = walker.currentNode;
              if (!node.textContent.trim()) continue;
              const parent = node.parentElement;
              const range = document.createRange();
              range.selectNodeContents(node);
              if (!inside(range.getBoundingClientRect(), column)) failures.push(`${step.dataset.capabilityStep}: clipped text`);
              if (parseFloat(getComputedStyle(parent).fontSize) < 12) failures.push(`${step.dataset.capabilityStep}: metadata below 12px`);
            }
          }
        }
        const layoutItems = [...firstRows, ...bandGroups];
        for (const [index, item] of layoutItems.entries()) {
          for (const previous of layoutItems.slice(0, index)) {
            if (overlap(item.getBoundingClientRect(), previous.getBoundingClientRect())) failures.push('overlapping step columns or part groups');
          }
        }
        return failures;
      }, { stripParts: OVERVIEW.strips.map(strip => strip.part), chartLabelFont });
      assert.deepEqual(failures, [], `${width}×${height}: legacy map content stays inside its pannable artboard without clipping, collision or smaller type`);
    }
    const assertRows = async (detail, expected, context) => {
      const links = detail.locator('a[data-operation]:visible');
      assert.deepEqual(await links.evaluateAll(items => items.map(item => `${item.dataset.server}:${item.dataset.operation}`)), expected.map(operationKey), context);
      assert.deepEqual(await links.evaluateAll(items => items.flatMap(item => {
        const code = item.querySelector('code');
        const range = document.createRange();
        range.selectNodeContents(code);
        const lines = new Set([...range.getClientRects()].map(rect => Math.round(rect.top)));
        const bounds = item.getBoundingClientRect();
        const text = range.getBoundingClientRect();
        const exception = item.querySelector('.mcp-tool-call-exception');
        let exceptionFailure = false;
        if (exception) {
          const exceptionRange = document.createRange();
          exceptionRange.selectNodeContents(exception);
          const exceptionText = exceptionRange.getBoundingClientRect();
          const exceptionLines = new Set([...exceptionRange.getClientRects()].map(rect => Math.round(rect.top)));
          exceptionFailure = exceptionLines.size > 1 || exceptionText.top >= text.bottom || exceptionText.bottom <= text.top ||
            exceptionText.left < bounds.left - 1 || exceptionText.right > bounds.right + 1;
        }
        return exceptionFailure || !item.classList.contains('mcp-tool-call-row') || lines.size > 1 || getComputedStyle(code).whiteSpace !== 'nowrap' ||
          text.left < bounds.left - 1 || text.right > bounds.right + 1 || item.scrollWidth > item.clientWidth + 1 ||
          item.querySelectorAll('.mcp-tool-call-exception').length > 1 ||
          item.querySelectorAll('.map-journey-tag, .map-journey-bar, .map-proof-scale, [data-proof]').length
          ? [`${item.dataset.server}:${item.dataset.operation}`] : [];
      })), [], `${context}: shared one-line rows without extra marks or clipping`);
      assert.deepEqual(await links.evaluateAll(items => items.map(item => ({
        label: item.querySelector('code').textContent,
        exception: item.querySelector('.mcp-tool-call-exception')?.textContent ?? null,
      }))), expected.map(operation => ({ label: canonicalLabel(operation), exception: expectedException(operation) })));
      return links;
    };
    const assertGroupRows = async (detail, expected, context, arrival = true) => {
      const used = expected.filter(operation => !unreferenced(operation));
      const unused = expected.filter(unreferenced);
      if (arrival) await assertRows(detail, used, `${context}: used tools are visible first`);
      const stepLinks = await detail.locator('.mcp-surface-used-call').evaluateAll(items => items.map(item => ({
        key: `${item.querySelector('a[data-operation]').dataset.server}:${item.querySelector('a[data-operation]').dataset.operation}`,
        href: item.querySelector('.mcp-surface-call-step')?.getAttribute('href') ?? null,
      })));
      assert.deepEqual(stepLinks.map(item => item.key), used.map(operationKey), `${context}: every used tool has a step link`);
      for (const item of stepLinks) {
        const target = parseIndexHash(item.href);
        const flow = FLOWS.find(flow => flow.id === target?.flow);
        const step = flow?.steps[target?.step - 1];
        assert.ok(target?.tab === 'flows' && step && operations.get(item.key).journeySteps.some(link =>
          link.flow === flow.id && link.step === step.id), `${context}: ${item.key} links to a real written reference`);
      }
      const disclosure = detail.locator('details.mcp-surface-unused-calls');
      assert.equal(await disclosure.count(), Number(unused.length > 0), `${context}: unused tools live only in their disclosure`);
      if (unused.length) {
        if (arrival) {
          assert.equal(await disclosure.evaluate(item => item.open), false, `${context}: unused tools start closed`);
          assert.equal(await disclosure.locator('a[data-operation]:visible').count(), 0, `${context}: unused tools are hidden on arrival`);
        }
        if (!await disclosure.evaluate(item => item.open)) await disclosure.locator(':scope > summary').click();
      }
      return assertRows(detail, [...used, ...unused], `${context}: expanding unused tools reveals the complete group`);
    };
    const traversed = [];
    for (const group of groups.values()) {
      let entry = map.locator(`a[data-capability-group="${group.id}"]:not([data-group-scope])`).first();
      if (!await entry.count()) {
        if (!await neutralDisclosure.evaluate(item => item.open)) await neutralDisclosure.locator(':scope > summary').click();
        entry = map.locator(`a[data-capability-group="${group.id}"][data-group-scope="unreferenced"]`).first();
      }
      await entry.focus();
      await page.keyboard.press('Enter');
      const detail = tools.locator(`[data-capability-detail="${group.id}"]`);
      await detail.waitFor();
      assert.equal(parseIndexHash(new URL(page.url()).hash).group, group.id);
      const expected = group.operations.map(key => operations.get(key));
      const links = await assertGroupRows(detail, expected, group.id);
      traversed.push(...await links.evaluateAll(items => items.map(item => `${item.dataset.server}:${item.dataset.operation}`)));
      const missingItems = [...new Map([...MCP_SURFACE.notBotButtons, ...Object.values(MCP_SURFACE.stepCoverage)
        .flatMap(coverage => coverage.missing ?? [])].filter(item => item.group === group.id).map(item => [item.name, item])).values()];
      const expectedMissing = missingItems.map(item => ({
        name: item.name,
        state: item.server ? `${item.server[0].toUpperCase()}${item.server.slice(1)} · ${MAP_STATE_NAMES.notBuilt}` : MAP_STATE_NAMES.notBuilt,
      })).sort((a, b) => a.name.localeCompare(b.name));
      assert.deepEqual((await detail.locator('.mcp-tool-call-missing').evaluateAll(items => items.map(item => ({
        name: item.querySelector('[data-missing-name]').textContent,
        state: [...item.querySelectorAll('.mcp-tool-call-exception')].map(signal => signal.textContent).join(' · '),
      })))).sort((a, b) => a.name.localeCompare(b.name)), expectedMissing,
        `${group.id}: missing tool calls retain truthful server scope at Level 2`);
      await assertMissingDetails(detail.locator('.mcp-tool-call-missing'), missingItems, group.id);
      await detail.getByRole('button', { name: /^Back/ }).click();
      await map.waitFor();
      assert.equal(parseIndexHash(new URL(page.url()).hash).group ?? '', '');
      assert.ok(await entry.evaluate(item => item === document.activeElement), `${group.id}: Back restores group focus`);
    }
    assert.deepEqual(traversed.sort(), MCP_SURFACE.operations.map(operationKey).sort(),
      `all ${groups.size} Level 2 groups partition all ${MCP_SURFACE.operations.length} tool calls exactly once`);
    const operatingKnowledge = map.locator('[data-capability-part="operating-the-instance"] a[data-capability-group="knowledge-and-decisions"]').first();
    assert.ok(await operatingKnowledge.count(), 'Operating retains a Knowledge and decisions reference even when charted more than once');
    const operatingDisclosure = operatingKnowledge.locator('xpath=ancestor::details[1]');
    if (await operatingDisclosure.count() && !await operatingDisclosure.evaluate(item => item.open)) {
      await operatingDisclosure.locator(':scope > summary').click();
    }
    await operatingKnowledge.focus();
    await page.keyboard.press('Enter');
    const operatingDetail = tools.locator('[data-capability-detail="knowledge-and-decisions"]');
    await operatingDetail.waitFor();
    await operatingDetail.getByRole('button', { name: /^Back/ }).click();
    await map.waitFor();
    assert.ok(await operatingKnowledge.evaluate(item => item === document.activeElement),
      'Back restores the Knowledge and decisions link in Operating, not the earlier Getting in link');
    for (const [index, entry] of neutral.entries()) {
      if (!await neutralDisclosure.evaluate(item => item.open)) await neutralDisclosure.locator(':scope > summary').click();
      await map.locator(`a[data-capability-group="${entry.id}"][data-group-scope="unreferenced"]`).click();
      const detail = tools.locator(`[data-capability-detail="${entry.id}"]`);
      await detail.waitFor();
      const view = parseIndexHash(new URL(page.url()).hash);
      assert.equal(view.groupScope, 'unreferenced');
      const expected = groups.get(entry.id).operations.map(key => operations.get(key));
      const rows = await assertGroupRows(detail, expected.filter(unreferenced), `${entry.id}: neutral subset`);
      if (!index) {
        await rows.first().focus();
        await page.keyboard.press('Enter');
        const inspector = tools.getByRole('region', { name: 'Tool call', exact: true });
        await inspector.waitFor();
        const references = (await inspector.getByRole('region', { name: 'Used in', exact: true }).getByRole('link')
          .evaluateAll(links => links.map(link => link.getAttribute('href')))).map(parseIndexHash);
        assert.equal(references.filter(view => view.tab === 'flows').length, 0, 'no journey uses this tool call');
        assert.deepEqual(references.filter(view => view.tab === 'evals').map(view => view.eval).sort(),
          expected.filter(unreferenced)[0].evalRules.map(rule => rule.id).sort(), 'eval links remain independent of journey use');
        await inspector.getByRole('button', { name: /^Back/ }).click();
        const returned = parseIndexHash(new URL(page.url()).hash);
        assert.equal(returned.group, entry.id);
        assert.equal(returned.groupScope, undefined, 'detail Back from a neutral subset returns to the canonical full group');
        await assertGroupRows(detail, expected, `${entry.id}: canonical group after neutral detail`, false);
      }
      await detail.getByRole('button', { name: /^Back/ }).click();
      await map.waitFor();
      if (index) {
        assert.equal(await neutralDisclosure.evaluate(item => item.open), true, `${entry.id}: Back reopens the neutral disclosure`);
        assert.ok(await map.locator(`a[data-capability-group="${entry.id}"][data-group-scope="unreferenced"]`)
          .evaluate(item => item === document.activeElement), `${entry.id}: Back restores the originating neutral link's focus`);
      }
    }
    await map.getByRole('link', { name: 'MCP metadata', exact: true }).click();
    const appendix = tools.locator('[data-tool-metadata]');
    await appendix.waitFor();
    assert.equal(parseIndexHash(new URL(page.url()).hash).group, 'metadata');
    assert.equal(await appendix.locator('[data-ancillary]').count(), 21);
    assert.deepEqual((await appendix.locator('[data-ancillary]').evaluateAll(items => items.map(item =>
      `${item.dataset.server ?? item.closest('[data-server]').dataset.server}:${item.dataset.ancillary}`))).sort(),
    MCP_SURFACE.ancillary.map(item => `${item.server}:${item.name}`).sort());
    await tools.getByRole('button', { name: /^Back/ }).click();
    await map.waitFor();
    const selectedOperation = MCP_SURFACE.operations.find(operation => operation.journeyParts.length > 1 && operation.journeySteps.length && operation.name.includes('?'));
    assert.ok(selectedOperation, 'a parameterized multi-part tool call exercises complete details and both directions');
    const selectedGroup = [...groups.values()].find(group => group.operations.includes(operationKey(selectedOperation)));
    const operationSelector = `a[data-server=${JSON.stringify(selectedOperation.server)}][data-operation=${JSON.stringify(selectedOperation.name)}]`;
    await map.locator(`a[data-capability-group="${selectedGroup.id}"]:not([data-group-scope])`).first().click();
    const selectedLink = tools.locator(operationSelector);
    await selectedLink.focus();
    await page.keyboard.press('Enter');
    const inspector = page.getByRole('region', { name: 'Tool call', exact: true });
    await inspector.getByText(selectedOperation.description, { exact: true }).waitFor();
    await inspector.getByRole('heading', { name: selectedOperation.name, exact: true }).waitFor();
    const toolView = parseIndexHash(new URL(page.url()).hash);
    assert.equal(toolView.tool, operationKey(selectedOperation));
    assert.equal(toolView.group, undefined, 'tool detail uses a clean global route');
    assert.equal(toolView.groupScope, undefined);
    assert.ok(await inspector.evaluate(region => region.contains(document.activeElement)), 'keyboard focus enters tool call details');
    await inspector.getByText(selectedOperation.journeyParts.map(id => getJourneyPart(id).name).join(' · '), { exact: true }).waitFor();
    await inspector.getByRole('button', { name: /^Back/ }).click();
    assert.equal(parseIndexHash(new URL(page.url()).hash).group, selectedGroup.id, 'detail Back returns to the tool call’s canonical group');
    assert.ok(await selectedLink.evaluate(item => item === document.activeElement), 'detail Back restores row focus');
    const journeyLink = selectedOperation.journeySteps[0];
    const linkedFlow = FLOWS.find(flow => flow.id === journeyLink.flow);
    const linkedStepIndex = linkedFlow.steps.findIndex(step => step.id === journeyLink.step);
    const linkedStep = linkedFlow.steps[linkedStepIndex];
    await page.goto(`${server.resolvedUrls.local[0]}#dev/components?flow=${linkedFlow.id}&step=${linkedStepIndex + 1}`);
    const stepArticle = page.getByRole('article', { name: ours(linkedFlow, linkedStep.title, linkedStep), exact: true });
    await stepArticle.waitFor();
    await stepArticle.locator(`[data-tool-calls] ${operationSelector}`).click();
    await inspector.getByText(selectedOperation.description, { exact: true }).waitFor();
    assert.equal(parseIndexHash(new URL(page.url()).hash).tool, operationKey(selectedOperation), 'step call opens the same detail');
    const usedInLinks = inspector.getByRole('region', { name: 'Used in', exact: true }).getByRole('link');
    const usedInHrefs = await usedInLinks.evaluateAll(links => links.map(link => link.getAttribute('href')));
    assert.deepEqual(usedInHrefs.map(parseIndexHash).filter(view => view.tab === 'flows').map(view => {
      const flow = FLOWS.find(flow => flow.id === view.flow);
      return `${flow?.id}#${flow?.steps[view.step - 1]?.id}`;
    }).sort(), selectedOperation.journeySteps.map(link => `${link.flow}#${link.step}`).sort(), 'Used in lists every real reverse reference');
    const returnLinkIndex = usedInHrefs.findIndex(href => {
      const view = parseIndexHash(href);
      return view?.tab === 'flows' && view.flow === linkedFlow.id && view.step === linkedStepIndex + 1;
    });
    assert.ok(returnLinkIndex >= 0, 'Used in contains the originating numbered step');
    await usedInLinks.nth(returnLinkIndex).click();
    const returned = parseIndexHash(new URL(page.url()).hash);
    assert.equal(returned.flow, linkedFlow.id);
    assert.equal(returned.step, linkedStepIndex + 1);
    await stepArticle.waitFor();
    console.log('PASS: the tool map fits both viewports, grouped tools and metadata remain inspectable, and journey calls link both ways');
  }

  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Evals', exact: true }).click();
  const evals = page.getByRole('navigation', { name: 'Evals', exact: true });
  // Every contract in the owning documents is listed; a new one needs no change here.
  const scenarioCount = ['collaboration', 'invite', 'learning', 'team'].reduce((count, family) =>
    count + [...readFileSync(new URL(`../../docs/${family}-eval-contracts.md`, import.meta.url), 'utf8').matchAll(/^### [A-Z]+-\d+ — /gm)].length, 0);
  assert.equal(await evals.locator('.nav-row').count(), scenarioCount);
  assert.deepEqual(await evals.locator('.nav-row').first().evaluate(row => {
    const style = getComputedStyle(row);
    return [style.padding, style.fontSize, style.lineHeight, style.gridTemplateColumns, style.gap];
  }), journeyRowStyle);
  await page.getByRole('heading', { name: 'Bring your own client and recover context', exact: true }).waitFor();
  await page.getByRole('textbox', { name: 'Search evals' }).fill('COL-34');
  assert.equal(await evals.locator('.nav-row').count(), 1);
  await evals.locator('.nav-row').click();
  await page.getByRole('heading', { name: 'Resume against current knowledge without replaying old outreach', exact: true }).waitFor();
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

  for (const scenario of [...INVITES, ...LEARNING, ...TEAM]) {
    await page.goto(`${server.resolvedUrls.local[0]}#dev/components?view=evals&eval=${scenario.id}`);
    const artboard = page.locator(`.journey-artboard[data-artboard="${scenario.id}"]`);
    await artboard.getByRole('heading', { name: scenario.title, exact: true }).waitFor();
    assert.equal(await artboard.locator('.artboard-status').getAttribute('data-status'), 'NOT RUN');
    assert.ok((await artboard.innerText()).includes('written and not yet run'));
    assert.doesNotMatch(await artboard.innerText(), /validated system behavior|recorded live evaluation evidence|Recorded evidence/);
    assert.equal(await artboard.getByRole('link', { name: 'Read the validated evidence ledger' }).count(), 0);
    const steps = FLOWS.flatMap(flow => flow.steps.filter(step => step.evals?.includes(scenario.id)));
    assert.ok(steps.length > 0, `${scenario.id}: linked interaction`);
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
    console.log(`PASS: ${scenario.id} shows its written interaction as Not run without validation claims`);
  }

  const catalog = parseEvalCatalog(
    readFileSync(new URL('../../docs/collaboration-eval-contracts.md', import.meta.url), 'utf8'),
    readFileSync(new URL('../../evals/collaboration/results.md', import.meta.url), 'utf8'),
    JSON.parse(readFileSync(new URL('../src/collaboration-evidence.json', import.meta.url), 'utf8')));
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
  await page.getByRole('heading', { name: 'Threads', exact: true }).waitFor();
  assert.deepEqual(errors, []);
  console.log('PASS: any signed-in person opens #dev/components by its link');
} finally {
  await browser.close();
  await server.close();
}
