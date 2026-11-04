import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server=await createServer({root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser=await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page=await browser.newPage({viewport:{width:1280,height:1000}});
const reply=(route,value,status=200)=>route.fulfill({status,contentType:'application/json',body:JSON.stringify(value)});
const errors=[];
page.on('pageerror',error=>errors.push(error.message));
let selections=[];let revisions=[];let sourceRefreshes=0;let unavailable=false;
const repository={installationId:1,id:2,fullName:'example/repo',defaultBranch:'main'};
await page.route('**/auth/session',route=>reply(route,{user:{id:'user-1',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'Fixture',canManageOrganization:true}],projects:[{id:'project-1',orgId:'org-1',name:'First project'}]}));
await page.route('**/api/v1/admin/organizations/org-1/github',route=>reply(route,{configured:true,appSlug:'fixture-app',installUrl:null,installations:[{id:1,account:'example',accountType:'Organization'}],repositories:[repository],projects:[{id:'project-1',name:'First project'}],projectRepositories:selections}));
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/repositories',route=>{
  const body=route.request().postDataJSON();
  if(body.repositories.some(r=>r.baseBranch==='missing'))return reply(route,{error:'That source base branch does not exist.'},400);
  selections=body.repositories.map(r=>({...repository,projectId:'project-1',baseBranch:r.baseBranch}));
  return reply(route,{projectId:'project-1',repositories:selections.map(r=>r.fullName)});
});
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/source/merged-revisions',route=>reply(route,{revisions}));
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/source/github/refresh',route=>{
  sourceRefreshes+=1;
  if(!unavailable)revisions=[{id:'merge-1',provider:'github',repositoryId:'2',branchRef:'refs/heads/release/preview',commitSha:'a'.repeat(40),treeSha:'b'.repeat(40),approvalReference:'github:6',mergedAt:'2026-11-04T05:00:39Z',observedAt:'2026-11-04T05:00:40Z'}];
  return reply(route,{revisionIds:unavailable?[]:['merge-1'],unavailableRepositories:unavailable?['2']:[]});
});
try{
  await page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html`);
  await page.getByRole('button',{name:'Choose',exact:true}).click();
  await page.getByRole('checkbox',{name:'example/repo',exact:true}).check();
  const branch=page.getByLabel('example/repo base branch',{exact:true});
  assert.equal(await branch.inputValue(),'main');
  await branch.fill('release/preview');
  await page.getByRole('button',{name:'Save',exact:true}).click();
  await page.getByText('Repositories saved.',{exact:true}).waitFor();
  assert.equal(selections[0].baseBranch,'release/preview');
  await page.getByRole('button',{name:'Choose',exact:true}).click();
  assert.equal(await branch.inputValue(),'release/preview');
  await branch.fill('missing');
  await page.getByRole('button',{name:'Save',exact:true}).click();
  await page.getByRole('alert').waitFor();
  assert.equal(selections[0].baseBranch,'release/preview');
  await page.getByRole('button',{name:'Cancel',exact:true}).click();
  assert.equal(await page.getByRole('alert').count(),0);
  await page.getByText('example/repo: release/preview',{exact:true}).waitFor();
  await page.getByRole('button',{name:'Merge history for First project',exact:true}).click();
  const history=page.getByRole('region',{name:'Recent source merges',exact:true});
  await history.getByText('No merged revisions recorded yet.',{exact:true}).waitFor();
  await history.getByRole('button',{name:'Refresh merges',exact:true}).click();
  await history.getByText('Merge history refreshed.',{exact:true}).waitFor();
  assert.equal(sourceRefreshes,1);
  assert.equal(await history.getByRole('link',{name:'Open commit',exact:true}).getAttribute('href'),'https://github.com/example/repo/commit/'+'a'.repeat(40));
  unavailable=true;
  await history.getByRole('button',{name:'Refresh merges',exact:true}).click();
  await history.getByRole('alert').waitFor();
  assert.equal(await history.getByRole('link',{name:'Open commit',exact:true}).count(),1);
  unavailable=false;
  await history.getByRole('button',{name:'Refresh merges',exact:true}).click();
  await history.getByText('Merge history refreshed.',{exact:true}).waitFor();
  await page.setViewportSize({width:390,height:844});
  await page.getByRole('heading',{name:'Source',exact:true}).waitFor();
  if(process.env.SOURCE_BRANCH_SCREENSHOT){
    await history.getByRole('link',{name:'Open commit',exact:true}).scrollIntoViewIfNeeded();
    await page.screenshot({path:process.env.SOURCE_BRANCH_SCREENSHOT});
  }
  assert.deepEqual(errors,[]);
  console.log('Source branch selection, merge history, readback, partial failure preservation and narrow layout passed.');
}finally{await browser.close();await server.close();}
