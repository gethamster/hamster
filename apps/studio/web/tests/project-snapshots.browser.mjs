import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser = await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page = await browser.newPage({viewport:{width:1280,height:1000}});
page.setDefaultTimeout(10000);
const errors=[];
page.on('pageerror',error=>errors.push(error.message));
const reply=(route,json,status=200)=>route.fulfill({status,contentType:'application/json',body:JSON.stringify(json)});
const sha=(c)=>c.repeat(64);
const current={image:`registry.example/snapshots/t/p@sha256:${sha('a')}`,baseImage:`registry.example/thread-minion@sha256:${sha('b')}`,fingerprint:'fp',sourceCommit:'995be55'.padEnd(40,'0'),readyAt:new Date(Date.now()-3*3600e3).toISOString()};
const build=(status,trigger='source',extra={})=>({status,trigger,requestedBy:null,requestedAt:new Date(Date.now()-120e3).toISOString(),fingerprint:null,sourceCommit:null,startedAt:null,finishedAt:null,logTail:null,...extra});
const log=Array.from({length:60},(_,i)=>`step ${i}: npm ci --prefer-offline ${'x'.repeat(i%7===0?240:20)}`).join('\n')+'\nerror: lockfile out of date';
const src=(id,name,provider,c,recipe)=>({repositoryId:id,fullName:name,provider,commit:c.repeat(40),recipe,recipeSha256:recipe?c.repeat(64):null});
const linked=[src('11','acme/api','github','1',true),src('7f1c2e4a-0000-4000-8000-000000000000','acme/web','our_git','2',false)];
const fixtures={
  'p-none':{records:[],rebuild:true},
  'p-ready':{records:[{runtime:'standard',current,build:build('ready','source')}],rebuild:true},
  'p-building':{records:[{runtime:'standard',current,build:build('building','manual')}],rebuild:true},
  'p-failed':{records:[{runtime:'standard',current,build:build('failed','source',{logTail:log})}],rebuild:true},
  'p-behind':{records:[{runtime:'standard',current,build:build('building','base')}],rebuild:true},
  'p-repos':{records:[{runtime:'standard',current:{...current,sources:linked},build:build('failed','source',{logTail:'error: npm ci failed',sources:[src('11','acme/api','github','3',true),linked[1]]})}],rebuild:true},
  'p-guest':{records:[{runtime:'standard',current,build:build('ready')}],rebuild:false},
  'p-busy':{records:[{runtime:'standard',current,build:build('ready')},{runtime:'docker',current:null,build:build('requested','manual')}],rebuild:true,conflict:true,runtimes:['standard','docker']},
  // A docker-only installation's first build, started for a thread image: building, not behind.
  'p-first':{records:[{runtime:'docker',current:null,build:build('building','base')}],rebuild:true,runtimes:['docker']},
  // A failed rebuild for a new thread image still shows its log.
  'p-behind-failed':{records:[{runtime:'standard',current,build:build('failed','base',{logTail:log})}],rebuild:true},
  // Studio does not know the installation's runtimes yet: the runtimes with a record.
  'p-unknown':{records:[{runtime:'docker',current,build:build('ready')}],rebuild:true,runtimes:null},
};
const names={'p-none':'None','p-ready':'Ready','p-building':'Building','p-failed':'Failed','p-behind':'Behind','p-repos':'Repositories','p-guest':'Guest','p-busy':'Busy','p-first':'First','p-behind-failed':'Behind failed','p-unknown':'Unknown'};
const gets={};const posts=[];
await page.route('**/auth/session',route=>reply(route,{
  user:{id:'user-1',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'Fixture',canManageOrganization:true}],
  projects:Object.keys(fixtures).map(id=>({id,orgId:'org-1',name:names[id]})),
}));
await page.route('**/api/v1/organizations/org-1/projects/*/snapshots**',route=>{
  const parts=new URL(route.request().url()).pathname.split('/');
  const project=parts[parts.indexOf('projects')+1];
  const fixture=fixtures[project];
  // The page reads the linked repositories with the listing; every fixture links one.
  if(route.request().method()==='GET'&&parts.at(-1)==='repositories')
    return reply(route,{repositories:[{provider:'github',repositoryId:'11',fullName:'acme/api',defaultBranch:'main',thread:null}]});
  if(route.request().method()==='GET'){gets[project]=(gets[project]||0)+1;
    return reply(route,{snapshots:fixture.records.map(r=>({projectId:project,...r})),runtimes:'runtimes' in fixture?fixture.runtimes:['standard'],permissions:{rebuild:fixture.rebuild}});}
  const input=route.request().postDataJSON();posts.push({project,...input});
  if(fixture.conflict){fixture.records=fixture.records.map(r=>r.runtime===input.runtime?{...r,build:build('building','manual')}:r);return reply(route,{error:'A snapshot build is already running for this project.'},409);}
  fixture.records=[...fixture.records.filter(r=>r.runtime!==input.runtime),{runtime:input.runtime,current:fixture.records.find(r=>r.runtime===input.runtime)?.current??null,build:build('requested','manual')}];
  return reply(route,{snapshot:{}});
});
const shot=async(name)=>{if(process.env.SNAPSHOT_SHOTS){await page.waitForTimeout(400);await page.screenshot({path:`${process.env.SNAPSHOT_SHOTS}/${name}.png`});}};
const choose=async(name)=>{await page.getByRole('combobox',{name:'Project',exact:true}).click();await page.getByRole('option',{name,exact:true}).click();};
const standard=()=>page.getByRole('region',{name:'Standard threads'});
const docker=()=>page.getByRole('region',{name:'Docker threads'});
// The log opens on its last lines, where the error is.
const atBottom=(region)=>region.evaluate(el=>el.scrollTop>0&&el.scrollTop+el.clientHeight>=el.scrollHeight-2);
const hasHorizontalScroll=()=>page.evaluate(()=>document.documentElement.scrollWidth>document.documentElement.clientWidth);
try{
  const open=()=>page.goto(`${server.resolvedUrls.local[0]}tests/project-snapshots.html`);
  await open();
  // None: empty state names the recipe and its requirements; the member can request a build.
  await standard().getByText('No snapshot',{exact:true}).waitFor();
  await page.getByText('ARG BASE',{exact:false}).waitFor();
  await page.getByText('/etc/system/sandbox.env').waitFor();
  assert.match(await standard().innerText(),/start on the plain thread image/);
  await shot('none-light');
  await page.getByRole('button',{name:'Rebuild standard snapshot'}).click();
  await standard().getByText('Requested',{exact:true}).waitFor();
  assert.deepEqual(posts.at(-1),{project:'p-none',runtime:'standard'});
  assert.equal(await page.getByRole('button',{name:'Rebuild standard snapshot'}).isDisabled(),true);
  await page.getByText('Rebuild requested for standard threads.').waitFor();
  // Ready: details, no polling.
  await choose('Ready');
  await standard().getByText('Ready',{exact:true}).waitFor();
  const ready=await standard().innerText();
  assert.match(ready,/already downloaded/);assert.match(ready,/main @ 995be55/);assert.match(ready,/sha256:aaaaaaaaaaaa/);assert.match(ready,/sha256:bbbbbbbbbbbb/);assert.match(ready,/3 hours ago/);assert.match(ready,/Recipe or its files changed/);
  assert.doesNotMatch(ready,/current_|baseImage/);
  assert.equal(await page.getByRole('button',{name:'Rebuild standard snapshot'}).isEnabled(),true);
  await shot('ready-light');
  // Failed: last good snapshot, scrollable log inside the block, no page-level horizontal scroll.
  await choose('Failed');
  await standard().getByText('Failed',{exact:true}).waitFor();
  await standard().getByText('Threads use the last good snapshot. Fix the recipe on main, or rebuild to try again.').waitFor();
  const logBlock=page.getByRole('region',{name:'Build log, last lines'});
  assert.match(await logBlock.innerText(),/lockfile out of date/);
  assert.equal(await logBlock.evaluate(el=>el.scrollHeight>el.clientHeight&&getComputedStyle(el).overflowY==='auto'),true);
  assert.equal(await logBlock.evaluate(el=>el.tabIndex),0);
  assert.equal(await atBottom(logBlock),true,'the log is scrolled to its last lines');
  assert.equal(await hasHorizontalScroll(),false);
  await shot('failed-light');
  // Behind: the plain thread image is in use, and say why.
  await choose('Behind');
  await standard().getByText('Behind',{exact:true}).waitFor();
  await standard().getByText(/start on the plain thread image/).waitFor();
  await shot('behind-light');
  // Behind with a failed build: its log is shown, scrolled to the end.
  await choose('Behind failed');
  await standard().getByText('Behind',{exact:true}).waitFor();
  await standard().getByText(/could not be rebuilt for the new thread image/).waitFor();
  const behindLog=standard().getByRole('region',{name:'Build log, last lines'});
  assert.match(await behindLog.innerText(),/lockfile out of date/);
  assert.equal(await atBottom(behindLog),true);
  await shot('behind-failed-light');
  // A docker-only installation: only its runtime, and a first build is building, not behind.
  await choose('First');
  await docker().getByText('Building',{exact:true}).waitFor();
  assert.equal(await standard().count(),0,'no section for a runtime the installation does not have');
  assert.match(await docker().innerText(),/Where threads run on this installation/);
  assert.match(await docker().innerText(),/until the first snapshot is ready/);
  assert.doesNotMatch(await docker().innerText(),/Behind|new thread image was released/);
  await shot('first-build-docker-light');
  // Runtimes not known yet: the records that exist.
  await choose('Unknown');
  await docker().getByText('Ready',{exact:true}).waitFor();
  assert.equal(await standard().count(),0);
  // Repositories: each linked repository's commit and recipe, the snapshot in use and the failed build.
  await choose('Repositories');
  const repos=page.getByRole('list',{name:'Repositories'});
  await repos.waitFor();
  const api=await repos.getByRole('listitem',{name:'acme/api'}).innerText();
  assert.match(api,/GitHub/);assert.match(api,/In use now\s*1111111 · recipe/);assert.match(api,/Failed build\s*3333333 · recipe/);
  const web=await repos.getByRole('listitem',{name:'acme/web'}).innerText();
  assert.match(web,/Our Git/);assert.match(web,/2222222 · no recipe, skipped/);assert.doesNotMatch(web,/Failed build/);
  assert.doesNotMatch(await standard().innerText(),/main @/);
  assert.equal(await hasHorizontalScroll(),false);
  await shot('repositories-light');
  // Permission: no Rebuild without approve.
  await choose('Guest');
  await standard().getByText('Ready',{exact:true}).waitFor();
  assert.equal(await page.getByRole('button',{name:/Rebuild/}).count(),0);
  // 409: plain message, and the page refetches the running build.
  await choose('Busy');
  await standard().getByText('Ready',{exact:true}).waitFor();
  await page.getByRole('region',{name:'Docker threads'}).getByText('Requested',{exact:true}).waitFor();
  assert.equal(await page.getByRole('button',{name:'Rebuild docker snapshot'}).isDisabled(),true);
  await page.getByRole('button',{name:'Rebuild standard snapshot'}).click();
  await page.getByRole('alert').getByText(/already running/).waitFor();
  await standard().getByText('Building',{exact:true}).waitFor();
  assert.equal(await page.getByRole('button',{name:'Rebuild standard snapshot'}).isDisabled(),true);
  await shot('busy-light');
  // Polling: a building snapshot refreshes until it is ready, then stops; a hidden tab does not poll.
  fixtures['p-building'].records[0].build=build('building','manual');
  await choose('Building');
  await standard().getByText('Building',{exact:true}).waitFor();
  assert.equal(await page.getByRole('button',{name:'Rebuild standard snapshot'}).isDisabled(),true);
  await shot('building-light');
  const before=gets['p-building'];
  fixtures['p-building'].records[0]={runtime:'standard',current,build:build('ready','manual')};
  await standard().getByText('Ready',{exact:true}).waitFor({timeout:9000});
  assert.ok(gets['p-building']>before);
  const settled=gets['p-building'];
  await page.waitForTimeout(6500);
  assert.equal(gets['p-building'],settled,'no polling once settled');
  // Dark and narrow.
  await page.evaluate(()=>document.documentElement.classList.add('dark'));
  for(const [project,label] of [['Failed','failed'],['Ready','ready'],['None','none'],['Behind','behind'],['Behind failed','behind-failed'],['Repositories','repositories']]){await choose(project);await standard().waitFor();await shot(`${label}-dark`);}
  await page.setViewportSize({width:390,height:844});
  await choose('Failed');await standard().getByText('Failed',{exact:true}).waitFor();
  assert.equal(await hasHorizontalScroll(),false);
  await shot('failed-narrow');
  await choose('Repositories');await page.getByRole('list',{name:'Repositories'}).waitFor();
  assert.equal(await hasHorizontalScroll(),false);
  await shot('repositories-narrow');
  assert.deepEqual(errors,[]);
  console.log('Sandbox snapshot states, reported runtimes, rebuild permission, conflict handling, polling, repositories and log layout passed.');
}finally{await browser.close();await server.close();}
