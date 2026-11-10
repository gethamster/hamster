import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { SURFACES } from '../src/mcp-apps-index.mjs';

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
  await page.getByRole('heading', { name: 'Flows and components', exact: true }).waitFor();
  assert.equal(await page.getByRole('tab', { name: 'Flows', exact: true }).getAttribute('aria-selected'), 'true');
  for (const flow of FLOWS) {
    const row = page.getByRole('region', { name: flow.title, exact: true });
    await row.getByText(flow.story, { exact: true }).waitFor();
    await row.getByText(`# Falsifier: ${flow.done.falsifier}`, { exact: true }).waitFor();
    await row.getByRole('button', { name: 'Copy as Gherkin', exact: true }).waitFor();
    assert.equal(await row.getByRole('list', { name: `${flow.title} steps`, exact: true }).locator(':scope > li').count(), flow.steps.length, flow.title);
  }
  console.log('PASS: the canvas shows every flow file as a lane, under its Gherkin Feature, with Copy as Gherkin');

  // The page never scrolls sideways; a lane scrolls inside itself, and a wide page scrolls inside its own frame.
  for (const width of [1568, 1440, 1280, 1024]) {
    await page.setViewportSize({ width, height: 900 });
    for (const hash of ['', '?flow=ship&step=4', '?flow=decide&step=3', '?flow=sign-up&step=2', '?view=web', '?view=mcp']) {
      await page.goto(`${server.resolvedUrls.local[0]}#dev/components${hash}`);
      await page.getByRole('heading', { name: 'Flows and components', exact: true }).waitFor();
      await page.waitForTimeout(300);
      const [scroll, inner] = await page.evaluate(() => [document.documentElement.scrollWidth, window.innerWidth]);
      assert.ok(scroll <= inner, `${width}px ${hash || 'canvas'}: the page is ${scroll}px wide`);
      if (!hash) {
        const long = FLOWS.find(item => item.id === 'sign-up');
        const [lane, box] = await page.getByRole('list', { name: `${long.title} steps`, exact: true }).evaluate(el => [el.scrollWidth, el.clientWidth]);
        assert.ok(lane > box, `${width}px: the sign-up lane doesn't scroll (${lane} in ${box})`);
        // Every lane reads as a shelf: each tile hugs its screens, every tile bottom on one line, captions under them,
        // nothing clipped.
        const problems = await page.evaluate(() => [...document.querySelectorAll('.mcp-index-lane')].flatMap(lane => {
          const name = lane.getAttribute('aria-label');
          const items = [...lane.children];
          const tiles = items.map(li => li.querySelector('.mcp-index-tile').getBoundingClientRect());
          const shelf = tiles[0].bottom;
          return items.flatMap((li, index) => {
            const tile = tiles[index];
            const element = li.querySelector('.mcp-index-tile');
            const style = getComputedStyle(element);
            const content = li.querySelector('.mcp-index-thumb').getBoundingClientRect().height + parseFloat(style.paddingTop) + parseFloat(style.paddingBottom);
            const caption = li.querySelector('.mcp-index-caption').getBoundingClientRect();
            const where = `${name} ${index + 1}`;
            return [
              tiles.some(other => caption.top < other.bottom && caption.bottom > other.top && caption.left < other.right && caption.right > other.left) && `${where}: caption over a tile`,
              Math.abs(tile.bottom - shelf) > 1 && `${where}: tile bottom off the shelf`,
              tile.height > content + 1 && `${where}: tile ${tile.height}px for ${content}px of content`,
              element.scrollWidth > element.clientWidth && `${where}: content clipped`,
            ].filter(Boolean);
          });
        }));
        assert.deepEqual(problems, [], `${width}px`);
      }
    }
  }
  await page.goto(`${server.resolvedUrls.local[0]}#dev/components`);
  console.log('PASS: no sideways page scroll at 1568, 1440, 1280 or 1024; lanes scroll inside themselves, evenly, unclipped');

  const flow = FLOWS.find(item => item.id === 'ship');
  await page.getByRole('button', { name: `${flow.title}, step 4: ${flow.steps[3].title}`, exact: true }).click();
  const board = page.getByRole('region', { name: flow.title, exact: true });
  const at = async step => {
    await board.getByRole('article', { name: flow.steps[step - 1].title, exact: true }).waitFor();
    assert.match(page.url(), step === 1 ? /\?flow=ship$/ : new RegExp(`flow=ship&step=${step}$`));
  };
  await at(4);
  await board.getByRole('button', { name: 'Next step', exact: true }).click();
  await at(5);
  await page.keyboard.press('ArrowLeft');
  await at(4);
  await board.getByRole('button', { name: 'Previous step', exact: true }).click();
  await at(3);
  await page.keyboard.press('ArrowLeft');
  await page.keyboard.press('ArrowLeft');
  await at(1);
  await board.getByText(`1 of ${flow.steps.length}`, { exact: true }).waitFor();
  console.log('PASS: a step on the canvas opens the step-through, which moves with the arrows and the keys');

  // The story and done-when stay pinned, and each step's scenario shows in full.
  await board.getByText(flow.story, { exact: true }).waitFor();
  await board.locator('.mcp-index-pinned').getByText(`The whole journey ends when: ${flow.done.then}`, { exact: true }).waitFor();
  assert.equal(await board.locator('.mcp-index-scenario').count(), 1, 'one Given-When-Then on a step: its own');
  for (const part of ['given', 'when', 'then']) await board.getByText(flow.steps[0][part], { exact: true }).waitFor();
  await board.getByText(`# Falsifier: ${flow.steps[0].falsifier}`, { exact: true }).waitFor();
  console.log('PASS: the step-through pins the story and done-when, and shows the step as a Gherkin scenario');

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
      const frames = step.screens.filter((screen, at) => !(at && inBot(screen) && inBot(step.screens[at - 1]))).length;
      assert.equal(await article.locator('figure').count(), frames, `${each.id}: ${step.title}`);
      assert.equal(await article.locator('.mcp-index-friction').count(), step.friction ? 1 : 0, `${each.id}: ${step.title}`);
      assert.equal(await article.locator('.mcp-index-scenario').getByText('Friction').count(), 0, `${each.id}: ${step.title}: friction inside the Gherkin`);
      await article.getByText(step.then, { exact: true }).waitFor();
      // Where the screen comes from, on every step: a live run, a blocked one, or the code.
      const origin = await article.locator('.mcp-index-capture').textContent();
      if (!step.run) assert.equal(origin, 'From the code, not run yet', `${each.id}: ${step.title}`);
      else assert.ok(origin.startsWith(step.run.blocked ? 'Run live' : 'Seen live') && origin.includes(step.run.ranBy), `${each.id}: ${step.title}: ${origin}`);
      for (const screen of step.screens) {
        // A chat line reads as rendered: bold, code and link markup gone, a link left as its words.
        if (screen.chat) await article.getByText(screen.chat[0].text.replace(/\*\*|`/g, '').replace(/\[([^\]]+)\]\([^)]*\)/g, '$1'), { exact: true }).waitFor();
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
  for (const each of FLOWS) {
    const bots = new Set(each.steps.map(step => step.bot).filter(Boolean));
    await page.goto(`${server.resolvedUrls.local[0]}#dev/components?flow=${each.id}`);
    const shared = page.getByRole('region', { name: each.title, exact: true }).locator('.mcp-index-shared');
    assert.equal(await shared.count(), bots.size > 1 ? 1 : 0, `${each.id}: shared across bots`);
  }
  for (const platform of BOTS.platforms) {
    const each = FLOWS.find(item => item.id === 'decide');
    await page.goto(`${server.resolvedUrls.local[0]}#dev/components?flow=${each.id}`);
    const region = page.getByRole('region', { name: each.title, exact: true });
    await region.getByRole('button', { name: platform.label, exact: true }).click();
    assert.equal(await region.getByRole('button', { name: platform.label, exact: true }).getAttribute('aria-pressed'), 'true');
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
        await article.locator('.mcp-index-capture').getByText(new RegExp(`^(Seen|Run) live on ${platform.label}`)).waitFor();
      }
    }
  }
  await page.getByRole('button', { name: 'As cast', exact: true }).click();
  assert.doesNotMatch(page.url(), /platform=/);
  console.log('PASS: the platform switch shows each platform’s capture or that it wasn’t run there, and keeps the choice in the link');

  await page.getByRole('button', { name: 'All flows', exact: true }).click();
  await page.getByRole('region', { name: FLOWS[0].title, exact: true }).waitFor();
  assert.match(page.url(), /#dev\/components$/);
  console.log('PASS: All flows returns to the canvas');

  await page.getByRole('tab', { name: 'Components', exact: true }).click();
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

  await page.getByRole('button', { name: 'Back to workspace', exact: true }).click();
  await page.getByRole('heading', { name: 'Threads', exact: true }).waitFor();
  assert.deepEqual(errors, []);
  console.log('PASS: any signed-in person opens #dev/components by its link');
} finally {
  await browser.close();
  await server.close();
}
