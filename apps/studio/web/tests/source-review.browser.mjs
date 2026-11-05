import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, value, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(value) });
const submitted = [];
await page.route('**/api/**', route => reply(route, []));
await page.route('**/auth/session', route => reply(route, {
  user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture',
  organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }],
  projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project' }],
}));
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/source', route => reply(route, {
  provider: 'our_git', ourGitAvailable: true, ourGitRepositories: [], repositories: [],
}));
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/source/our-git/submissions', route => {
  if (route.request().method() === 'POST') { submitted.push(route.request().postDataJSON()); return reply(route, {}, 201); }
  return reply(route, { submissions: [], threads: [{ id: 'thread-1', title: 'Fix login' }] });
});
try {
  await page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html#settings/projects/project-1/source`);
  await page.getByRole('combobox', { name: 'Source provider settings', exact: true }).click();
  await page.getByRole('option', { name: 'Our Git', exact: true }).click();
  const submit = page.getByRole('button', { name: 'Submit for review', exact: true });
  await submit.waitFor();
  assert.equal(await submit.isDisabled(), true, 'review needs a delivery thread');
  await page.getByRole('combobox', { name: 'Delivery thread', exact: true }).click();
  await page.getByRole('option', { name: 'Fix login', exact: true }).click();
  await page.getByLabel('Commit to review', { exact: true }).fill('0123456789abcdef0123456789abcdef01234567');
  const request = page.waitForRequest(value => value.method() === 'POST' && value.url().endsWith('/our-git/submissions'));
  await submit.click();
  await request;
  assert.deepEqual(submitted.map(({ threadId, headSha }) => ({ threadId, headSha })), [{ threadId: 'thread-1', headSha: '0123456789abcdef0123456789abcdef01234567' }]);
  assert.deepEqual(errors, []);
  console.log('Our Git review submits when Submit for review is clicked.');
} finally {
  await browser.close();
  await server.close();
}
