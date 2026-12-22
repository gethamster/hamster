import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { toastWith } from './toasts.mjs';

const server = await createServer({cacheDir:process.env.VITE_CACHE_DIR,root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser = await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page = await browser.newPage({viewport:{width:1280,height:1000},permissions:['clipboard-read','clipboard-write']});
page.setDefaultTimeout(10000);
const errors=[];
page.on('pageerror',error=>errors.push(error.message));
const reply=(route,json,status=200)=>route.fulfill({status,contentType:'application/json',body:JSON.stringify(json)});
const environments={'project-1':{name:'retained',revision:1},'project-2':{name:'retained',revision:1}};
const previewLinks={'project-1':{enabled:false,offered:false,sizePage:'https://account.example.test/tenants/t-1/settings'},'project-2':{enabled:false,offered:false}};
let previewFailure=false,previewHold=null;
const previewWrites=[];
const records={'project-1':[],'project-2':[
  {id:'origin-2',name:'API_ORIGIN',environment:'',kind:'variable',value:'https://second.example.test',consumers:['build'],revision:1},
  {id:'secret-1',name:'DEPLOY_KEY',environment:'',kind:'secret',consumers:['deployment'],revision:1},
  {id:'secret-2',name:'SERVICE_TOKEN',environment:'',kind:'secret',consumers:['build'],revision:1},
]};
let secretsAvailable=false;
const secretWrites=[];
await page.route('**/auth/session',route=>reply(route,{
  user:{id:'user-1',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'Fixture',canManageOrganization:true}],
  projects:[{id:'project-1',orgId:'org-1',name:'First project'},{id:'project-2',orgId:'org-1',name:'Second project',telemetryConfigured:true,canManageAccess:true}],
}));
await page.route('**/api/v1/admin/organizations/org-1/projects/*/variables**',route=>{
  const url=new URL(route.request().url());
  const parts=url.pathname.split('/');
  const project=parts[parts.indexOf('projects')+1];
  const list=records[project];
  if(route.request().method()==='GET')return reply(route,{projectId:project,variables:list,buildSecretsAvailable:secretsAvailable,deliveryEnvironment:environments[project],previewLinks:previewLinks[project]});
  assert.notEqual(route.request().method(),'PUT','the stored environment selection is preserved without writes');
  if(route.request().method()==='DELETE'){
    const index=list.findIndex(record=>record.id===parts.at(-1));
    if(index<0 || list[index].revision!==Number(url.searchParams.get('revision')))return reply(route,{error:'Reload the changed variable.'},409);
    list.splice(index,1);
    return route.fulfill({status:204});
  }
  const input=route.request().postDataJSON();
  const prior=list.find(record=>record.name===input.name && record.environment===input.environment);
  if(prior && prior.revision!==input.expectedRevision)return reply(route,{error:'Reload the changed variable.'},409);
  const saved={id:prior?.id || `variable-${list.length+1}`,kind:'variable',...input,revision:(prior?.revision || 0)+1};
  if(prior)list.splice(list.indexOf(prior),1,saved);else list.push(saved);
  return reply(route,saved);
});
await page.route('**/api/v1/admin/organizations/org-1/projects/*/delivery-settings',async route=>{
  const project=new URL(route.request().url()).pathname.split('/').at(-2);
  const settings=()=>({projectId:project,docker:'automatic',size:'standard',largestSize:'standard',sizes:[{value:'standard',label:'Standard',shape:'4 vCPU, 8 GiB'}],chooseSize:false,
    dockerModes:[{value:'automatic',label:'Automatic',description:'Docker runs when the project needs it.'}],billed:false,applies:'Changes apply to new threads.',previewLinks:previewLinks[project]});
  if(route.request().method()==='GET')return reply(route,settings());
  const input=route.request().postDataJSON();
  previewWrites.push(input);
  await previewHold;
  if(previewFailure)return reply(route,{error:'Preview links could not be saved. Try again.'},422);
  previewLinks[project]={...previewLinks[project],enabled:input.previewLinks};
  return reply(route,settings());
});
await page.route('**/api/v1/admin/organizations/org-1/projects/*/secrets**',route=>{
  assert.equal(secretsAvailable,true,'secret actions require an available store');
  const url=new URL(route.request().url());
  const parts=url.pathname.split('/');
  const project=parts[parts.indexOf('projects')+1];
  const list=records[project];
  if(route.request().method()==='DELETE'){
    const prior=list.find(record=>record.id===parts.at(-1));
    assert.equal(Number(url.searchParams.get('revision')),prior.revision);
    records[project]=list.filter(record=>record.id!==prior.id);
    return route.fulfill({status:204});
  }
  const input=route.request().postDataJSON();
  secretWrites.push(input);
  const prior=list.find(record=>record.name===input.name && record.environment===input.environment);
  assert.equal(input.expectedRevision,prior.revision);
  // The secret API returns metadata only, including after replacement.
  const saved={id:prior.id,name:input.name,environment:input.environment,kind:'secret',consumers:input.consumers,revision:prior.revision+1};
  records[project]=list.map(record=>record.id===prior.id?saved:record);
  return reply(route,saved);
});
await page.route('**/api/v1/organizations/org-1/projects/project-1/dependency-preparations**',route=>{
  return reply(route,{available:true,permissions:{retry:true},preparations:[{repositoryId:'repo-1',workspace:'.',ecosystem:'npm',platform:'linux/amd64',buildId:'build-1',status:{logTail:'Installed dependencies',result:{outcome:{status:'succeeded'}}}}]});
});
let telemetryCreated=false;
await page.route('**/api/v1/organizations/org-1/projects/project-2/telemetry**',route=>{
  if(route.request().method()==='GET')return telemetryCreated?reply(route,{error:'You no longer have access to this project.'},403):reply(route,{items:[{id:'credential-1',name:'web',scope:'product',environment:'development'}],endpoint:'https://otel.example.test',grpc_endpoint:'https://otel-grpc.example.test'});
  if(new URL(route.request().url()).pathname.endsWith('/revoke'))return reply(route,{error:'This credential changed. Reload the page.'},409);
  if(route.request().postDataJSON().name==='api')return reply(route,{error:'Choose another application name.'},422);
  telemetryCreated=true;
  return reply(route,{token:'otel-token-1'});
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
    await page.screenshot({path:`${captureDirectory}/${name}-${theme}-${width}.png`,animations:'disabled'});
    assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),`${name} fits ${width}px`);
    const toggle=page.getByRole('switch',{name:'Send a preview link',exact:true});
    if(await toggle.count()){
      const control=await toggle.boundingBox();
      const label=await page.locator('label[for^="preview-links-control-"]').boundingBox();
      assert.ok(control.x>label.x+label.width,'preview switch stays right of its label');
    }
  }
  await page.setViewportSize(original);
  await page.evaluate(()=>document.documentElement.classList.remove('dark'));
}
try{
  const open=()=>page.goto(`${server.resolvedUrls.local[0]}tests/project-variables.html`);
  await open();
  await page.getByText('No variables or secrets configured').waitFor();
  await capture('variables-empty');
  assert.equal(await page.getByRole('heading',{name:'Thread environments',exact:true}).count(),0);
  assert.equal(await page.getByLabel('Variable environment',{exact:true}).count(),0);
  assert.equal(await page.getByRole('button',{name:'Save environment',exact:true}).count(),0);
  // Preview links are on Settings > Delivery, and only where the installation offers them.
  const previewSwitch=page.getByRole('switch',{name:'Send a preview link',exact:true});
  const openDelivery=async()=>{
    await page.getByRole('button',{name:'Delivery',exact:true}).click();
    await page.getByRole('heading',{name:'Delivery sandboxes',exact:true}).waitFor();
  };
  await openDelivery();
  assert.equal(await previewSwitch.count(),0,'no preview setting where previews are not offered');
  previewLinks['project-1']={enabled:false,offered:true};
  await open();
  await openDelivery();
  await previewSwitch.waitFor();
  let releasePreview;
  previewHold=new Promise(resolve=>{releasePreview=resolve;});
  const previewRequested=page.waitForRequest(request=>request.method()==='PUT' && request.url().endsWith('/delivery-settings'));
  await previewSwitch.click();
  await previewRequested;
  assert.equal(await previewSwitch.isDisabled(),true,'pending autosave disables the switch');
  await capture('delivery-preview-pending');
  releasePreview();previewHold=null;
  await page.getByText('Preview link setting saved.',{exact:true}).waitFor();
  assert.equal(await previewSwitch.isChecked(),true);
  assert.deepEqual(previewWrites.at(-1),{previewLinks:true});
  previewFailure=true;
  await previewSwitch.click();
  await toastWith(page,'Preview links could not be saved. Try again.').waitFor();
  assert.equal(await previewSwitch.isChecked(),true,'rejected autosave keeps the saved state');
  assert.equal(await page.getByRole('alert').count(),0,'preview action refusals retain existing toast feedback');
  await capture('delivery-preview-rejected');
  previewFailure=false;
  await previewSwitch.click();
  await page.getByText('Preview link setting saved.',{exact:true}).waitFor();
  assert.equal(await previewSwitch.isChecked(),false);
  assert.equal(environments['project-1'].name,'retained');
  await page.getByRole('button',{name:'Variables and secrets',exact:true}).click();
  await page.getByRole('button',{name:'Add variable',exact:true}).click();
  await page.getByLabel('Name',{exact:true}).fill('API_ORIGIN');
  await page.getByLabel('Environment',{exact:true}).fill('production');
  await page.getByLabel('Value',{exact:true}).fill('https://first.example.test');
  await capture('variables-form');
  await page.getByRole('checkbox',{name:'Build',exact:true}).check();
  await page.getByRole('checkbox',{name:'Delivery',exact:true}).check();
  await page.getByText('Delivery values apply when a new thread environment starts.',{exact:true}).waitFor();
  await page.getByRole('checkbox',{name:'Delivery',exact:true}).uncheck();
  await page.getByRole('button',{name:'Save variable',exact:true}).click();
  await page.getByText('production · Build',{exact:true}).waitFor();
  await capture('variables-populated');
  assert.equal(await page.getByText('Variable saved.',{exact:true}).count(),0,'the saved row is the confirmation');
  assert.equal(records['project-1'][0].environment,'production');
  assert.deepEqual(records['project-1'][0].consumers,['build']);
  await page.getByRole('button',{name:'Edit',exact:true}).click();
  assert.equal(await page.getByLabel('Name',{exact:true}).isDisabled(),true);
  await page.getByLabel('Value',{exact:true}).fill('https://second.example.test');
  records['project-1'][0].revision++;
  await page.getByRole('button',{name:'Save variable',exact:true}).click();
  await page.getByRole('alert').waitFor();
  assert.equal(records['project-1'][0].value,'https://first.example.test');
  await open();
  await page.getByText('API_ORIGIN',{exact:true}).waitFor();
  await page.getByRole('button',{name:'Delete',exact:true}).click();
  const confirm=page.getByRole('region',{name:'Delete API_ORIGIN',exact:true});
  await confirm.getByText('Delete API_ORIGIN? You cannot undo this.',{exact:true}).waitFor();
  assert.equal(await confirm.getByRole('button',{name:'Cancel',exact:true}).evaluate(element=>element===document.activeElement),true);
  assert.equal(records['project-1'].length,1);
  await confirm.getByRole('button',{name:'Delete',exact:true}).click();
  await page.getByText('No variables or secrets configured').waitFor();
  assert.equal(await page.getByText('API_ORIGIN',{exact:true}).count(),0);
  assert.equal(await page.getByText('Variable deleted.',{exact:true}).count(),0,'the row leaving the list is the confirmation');
  assert.equal(records['project-1'].length,0);
  await page.getByRole('region',{name:'Project',exact:true}).getByRole('combobox',{name:'Project',exact:true}).click();
  await page.getByRole('option',{name:'Second project',exact:true}).click();
  await page.getByText('DEPLOY_KEY',{exact:true}).waitFor();
  const secretRow=page.getByRole('listitem').filter({has:page.getByText('DEPLOY_KEY',{exact:true})});
  const variableRow=page.getByRole('listitem').filter({has:page.getByText('API_ORIGIN',{exact:true})});
  await variableRow.getByText('https://second.example.test',{exact:true}).waitFor();
  assert.equal(await variableRow.getByRole('button',{name:'Edit',exact:true}).isEnabled(),true);
  const storeNotice=page.getByText('Secret store unavailable',{exact:true});
  await storeNotice.waitFor();
  assert.equal(await storeNotice.count(),1,'one store notice covers every secret');
  assert.equal(await page.getByText(/Secret values are never shown/).count(),0);
  assert.equal(await secretRow.getByRole('button',{name:'Replace',exact:true}).getAttribute('aria-describedby'),await storeNotice.evaluate(element=>element.closest('[id]').id));
  for(const name of ['Replace','Delete'])assert.equal(await secretRow.getByRole('button',{name,exact:true}).isDisabled(),true);
  assert.equal(await page.getByRole('button',{name:'Add secret',exact:true}).count(),0);
  assert.equal(await secretRow.locator('input,textarea,code').count(),0,'saved secret values are not rendered');
  assert.equal(secretWrites.length,0);
  await capture('variables-secret-store-unavailable');
  secretsAvailable=true;
  // Settings shows a page it read in the last 30 seconds without reading it again; a fresh visit reads the store.
  await open();
  await page.getByRole('region',{name:'Project',exact:true}).getByRole('combobox',{name:'Project',exact:true}).click();
  await page.getByRole('option',{name:'Second project',exact:true}).click();
  await secretRow.waitFor();
  assert.equal(await page.getByText('Secret store unavailable',{exact:true}).count(),0);
  await page.getByRole('button',{name:'Add secret',exact:true}).waitFor();
  await secretRow.getByRole('button',{name:'Replace',exact:true}).click();
  const replacement=page.getByLabel('Replacement secret',{exact:true});
  assert.equal(await replacement.inputValue(),'','replacement never reveals the saved secret');
  await replacement.fill('fixture-replacement-only');
  await capture('variables-secret-replacement');
  await page.getByRole('button',{name:'Save secret',exact:true}).click();
  await secretRow.getByRole('button',{name:'Replace',exact:true}).waitFor();
  assert.equal(secretWrites.at(-1).value,'fixture-replacement-only');
  assert.equal(secretWrites.at(-1).expectedRevision,1);
  assert.equal(records['project-2'].find(record=>record.kind==='secret').revision,2);
  assert.equal(Object.hasOwn(records['project-2'].find(record=>record.kind==='secret'),'value'),false);
  assert.equal(await page.getByText('fixture-replacement-only',{exact:true}).count(),0);
  await secretRow.getByRole('button',{name:'Delete',exact:true}).click();
  const deleteSecret=page.getByRole('region',{name:'Delete DEPLOY_KEY',exact:true});
  await deleteSecret.getByRole('button',{name:'Cancel',exact:true}).click();
  await secretRow.getByRole('button',{name:'Delete',exact:true}).click();
  await deleteSecret.getByRole('button',{name:'Delete',exact:true}).click();
  await secretRow.waitFor({state:'detached'});
  assert.equal(records['project-2'].some(record=>record.id==='secret-1'),false);
  await variableRow.getByText('https://second.example.test',{exact:true}).waitFor();
  assert.equal(environments['project-2'].name,'retained');
  // Telemetry: a failed revoke (a row action) toasts; the create form shows its rejection at the form.
  await page.getByRole('button',{name:'Telemetry',exact:true}).click();
  const telemetry=page.getByRole('region',{name:'Telemetry',exact:true});
  await telemetry.getByText('web',{exact:true}).waitFor();
  await capture('telemetry-populated');
  await telemetry.getByRole('button',{name:'Revoke web',exact:true}).click();
  await telemetry.getByRole('region',{name:'Revoke web',exact:true}).getByRole('button',{name:'Revoke',exact:true}).click();
  await toastWith(page,'This credential changed. Reload the page.').waitFor();
  assert.equal(await telemetry.getByRole('alert').count(),0,'a failed revoke is not an inline alert');
  await telemetry.getByRole('button',{name:'Add application',exact:true}).click();
  await telemetry.getByLabel('Application name',{exact:true}).fill('api');
  await telemetry.getByRole('button',{name:'Create credential',exact:true}).click();
  await telemetry.getByRole('alert').filter({hasText:'Choose another application name.'}).waitFor();
  await capture('telemetry-rejected-form');
  assert.equal(await toastWith(page,'Choose another application name.').count(),0,'a rejected create is not toasted');
  // A refused reload after Create shows the refusal beside the shown-once token, which stays copyable.
  await telemetry.getByLabel('Application name',{exact:true}).fill('worker');
  await telemetry.getByRole('button',{name:'Create credential',exact:true}).click();
  await telemetry.getByRole('alert').filter({hasText:'You no longer have access to this project.'}).waitFor();
  assert.ok(await telemetry.getByText(/Bearer%20otel-token-1/).isVisible(),'a refused reload keeps the token on screen');
  await capture('telemetry-token-refused');
  await telemetry.getByRole('button',{name:'Copy configuration',exact:true}).click();
  await telemetry.getByRole('button',{name:'Configuration copied',exact:true}).waitFor();
  assert.match(await page.evaluate(()=>navigator.clipboard.readText()),/Bearer%20otel-token-1/);
  await page.getByRole('button',{name:'Variables and secrets',exact:true}).click();
  await page.setViewportSize({width:390,height:844});
  await page.getByRole('heading',{name:'Variables and secrets',exact:true}).waitFor();
  if(process.env.VARIABLES_SCREENSHOT)await page.screenshot({path:process.env.VARIABLES_SCREENSHOT});
  await page.setViewportSize({width:1280,height:1000});
  await page.getByRole('region',{name:'Project',exact:true}).getByRole('combobox',{name:'Project',exact:true}).click();
  await page.getByRole('option',{name:'First project',exact:true}).click();
  await page.getByRole('button',{name:'Delivery',exact:true}).click();
  await page.getByRole('button',{name:'Dependencies',exact:true}).click();
  await page.getByText('Ready for new threads',{exact:true}).waitFor();
  const details=page.getByRole('button',{name:'Preparation log',exact:true});
  assert.equal(await details.getAttribute('aria-expanded'),'false');
  await details.click();
  const preparationLog=page.getByRole('dialog',{name:'Preparation log',exact:true});
  await preparationLog.getByText('Installed dependencies',{exact:true}).waitFor();
  await capture('dependencies-ready');
  await page.keyboard.press('Escape');
  await preparationLog.waitFor({state:'hidden'});
  assert.deepEqual(errors,[]);
  console.log('Project variable creation, stale writes, deletion, project isolation, write-only secret replacement/deletion, one global secret store notice, preview autosave and narrow layout passed.');
}finally{await browser.close();await server.close();}
