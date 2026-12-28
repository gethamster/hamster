import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage();
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const project = '11111111-1111-4111-8111-111111111111';
const reply = (route, json) => route.fulfill({ json });
const session = { id: project, name: 'System', orgId: 'org', canReadGit: true, telemetryConfigured: true };
await page.route('**/api/**', route => reply(route, []));
await page.route(url => url.pathname === '/api/v1/projects', route => reply(route, [session]));
await page.route('**/telemetry/**', route => reply(route, { items: [] }));
const environments = ['blue', 'green'].map(ending => `${'preview-customer-'.repeat(7)}${ending}`);
await page.route('**/telemetry/sources', route => reply(route, { scopes: ['system', 'inference', 'delivery', 'product'], items: environments.map(environment => ({ scope: 'product', environment })) }));
await page.route('**/projects/*/source', route => reply(route, { provider: 'our_git' }));
await page.route('**/projects/*/releases/changes', route => reply(route, { changes: [] }));
await page.route('**/auth/session', route => reply(route, {
  user: { id: 'reader', name: 'Reader' }, csrfToken: 'fixture', canManageInstance: false,
  organizations: [{ id: 'org', name: 'System', canManageOrganization: false }], projects: [session],
}));
const cases = [
  { title: 'Releases', hash: `#releases?project=${project}`, control: 'Review imported source' },
  { title: 'Signals', hash: `#signals&project=${project}`, control: 'Filters' },
];
let navigation = 0;
try {
  for (const width of [390, 600]) for (const item of cases) {
    await page.setViewportSize({ width, height: 844 });
    await page.goto(`${server.resolvedUrls.local[0]}tests/thread-list.html?toolbar=${++navigation}${item.hash}`);
    await page.locator('.list-panel-toolbar').getByLabel(item.control, { exact: true }).or(page.locator('.list-panel-toolbar').getByRole('button', { name: item.control, exact: true })).first().waitFor();
    const problems = await page.locator('.list-panel-toolbar').evaluate(bar => {
      const controls = [...bar.querySelectorAll('button, input')].filter(el => el.offsetParent);
      const name = el => el.getAttribute('aria-label') || el.textContent.trim() || el.getAttribute('placeholder');
      const clipped = controls.filter(el => el.tagName !== 'INPUT' && [el, ...el.querySelectorAll('*')].some(node => node.scrollWidth > node.clientWidth + 1)).map(name);
      const overlapping = [];
      controls.forEach((a, i) => controls.slice(i + 1).forEach(b => {
        const r = a.getBoundingClientRect(), s = b.getBoundingClientRect();
        if (Math.min(r.right, s.right) - Math.max(r.left, s.left) > 1 && Math.min(r.bottom, s.bottom) - Math.max(r.top, s.top) > 1) overlapping.push(`${name(a)} / ${name(b)}`);
      }));
      return { clipped, overlapping };
    });
    assert.deepEqual(problems, { clipped: [], overlapping: [] }, `${item.title} at ${width}px: every toolbar control shows its whole label and none overlaps another`);
    if (width !== 390) continue;
    const layout = await page.locator('.list-panel-toolbar').evaluate(bar => {
      const search = bar.querySelector('input[type="search"], .search-input').getBoundingClientRect();
      const filterRows = new Set([...bar.querySelectorAll('.list-panel-filters > *')].filter(el => el.offsetHeight > 1).map(el => Math.round(el.getBoundingClientRect().top)));
      return { searchSpansRow: search.width >= bar.getBoundingClientRect().width - 2, filterRows: filterRows.size };
    });
    assert.ok(layout.searchSpansRow, `${item.title} at 390px: search takes the whole first row`);
    assert.ok(layout.filterRows <= 3, `${item.title} at 390px: filters share rows instead of stacking one per row (${layout.filterRows} rows)`);
  }
  const shown = () => page.locator('.list-panel-filters').getByRole('combobox').evaluateAll(pills => pills.map(pill => pill.innerText.trim()));
  const oneRowOfDurations = async width => {
    const durations = page.getByRole('group', { name: 'Minimum duration', exact: true });
    await durations.waitFor();
    assert.deepEqual(await durations.evaluate(group => ({ names: [...group.children].map(chip => chip.textContent), rows: new Set([...group.children].map(chip => chip.offsetTop)).size,
      fits: group.scrollWidth <= group.clientWidth && group.closest('[data-slot="popover-content"]').scrollWidth <= group.closest('[data-slot="popover-content"]').clientWidth })),
    { names: ['Any', '10 ms+', '100 ms+', '1 s+', '10 s+'], rows: 1, fits: true }, `At ${width}px the durations share one row in the panel`);
  };
  const rowsPerGroup = () => page.locator('[data-slot="popover-content"]').evaluate(panel => ({ sideways: panel.scrollWidth > panel.clientWidth,
    rows: [...panel.querySelectorAll('.list-display-chips')].map(group => new Set([...group.children].map(chip => chip.offsetTop)).size) }));
  await page.setViewportSize({ width: 320, height: 700 });
  for (const [hash, name, groups] of [[`#signals&project=${project}&view=traces`, 'Filters', 2], [`#signals&project=${project}&view=incidents`, 'Filters', 1], ['#threads', 'Display', 2]]) {
    await page.goto(`${server.resolvedUrls.local[0]}tests/thread-list.html?toolbar=${++navigation}${hash}`);
    await page.getByRole('button', { name, exact: true }).click();
    await page.locator('[data-slot="popover-content"]').waitFor();
    assert.deepEqual(await rowsPerGroup(), { sideways: false, rows: Array(groups).fill(1) }, `${hash} at 320px: each set of choices keeps one row in the panel`);
  }
  for (const width of [320, 360, 390, 430]) {
    await page.setViewportSize({ width, height: 844 });
    await page.goto(`${server.resolvedUrls.local[0]}tests/thread-list.html?toolbar=${++navigation}#signals&project=${project}&view=traces`);
    await page.locator('.list-panel-toolbar').getByRole('button', { name: 'Filters', exact: true }).waitFor();
    assert.deepEqual(await page.locator('.list-panel-toolbar').evaluate(bar => {
      const box = bar.getBoundingClientRect(), at = el => { const r = el.getBoundingClientRect(); return [r.left - box.left, r.top - box.top].map(Math.round); };
      return { search: Math.round(bar.querySelector('.search-input').getBoundingClientRect().width - box.width), range: at(bar.querySelector('[aria-label="Time range"]')), filters: at(bar.querySelector('[aria-label="Filters"]')) };
    }), { search: 0, range: [0, 40], filters: [104, 40] }, `Signals at ${width}px: search spans the first row, then the time range and Filters share one row from the same left edge`);
    await page.getByRole('button', { name: 'Filters', exact: true }).click();
    await oneRowOfDurations(width);
    if (width !== 390) continue;
    await page.getByRole('group', { name: 'Status', exact: true }).getByRole('button', { name: 'Error', exact: true }).click();
    await page.getByRole('textbox', { name: 'Service', exact: true }).fill('queue');
    await page.getByRole('combobox', { name: 'Service', exact: true }).waitFor();
    assert.deepEqual(await shown(), ['Last hour', 'Status: Error', 'Service: queue'], 'On a phone a set filter says which filter it is');
    assert.deepEqual(await page.locator('.list-panel-toolbar').evaluate(bar => {
      const box = bar.getBoundingClientRect(), filters = bar.querySelector('[aria-label="Filters"]').getBoundingClientRect();
      return { height: bar.offsetHeight, filters: [filters.left - box.left, filters.top - box.top].map(Math.round) };
    }), { height: 112, filters: [104, 40] }, 'On a phone Filters keeps its place beside the time range, and two set filters add at most one row');
  }
  await page.setViewportSize({ width: 1543, height: 900 });
  await page.goto(`${server.resolvedUrls.local[0]}tests/thread-list.html?toolbar=${++navigation}#signals&project=${project}&view=traces&signal=${'1'.repeat(32)}`);
  await page.locator('[data-panel-id="detail"]').waitFor();
  const toolbar = page.locator('.list-panel-toolbar');
  const row = () => toolbar.evaluate(bar => ({ height: bar.offsetHeight, fits: bar.scrollWidth <= bar.clientWidth,
    controls: [...bar.querySelectorAll('button, input:not([aria-hidden])')].filter(el => el.offsetParent).map(el => el.getAttribute('aria-label')) }));
  assert.deepEqual(await row(), { height: 32, fits: true, controls: ['Search traces', 'Time range', 'Filters'] }, 'Signals with a trace open: unset filters leave one row');
  const filters = toolbar.getByRole('button', { name: 'Filters', exact: true });
  const applied = name => toolbar.getByRole('combobox', { name, exact: true });
  const request = (name, value) => page.waitForRequest(sent => new URL(sent.url()).pathname.endsWith('/telemetry/traces') && new URL(sent.url()).searchParams.get(name) === value);
  await filters.click();
  await oneRowOfDurations(1543);
  const slow = request('min_duration_ms', '1000');
  await page.getByRole('button', { name: '1 s+', exact: true }).click();
  await slow;
  await applied('Minimum duration').waitFor();
  assert.deepEqual(await shown(), ['Last hour', 'Duration: 1 s+'], 'A set duration reads the same on the row');
  await page.getByRole('group', { name: 'Minimum duration', exact: true }).getByRole('button', { name: 'Any', exact: true }).click();
  await applied('Minimum duration').waitFor({ state: 'detached' });
  const failing = request('status', 'error');
  await page.getByRole('group', { name: 'Status', exact: true }).getByRole('button', { name: 'Error', exact: true }).click();
  await failing;
  const service = page.getByRole('textbox', { name: 'Service', exact: true });
  const named = request('service', 'queue');
  await service.pressSequentially('quee');
  await page.keyboard.press('ArrowLeft');
  await page.keyboard.press('Delete');
  await page.keyboard.press('ArrowLeft');
  await page.keyboard.press('ArrowRight');
  await service.pressSequentially('ue');
  assert.equal(await service.inputValue(), 'queue', 'Arrow keys move the cursor in the Service box');
  await named;
  await applied('Service').waitFor();
  await page.keyboard.press('Escape');
  assert.deepEqual(await row(), { height: 32, fits: true, controls: ['Search traces', 'Time range', 'Filters', 'Status', 'Service'] }, 'Set filters show on the row, after Filters');
  assert.deepEqual(await shown(), ['Last hour', 'Status: Error', 'Service: queue'], 'A set filter says which filter it is');
  for (const [name, none] of [['Status', 'All'], ['Service', 'Any']]) {
    await applied(name).click();
    await page.getByRole('option', { name: none, exact: true }).click();
    await applied(name).waitFor({ state: 'detached' });
    await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Filters');
  }
  await filters.click();
  assert.equal(await service.inputValue(), '', 'Clearing Service on the row empties its box');
  const panel = page.getByRole('dialog', { name: 'Filters', exact: true });
  const closed = async () => {
    await page.keyboard.press('Escape');
    await panel.waitFor({ state: 'detached' });
    await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Filters');
  };
  await closed();
  await page.keyboard.press('Enter');
  await panel.waitFor();
  await page.waitForFunction(() => document.activeElement?.closest('[data-slot="popover-content"]') && document.activeElement.textContent === 'All');
  assert.equal(await page.evaluate(() => document.activeElement.getAttribute('aria-label')), 'Telemetry source');
  await page.keyboard.press('Enter');
  await page.getByRole('option', { name: 'All', exact: true }).waitFor();
  assert.deepEqual(await page.getByRole('option').allInnerTexts(), ['All', 'System', 'Inference', 'Delivery', 'Product'], 'Source lists every source the project has');
  await page.keyboard.press('Escape');
  await page.getByRole('option').first().waitFor({ state: 'detached' });
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Telemetry source');
  for (let step = 0; step < 2; step++) await page.keyboard.press('Tab');
  for (let step = 0; step < 2; step++) await page.keyboard.press('ArrowRight');
  assert.equal(await page.evaluate(() => document.activeElement.textContent), 'OK', 'Arrow keys reach every chip in the panel');
  const chosen = request('status', 'ok');
  await page.keyboard.press('Enter');
  await chosen;
  await closed();
  await page.keyboard.press('Tab');
  assert.equal(await page.evaluate(() => document.activeElement.getAttribute('aria-label')), 'Status', 'The set filter comes after Filters');
  await page.keyboard.press('Enter');
  const option = name => page.waitForFunction(text => document.activeElement?.role === 'option' && document.activeElement.textContent === text, name);
  await option('OK');
  await page.keyboard.press('Home');
  await option('All');
  await page.keyboard.press('Enter');
  await applied('Status').waitFor({ state: 'detached' });
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Filters');
  await page.keyboard.press('Enter');
  for (const width of [390, 1543]) {
    await page.setViewportSize({ width, height: 900 });
    await page.waitForFunction(() => { const box = document.querySelector('[data-slot="popover-content"]').getBoundingClientRect(); return box.left >= 0 && box.right <= innerWidth; });
    await panel.getByRole('combobox', { name: 'Environment', exact: true }).click();
    const list = page.locator('.pill-picker-popup:visible');
    await list.waitFor();
    assert.deepEqual(await list.evaluate((popup, names) => {
      const box = popup.getBoundingClientRect(), chips = [...popup.querySelectorAll('[role="option"] .overlay-item-label')].slice(1);
      return { names: chips.map(chip => chip.textContent).join() === names.join(), inWindow: box.left >= 0 && box.right <= innerWidth, sideways: popup.scrollWidth > popup.clientWidth,
        endings: chips.map(chip => { const end = document.createRange(); end.setStart(chip.lastChild, chip.textContent.length - 5); end.setEnd(chip.lastChild, chip.textContent.length);
          const text = end.getBoundingClientRect(), edge = chip.getBoundingClientRect(); return text.left >= edge.left && text.right <= edge.right && text.bottom <= edge.bottom && edge.right <= box.right; }) };
    }, environments), { names: true, inWindow: true, sideways: false, endings: [true, true] }, `At ${width}px long environment names wrap in their list, so the endings that tell them apart show`);
    await page.keyboard.press('Escape');
    await list.waitFor({ state: 'detached' });
    assert.ok(await panel.isVisible(), 'Escape closes the environment list and leaves the panel open');
  }
  await page.setViewportSize({ width: 1543, height: 320 });
  await service.fill('s'.repeat(128));
  await applied('Service').waitFor();
  assert.equal(await page.locator('[data-slot="popover-content"]').evaluate(panel => panel.scrollHeight > panel.clientHeight && panel.getBoundingClientRect().bottom <= innerHeight), true, 'The Filters panel scrolls inside a short window');
  assert.equal((await row()).fits, true, 'A long service name stays inside the row');
  assert.equal(await applied('Service').locator('.pill-picker-value').evaluate(value => value.innerText.startsWith('Service: ') && value.scrollWidth > value.clientWidth && getComputedStyle(value).textOverflow === 'ellipsis'), true, 'A long service name keeps its label and ends in an ellipsis');
  assert.deepEqual(errors, []);
  console.log('List toolbar: Releases and Signals controls keep their full width without overlapping at 390px and 600px, with search on its own row and filters sharing rows on a phone. Signals keeps one row beside an open trace, and set filters show and clear on it.');
} finally {
  await browser.close();
  await server.close();
}
