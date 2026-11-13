import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server=await createServer({root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser=await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page=await browser.newPage({viewport:{width:1280,height:1000}});
const reply=(route,value,status=200)=>route.fulfill({status,contentType:'application/json',body:JSON.stringify(value)});
const toastWith=(page,text)=>page.locator('li[data-sonner-toast]').filter({hasText:text});
const errors=[];
page.on('pageerror',error=>errors.push(error.message));
let selections=[];
const ourGitRepositories=[
  {repositoryId:'our-1',fullName:'example/first',baseBranch:'main'},
  {repositoryId:'our-2',fullName:'example/second',baseBranch:'release/2026'},
];
let ourGitSelection=[];
// Milliseconds each settings read takes; a live GitHub listing asks GitHub for every installation's repositories.
let readDelay=0;
const slow=()=>new Promise(resolve=>setTimeout(resolve,readDelay));
let failOurGitSelection=false;
let failSourceRead=false,refuseGitHub=false;
const repository={installationId:1,id:2,fullName:'example/repo',defaultBranch:'main'};
await page.route('**/auth/session',route=>reply(route,{user:{id:'user-1',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'Fixture',canManageOrganization:true}],projects:[{id:'project-1',orgId:'org-1',name:'First project'}]}));
await page.route('**/api/v1/admin/organizations/org-1/github',async route=>{
  await slow();
  if(refuseGitHub)return reply(route,{error:'You no longer have access to this organization.'},403);
  return reply(route,{configured:true,appSlug:'fixture-app',installUrl:null,installations:[{id:1,account:'example',accountType:'Organization'}],repositories:[repository],projects:[{id:'project-1',name:'First project'}],projectRepositories:selections});
});
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/source',async route=>{
  await slow();
  if(failSourceRead)return reply(route,{error:'Could not load the project source.'},400);
  const provider=ourGitSelection.length?'our_git':'github';
  const repositories=provider==='our_git'
    ?ourGitRepositories.filter(r=>ourGitSelection.includes(r.repositoryId)).map(r=>({...r,defaultBranch:r.baseBranch}))
    :selections.map(r=>({repositoryId:String(r.id),fullName:r.fullName,defaultBranch:r.baseBranch}));
  return reply(route,{provider,ourGitAvailable:true,ourGitRepositories,repositories});
});
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/source/our-git/selection',route=>{
  if(failOurGitSelection)return reply(route,{error:'Our Git could not save that selection.'},400);
  ourGitSelection=route.request().postDataJSON().repositoryIds;
  return reply(route,{provider:'our_git',repositoryIds:ourGitSelection});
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
  assert.equal(await page.getByText('Repositories saved.',{exact:true}).count(),0,'the row shows the saved selection; no success line repeats it');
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
  await page.getByRole('combobox',{name:'Source provider settings'}).click();
  await page.getByRole('option',{name:'Our Git',exact:true}).click();
  await page.getByRole('button',{name:'Choose',exact:true}).click();
  await page.getByRole('checkbox',{name:'example/first',exact:true}).check();
  await page.getByRole('checkbox',{name:'example/second',exact:true}).check();
  assert.equal(await page.getByLabel('example/first base branch',{exact:true}).inputValue(),'main');
  assert.equal(await page.getByLabel('example/second base branch',{exact:true}).inputValue(),'release/2026');
  await save.click();
  await save.waitFor({state:'detached'});
  await page.getByText('example/first: main, example/second: release/2026',{exact:true}).waitFor();
  assert.deepEqual(ourGitSelection,['our-1','our-2']);
  await page.getByRole('button',{name:'Choose',exact:true}).click();
  await page.getByRole('checkbox',{name:'example/first',exact:true}).uncheck();
  await save.click();
  await save.waitFor({state:'detached'});
  await page.getByText('example/second: release/2026',{exact:true}).waitFor();
  assert.deepEqual(ourGitSelection,['our-2']);
  // A failed Our Git save is said inline and keeps the picker open on the choice.
  await page.getByRole('button',{name:'Choose',exact:true}).click();
  await page.getByRole('checkbox',{name:'example/first',exact:true}).check();
  failOurGitSelection=true;
  await save.click();
  await page.getByRole('alert').filter({hasText:'Our Git could not save that selection.'}).waitFor();
  failOurGitSelection=false;
  assert.ok(await page.getByRole('checkbox',{name:'example/first',exact:true}).isChecked());
  assert.deepEqual(ourGitSelection,['our-2']);
  await page.getByRole('button',{name:'Cancel',exact:true}).click();
  await page.getByText('example/second: release/2026',{exact:true}).waitFor();
  // A save that succeeded still shows when the reload after it fails; the reload's sentence is a warning toast.
  await page.getByRole('button',{name:'Choose',exact:true}).click();
  await page.getByRole('checkbox',{name:'example/first',exact:true}).check();
  failSourceRead=true;
  await save.click();
  await toastWith(page,'Could not load the project source.').and(page.locator('[data-type="warning"]')).waitFor();
  failSourceRead=false;
  await save.waitFor({state:'detached'});
  assert.deepEqual([...ourGitSelection].sort(),['our-1','our-2']);
  await page.getByText('example/first: main',{exact:false}).waitFor();
  await page.getByText('example/second: release/2026',{exact:false}).waitFor();
  assert.equal(await page.getByRole('alert').filter({hasText:'Could not load the project source.'}).count(),0,'a failed reload after a save is a toast, not an inline alert');
  await page.setViewportSize({width:390,height:844});
  await page.getByRole('heading',{name:'Source',exact:true}).waitFor();
  if(process.env.SOURCE_BRANCH_SCREENSHOT)await page.screenshot({path:process.env.SOURCE_BRANCH_SCREENSHOT});
  // The GitHub header's Refresh, refused: the server's sentence replaces the installations, in place.
  await page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html?harness=github-organization`);
  const connections=page.getByRole('region',{name:'GitHub connections',exact:true});
  await connections.getByText('example',{exact:true}).waitFor();
  refuseGitHub=true;
  await connections.getByRole('button',{name:'Refresh GitHub',exact:true}).click();
  await connections.getByRole('alert').filter({hasText:'You no longer have access to this organization.'}).waitFor();
  refuseGitHub=false;
  assert.equal(await connections.getByText('example',{exact:true}).count(),0,'a refused Refresh drops the installations');
  assert.equal(await toastWith(page,'You no longer have access to this organization.').count(),0,'a refusal stays in place, not in a toast');
  assert.deepEqual(errors,[]);
  console.log('GitHub base branch selection and multi-repository Our Git settings passed.');
}finally{await browser.close();await server.close();}
