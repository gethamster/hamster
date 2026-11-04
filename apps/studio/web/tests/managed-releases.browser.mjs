import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const artifact=Buffer.from('fixture artifact');
const digest=createHash('sha256').update(artifact).digest('hex');
const server = await createServer({ root:fileURLToPath(new URL('..',import.meta.url)), server:{host:'127.0.0.1',port:0}, plugins:[{name:'artifact-fixture',configureServer(server){server.middlewares.use((request,response,next)=>{
 if(!request.url?.endsWith(`/artifacts/${digest}`))return next();
 response.writeHead(200,{'Content-Type':'application/octet-stream','Content-Disposition':'attachment','Content-Length':artifact.length,'x-content-sha256':digest});response.end(artifact);
});}}] });
await server.listen();
const browser = await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page = await browser.newPage({viewport:{width:1280,height:1000}});
page.setDefaultTimeout(10000);
const errors=[];
page.on('pageerror', error=>errors.push(error.message));
const reply=(route,json,status=200)=>route.fulfill({status,contentType:'application/json',body:JSON.stringify(json)});
const id='a'.repeat(64), commit='b'.repeat(40);
let configuration={mode:'disabled',revision:1,recipe:'release.json',platform:'linux/amd64',requiredChecks:['test'],source:{provider:'github',repositoryId:'example/app',branch:'main'}};
const builds=[{id,state:'succeeded',source:{commit_sha:commit,tree_sha:'c'.repeat(40),branch_ref:'refs/heads/main'}}];
await page.route('**/auth/session', route=>reply(route,{
 user:{id:'user-1',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'Fixture',canManageOrganization:true}],
 projects:[{id:'project-1',orgId:'org-1',name:'First project'},{id:'project-2',orgId:'org-1',name:'Second project'},{id:'project-3',orgId:'org-1',name:'New project'}],
}));
await page.route('**/api/v1/admin/organizations/org-1/projects/*/releases**', route=>{
 const path=new URL(route.request().url()).pathname;
 if(path.includes('/project-3/')) {
  if(route.request().method()==='GET')return reply(route,{available:true,configuration:null,builds:[],source:{provider:'github',repositoryId:'43',name:'example/component',branch:'main'},publicationAvailable:true});
  const input=route.request().postDataJSON();
  assert.equal(input.expectedRevision,0);assert.equal(input.mode,'publish');
  return reply(route,{...input,revision:1,source:{provider:'github',repositoryId:'43',branch:'main'}});
 }
 if(path.includes('/project-2/'))return reply(route,{available:false,configuration:null,builds:[]});
 if(path.includes('/artifacts/'))return route.fulfill({status:200,headers:{'Content-Type':'application/octet-stream','Content-Disposition':'attachment','x-content-sha256':digest},body:artifact});
 if(path.includes('/builds/'))return reply(route,{build:builds[0],result:{outcome:{status:'succeeded',checks:[{name:'test',passed:true}],artifacts:[{name:'app.tar',size:artifact.length,sha256:digest}]}},publications:[{id:'publication',state:'failed',failure_code:'artifact_upload_failed'}]});
 if(route.request().method()==='GET')return reply(route,{available:true,configuration,builds});
 assert.equal(route.request().headers()['x-studio-csrf'],'fixture');
 const input=route.request().postDataJSON();
 if(input.expectedRevision!==configuration.revision)return reply(route,{error:'Release settings changed. Reload before saving.'},409);
 configuration={...configuration,...input,revision:configuration.revision+1};
 return reply(route,configuration);
});
try{
 await page.goto(`${server.resolvedUrls.local[0]}tests/managed-releases.html`);
 await page.getByLabel('Recipe',{exact:true}).waitFor();
 assert.equal(await page.getByRole('button',{name:'Save settings',exact:true}).isDisabled(),true);
 await page.getByRole('combobox',{name:'Managed Releases',exact:true}).click();
 await page.getByRole('option',{name:'Build only',exact:true}).click();
 await page.getByLabel('Recipe',{exact:true}).fill('ci/release.json');
 await page.getByLabel('Required checks',{exact:true}).fill('test, lint');
 await page.getByRole('button',{name:'Save settings',exact:true}).click();
 await page.getByText('Release settings saved.',{exact:true}).waitFor();
 assert.equal(await page.getByRole('button',{name:'Save settings',exact:true}).isDisabled(),true);
 assert.equal(configuration.mode,'build_only');
 assert.equal(configuration.recipe,'ci/release.json');
 assert.deepEqual(configuration.requiredChecks,['test','lint']);
 await page.getByText('Build details',{exact:true}).click();
 await page.getByText('test: Passed',{exact:true}).waitFor();
 await page.getByText('Publication failed · artifact upload failed',{exact:true}).waitFor();
 assert.equal(await page.getByText('Build passed',{exact:true}).count(),1);
 const received=page.waitForEvent('download');
 await page.getByRole('link',{name:'app.tar',exact:true}).click();
 const download=await received;
 assert.equal(download.suggestedFilename(),'app.tar');
 assert.deepEqual(await readFile(await download.path()),artifact);
 if(process.env.RELEASES_SCREENSHOT)await page.screenshot({path:process.env.RELEASES_SCREENSHOT});
 configuration.revision++;
 await page.getByLabel('Recipe',{exact:true}).fill('stale.json');
 await page.getByRole('button',{name:'Save settings',exact:true}).click();
 await page.getByRole('alert').waitFor();
 assert.equal(configuration.recipe,'ci/release.json');
 await page.getByRole('button',{name:'Refresh',exact:true}).click();
 await page.waitForFunction(()=>[...document.querySelectorAll('input')].some(input=>input.value==='ci/release.json'));
 await page.getByText('test: Passed',{exact:true}).waitFor();
 await page.setViewportSize({width:390,height:844});
 await page.getByRole('heading',{name:'Releases',exact:true}).waitFor();
 if(process.env.RELEASES_NARROW_SCREENSHOT)await page.screenshot({path:process.env.RELEASES_NARROW_SCREENSHOT});
 await page.getByRole('combobox',{name:'Project',exact:true}).click();
 await page.getByRole('option',{name:'Second project',exact:true}).click();
 await page.getByText('Managed Releases is not configured for this project.',{exact:true}).waitFor();
 assert.equal(await page.getByRole('button',{name:'Save settings',exact:true}).count(),0);
 assert.equal(await page.getByText('Build passed',{exact:true}).count(),0);
 await page.getByRole('combobox',{name:'Project',exact:true}).click();
 await page.getByRole('option',{name:'New project',exact:true}).click();
 await page.getByText('example/component · main',{exact:true}).waitFor();
 assert.equal(await page.getByRole('button',{name:'Save settings',exact:true}).isDisabled(),true);
 await page.getByRole('combobox',{name:'Managed Releases',exact:true}).click();
 await page.getByRole('option',{name:'Build and publish',exact:true}).click();
 await page.getByRole('button',{name:'Save settings',exact:true}).click();
 await page.getByText('Release settings saved.',{exact:true}).waitFor();
 if(process.env.RELEASES_INITIAL_SCREENSHOT)await page.screenshot({path:process.env.RELEASES_INITIAL_SCREENSHOT});
 assert.deepEqual(errors,[]);
 console.log('Release configuration, stale writes, separate publication status, project isolation, and narrow layout passed.');
}finally{await browser.close();await server.close();}
