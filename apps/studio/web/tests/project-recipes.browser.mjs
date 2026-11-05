import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

// The sandbox recipe entry points on the Sandbox snapshot page, against a mocked Studio:
// per-repository recipe status, Create recipe (Chief request, then the thread link),
// upload/paste with client limits, check failures with Convert, trial running/passed/failed,
// Add to repository, unavailable trials, and no actions without approve.
const server = await createServer({root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser = await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page = await browser.newPage({viewport:{width:1280,height:1000}});
page.setDefaultTimeout(20000);
const errors=[];
page.on('pageerror',error=>errors.push(error.message));
const reply=(route,json,status=200)=>route.fulfill({status,contentType:'application/json',body:JSON.stringify(json)});
const sha=(c)=>c.repeat(64);
const current={image:`registry.example/snapshots/t/p@sha256:${sha('a')}`,baseImage:`registry.example/thread-minion@sha256:${sha('b')}`,fingerprint:'fp',sourceCommit:'995be55'.padEnd(40,'0'),readyAt:new Date(Date.now()-3*3600e3).toISOString(),
  sources:[{repositoryId:'11',fullName:'acme/web',provider:'github',commit:'abc1234'.padEnd(40,'0'),recipe:true,recipeSha256:sha('c')}]};
const build=(status,extra={})=>({status,trigger:'source',requestedBy:null,requestedAt:new Date(Date.now()-120e3).toISOString(),fingerprint:null,sourceCommit:null,startedAt:null,finishedAt:null,logTail:null,...extra});
const repositories=[{provider:'github',repositoryId:'11',fullName:'acme/web',defaultBranch:'main'},{provider:'github',repositoryId:'12',fullName:'acme/api',defaultBranch:'main'}];
const fixtures={
  'p-none':{records:[],rebuild:true,trials:true},
  'p-failed':{records:[{runtime:'standard',current,build:build('failed',{logTail:'error: go.sum is missing'})}],rebuild:true,trials:true},
  'p-unavailable':{records:[],rebuild:true,trials:false},
  'p-guest':{records:[],rebuild:false,trials:true},
};
const names={'p-none':'None','p-failed':'Failed','p-unavailable':'Unavailable','p-guest':'Guest'};
const checks=[];const trialPosts=[];const messages=[];const trials={};let trialReads=0;let conversationReads=0;
const thread='7d3c1b2a-1111-4222-8333-944455556666';
await page.route('**/auth/session',route=>reply(route,{
  user:{id:'user-1',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'Fixture',canManageOrganization:true}],
  projects:Object.keys(fixtures).map(id=>({id,orgId:'org-1',name:names[id]})),
}));
await page.route('**/api/v1/organizations/org-1/projects/*/snapshots**',route=>{
  const url=new URL(route.request().url());const parts=url.pathname.split('/');
  const project=parts[parts.indexOf('projects')+1];const fixture=fixtures[project];
  const rest=parts.slice(parts.indexOf('snapshots')+1).join('/');
  const method=route.request().method();
  if(method==='GET'&&rest==='')return reply(route,{snapshots:fixture.records.map(r=>({projectId:project,...r})),permissions:{rebuild:fixture.rebuild}});
  if(method==='GET'&&rest==='repositories')return reply(route,{repositories});
  if(method==='POST'&&rest==='recipe-check'){
    const {recipe}=route.request().postDataJSON();checks.push(recipe);
    if(recipe.includes('COPY . .'))return reply(route,{report:{ok:false,productionLike:true,treeChecked:false,copied:[],ecosystems:[],findings:[
      {severity:'error',code:'missing-arg-base',line:1,message:'Start the recipe with `ARG BASE`.'},
      {severity:'error',code:'copies-whole-tree',line:3,message:'Do not copy the whole repository (`COPY . …`).'},
      {severity:'warning',code:'no-verify',message:'Add /etc/system/sandbox.verify.'}]}});
    return reply(route,{report:{ok:true,productionLike:false,treeChecked:false,copied:['go.mod','go.sum'],ecosystems:['go'],findings:[]}});
  }
  if(method==='POST'&&rest==='trials'){
    if(!fixture.trials)return reply(route,{error:'Not found'},404);
    const input=route.request().postDataJSON();trialPosts.push({project,...input});
    const id=`trial-${trialPosts.length}`;
    trials[id]={id,status:'requested',runtime:input.runtime,repositoryId:input.repositoryId,recipeSource:'upload',logTail:null,fail:input.recipe.includes('FAIL'),reads:0};
    return reply(route,{trial:trials[id]},202);
  }
  if(method==='GET'&&rest.startsWith('trials/')){
    trialReads++;const trial=trials[rest.split('/')[1]];trial.reads++;
    if(trial.reads===1)Object.assign(trial,{status:'building',logTail:'#5 RUN go mod download'});
    else Object.assign(trial,trial.fail?{status:'failed',logTail:'#5 RUN go mod download\ngo: FAIL: missing go.sum entry'}:{status:'passed',logTail:'#7 sandbox.verify\nok example.com/hello-go'});
    return reply(route,{trial});
  }
  return reply(route,{error:'unexpected'},500);
});
await page.route('**/api/v1/conversations**',route=>{
  const path=new URL(route.request().url()).pathname;const method=route.request().method();
  if(method==='POST'&&path==='/api/v1/conversations')return reply(route,{id:`conv-${messages.length+1}`,scope:'personal'});
  if(method==='POST'&&path.endsWith('/messages')){messages.push({conversation:path.split('/')[4],...route.request().postDataJSON()});return reply(route,{accepted:true});}
  if(method==='GET'){conversationReads++;return reply(route,{id:path.split('/')[4],events:conversationReads>1?[{type:'tool_result',output:JSON.stringify({threadId:thread,state:'running'})}]:[]});}
  return reply(route,{error:'unexpected'},500);
});
const shot=async(name)=>{if(process.env.SNAPSHOT_SHOTS){await page.waitForTimeout(400);await page.screenshot({path:`${process.env.SNAPSHOT_SHOTS}/recipes-${name}.png`,fullPage:true});}};
const choose=async(name)=>{await page.getByRole('combobox',{name:'Project',exact:true}).click();await page.getByRole('option',{name,exact:true}).click();};
const recipes=()=>page.getByRole('region',{name:'Recipes'});
const panel=()=>page.getByRole('region',{name:'Upload or paste a Dockerfile'});
const hasHorizontalScroll=()=>page.evaluate(()=>document.documentElement.scrollWidth>document.documentElement.clientWidth);
const good='ARG BASE\nFROM ${BASE}\nCOPY go.mod go.sum /tmp/deps/\nWORKDIR /sandbox\n';
const production='FROM golang:1.22\nWORKDIR /app\nCOPY . .\nRUN go build -o /server\nCMD ["/server"]\n';
const until=async(condition)=>{for(let i=0;i<100&&!condition();i++)await page.waitForTimeout(100);assert.ok(condition());};
const paste=async(text)=>{await panel().getByRole('textbox',{name:'Dockerfile'}).fill(text);await panel().getByRole('button',{name:'Check and try it'}).click();};
try{
  await page.goto(`${server.resolvedUrls.local[0]}tests/project-snapshots.html`);
  // None: each repository without a recipe offers Create and Upload; the guide is linked.
  await recipes().getByText('acme/web').waitFor();
  assert.equal(await recipes().getByText('No recipe').count(),2);
  assert.ok((await recipes().getByRole('link',{name:/recipe guide/}).getAttribute('href')).endsWith('recipe-guide.md'));
  await shot('none');
  // Create recipe: Chief receives the fixed request; the thread link appears once delegated.
  await page.getByRole('button',{name:'Create recipe for acme/api'}).click();
  await page.getByText(/Chief is scoping a recipe for acme\/api/).waitFor();
  assert.match(messages.at(-1).text,/delegate one scope titled "Add a sandbox recipe for acme\/api"/);
  assert.match(messages.at(-1).text,/system_snapshot_trial/);
  assert.equal(await page.evaluate(()=>sessionStorage.getItem('studio:user-1:org-1:p-none:chief')),'conv-1');
  await page.getByRole('link',{name:'Open the thread'}).waitFor();
  assert.equal(await page.getByRole('link',{name:'Open the thread'}).getAttribute('href'),`#thread=${thread}`);
  await shot('create-requested');
  // Upload limits are enforced before anything is sent.
  await page.getByRole('button',{name:'Upload or paste a Dockerfile for acme/web'}).click();
  await panel().waitFor();
  await panel().getByLabel('Dockerfile file').setInputFiles({name:'Dockerfile',mimeType:'application/octet-stream',buffer:Buffer.from([0xff,0xfe,0x41])});
  await panel().getByText('The file is not UTF-8 text.').waitFor();
  await panel().getByLabel('Dockerfile file').setInputFiles({name:'Dockerfile',mimeType:'text/plain',buffer:Buffer.alloc(64*1024+1,0x23)});
  await panel().getByText(/larger than 64 KiB/).waitFor();
  await panel().getByRole('button',{name:'Check and try it'}).click();
  await panel().getByText('Paste or upload a Dockerfile.').waitFor();
  assert.equal(checks.length,0);
  await panel().getByLabel('Dockerfile file').setInputFiles({name:'Dockerfile',mimeType:'text/plain',buffer:Buffer.from(production)});
  await page.waitForFunction(text=>document.querySelector('textarea[aria-label="Dockerfile"]')?.value===text,production);
  // A production Dockerfile: plain explanation, findings, and Convert this for me.
  await panel().getByRole('button',{name:'Check and try it'}).click();
  const refusal=panel().getByRole('alert',{name:'Recipe check'});
  await refusal.getByText("This isn't a sandbox recipe yet.").waitFor();
  assert.match(await refusal.innerText(),/builds and runs your application/);
  assert.match(await refusal.innerText(),/Line 3: Do not copy the whole repository/);
  await panel().getByText('Add /etc/system/sandbox.verify.').waitFor();
  assert.equal(trialPosts.length,0,'no trial for a refused recipe');
  await shot('check-failed');
  await panel().getByRole('button',{name:'Convert this for me'}).click();
  await page.getByText(/Chief is scoping a recipe for acme\/web/).waitFor();
  assert.match(messages.at(-1).text,/It is not a sandbox recipe yet/);
  assert.ok(messages.at(-1).text.includes('```dockerfile\n'+production+'```'));
  assert.equal(await panel().count(),0);
  // A good recipe: trial running, then passed, then Add to repository.
  await page.getByRole('button',{name:'Upload or paste a Dockerfile for acme/web'}).click();
  await paste(good);
  await panel().getByText('Waiting for a builder').waitFor();
  assert.deepEqual(trialPosts.at(-1),{project:'p-none',runtime:'standard',repositoryId:'11',recipe:good});
  await shot('trial-requested');
  await panel().getByText('Building',{exact:true}).waitFor();
  await shot('trial-building');
  await panel().getByText('Passed',{exact:true}).waitFor();
  assert.match(await panel().getByRole('region',{name:'Trial log, last lines'}).innerText(),/sandbox.verify/);
  await shot('trial-passed');
  const sent=messages.length;
  await panel().getByRole('button',{name:'Add to repository'}).click();
  await until(()=>messages.length>sent);
  assert.match(messages.at(-1).text,/Commit the recipe below unchanged; it passed Studio's recipe check and trial build trial-1/);
  // A failing trial shows its log and offers Delivery's fix; the repository picker targets acme/api.
  await page.getByRole('button',{name:'Upload or paste a Dockerfile for acme/api'}).click();
  await panel().getByRole('combobox',{name:'Repository'}).waitFor();
  await paste(good+'# FAIL\n');
  await panel().getByText('Failed',{exact:true}).waitFor({timeout:20000});
  assert.equal(trialPosts.at(-1).repositoryId,'12');
  assert.match(await panel().getByRole('region',{name:'Trial log, last lines'}).innerText(),/missing go.sum entry/);
  await panel().getByRole('button',{name:'Have Delivery fix it'}).waitFor();
  await shot('trial-failed');
  // Failed snapshot: the repository with a recipe shows what it contributed and can be replaced.
  await choose('Failed');
  await recipes().getByText(/Recipe · in the current snapshot from abc1234/).waitFor();
  await page.getByRole('button',{name:'Upload or paste a Dockerfile for acme/web'}).waitFor();
  assert.equal(await page.getByRole('button',{name:'Create recipe for acme/web'}).count(),0);
  await page.getByRole('button',{name:'Create recipe for acme/api'}).waitFor();
  assert.equal(await recipes().getByRole('link',{name:/recipe guide/}).count(),0);
  await shot('failed');
  // Trials not available in this installation: a plain message after a passing check.
  await choose('Unavailable');
  await page.getByRole('button',{name:'Upload or paste a Dockerfile for acme/web'}).click();
  await paste(good);
  await panel().getByText(/Trial builds are not available in this installation yet/).waitFor();
  // Without approve: status only.
  await choose('Guest');
  await recipes().getByText('acme/web').waitFor();
  assert.equal(await recipes().getByRole('button').count(),0);
  // Dark and narrow.
  await choose('None');
  await page.evaluate(()=>document.documentElement.classList.add('dark'));
  await page.getByRole('button',{name:'Upload or paste a Dockerfile for acme/web'}).click();
  await paste(production);
  await panel().getByRole('alert',{name:'Recipe check'}).waitFor();
  await shot('check-failed-dark');
  await page.setViewportSize({width:390,height:844});
  assert.equal(await hasHorizontalScroll(),false);
  await shot('check-failed-narrow');
  assert.deepEqual(errors,[]);
  console.log('Recipe entry points: status per repository, create, upload limits, check failure and convert, trial running/passed/failed, add to repository, unavailable trials and permissions passed.');
}finally{await browser.close();await server.close();}
