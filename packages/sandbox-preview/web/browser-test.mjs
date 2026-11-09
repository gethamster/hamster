import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {fileURLToPath} from 'node:url';
import path from 'node:path';
const require=createRequire(path.resolve(path.dirname(fileURLToPath(import.meta.url)),'../../../apps/studio/web/package.json'));
const {chromium}=require('playwright');
const fixture=JSON.parse(process.env.PREVIEW_BROWSER_FIXTURE);
assert.match(fixture.preview_host_prefix,/^(?:pv|pv-r[0-9a-f]{12})$/);
assert.equal(fixture.preview_domain,'tryhamster.dev');
const previewHost=new RegExp(`^${fixture.preview_host_prefix}-[a-f0-9]{32}\\.tryhamster\\.dev$`);
const previewUrl=new RegExp(`^https://`+previewHost.source.slice(1,-1)+`/$`);
const browser=await chromium.launch({headless:true,proxy:{server:fixture.proxy},args:['--disable-background-networking']});
try{
  const context=await browser.newContext({ignoreHTTPSErrors:true});
  const failures=[];
  const previewRequests=[];
  context.on('request',request=>{
    const original=new URL(request.url());
    if(!previewHost.test(original.hostname))return;
    request.allHeaders().then(headers=>previewRequests.push({path:original.pathname,method:request.method(),cookie:headers.cookie||'',origin:headers.origin||'',mode:headers['sec-fetch-mode']||'',dest:headers['sec-fetch-dest']||'',site:headers['sec-fetch-site']||''}));
  });
  await context.addCookies([{name:fixture.cookie_name,value:'a'.repeat(43),domain:'tenant-a.tryhamster.dev',path:'/',httpOnly:true,secure:true,sameSite:'Lax'}]);
  const page=await context.newPage();page.on('pageerror',error=>failures.push(error.message));
  page.on('console',message=>{if(message.type()==='error')failures.push(message.text().slice(0,1000));});
  await page.goto('https://tenant-a.tryhamster.dev/sandbox-previews');
  try{await page.getByRole('combobox',{name:'Conversation',exact:true}).getByText('System work',{exact:true}).waitFor({timeout:10000});}
  catch(error){throw new Error(`Control UI failed: ${JSON.stringify({errors:failures,text:(await page.locator('body').innerText()).slice(0,1000)})}`,{cause:error});}
  await page.getByLabel('Sandbox',{exact:true}).fill('system-work');
  const previewPromise=context.waitForEvent('page');
  await page.getByRole('button',{name:'Open preview',exact:true}).click();
  const preview=await previewPromise;
  try{await preview.waitForURL(previewUrl,{timeout:10000});}
  catch(error){throw new Error(`Preview handoff failed: ${JSON.stringify({requests:previewRequests.map(({cookie,...request})=>request),text:(await preview.locator('body').innerText()).slice(0,1000)})}`,{cause:error});}
  try{await preview.getByText('guest:/',{exact:true}).waitFor({timeout:10000});}
  catch(error){throw new Error(`Preview HTTP failed: ${JSON.stringify({requests:previewRequests.map(({cookie,...request})=>({...request,hasPreviewCookie:cookie.includes('__Host-preview=')})),text:(await preview.locator('body').innerText()).slice(0,1000)})}`,{cause:error});}
  assert.equal(await preview.evaluate(()=>window.opener),null);
  const hostname=new URL(preview.url()).hostname;
  assert(previewRequests.some(request=>request.path==='/__preview/launch'&&request.method==='POST'&&request.origin==='https://tenant-a.tryhamster.dev'));
  assert(previewRequests.every(request=>!request.cookie.includes('studio-session')));
  const before=await context.cookies('https://tenant-a.tryhamster.dev');
  await preview.evaluate(({cookieName})=>{
    document.cookie=`${cookieName}=evil; Domain=.tryhamster.dev; Path=/; Secure`;
    document.cookie='__Host-preview=evil; Domain=.tryhamster.dev; Path=/; Secure';
  },{cookieName:fixture.cookie_name});
  const after=await context.cookies('https://tenant-a.tryhamster.dev');
  assert.deepEqual(after,before);
  const previewCookies=await context.cookies(preview.url());
  assert(previewCookies.some(cookie=>cookie.name==='__Host-preview'&&cookie.httpOnly&&cookie.secure&&cookie.domain===hostname));
  assert(previewCookies.every(cookie=>!cookie.name.includes('studio-session')));
  await page.getByRole('button',{name:'Revoke preview',exact:true}).click();
  await page.getByRole('button',{name:'Revoke preview',exact:true}).waitFor({state:'detached'});
  await preview.reload();
  await preview.getByText('This preview went to sleep. Reopen it from its thread.').waitFor();
  assert.deepEqual(failures,[]);
  process.stdout.write(JSON.stringify({status:'PASS',real_form_post:true,host_only_cookie:true,cookie_tossing_rejected:true,guest_received_no_tenant_cookie:true,revoke_reopen_page:true})+'\n');
}finally{await browser.close();}
