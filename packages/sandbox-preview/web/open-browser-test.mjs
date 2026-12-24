import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {fileURLToPath} from 'node:url';
import {mkdirSync} from 'node:fs';
import path from 'node:path';
const require=createRequire(path.resolve(path.dirname(fileURLToPath(import.meta.url)),'../../../apps/studio/web/package.json'));
const {chromium}=require('playwright');
const fixture=JSON.parse(process.env.PREVIEW_BROWSER_FIXTURE);
const proof=process.env.PREVIEW_PROOF_DIR;
if(proof)mkdirSync(proof,{recursive:true});
const capture=async(page,name)=>{if(proof)await page.screenshot({path:path.join(proof,`${name}.png`),fullPage:true});};
assert.equal(fixture.preview_host_prefix,'pv-tenant-a');
assert.equal(fixture.preview_domain,'tryhamster.io');
const tenant='https://tenant-a.tryhamster.dev';
const previewHost=/^pv-tenant-a-[a-f0-9]{32}\.tryhamster\.io$/;
const open=`${tenant}/sandbox-previews/open/${fixture.thread}/8080`;
const browser=await chromium.launch({headless:true,proxy:{server:fixture.proxy},args:['--disable-background-networking']});
try{
  const context=await browser.newContext({ignoreHTTPSErrors:true,viewport:{width:1100,height:640}});
  const failures=[];
  const previewRequests=[];
  context.on('request',request=>{
    const url=new URL(request.url());
    if(!previewHost.test(url.hostname))return;
    request.allHeaders().then(headers=>previewRequests.push({path:url.pathname,method:request.method(),cookie:headers.cookie||'',origin:headers.origin||'',site:headers['sec-fetch-site']||''}));
  });
  const page=await context.newPage();
  page.on('pageerror',error=>failures.push(error.message));
  page.on('console',message=>{if(message.type()==='error')failures.push(message.text().slice(0,1000));});

  await page.goto(open);
  const signIn=new URL(page.url());
  assert.equal(signIn.origin+signIn.pathname,`${tenant}/auth/login`);
  assert.equal(signIn.searchParams.get('next'),new URL(open).pathname);
  await page.getByRole('heading',{name:'Studio sign-in (test stand-in)'}).waitFor();
  assert.equal(await page.locator('#target').innerText(),`${tenant}/auth/login?next=/sandbox-previews/open/${fixture.thread}/8080`);
  await capture(page,'1-signed-out');

  await context.addCookies([{name:fixture.cookie_name,value:'a'.repeat(43),domain:'tenant-a.tryhamster.dev',path:'/',httpOnly:true,secure:true,sameSite:'Lax'}]);
  await page.goto(open);
  try{await page.getByRole('heading',{name:'Starting the app'}).waitFor({timeout:10000});}
  catch(error){throw new Error(`Open page failed: ${JSON.stringify({errors:failures,text:(await page.locator('body').innerText()).slice(0,1000)})}`,{cause:error});}
  await page.getByText('It takes longer when it must wait for a free machine.').waitFor();
  await capture(page,'2-starting');

  try{await page.waitForURL(url=>previewHost.test(url.hostname)&&url.pathname==='/',{timeout:20000});}
  catch(error){throw new Error(`Preview handoff failed: ${JSON.stringify({url:page.url(),requests:previewRequests.map(({cookie,...request})=>({...request,hasPreviewCookie:cookie.includes('__Host-preview=')})),text:(await page.locator('body').innerText()).slice(0,1000)})}`,{cause:error});}
  try{await page.getByText('live reload connected',{exact:true}).waitFor({timeout:10000});}
  catch(error){throw new Error(`Preview HTTP failed: ${JSON.stringify({requests:previewRequests.map(({cookie,...request})=>({...request,hasPreviewCookie:cookie.includes('__Host-preview=')})),text:(await page.locator('body').innerText()).slice(0,1000)})}`,{cause:error});}
  assert.equal(await page.locator('#script').innerText(),'Written by app.js');
  assert.equal(await page.locator('h1').evaluate(element=>getComputedStyle(element).color),'rgb(5, 150, 105)');
  assert(await page.locator('#logo').evaluate(image=>image.complete&&image.naturalWidth===64));
  for(const asset of ['/assets/app.css','/assets/app.js','/assets/logo.svg'])
    assert(previewRequests.some(request=>request.path===asset&&request.cookie.includes('__Host-preview=')),asset);
  await capture(page,'3-opened-app');
  const hostname=new URL(page.url()).hostname;

  const launch=previewRequests.find(request=>request.path==='/__preview/launch');
  assert(launch&&launch.method==='POST'&&launch.origin===tenant&&launch.site==='cross-site');
  const app=previewRequests.find(request=>request.path==='/'&&request.method==='GET');
  assert(app&&app.cookie.includes('__Host-preview=')&&app.site==='same-origin');
  assert(previewRequests.every(request=>!request.cookie.includes('studio-session')));
  const cookies=await context.cookies(page.url());
  assert(cookies.some(cookie=>cookie.name==='__Host-preview'&&cookie.sameSite==='Strict'&&cookie.httpOnly&&cookie.secure&&cookie.domain===hostname));
  assert(cookies.every(cookie=>!cookie.name.includes('studio-session')));

  const echoed=await page.evaluate(()=>new Promise((resolve,reject)=>{
    const socket=new WebSocket(`wss://${location.host}/live-reload`);
    window.liveReload=socket;
    socket.onopen=()=>socket.send('reload');
    socket.onmessage=event=>resolve(event.data);
    socket.onerror=()=>reject(new Error('WebSocket failed'));
  }));
  assert.equal(echoed,'reload');
  const closed=page.evaluate(()=>new Promise(resolve=>{window.liveReload.onclose=event=>resolve(event.code);}));

  const control=await context.newPage();
  await control.goto(`${tenant}/sandbox-previews`);
  await control.evaluate(async host=>{
    const session=await (await fetch('/sandbox-previews/session')).json();
    const response=await fetch('/sandbox-previews/revoke',{method:'POST',headers:{'Content-Type':'application/json','X-Studio-CSRF':session.csrfToken},body:JSON.stringify({preview_host:host})});
    if(response.status!==204)throw new Error(`revoke ${response.status}`);
  },hostname);
  const code=await Promise.race([closed,new Promise((_,reject)=>setTimeout(()=>reject(new Error('WebSocket stayed open after revoke')),10000))]);
  assert.notEqual(code,1000);
  await page.getByText('live reload closed',{exact:true}).waitFor({timeout:10000});
  assert.deepEqual(failures,[]);
  await page.reload();
  await page.getByText('This preview went to sleep. Reopen it from its thread.').waitFor();
  assert.equal(await page.getByRole('link',{name:'Back to System'}).getAttribute('href'),`${tenant}/`);

  // The open page branches on the error code, not its text: the service's own
  // session-cap body without its code keeps waking; with the code it stops.
  const capped=await context.newPage();
  const {code:_,...uncoded}=fixture.sessions_full;
  assert.equal(fixture.sessions_full.code,'sessions_full');
  let launches=0;
  await capped.route(`${tenant}/sandbox-previews/launch`,route=>{
    launches+=1;
    return route.fulfill({status:429,contentType:'application/json',body:JSON.stringify(launches>1?fixture.sessions_full:uncoded)});
  });
  await capped.goto(open);
  await capped.getByRole('heading',{name:'The preview could not open'}).waitFor({timeout:20000});
  assert.equal(launches,2);
  assert.equal(await capped.getByRole('alert').innerText(),fixture.sessions_full.error);
  await capture(capped,'4-sessions-full');
  process.stdout.write(JSON.stringify({status:'PASS',sign_in_redirect:true,starting_shown:true,cross_site_strict_cookie:true,app_css_js_image:true,app_live_reload_connected:true,websocket_echo:true,websocket_closed_on_revoke:code,revoke_reopen_page:true,sessions_full_by_code:true})+'\n');
}finally{await browser.close();}
