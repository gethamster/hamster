import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
const server=await createServer({root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser=await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page=await browser.newPage({viewport:{width:1200,height:900}});
const errors=[];page.on('pageerror',e=>errors.push(e.message));
const rows=[];let selected=null;
const reply=(route,value)=>route.fulfill({contentType:'application/json',body:JSON.stringify(value)});
await page.route('**/auth/session',r=>reply(r,{user:{id:'user',name:'Owner'},csrfToken:'fixture',organizations:[],projects:[],canManageInstance:true}));
await page.route('**/api/v1/infrastructure/networks**',r=>{
 if(r.request().method()==='GET') return reply(r,{connections:rows});
 if(r.request().url().endsWith('/revoke')){rows.length=0;return reply(r,{});}
 const input=r.request().postDataJSON();assert.equal(input.secrets.address,'tcSynthetic');assert.ok(input.secrets.client_key);
 rows.push({id:input.operationId,name:input.name,revision:1,capability:'network',configuration:{}});return reply(r,rows[0]);
});
await page.route('**/api/v1/organizations/org/projects/project/build-connection',r=>{
 if(r.request().method()==='PUT')selected=r.request().postDataJSON().connectionId;
 return reply(r,{connectionId:selected,connections:[{id:'builder',name:'Mac builder'}]});
});
try {
 await page.goto(`${server.resolvedUrls.local[0]}tests/infrastructure.html`);
 await page.getByRole('button',{name:'Add network'}).click();
 await page.getByLabel('Name',{exact:true}).fill('Mac network');
 await page.getByLabel('Address',{exact:true}).fill('tcSynthetic');
 await page.getByLabel('Client key',{exact:true}).fill('{"key":"synthetic"}');
 await page.getByRole('button',{name:'Save',exact:true}).click();
 await page.getByText('Mac network',{exact:true}).waitFor();
 assert.equal(await page.getByLabel('Address',{exact:true}).count(),0);
 await page.getByRole('button',{name:'Disconnect',exact:true}).click();
 await page.getByRole('button',{name:'Disconnect',exact:true}).last().click();
 await page.getByText('No networks connected.').waitFor();
 await page.getByRole('combobox',{name:'Build provider',exact:true}).click();
 await page.getByRole('option',{name:'Mac builder',exact:true}).click();
 await page.waitForFunction(() => document.querySelector('[aria-label="Build provider"]')?.textContent.includes('Mac builder'));
 assert.equal(selected,'builder');
 await page.getByRole('combobox',{name:'Build provider',exact:true}).click();
 await page.getByRole('option',{name:'Installation default',exact:true}).click();
 await page.waitForFunction(() => document.querySelector('[aria-label="Build provider"]')?.textContent.includes('Installation default'));
 assert.equal(selected,null);
 assert.deepEqual(errors,[]);
 console.log('Network create, secret clearing, disconnect and project assignment passed');
} finally {await browser.close();await server.close();}
