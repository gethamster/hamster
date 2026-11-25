import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { toastWith } from './toasts.mjs';

const server = await createServer({root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser = await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page = await browser.newPage({viewport:{width:1280,height:1000},permissions:['clipboard-read','clipboard-write']});
page.setDefaultTimeout(10000);
const errors=[];
page.on('pageerror',error=>errors.push(error.message));
const reply=(route,json,status=200)=>route.fulfill({status,contentType:'application/json',body:JSON.stringify(json)});
const environments={'project-1':{name:'',revision:1},'project-2':{name:'',revision:1}};
const records={'project-1':[],'project-2':[{id:'secret-1',name:'DEPLOY_KEY',environment:'',kind:'secret',consumers:['deployment'],revision:1}]};
await page.route('**/auth/session',route=>reply(route,{
  user:{id:'user-1',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'Fixture',canManageOrganization:true}],
  projects:[{id:'project-1',orgId:'org-1',name:'First project'},{id:'project-2',orgId:'org-1',name:'Second project',telemetryConfigured:true,canManageAccess:true}],
}));
await page.route('**/api/v1/admin/organizations/org-1/projects/*/variables**',route=>{
  const url=new URL(route.request().url());
  const parts=url.pathname.split('/');
  const project=parts[parts.indexOf('projects')+1];
  const list=records[project];
  if(route.request().method()==='GET')return reply(route,{projectId:project,variables:list,deliveryEnvironment:environments[project],previewLinks:{enabled:false,offered:false,sizePage:'https://account.example.test/tenants/t-1/settings'}});
  if(route.request().method()==='PUT'){
    assert.equal(parts.at(-1),'delivery-environment');
    const input=route.request().postDataJSON();
    if(input.expectedRevision!==environments[project].revision)return reply(route,{error:'Reload the delivery environment.'},409);
    environments[project]={name:input.name,revision:environments[project].revision+1};
    return reply(route,environments[project]);
  }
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
let telemetryCreated=false;
await page.route('**/api/v1/organizations/org-1/projects/project-2/telemetry**',route=>{
  if(route.request().method()==='GET')return telemetryCreated?reply(route,{error:'You no longer have access to this project.'},403):reply(route,{items:[{id:'credential-1',name:'web',scope:'product',environment:'development'}],endpoint:'https://otel.example.test',grpc_endpoint:'https://otel-grpc.example.test'});
  if(new URL(route.request().url()).pathname.endsWith('/revoke'))return reply(route,{error:'This credential changed. Reload the page.'},409);
  if(route.request().postDataJSON().name==='api')return reply(route,{error:'Choose another application name.'},422);
  telemetryCreated=true;
  return reply(route,{token:'otel-token-1'});
});
try{
  const open=()=>page.goto(`${server.resolvedUrls.local[0]}tests/project-variables.html`);
  await open();
  await page.getByText('No variables configured').waitFor();
  // Delivery settings sit under one Delivery heading; without previews the size words link to the instance's settings.
  await page.getByRole('heading',{name:'Delivery',exact:true}).waitFor();
  assert.equal(await page.getByRole('checkbox',{name:'Send a preview link',exact:true}).isDisabled(),true);
  assert.equal(await page.getByRole('link',{name:'Change it to Small or larger',exact:true}).getAttribute('href'),'https://account.example.test/tenants/t-1/settings');
  if(process.env.SCREENSHOT)await page.screenshot({path:process.env.SCREENSHOT,fullPage:true});
  assert.equal(await page.getByRole('button',{name:'Save environment',exact:true}).isDisabled(),true);
  await page.getByLabel('Delivery environment',{exact:true}).fill('preview');
  await page.getByRole('button',{name:'Save environment',exact:true}).click();
  await page.getByText('Delivery environment saved.',{exact:true}).waitFor();
  assert.deepEqual(environments['project-1'],{name:'preview',revision:2});
  await page.getByLabel('Delivery environment',{exact:true}).fill('early-access');
  environments['project-1'].revision++;
  await page.getByRole('button',{name:'Save environment',exact:true}).click();
  await page.getByRole('alert').waitFor();
  assert.equal(environments['project-1'].name,'preview');
  await page.getByRole('button',{name:'Add variable',exact:true}).click();
  await page.getByLabel('Name',{exact:true}).fill('API_ORIGIN');
  await page.getByLabel('Environment',{exact:true}).fill('production');
  await page.getByLabel('Value',{exact:true}).fill('https://first.example.test');
  await page.getByRole('checkbox',{name:'Build',exact:true}).check();
  await page.getByRole('checkbox',{name:'Delivery',exact:true}).check();
  await page.getByText('Delivery values apply when a new delivery environment starts.',{exact:true}).waitFor();
  await page.getByRole('checkbox',{name:'Delivery',exact:true}).uncheck();
  await page.getByRole('button',{name:'Save variable',exact:true}).click();
  await page.getByText('production · Build',{exact:true}).waitFor();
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
  await page.getByText('No variables configured').waitFor();
  assert.equal(await page.getByText('API_ORIGIN',{exact:true}).count(),0);
  assert.equal(await page.getByText('Variable deleted.',{exact:true}).count(),0,'the row leaving the list is the confirmation');
  assert.equal(records['project-1'].length,0);
  await page.getByRole('region',{name:'Project',exact:true}).getByRole('combobox',{name:'Project',exact:true}).click();
  await page.getByRole('option',{name:'Second project',exact:true}).click();
  await page.getByText('DEPLOY_KEY',{exact:true}).waitFor();
  assert.equal(await page.getByRole('button',{name:'Edit',exact:true}).count(),0);
  assert.equal(await page.getByLabel('Delivery environment',{exact:true}).inputValue(),'');
  // Telemetry: a failed revoke (a row action) toasts; the create form shows its rejection at the form.
  await page.getByRole('button',{name:'Telemetry',exact:true}).click();
  const telemetry=page.getByRole('region',{name:'Telemetry',exact:true});
  await telemetry.getByText('web',{exact:true}).waitFor();
  await telemetry.getByRole('button',{name:'Revoke',exact:true}).click();
  await telemetry.getByRole('region',{name:'Revoke web',exact:true}).getByRole('button',{name:'Revoke',exact:true}).click();
  await toastWith(page,'This credential changed. Reload the page.').waitFor();
  assert.equal(await telemetry.getByRole('alert').count(),0,'a failed revoke is not an inline alert');
  await telemetry.getByRole('button',{name:'Add application',exact:true}).click();
  await telemetry.getByLabel('Application name',{exact:true}).fill('api');
  await telemetry.getByRole('button',{name:'Create credential',exact:true}).click();
  await telemetry.getByRole('alert').filter({hasText:'Choose another application name.'}).waitFor();
  assert.equal(await toastWith(page,'Choose another application name.').count(),0,'a rejected create is not toasted');
  // A refused reload after Create shows the refusal beside the shown-once token, which stays copyable.
  await telemetry.getByLabel('Application name',{exact:true}).fill('worker');
  await telemetry.getByRole('button',{name:'Create credential',exact:true}).click();
  await telemetry.getByRole('alert').filter({hasText:'You no longer have access to this project.'}).waitFor();
  assert.ok(await telemetry.getByText(/Bearer%20otel-token-1/).isVisible(),'a refused reload keeps the token on screen');
  await telemetry.getByRole('button',{name:'Copy configuration',exact:true}).click();
  await telemetry.getByRole('button',{name:'Copied',exact:true}).waitFor();
  assert.match(await page.evaluate(()=>navigator.clipboard.readText()),/Bearer%20otel-token-1/);
  await page.getByRole('button',{name:'Variables and secrets',exact:true}).click();
  await page.setViewportSize({width:390,height:844});
  await page.getByRole('heading',{name:'Variables and secrets',exact:true}).waitFor();
  if(process.env.VARIABLES_SCREENSHOT)await page.screenshot({path:process.env.VARIABLES_SCREENSHOT});
  assert.deepEqual(errors,[]);
  console.log('Project variable creation, stale writes, deletion, project isolation, secret metadata and narrow layout passed.');
}finally{await browser.close();await server.close();}
