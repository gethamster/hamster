import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { toastWith } from './toasts.mjs';
import { checkSettingsAlignment } from './settings-alignment.mjs';

const server=await createServer({root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser=await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page=await browser.newPage({viewport:{width:1280,height:1000}});
const reply=(route,value,status=200)=>route.fulfill({status,contentType:'application/json',body:JSON.stringify(value)});
const errors=[];
page.on('pageerror',error=>errors.push(error.message));
let selections=[];
const ourGitRepositories=[
  {repositoryId:'our-1',fullName:'example/first',baseBranch:'main'},
  {repositoryId:'our-2',fullName:'example/second',baseBranch:'release/2026'},
];
let ourGitSelection=[];
let sourceExports=[];
let creationAvailable=false;
const remoteWrites=[];
// Milliseconds each settings read takes; a live GitHub listing asks GitHub for every installation's repositories.
let readDelay=0;
const slow=()=>new Promise(resolve=>setTimeout(resolve,readDelay));
let failOurGitSelection=false;
let failSourceRead=false;
let failForceSync=false;
const forceSyncCalls=[];
const branchCalls=[];
const repository={installationId:1,id:2,fullName:'example/repo',defaultBranch:'main'};
let githubRepositories=[repository];
await page.route('**/auth/session',route=>reply(route,{user:{id:'user-1',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'Fixture',canManageOrganization:true}],projects:[{id:'project-1',orgId:'org-1',name:'First project'}]}));
await page.route('**/api/v1/admin/organizations/org-1/{,projects/*/}github',async route=>{
  await slow();
  return reply(route,{configured:true,appSlug:'fixture-app',installUrl:null,installations:[{id:1,account:'example',accountType:'Organization'}],repositories:githubRepositories,projects:[{id:'project-1',name:'First project'}],projectRepositories:selections});
});
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/source',async route=>{
  await slow();
  if(failSourceRead)return reply(route,{error:'Could not load the project source.'},400);
  const provider=ourGitSelection.length?'our_git':'github';
  const repositories=provider==='our_git'
    ?ourGitRepositories.filter(r=>ourGitSelection.includes(r.repositoryId)).map(r=>({...r,defaultBranch:r.baseBranch,cloneUrl:`https://git.example.test/${r.fullName}.git`}))
    :selections.map(r=>({repositoryId:String(r.id),fullName:r.fullName,defaultBranch:r.baseBranch}));
  return reply(route,{provider,ourGitAvailable:true,ourGitCreationAvailable:creationAvailable,ourGitRepositories,repositories,exportAvailable:true,exports:sourceExports});
});
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/source/our-git/repositories/*/export',route=>{
  remoteWrites.push({method:route.request().method(),body:route.request().postDataJSON()});
  const input=route.request().postDataJSON();
  sourceExports=route.request().method()==='DELETE'?[]:[{repositoryId:'our-1',kind:input.kind,remote:input.remote,state:'current',pushedSha:'a'.repeat(40),detail:null,updatedAt:'2026-11-26T12:00:00Z'}];
  return reply(route,{});
});
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/source/our-git/repositories/*/export/force-sync',route=>{
  forceSyncCalls.push({method:route.request().method(),url:route.request().url()});
  if(failForceSync)return reply(route,{error:'The remote branch is protected and rejected the force-sync. Allow this access token to force-push to the branch on the remote host, then try again.'},400);
  sourceExports=sourceExports.map(item=>item.repositoryId==='our-1'?{...item,state:'current',detail:null,pushedSha:'b'.repeat(40),updatedAt:'2026-11-26T12:05:00Z'}:item);
  return reply(route,sourceExports.find(item=>item.repositoryId==='our-1')??{});
});
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/source/our-git/selection',route=>{
  if(failOurGitSelection)return reply(route,{error:'Our Git could not save that selection.'},400);
  ourGitSelection=route.request().postDataJSON().repositoryIds;
  return reply(route,{provider:'our_git',repositoryIds:ourGitSelection});
});
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/repositories/*/*/branches',route=>{
  branchCalls.push(route.request().url());
  return reply(route,{branches:['main','develop','release/preview'],defaultBranch:'main',empty:false});
});
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/repositories',route=>{
  const body=route.request().postDataJSON();
  if(body.repositories.some(r=>r.baseBranch==='missing'))return reply(route,{error:'Branch `missing` does not exist on `example/repo`.'},400);
  selections=body.repositories.map(r=>({...repository,projectId:'project-1',baseBranch:r.baseBranch}));
  return reply(route,{projectId:'project-1',repositories:selections.map(r=>r.fullName)});
});
const captureDirectory=process.env.PROJECT_SETTINGS_SCREENSHOTS;
async function capture(name){
  if(!captureDirectory)return;
  await mkdir(captureDirectory,{recursive:true});
  const original=page.viewportSize();
  for(const [theme,width] of [['light',1280],['dark',1280],['light',390],['dark',390]]){
    await page.setViewportSize({width,height:1000});
    await page.evaluate(theme=>document.documentElement.classList.toggle('dark',theme==='dark'),theme);
    await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
    await page.waitForFunction(()=>!document.getAnimations().some(animation=>animation.playState==='running'&&animation.effect?.getComputedTiming().iterations!==Infinity));
    await page.screenshot({path:`${captureDirectory}/${name}-${theme}-${width}.png`,animations:'disabled'});
    assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),`${name} fits ${width}px`);
  }
  await page.setViewportSize(original);
  await page.evaluate(()=>document.documentElement.classList.remove('dark'));
}
try{
  await page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html`);
  // The project holds Built-in Git repositories, so Source opens on Built-in Git; GitHub is one tab away.
  await page.getByRole('tab',{name:/^GitHub/}).click();
  await page.getByRole('button',{name:'Select repositories',exact:true}).click();
  await page.getByRole('checkbox',{name:'example/repo',exact:true}).check();
  assert.equal(branchCalls.length,0,'opening picker and selecting a repo makes zero branch calls');
  const branch=page.getByLabel('example/repo base branch',{exact:true});
  assert.equal(await branch.inputValue(),'main');
  await branch.focus();
  const listbox=page.getByRole('listbox',{name:'example/repo base branch options',exact:true});
  await listbox.getByRole('option',{name:/main.*default/}).waitFor();
  assert.equal(branchCalls.length,1,'first focus lazily fetches branches once');
  await branch.fill('rel');
  assert.equal(await listbox.getByRole('option').count(),1,'typing filters branch options');
  await listbox.getByRole('option',{name:'release/preview',exact:true}).click();
  assert.equal(await branch.inputValue(),'release/preview');
  assert.ok(await page.getByRole('checkbox',{name:'example/repo',exact:true}).isChecked(),'selecting a branch does not toggle the repo checkbox');
  // Re-focusing uses the per-repo cache with zero extra requests.
  await branch.blur();
  await branch.focus();
  await listbox.waitFor();
  assert.equal(branchCalls.length,1,'re-focusing uses cached branches');
  await branch.press('Escape');
  readDelay=1500;
  const save=page.getByRole('button',{name:'Save',exact:true});
  await save.click();
  await save.waitFor({state:'detached'});
  assert.equal(await page.getByText('No repositories selected',{exact:true}).count(),0,'the picker closes on the saved selection, not the one before it');
  await page.getByText('example/repo: release/preview',{exact:true}).waitFor({timeout:500});
  assert.equal(await page.getByText('Repositories saved.',{exact:true}).count(),0,'the row shows the saved selection; no success line repeats it');
  readDelay=0;
  assert.equal(selections[0].baseBranch,'release/preview');
  await page.getByRole('button',{name:'Select repositories',exact:true}).click();
  assert.equal(await branch.inputValue(),'release/preview');
  await branch.fill('missing');
  await page.getByRole('button',{name:'Save',exact:true}).click();
  await page.getByRole('alert').waitFor();
  assert.equal(selections[0].baseBranch,'release/preview');
  await page.getByRole('button',{name:'Cancel',exact:true}).click();
  assert.equal(await page.getByRole('alert').count(),0);
  await page.getByText('example/repo: release/preview',{exact:true}).waitFor();
  await page.getByRole('tab',{name:/^Built-in Git/}).click();
  await page.getByRole('button',{name:'Select repositories',exact:true}).click();
  await page.getByRole('checkbox',{name:'example/first',exact:true}).check();
  await page.getByRole('checkbox',{name:'example/second',exact:true}).check();
  assert.equal(await page.getByLabel('example/first base branch',{exact:true}).inputValue(),'main');
  assert.equal(await page.getByLabel('example/second base branch',{exact:true}).inputValue(),'release/2026');
  await save.click();
  await save.waitFor({state:'detached'});
  await page.getByText('example/first: main, example/second: release/2026',{exact:true}).waitFor();
  assert.deepEqual(ourGitSelection,['our-1','our-2']);
  await page.getByRole('button',{name:'Select repositories',exact:true}).click();
  await page.getByRole('checkbox',{name:'example/first',exact:true}).uncheck();
  await save.click();
  await save.waitFor({state:'detached'});
  await page.getByText('example/second: release/2026',{exact:true}).waitFor();
  assert.deepEqual(ourGitSelection,['our-2']);
  // A failed Our Git save is said inline and keeps the picker open on the choice.
  await page.getByRole('button',{name:'Select repositories',exact:true}).click();
  await page.getByRole('checkbox',{name:'example/first',exact:true}).check();
  failOurGitSelection=true;
  await save.click();
  await page.getByRole('alert').filter({hasText:'Our Git could not save that selection.'}).waitFor();
  failOurGitSelection=false;
  assert.ok(await page.getByRole('checkbox',{name:'example/first',exact:true}).isChecked());
  assert.deepEqual(ourGitSelection,['our-2']);
  await page.getByRole('button',{name:'Cancel',exact:true}).click();
  await page.getByText('example/second: release/2026',{exact:true}).waitFor();
  // A save whose reload fails: one warning says it saved, and the row stays as it was.
  await page.getByRole('button',{name:'Select repositories',exact:true}).click();
  await page.getByRole('checkbox',{name:'example/first',exact:true}).check();
  failSourceRead=true;
  await save.click();
  await toastWith(page,'Changes saved, but the latest source settings could not be loaded. Refresh the page.').and(page.locator('[data-type="warning"]')).waitFor();
  failSourceRead=false;
  await save.waitFor({state:'detached'});
  assert.deepEqual([...ourGitSelection].sort(),['our-1','our-2']);
  await page.getByText('example/second: release/2026',{exact:true}).waitFor();
  assert.equal(await page.getByRole('alert').filter({hasText:'Could not load the project source.'}).count(),0,'a failed reload after a save says nothing inline');
  // A connected remote copies reviewed branches and later base-branch merges; its controls remain usable after the rename.
  await page.reload();
  const remotes=page.getByRole('region',{name:'Remote repositories',exact:true});
  const remoteRow=remotes.getByRole('listitem').filter({hasText:'example/first'});
  await remoteRow.getByRole('button',{name:'Connect remote',exact:true}).click();
  await remoteRow.getByRole('combobox',{name:'Git host',exact:true}).click();
  await page.getByRole('option',{name:'GitLab',exact:true}).click();
  await remoteRow.getByLabel('Repository address',{exact:true}).fill('https://gitlab.com/example/first.git');
  await remoteRow.getByLabel('Access token',{exact:true}).fill('fixture-remote-token');
  await remoteRow.getByText('The repository there must be empty, with no README.',{exact:false}).waitFor();
  await remoteRow.getByRole('button',{name:'Connect',exact:true}).click();
  await remoteRow.getByText('GitLab: https://gitlab.com/example/first.git · Mirror only',{exact:true}).waitFor();
  assert.deepEqual(remoteWrites[0],{method:'PUT',body:{kind:'gitlab',remote:'https://gitlab.com/example/first.git',token:'fixture-remote-token',syncMode:'mirror_only'}});
  // Guided diverged recovery: two-step confirmation, inline protected-branch error, then successful force-sync.
  sourceExports=[{repositoryId:'our-1',kind:'gitlab',remote:'https://gitlab.com/example/first.git',state:'diverged',pushedSha:'a'.repeat(40),detail:'The branch on the other Git host has commits that Our Git does not have. Force-sync from Hamster in Settings to overwrite the remote branch, or remove those commits on the remote host.',updatedAt:'2026-11-26T12:01:00Z'}];
  await page.reload();
  await remoteRow.getByRole('button',{name:'Force-sync from Hamster',exact:true}).waitFor();
  await capture('source-diverged');
  await remoteRow.getByRole('button',{name:'Force-sync from Hamster',exact:true}).click();
  const forcePanel=remoteRow.getByRole('region',{name:'Force-sync example/first',exact:true});
  await forcePanel.getByText('Overwrite the base branch of example/first on GitLab',{exact:false}).waitFor();
  await forcePanel.getByRole('button',{name:'Cancel',exact:true}).click();
  assert.equal(forceSyncCalls.length,0,'canceling force-sync confirmation sends no request');
  await remoteRow.getByRole('button',{name:'Force-sync from Hamster',exact:true}).click();
  failForceSync=true;
  await forcePanel.getByRole('button',{name:'Force-sync from Hamster',exact:true}).click();
  await remoteRow.getByRole('alert').filter({hasText:'The remote branch is protected and rejected the force-sync.'}).waitFor();
  failForceSync=false;
  await forcePanel.getByRole('button',{name:'Force-sync from Hamster',exact:true}).click();
  await remoteRow.getByText('Up to date (bbbbbbb)',{exact:true}).waitFor();
  await remoteRow.getByText('Remote branch synced from Hamster.',{exact:true}).waitFor();
  assert.equal(forceSyncCalls.length,2);
  await remoteRow.getByRole('button',{name:'Disconnect',exact:true}).click();
  const disconnect=remoteRow.getByRole('region',{name:'Disconnect remote',exact:true});
  await disconnect.getByText('The repository there stays as it is.',{exact:false}).waitFor();
  await disconnect.getByRole('button',{name:'Disconnect remote',exact:true}).click();
  await remoteRow.getByRole('button',{name:'Connect remote',exact:true}).waitFor();
  assert.equal(remoteWrites.at(-1).method,'DELETE');
  creationAvailable=true;
  await page.reload();
  const repositories=page.getByRole('region',{name:'Repositories',exact:true});
  for(const name of ['Select repositories','Create repository','Import repository'])await repositories.getByRole('button',{name,exact:true}).waitFor();
  // Both providers show side by side; the one in use says so, and the selected tab is the view on screen.
  const providers=page.getByRole('tablist',{name:'Source provider',exact:true});
  assert.equal(await providers.getByRole('tab').count(),2);
  assert.equal(await providers.getByRole('tab',{name:/^Built-in Git.*In use/,selected:true}).count(),1);
  await checkSettingsAlignment(page,'Clone address');
  await capture('source-selected');
  await repositories.getByRole('button',{name:'Select repositories',exact:true}).click();
  await repositories.getByLabel('example/first base branch',{exact:true}).waitFor();
  await capture('source-selection');
  await repositories.getByRole('button',{name:'Cancel',exact:true}).click();
  for(const [action,submit,state] of [['Create repository','Create and use repository','create'],['Import repository','Import','import']]){
    await repositories.getByRole('button',{name:action,exact:true}).click();
    await repositories.getByLabel('Repository name',{exact:true}).waitFor();
    await repositories.getByRole('button',{name:submit,exact:true}).waitFor();
    assert.equal(await repositories.getByRole('button',{name:'Cancel',exact:true}).count(),1,'one Cancel closes the repository form');
    await capture(`source-${state}`);
    await repositories.getByRole('button',{name:'Cancel',exact:true}).click();
  }
  ourGitSelection=[];
  selections=[];
  await page.reload();
  await repositories.getByText('No repositories selected',{exact:true}).waitFor();
  await capture('source-empty');
  // More than eight repositories, from two accounts: the search narrows them without saving, and choosing from the other account says what it replaces.
  githubRepositories=[repository,...Array.from({length:9},(_,i)=>({installationId:2,id:10+i,fullName:`northwind/customer-onboarding-and-billing-platform-${i+1}`,defaultBranch:'main'}))];
  await page.reload();
  await page.getByRole('tab',{name:/^GitHub/}).click();
  await page.getByRole('button',{name:'Select repositories',exact:true}).click();
  const filter=page.getByRole('searchbox',{name:'Filter repositories',exact:true});
  await filter.waitFor();
  await page.getByRole('checkbox',{name:'example/repo',exact:true}).check();
  await page.getByRole('checkbox',{name:/platform-3$/}).check();
  await page.getByRole('status').filter({hasText:'replaces example/repo.'}).waitFor();
  await filter.fill('platform-3');
  await filter.press('Enter');
  await capture('source-search');
  assert.equal(await page.getByRole('checkbox').count(),1,'the search leaves the matching repository, and Enter does not save');
  await page.getByRole('button',{name:'Clear search',exact:true}).click();
  assert.equal(await page.getByRole('checkbox').count(),10,'clearing the search brings every repository back');
  assert.equal(await filter.evaluate(input=>input===document.activeElement),true);
  await filter.fill('platform-3');
  // Safari ends the composition before the key arrives, so only keyCode 229 says the Escape was the input method's.
  await filter.evaluate(input=>{
    for(const type of ['compositionstart','compositionend'])input.dispatchEvent(new CompositionEvent(type,{bubbles:true}));
    input.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',keyCode:229,bubbles:true,cancelable:true}));
  });
  assert.equal(await filter.inputValue(),'platform-3','an Escape that cancels an input method suggestion leaves the search alone');
  await filter.press('Escape');
  assert.deepEqual(await page.evaluate(()=>window.openChanges),[],'Escape with text does not ask Settings to close');
  assert.equal(await filter.inputValue(),'','Escape empties the search');
  assert.equal(await page.getByRole('checkbox').count(),10);
  assert.equal(await page.getByRole('checkbox',{name:/platform-3$/}).isChecked(),true,'with the unsaved choice kept');
  // A save takes the picker's controls with it: the search keeps its text until the save ends.
  await filter.fill('platform-3');
  readDelay=1500;
  await page.getByRole('button',{name:'Save',exact:true}).click();
  assert.equal(await filter.isDisabled(),true);
  assert.equal(await page.getByRole('button',{name:'Clear search',exact:true}).isDisabled(),true,'the search cannot be cleared while its box is disabled');
  await filter.waitFor({state:'detached'});
  readDelay=0;
  await page.setViewportSize({width:390,height:844});
  await page.getByRole('heading',{name:'Source',exact:true}).waitFor();
  if(process.env.SOURCE_BRANCH_SCREENSHOT)await page.screenshot({path:process.env.SOURCE_BRANCH_SCREENSHOT});
  // With nothing to empty, Escape closes Settings.
  await page.getByRole('button',{name:'Select repositories',exact:true}).click();
  await filter.press('Escape');
  assert.deepEqual(await page.evaluate(()=>window.openChanges),[false],'an empty search leaves Escape to Settings');
  await page.getByRole('dialog',{name:'Settings',exact:true}).waitFor({state:'detached'});
  assert.deepEqual(errors,[]);
  console.log('GitHub base branch selection and multi-repository Our Git settings passed.');
}finally{await browser.close();await server.close();}
