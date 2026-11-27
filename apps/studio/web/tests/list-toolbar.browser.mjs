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
await page.route('**/projects/*/source', route => reply(route, { provider: 'our_git' }));
await page.route('**/projects/*/releases/changes', route => reply(route, { changes: [] }));
await page.route('**/auth/session', route => reply(route, {
  user: { id: 'reader', name: 'Reader' }, csrfToken: 'fixture', canManageInstance: false,
  organizations: [{ id: 'org', name: 'System', canManageOrganization: false }], projects: [session],
}));
const cases = [
  { title: 'Releases', hash: `#releases?project=${project}`, control: 'Review imported source' },
  { title: 'Signals', hash: `#signals&project=${project}`, control: 'Service' },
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
  }
  assert.deepEqual(errors, []);
  console.log('List toolbar: Releases and Signals controls keep their full width without overlapping at 390px and 600px.');
} finally {
  await browser.close();
  await server.close();
}
