import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer, preview } from 'vite';
import { BROWSER, SURFACES, fillBot, flowCast, lane, parseIndexHash, seen, splice } from '../src/mcp-apps-index.mjs';
import { parseEvalCatalog } from '../src/eval-catalog.mjs';
import { JOURNEY_PARTS, getJourneyPart, MAP_STATE_NAMES, PROOF_STATES } from '../src/MapLanguage.mjs';

// The flow files, in the page's order, and our journey's words as the page reads them with no platform selected.
const flowsDir = new URL('../src/flows/', import.meta.url);
const FLOWS = readdirSync(flowsDir).filter(name => name.endsWith('.json') && !['bots.json', 'overview.json', 'mcp-surface.json'].includes(name))
  .sort((a, b) => a.localeCompare(b, undefined, { numeric: true })).map(name => JSON.parse(readFileSync(new URL(name, flowsDir), 'utf8')));
const BOTS = JSON.parse(readFileSync(new URL('bots.json', flowsDir), 'utf8'));
const MCP_SURFACE = JSON.parse(readFileSync(new URL('mcp-surface.json', flowsDir), 'utf8'));
const OVERVIEW = JSON.parse(readFileSync(new URL('overview.json', flowsDir), 'utf8'));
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

const root = fileURLToPath(new URL('..', import.meta.url));
const previewMode = process.argv.includes('--preview');
const mode = previewMode ? 'production preview' : 'dev server';
const server = previewMode
  ? await preview({ root, build: { outDir: process.env.STUDIO_DEV_COMPONENTS_PREVIEW_OUT_DIR || 'dist' }, preview: { host: '127.0.0.1', port: 0 } })
  : await createServer({ root, server: { host: '127.0.0.1', port: 0 } });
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
  const overviewBoxes = [...(OVERVIEW.steps ?? []), ...OVERVIEW.strips.flatMap(strip => strip.boxes)];
  assert.equal(await overview.locator('[data-overview-box]').count(), overviewBoxes.length);
  assert.deepEqual(await overview.locator('.overview-main-row .overview-box-meta > span:first-child').allTextContents(),
    (OVERVIEW.steps ?? []).map((_, index) => String(index + 1)));
  assert.deepEqual(await overview.locator('.overview-strips .overview-box-meta > span:first-child').allTextContents(),
    OVERVIEW.strips.flatMap(strip => strip.boxes.map(() => '')));
  assert.deepEqual(await overview.locator('[data-overview-box]').evaluateAll(boxes => boxes.map(box => ({
    id: box.dataset.overviewBox, accessibleId: box.querySelector('.overview-box-meta .sr-only').textContent,
  }))), overviewBoxes.map(box => ({ id: box.id, accessibleId: box.id })));
  for (const strip of OVERVIEW.strips) {
    const section = overview.locator(`section[aria-labelledby="overview-strip-${strip.id}"]`);
    assert.equal(await section.locator('h3').getAttribute('id'), `overview-strip-${strip.id}`);
    assert.equal(await section.locator('h3').textContent(), getJourneyPart(strip.part).name);
    assert.deepEqual(await section.locator('.overview-strip-heading > p').allTextContents(), strip.subtitle ? [strip.subtitle] : []);
  }
  const usedProof = PROOF_STATES.filter(proof => overviewBoxes.some(box => box.built && box.proof === proof.id));
  assert.equal(await overview.locator('.map-legend').count(), 1);
  assert.deepEqual(await overview.locator('.map-legend-entry').allTextContents(),
    [...usedProof.map(proof => proof.label), ...(overviewBoxes.some(box => !box.built) ? [MAP_STATE_NAMES.notBuilt] : [])]);
  assert.equal(await overview.locator('.map-legend time').getAttribute('datetime'), OVERVIEW.proofAsOf);
  const proofDate = new Date(`${OVERVIEW.proofAsOf}T00:00:00Z`).toLocaleDateString('en-US', {
    month: 'short', day: 'numeric', year: 'numeric', timeZone: 'UTC',
  });
  assert.equal(await overview.locator('.map-legend time').textContent(), `Proof as of ${proofDate}`);
  assert.equal(await overview.locator('.overview-zoom').count(), 0);
  assert.equal(await overview.locator('.overview-loop').count(), 0);
  const overviewRows = [OVERVIEW.steps ?? [], ...OVERVIEW.strips.map(strip => strip.boxes)];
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
  assert.deepEqual(await overview.locator('[data-overview-box]').evaluateAll(items => items.map(item => {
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
    const word = box.blockedOnHosted ? MAP_STATE_NAMES.blocked : box.optional ? MAP_STATE_NAMES.optional : undefined;
    return {
      id: box.id,
      tag: box.link ? 'A' : 'DIV',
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
  assert.equal(await overview.locator('.overview-box-actor').evaluateAll(words =>
    new Set(words.map(word => getComputedStyle(word).color)).size), 1,
    'actor, Optional and blocker words share the same muted ink');
  const linkedBoxes = overviewBoxes.filter(box => box.link);
  assert.ok(linkedBoxes.length, 'overview has authored journey links');
  for (const box of linkedBoxes) {
    await page.getByRole('button', { name: 'Fit journey', exact: true }).click();
    const linkedFlow = JSON.parse(readFileSync(new URL(box.link.file, flowsDir), 'utf8'));
    const linkedStepIndex = linkedFlow.steps.findIndex(step => step.id === box.link.step);
    const linkedStep = linkedFlow.steps[linkedStepIndex];
    await overview.locator(`[data-overview-box="${box.id}"]`).click();
    const linkedView = parseIndexHash(new URL(page.url()).hash);
    assert.equal(linkedView.flow, linkedFlow.id, `${box.id}: linked journey`);
    assert.equal(linkedView.step, linkedStepIndex + 1, `${box.id}: linked step`);
    await page.getByRole('region', { name: ours(linkedFlow, linkedFlow.title), exact: true })
      .getByRole('article', { name: ours(linkedFlow, linkedStep.title, linkedStep), exact: true }).waitFor();
    await index.locator('.nav-row').first().click();
    await overview.waitFor();
  }
  await index.locator(`button[title="${FLOWS[0].id}"]`).click();
  console.log(`PASS: ${OVERVIEW.entryName} shows ${overviewBoxes.length} boxes, ${overviewBoxes.length - linkedBoxes.length} plain cards, and opens all ${linkedBoxes.length} authored links`);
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

  for (const journey of FLOWS) {
    await index.locator(`button[title="${journey.id}"]`).click();
    assert.equal(await page.locator('.journey-artboard').count(), 1);
    await page.getByRole('button', { name: 'Reset zoom', exact: true }).getByText('80%', { exact: true }).waitFor();
    await page.getByRole('button', { name: 'Fit journey', exact: true }).click();
    await page.waitForFunction(id => {
      const viewport = document.querySelector('.journey-canvas-viewport').getBoundingClientRect();
      const board = [...document.querySelectorAll('.journey-artboard')].find(item => item.dataset.artboard === id).getBoundingClientRect();
      return board.left >= viewport.left && board.right <= viewport.right && board.top >= viewport.top && board.bottom <= viewport.bottom
        && Math.abs((board.top + board.bottom - viewport.top - viewport.bottom) / 2) < 3;
    }, journey.id);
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
    let cardIndex = 0;
    for (const screen of screens.flatMap(screen => screen.conversation?.screens ?? [screen])) {
      // A chat turn's first line reads as rendered: bold, code and link markup gone, a link left as its words. Its
      // paragraphs render in one block, so the first line is found within it.
      if (screen.chat) await article.getByText(shownLine(screen.chat[0].text)).first().waitFor();
      if (screen.web) await article.locator(`[data-web="${screen.web}"]`).waitFor();
      if (screen.wireframe) await (screen.wireframe.title
        ? article.locator('strong', { hasText: screen.wireframe.title })
        : article.getByText(screen.wireframe.elements[0], { exact: true })).first().waitFor();
      if (screen.missing) await article.getByText(screen.missing, { exact: true }).waitFor();
      if (screen.card) {
        const card = article.frameLocator('iframe').nth(cardIndex++);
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
  const instanceToolCount = MCP_SURFACE.tools.filter(tool => tool.server === 'instance').length;
  const accountToolCount = MCP_SURFACE.tools.filter(tool => tool.server === 'account').length;
  const pathCount = MCP_SURFACE.paths.length + (MCP_SURFACE.projectPrefix ? 1 : 0);
  await tools.getByRole('heading', { name: `Instance server · ${instanceToolCount} tools (${MCP_SURFACE.registrationCounts.instanceBaseline} on every host, ${instanceToolCount - MCP_SURFACE.registrationCounts.instanceBaseline} host-dependent) · ${pathCount} paths`, exact: true }).waitFor();
  await tools.getByRole('heading', { name: `Account server · ${accountToolCount} named tools`, exact: true }).waitFor();
  await tools.getByRole('status').getByText(`${MCP_SURFACE.operations.length}`, { exact: true }).waitFor();
  assert.equal(await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Tools', exact: true }).getAttribute('aria-current'), 'page');
  assert.match(page.url(), /view=tools$/);
  const operationButtons = tools.locator('button[data-operation]');
  assert.equal(await operationButtons.count(), MCP_SURFACE.operations.length);
  const ancillaryButtons = tools.locator('button[data-ancillary]');
  assert.equal(await ancillaryButtons.count(), MCP_SURFACE.ancillary.length);
  assert.deepEqual((await ancillaryButtons.evaluateAll(buttons => buttons.map(button => `${button.closest('[data-server]').dataset.server}:${button.dataset.ancillary}`))).sort(),
    MCP_SURFACE.ancillary.map(item => `${item.server}:${item.name}`).sort());
  const renderedRows = await operationButtons.evaluateAll(buttons => buttons.map(button => {
    const panel = button.closest('.mcp-surface-object');
    const marks = element => [...element.querySelectorAll('.map-journey-tag')].map(mark => mark.getAttribute('aria-label') ?? mark.textContent);
    return {
      server: button.closest('[data-server]').dataset.server,
      name: button.dataset.operation,
      marks: marks(button),
      headingMarks: panel ? marks(panel.querySelector(':scope > h4')) : [],
      panelNames: panel ? [...panel.querySelectorAll('button[data-operation]')].map(row => row.dataset.operation) : [],
    };
  }));
  let sharedPanels = 0;
  for (const row of renderedRows) {
    const operation = MCP_SURFACE.operations.find(item => item.server === row.server && item.name === row.name);
    const primary = operation.journeyParts[0];
    const shared = row.panelNames.length > 0 && primary && row.panelNames.every(name =>
      MCP_SURFACE.operations.find(item => item.server === row.server && item.name === name).journeyParts[0] === primary);
    assert.ok(row.marks.length <= 1, `${row.name} has at most one journey mark`);
    const primaryNames = primary ? [JOURNEY_PARTS.find(part => part.id === primary).name] : [];
    assert.deepEqual(row.marks, shared ? [] : primaryNames, row.name);
    assert.deepEqual(row.headingMarks, shared ? primaryNames : [], `${row.name} panel heading`);
    if (shared) sharedPanels++;
  }
  assert.ok(sharedPanels > 0, 'shared primary journey marks appear only in panel headings');
  const renderedAncillary = await ancillaryButtons.evaluateAll(buttons => buttons.map(button => {
    const panel = button.closest('.mcp-surface-ancillary > section');
    const marks = element => [...element.querySelectorAll('.map-journey-tag')].map(mark => mark.getAttribute('aria-label') ?? mark.textContent);
    return {
      server: button.closest('[data-server]').dataset.server,
      name: button.dataset.ancillary,
      marks: marks(button),
      headingMarks: marks(panel.querySelector(':scope > h4')),
    };
  }));
  for (const row of renderedAncillary) {
    const item = MCP_SURFACE.ancillary.find(item => item.server === row.server && item.name === row.name);
    const panelRows = MCP_SURFACE.ancillary.filter(record => record.type === item.type);
    const primary = item.journeyParts[0];
    const shared = primary && panelRows.every(record => record.journeyParts[0] === primary);
    const primaryNames = primary ? [JOURNEY_PARTS.find(part => part.id === primary).name] : [];
    assert.ok(row.marks.length <= 1, `${row.name} has at most one journey mark`);
    assert.deepEqual(row.marks, shared ? [] : primaryNames, row.name);
    assert.deepEqual(row.headingMarks, shared ? primaryNames : [], `${row.name} panel heading`);
  }
  for (const [width, height] of [[1440, 900], [1568, 1000]]) {
    await page.setViewportSize({ width, height });
    const failures = await tools.locator('button[data-operation], button[data-ancillary]').evaluateAll(buttons =>
      buttons.flatMap(button => {
        const name = button.querySelector('.mcp-surface-operation-name');
        const line = getComputedStyle(name);
        const signals = button.querySelectorAll('.map-journey-tag, .mcp-surface-kind');
        return button.scrollWidth > button.clientWidth + 1 || line.whiteSpace !== 'nowrap' || signals.length > 2
          ? [button.getAttribute('data-operation') ?? button.getAttribute('data-ancillary')] : [];
      }));
    assert.deepEqual(failures, [], `${width}px: names stay on one line with at most two signals`);
  }
  const operatingPart = JOURNEY_PARTS.at(-1);
  const operatingOperations = MCP_SURFACE.operations.filter(operation => operation.journeyParts.includes(operatingPart.id));
  assert.ok(operatingOperations.length > 0, 'the fifth journey part has operations');
  await tools.getByRole('button', { name: operatingPart.name, exact: true }).click();
  assert.equal(await operationButtons.count(), operatingOperations.length);
  assert.ok(await tools.getByRole('img', { name: operatingPart.name, exact: true }).count() > 0, 'the fifth part retains visible marks');
  await tools.getByRole('button', { name: /^All operations/ }).click();
  const notReferenced = item => !item.journeySteps.length && !item.evalRules.length;
  const unreferencedOperations = MCP_SURFACE.operations.filter(notReferenced);
  const unreferencedAncillary = MCP_SURFACE.ancillary.filter(notReferenced);
  await tools.getByRole('navigation', { name: 'Filter operations by journey', exact: true }).getByRole('button', { name: new RegExp(`^${MAP_STATE_NAMES.notReferenced}(?:\\s|$)`) }).click();
  await tools.getByRole('status').getByText(`${unreferencedOperations.length}/${MCP_SURFACE.operations.length}`, { exact: true }).waitFor();
  assert.equal(await operationButtons.count(), unreferencedOperations.length);
  assert.deepEqual((await operationButtons.evaluateAll(buttons => buttons.map(button => `${button.closest('[data-server]').dataset.server}:${button.dataset.operation}`))).sort(),
    unreferencedOperations.map(operation => `${operation.server}:${operation.name}`).sort());
  assert.equal(await ancillaryButtons.count(), unreferencedAncillary.length);
  assert.deepEqual((await ancillaryButtons.evaluateAll(buttons => buttons.map(button => `${button.closest('[data-server]').dataset.server}:${button.dataset.ancillary}`))).sort(),
    unreferencedAncillary.map(item => `${item.server}:${item.name}`).sort());
  const part = JOURNEY_PARTS.find(part => {
    const count = MCP_SURFACE.operations.filter(operation => operation.journeyParts.includes(part.id)).length;
    return count > 0 && count < MCP_SURFACE.operations.length;
  });
  assert.ok(part, 'the atlas has a journey part that narrows the operation list');
  const filteredOperations = MCP_SURFACE.operations.filter(operation => operation.journeyParts.includes(part.id));
  const journeyFilter = tools.getByRole('navigation', { name: 'Filter operations by journey', exact: true }).getByRole('button', { name: part.name, exact: true });
  assert.ok(await journeyFilter.isEnabled(), 'journey filtering is enabled');
  await journeyFilter.click();
  assert.equal(await journeyFilter.getAttribute('aria-pressed'), 'true');
  await tools.getByRole('status').getByText(`${filteredOperations.length}/${MCP_SURFACE.operations.length}`, { exact: true }).waitFor();
  assert.equal(await operationButtons.count(), filteredOperations.length);
  assert.deepEqual((await operationButtons.evaluateAll(buttons => buttons.map(button => `${button.closest('[data-server]').dataset.server}:${button.dataset.operation}`))).sort(),
    filteredOperations.map(operation => `${operation.server}:${operation.name}`).sort());
  await tools.getByRole('button', { name: /^All operations/ }).click();
  await journeyFilter.focus();
  await page.keyboard.press('Enter');
  await tools.getByRole('status').getByText(`${filteredOperations.length}/${MCP_SURFACE.operations.length}`, { exact: true }).waitFor();
  const selectedOperation = filteredOperations.find(operation => operation.journeyParts.length > 1 && operation.journeySteps.some(link =>
    FLOWS.some(flow => flow.id === link.flow && flow.steps.some(step => step.id === link.step))));
  assert.ok(selectedOperation, 'the filtered operations include a multi-part operation with a linked journey step');
  const operationButton = tools.locator(`[data-server="${selectedOperation.server}"] button[data-operation="${selectedOperation.name}"]`);
  await operationButton.focus();
  assert.ok(await operationButton.evaluate(button => button === document.activeElement), 'an operation receives keyboard focus');
  await page.keyboard.press('Enter');
  const inspector = page.getByRole('region', { name: 'Selected operation', exact: true });
  await inspector.getByText(selectedOperation.description, { exact: true }).waitFor({ state: 'visible' });
  const journeyLabels = selectedOperation.journeyParts.map(id => JOURNEY_PARTS.find(part => part.id === id).name);
  await inspector.getByText(journeyLabels.join(' · '), { exact: true }).waitFor({ state: 'visible' });
  assert.ok(await inspector.evaluate(region => region.contains(document.activeElement)), 'focus enters operation details');
  await inspector.getByRole('button', { name: 'Back to atlas', exact: true }).click();
  assert.ok(await operationButton.evaluate(button => button === document.activeElement), 'Back restores operation-row focus');
  await page.keyboard.press('Enter');
  await inspector.getByText(selectedOperation.description, { exact: true }).waitFor();
  const journeyLink = selectedOperation.journeySteps.find(link => FLOWS.some(flow => flow.id === link.flow && flow.steps.some(step => step.id === link.step)));
  const linkedFlow = FLOWS.find(flow => flow.id === journeyLink.flow);
  const linkedStep = linkedFlow.steps.findIndex(step => step.id === journeyLink.step);
  const linkedStepData = linkedFlow.steps[linkedStep];
  await inspector.getByRole('link', { name: `${ours(linkedFlow, linkedFlow.title)} · ${ours(linkedFlow, linkedStepData.title, linkedStepData)}`, exact: true }).click();
  const linkedHash = new URLSearchParams(new URL(page.url()).hash.split('?')[1]);
  assert.equal(linkedHash.get('flow'), linkedFlow.id);
  assert.equal(Number(linkedHash.get('step') ?? 1), linkedStep + 1);
  await page.getByRole('region', { name: ours(linkedFlow, linkedFlow.title), exact: true }).waitFor();
  console.log('PASS: Tools shows exact named-tool, path and operation counts, filters rendered operations, supports keyboard inspection and opens a linked journey step');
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
      const trace = artboard.locator('.mcp-index-chat-calls').first();
      await trace.locator('summary').click();
      assert.ok(await trace.locator('code').first().isVisible(), `${scenario.id}: inspect the MCP call`);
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
