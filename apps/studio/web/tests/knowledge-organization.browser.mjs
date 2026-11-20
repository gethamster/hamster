import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 920 } });
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const organizations = [{ id: 'org-1', name: 'First', canManageOrganization: true }, { id: 'org-2', name: 'Second', canManageOrganization: true }];
const projects = [
  { id: '11111111-1111-4111-8111-111111111111', orgId: 'org-1', name: 'First project' },
  { id: '22222222-2222-4222-8222-222222222222', orgId: 'org-2', name: 'Second project' },
];
const document = project => ({ id: `${project.id.slice(0, 8)}-aaaa-4aaa-8aaa-aaaaaaaaaaaa`, path: 'guidance/project.md', title: `${project.name} guidance`, type: 'guidance', standing: 'accepted', revision: project.id });
const reply = (route, value) => route.fulfill({ contentType: 'application/json', body: JSON.stringify(value) });
await page.route('**/api/**', route => reply(route, []));
await page.route('**/auth/session', route => reply(route, { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', organizations, projects }));
// The server lists only the asked organization's projects.
await page.route(url => url.pathname === '/api/v1/projects', route => reply(route, projects.filter(project => project.orgId === new URL(route.request().url()).searchParams.get('orgId'))));
await page.route('**/projects/*/knowledge/**', route => {
  const project = projects.find(item => route.request().url().includes(`/projects/${item.id}/`));
  return reply(route, { documents: [document(project)] });
});
const fixtureUrl = `${server.resolvedUrls.local[0]}tests/thread-list.html`;
const link = project => `#knowledge&project=${project.id}`;
const shows = async project => {
  await page.getByText(`${project.name} guidance`, { exact: true }).waitFor();
  assert.equal(new URLSearchParams(new URL(page.url()).hash.slice(1)).get('project'), project.id, 'the link keeps its project');
};
try {
  // A link for a project of the second organization, opened while the session's first organization would be active.
  await page.goto(`${fixtureUrl}${link(projects[1])}`);
  await shows(projects[1]);
  // A link followed inside the open app switches organization the same way.
  await page.evaluate(hash => { location.hash = hash; }, link(projects[0]));
  await shows(projects[0]);
  await page.evaluate(hash => { location.hash = hash; }, link(projects[1]));
  await shows(projects[1]);
  assert.deepEqual(errors, []);
  console.log('PASS A Knowledge link for a project in another organization opens that project.');
} finally {
  await browser.close();
  await server.close();
}
