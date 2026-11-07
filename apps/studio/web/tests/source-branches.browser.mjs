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
let selections=[];
// Milliseconds each settings read takes; a live GitHub listing asks GitHub for every installation's repositories.
let readDelay=0;
const slow=()=>new Promise(resolve=>setTimeout(resolve,readDelay));
const repository={installationId:1,id:2,fullName:'example/repo',defaultBranch:'main'};
await page.route('**/auth/session',route=>reply(route,{user:{id:'user-1',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'Fixture',canManageOrganization:true}],projects:[{id:'project-1',orgId:'org-1',name:'First project'}]}));
await page.route('**/api/v1/admin/organizations/org-1/github',async route=>{
  await slow();
  return reply(route,{configured:true,appSlug:'fixture-app',installUrl:null,installations:[{id:1,account:'example',accountType:'Organization'}],repositories:[repository],projects:[{id:'project-1',name:'First project'}],projectRepositories:selections});
});
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/source',async route=>{
  await slow();
  return reply(route,{provider:'github',ourGitAvailable:false,ourGitRepositories:[],repositories:selections.map(r=>({repositoryId:String(r.id),fullName:r.fullName}))});
});
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/repositories',route=>{
  const body=route.request().postDataJSON();
  if(body.repositories.some(r=>r.baseBranch==='missing'))return reply(route,{error:'That source base branch does not exist.'},400);
  selections=body.repositories.map(r=>({...repository,projectId:'project-1',baseBranch:r.baseBranch}));
  return reply(route,{projectId:'project-1',repositories:selections.map(r=>r.fullName)});
});
try{
  await page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html`);
  await page.getByRole('button',{name:'Choose',exact:true}).click();
  await page.getByRole('checkbox',{name:'example/repo',exact:true}).check();
  const branch=page.getByLabel('example/repo base branch',{exact:true});
  assert.equal(await branch.inputValue(),'main');
  await branch.fill('release/preview');
  readDelay=1500;
  const save=page.getByRole('button',{name:'Save',exact:true});
  await save.click();
  await save.waitFor({state:'detached'});
  assert.equal(await page.getByText('No repositories selected',{exact:true}).count(),0,'the picker closes on the saved selection, not the one before it');
  await page.getByText('example/repo: release/preview',{exact:true}).waitFor({timeout:500});
  await page.getByText('In use: GitHub. New threads use example/repo.',{exact:false}).waitFor({timeout:500});
  await page.getByText('Repositories saved.',{exact:true}).waitFor();
  readDelay=0;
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
  await page.setViewportSize({width:390,height:844});
  await page.getByRole('heading',{name:'Source',exact:true}).waitFor();
  if(process.env.SOURCE_BRANCH_SCREENSHOT)await page.screenshot({path:process.env.SOURCE_BRANCH_SCREENSHOT});
  assert.deepEqual(errors,[]);
  console.log('Source branch selection, saved selection shown when the picker closes, readback, invalid-branch preservation and narrow layout passed.');
}finally{await browser.close();await server.close();}
