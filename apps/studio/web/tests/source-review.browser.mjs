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
const submitted = [], approvals = [], imports = [];
const imported = {repositoryId:'repo-1',baseSha:'a'.repeat(40),commitSha:'b'.repeat(40),treeSha:'c'.repeat(40),diff:'Pinned dependency change'};
const available = {id:'thread:thread-1',provider:'our_git',title:'Fix login',repositoryId:'repo-1',repository:'fixture/repo',branch:'threads/thread-1',baseBranch:'main',headSha:'d'.repeat(40),baseSha:'a'.repeat(40),threadId:'thread-1',author:'Andrew',state:'available',blockers:[],canReview:true,canApprove:false,checks:[],files:[{path:'src/login.ts',status:'modified',additions:1,deletions:1,patch:'@@ -1 +1 @@\n-old login\n+fixed login'}]};
let change = available;
await page.route('**/api/**', route => reply(route, []));
await page.route('**/auth/session', route => reply(route, {
  user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance:true,
  organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }],
  projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project' }],
}));
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/source', route => reply(route, {
  provider:'our_git',ourGitAvailable:true,ourGitRepositories:[{repositoryId:'repo-1',fullName:'fixture/repo',baseBranch:'main'}],repositories:[{repositoryId:'repo-1'}],
}));
await page.route('**/projects/project-1/releases', route => reply(route, {available:false,configuration:null,builds:[]}));
await page.route('**/releases/changes**', route => {
  const path = decodeURIComponent(new URL(route.request().url()).pathname);
  if (path.endsWith('/review')) {
    submitted.push(route.request().postDataJSON());
    assert.equal(route.request().headers()['x-studio-csrf'],'fixture');
    change={...available,id:'submission:submission-1',state:'pending',canReview:false,canApprove:true};
    return reply(route,change);
  }
  if (path.endsWith('/approve')) {
    approvals.push(route.request().postDataJSON());
    if(approvals.length===1)return reply(route,{error:'Merge response was interrupted. Retry this approval.'},503);
    change={...change,state:'merged',mergeSha:'e'.repeat(40),canApprove:false};
    return reply(route,change);
  }
  return reply(route,path.endsWith('/changes')?{changes:[change]}:change);
});
await page.route('**/source/our-git/imports/current', route => reply(route, imported));
await page.route('**/source/our-git/imports', route => {
  imports.push(route.request().postDataJSON());
  return imports.length===1?reply(route,{error:'Uncertain response; retry approval.'},503):reply(route,{revisionId:'revision-1'});
});
try {
  const base=server.resolvedUrls.local[0];
  await page.goto(`${base}tests/source-branches.html#settings/projects/project-1/source`);
  await page.getByRole('combobox',{name:'Source provider settings',exact:true}).click();
  await page.getByRole('option',{name:'Our Git',exact:true}).click();
  await page.getByText('fixture/repo: main',{exact:true}).waitFor();
  assert.equal(await page.getByRole('heading',{name:'Review and merge',exact:true}).count(),0);
  assert.equal(await page.getByRole('button',{name:'Submit for review',exact:true}).count(),0);
  assert.equal(await page.getByRole('button',{name:'Review imported revision',exact:true}).count(),0);
  await page.goto(`${base}tests/managed-releases.html#releases?project=project-1`);
  await page.getByRole('button',{name:/Fix login/}).click();
  await page.getByRole('region',{name:'Changed files',exact:true}).waitFor();
  assert.equal(submitted.length,0,'opening the discovered diff does not submit a moving branch');
  assert.equal(await page.getByLabel('Commit to review',{exact:true}).count(),0,'normal review requires no copied SHA');
  await page.getByRole('button',{name:'Prepare approval',exact:true}).click();
  const approve=page.getByRole('button',{name:'Approve and merge',exact:true});
  await approve.waitFor();
  assert.match(page.url(),/change=submission%3Asubmission-1/);
  assert.equal(submitted.length,1);
  assert.equal(submitted[0].headSha,available.headSha);
  assert.match(submitted[0].operationId,/^[0-9a-f-]{36}$/);
  await approve.click();
  await page.getByRole('alert').filter({hasText:'Merge response was interrupted'}).waitFor();
  await approve.click();
  await page.getByLabel('Change review').getByText('Merged',{exact:true}).waitFor();
  assert.equal(approvals.length,2);
  assert.deepEqual(approvals[0],approvals[1],'uncertain source approval reuses the same operation and reviewed head');
  assert.equal(approvals[0].headSha,available.headSha);
  assert.equal(approvals[0].baseSha,available.baseSha);
  await page.getByRole('button',{name:'Close review',exact:true}).click();
  await page.getByRole('button',{name:'Review imported source',exact:true}).click();
  await page.getByRole('button',{name:'Review imported revision',exact:true}).click();
  await page.getByText('Pinned dependency change',{exact:true}).waitFor();
  const approveImport=page.getByRole('button',{name:'Approve imported revision',exact:true});
  await approveImport.click();
  await page.getByRole('alert').filter({hasText:'Uncertain response'}).waitFor();
  await approveImport.click();
  await page.getByText('Imported revision approved: '+imported.commitSha,{exact:true}).waitFor();
  assert.deepEqual(imports[0],imports[1],'uncertain import approval retains the reviewed tuple');
  assert.deepEqual({...imports[0],operationId:undefined},{operationId:undefined,repositoryId:imported.repositoryId,baseSha:imported.baseSha,commitSha:imported.commitSha,treeSha:imported.treeSha});
  assert.deepEqual(errors,[]);
  console.log('Source settings exclude review; discovered source changes freeze exact revisions and source/import retries preserve approval identity.');
} catch (error) { console.error('PAGE ERRORS',errors); console.error((await page.locator('body').innerText()).slice(0,6000)); throw error; } finally { await browser.close(); await server.close(); }
