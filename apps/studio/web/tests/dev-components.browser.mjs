import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { SURFACES } from '../src/mcp-apps-index.mjs';
import { parseEvalCatalog } from '../src/eval-catalog.mjs';

// The flow files, in the page's order.
const flowsDir = new URL('../src/flows/', import.meta.url);
const FLOWS = readdirSync(flowsDir).filter(name => name.endsWith('.json') && name !== 'bots.json')
  .sort((a, b) => a.localeCompare(b, undefined, { numeric: true })).map(name => JSON.parse(readFileSync(new URL(name, flowsDir), 'utf8')));

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage();
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, body) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(body) });
await page.route('**/api/**', route => reply(route, []));
await page.route('**/chatgpt/**', route => route.fulfill({ contentType: 'text/javascript', body: '' }));
await page.route('**/auth/session', route => reply(route, {
  user: { id: 'user-1', name: 'Local test' }, csrfToken: 'fixture',
  organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: false }],
  projects: [], canManageInstance: false,
}));

try {
  await page.goto(`${server.resolvedUrls.local[0]}#dev/components`);
  await page.getByRole('heading', { name: 'User journeys', exact: true }).waitFor();
  assert.equal(await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Journeys', exact: true }).getAttribute('aria-current'), 'page');
  const index = page.getByRole('navigation', { name: 'Artboards' });
  const journeyRowStyle = await index.locator('.nav-row').first().evaluate(row => {
    const style = getComputedStyle(row);
    return [style.padding, style.fontSize, style.lineHeight, style.gridTemplateColumns, style.gap];
  });
  const search = page.getByRole('textbox', { name: 'Search artboards' });
  await search.fill('DECIDE');
  assert.equal(await index.locator('.nav-row').count(), 1);
  await search.fill('no matching journey');
  await index.getByRole('status').getByText('No matching artboards').waitFor();
  await page.getByRole('button', { name: 'Clear search', exact: true }).click();
  assert.equal(await index.locator('.nav-row').count(), FLOWS.length);
  for (const flow of FLOWS) {
    await index.locator(`button[title="${flow.id}"]`).click();
    const row = page.getByRole('region', { name: flow.title, exact: true });
    await row.getByText(flow.story, { exact: true }).waitFor();
    assert.equal(await row.locator('.journey-scenario').count(), flow.steps.length + 1);
    assert.equal(await row.locator('.journey-scenario').first().locator('dd').first().textContent(), flow.done.given);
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
    assert.equal(await row.getByRole('list', { name: `${flow.title} steps`, exact: true }).locator(':scope > li').count(), flow.steps.length, flow.title);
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
  await page.getByRole('button', { name: `${flow.title}, step 3: ${flow.steps[2].title}`, exact: true }).click();
  const board = page.getByRole('region', { name: flow.title, exact: true });
  const at = async step => {
    await board.getByRole('article', { name: flow.steps[step - 1].title, exact: true }).waitFor();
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

  await board.getByText(flow.story, { exact: true }).waitFor();
  await board.getByText(flow.steps[0].then, { exact: true }).first().waitFor();
  await board.getByText('Scenario details', { exact: true }).click();
  for (const part of ['given', 'when', 'then', 'falsifier']) await board.locator('.journey-step-details').getByText(flow.steps[0][part], { exact: true }).waitFor();
  console.log('PASS: the step shows its outcome, with the complete scenario in details');

  // Every step of every flow: its screens render in their frames, each kind as itself, and its friction when it has one.
  for (const each of FLOWS) {
    await page.goto(`${server.resolvedUrls.local[0]}#dev/components?flow=${each.id}`);
    const region = page.getByRole('region', { name: each.title, exact: true });
    for (const [index, step] of each.steps.entries()) {
      if (index) await page.keyboard.press('ArrowRight');
      const article = region.getByRole('article', { name: step.title, exact: true });
      await article.waitFor();
      // One frame per place the person is: a bot's chat and cards share one, a page has its own.
      const inBot = screen => !screen.web && !screen.wireframe;
      const frames = step.screens.filter((screen, at) => !(at && !screen.conversation && !step.screens[at - 1].conversation && inBot(screen) && inBot(step.screens[at - 1]))).length;
      assert.equal(await article.locator('figure').count(), frames, `${each.id}: ${step.title}`);
      assert.equal(await article.locator('.mcp-index-friction').count(), step.friction ? 1 : 0, `${each.id}: ${step.title}`);
      assert.equal(await article.locator('.journey-step-details').getByText('Friction').count(), 0, `${each.id}: ${step.title}: friction inside the Gherkin`);
      await article.getByText(step.then, { exact: true }).first().waitFor();
      // Where the screen comes from, on every step: a live run, a blocked one, or the code.
      const origin = await article.locator('.mcp-index-origin-mark').getAttribute('aria-label');
      if (!step.run) assert.equal(origin, step.evals ? 'Illustrated conversation · linked live system evidence, not a host capture' : 'From the code, not run yet', `${each.id}: ${step.title}`);
      else assert.ok(origin.startsWith(step.run.blocked ? 'Run live' : 'Seen live') && origin.includes(step.run.ranBy), `${each.id}: ${step.title}: ${origin}`);
      for (const screen of step.screens.flatMap(screen => screen.conversation?.screens ?? [screen])) {
        // A chat turn's first line reads as rendered: bold, code and link markup gone, a link left as its words. Its
        // paragraphs render in one block, so the first line is found within it.
        if (screen.chat) await article.getByText(screen.chat[0].text.split('\n')[0].replace(/\*\*|`/g, '').replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')).first().waitFor();
        if (screen.web) await article.locator(`[data-web="${screen.web}"]`).waitFor();
        if (screen.wireframe) await (screen.wireframe.title
          ? article.locator('strong', { hasText: screen.wireframe.title })
          : article.getByText(screen.wireframe.elements[0], { exact: true })).first().waitFor();
        if (screen.missing) await article.getByText(screen.missing, { exact: true }).waitFor();
        if (screen.card) await article.locator('iframe').first().waitFor();
      }
    }
  }
  console.log('PASS: every step’s screens render: cards, Studio web screens, chats, wireframes and missing screens');

  // The platform switch: every step a bot acts in shows that platform's capture or says it hasn't been run there, a
  // step in a browser or Studio stays as cast, and the choice stays in the link as the steps move.
  const BOTS = JSON.parse(readFileSync(new URL('bots.json', flowsDir), 'utf8'));
  const firstLine = screens => screens.find(screen => screen.chat)?.chat[0].text.replace(/\*\*|`/g, '').replace(/\[([^\]]+)\]\([^)]*\)/g, '$1');
  for (const platform of BOTS.platforms) {
    const each = FLOWS.find(item => item.id === 'decide');
    await page.goto(`${server.resolvedUrls.local[0]}#dev/components?flow=${each.id}`);
    const region = page.getByRole('region', { name: each.title, exact: true });
    await page.getByRole('combobox', { name: 'Client', exact: true }).click();
    await page.getByRole('option', { name: platform.label, exact: true }).click();
    await page.getByRole('combobox', { name: 'Client', exact: true }).getByText(platform.label, { exact: true }).waitFor();
    for (const [index, step] of each.steps.entries()) {
      if (index) await page.keyboard.press('ArrowRight');
      assert.match(page.url(), new RegExp(`platform=${platform.id}$`), `${each.id} ${index + 1}: the platform stays`);
      const article = region.getByRole('article', { name: step.title, exact: true });
      await article.waitFor();
      const capture = step.run?.on === platform.id ? { screens: step.screens } : step.captures?.[platform.id];
      const note = article.getByText(`This step hasn't been run on ${platform.label}.`, { exact: true });
      if (!step.bot) assert.equal(await note.count(), 0, `${each.id}: ${step.title} has no bot`);
      else if (!capture) await note.waitFor();
      else {
        const line = firstLine(capture.screens);
        if (line) await article.getByText(line, { exact: true }).first().waitFor();
        assert.match(await article.locator('.mcp-index-origin-mark').getAttribute('aria-label'), new RegExp(`^(Seen|Run) live on ${platform.label}`));
      }
    }
  }
  await page.getByRole('combobox', { name: 'Client', exact: true }).click();
  await page.getByRole('option', { name: 'As cast', exact: true }).click();
  assert.doesNotMatch(page.url(), /platform=/);
  console.log('PASS: the platform switch shows each platform’s capture or that it wasn’t run there, and keeps the choice in the link');

  for (const platform of BOTS.platforms) {
    await page.goto(`${server.resolvedUrls.local[0]}#dev/components?flow=collaboration-start&platform=${platform.id}`);
    const article = page.getByRole('article', { name: 'A fresh client gets oriented', exact: true });
    await article.getByText('What is happening with saved carts?', { exact: true }).waitFor();
    assert.equal(await article.locator('figure').getAttribute('data-agent'), platform.bot);
    assert.equal(await article.locator('.mcp-index-origin-mark').getAttribute('aria-label'), 'Illustrated conversation · linked live system evidence, not a host capture');
    assert.equal(await article.getByText(`This step hasn't been run on ${platform.label}.`, { exact: true }).count(), 0);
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
  console.log('PASS: the MCP canvas shows the bots, the vocabulary and every card state');

  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Brand', exact: true }).click();
  await page.getByRole('heading', { name: 'Typography', exact: true }).waitFor();
  await page.getByRole('heading', { name: 'Spacing', exact: true }).waitFor();
  await page.getByRole('heading', { name: 'Surfaces', exact: true }).waitFor();
  assert.match(page.url(), /view=brand$/);
  await page.evaluate(() => document.fonts.ready);
  assert.ok(await page.evaluate(() => document.fonts.check('500 56px Agrandir')));
  console.log('PASS: Brand renders the loaded Agrandir face, UI type, spacing, and surface tokens');

  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Evals', exact: true }).click();
  const evals = page.getByRole('navigation', { name: 'Evals', exact: true });
  assert.equal(await evals.locator('.nav-row').count(), 34);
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
  console.log('PASS: Evals lists the 34 BDD scenarios with recorded status and opens a searched scenario as an artboard');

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
  assert.ok(page.url().includes(`eval=COL-34&platform=${lastClient.id}`));

  await page.getByRole('button', { name: 'Back to workspace', exact: true }).click();
  await page.getByRole('heading', { name: 'Threads', exact: true }).waitFor();
  assert.deepEqual(errors, []);
  console.log('PASS: any signed-in person opens #dev/components by its link');
} finally {
  await browser.close();
  await server.close();
}
