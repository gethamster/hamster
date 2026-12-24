// Threads start in a conversation with Chief: Studio has no Start-a-thread page or New thread
// button. The empty thread list and the list's header point to Chief, and nothing in the page
// creates a thread record.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server=await createServer({root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser=await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE||'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page=await browser.newPage({viewport:{width:1440,height:1100}});
page.setDefaultTimeout(10000);
const errors=[];page.on('pageerror',error=>errors.push(error.message));
const reply=(route,value,status=200)=>route.fulfill({status,contentType:'application/json',body:JSON.stringify(value)}).catch(()=>{});
const threadPosts=[];
await page.route('**/api/**',route=>{
  const request=route.request();
  if(request.method()==='POST'&&new URL(request.url()).pathname==='/api/v1/threads')threadPosts.push(request.postDataJSON());
  return reply(route,[]);
});
await page.route('**/auth/session',route=>reply(route,{user:{id:'owner',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'Fixture'}],projects:[{id:'project-1',orgId:'org-1',name:'Studio'}]}));

const onChief=async()=>{
  await page.getByRole('textbox',{name:'Message Chief'}).waitFor();
  assert.equal(page.url().split('#')[1],'system');
};
try {
  await page.goto(`${server.resolvedUrls.local[0]}tests/thread-list.html#threads`);
  await page.getByText('No threads yet. Threads start when you ask Chief.').waitFor();
  assert.equal(await page.getByRole('button',{name:'New thread'}).count(),0,'there is no New thread button');
  assert.equal(await page.getByRole('region',{name:'Start a thread'}).count(),0);

  // The empty state's action opens Chief.
  await page.locator('.thread-inbox').getByRole('button',{name:'Ask Chief'}).last().click();
  await onChief();

  // So does the list header's action.
  await page.getByRole('button',{name:'Threads',exact:true}).click();
  await page.getByText('No threads yet. Threads start when you ask Chief.').waitFor();
  await page.locator('.thread-inbox').getByRole('button',{name:'Ask Chief'}).first().click();
  await onChief();

  // The phone layout has no New thread button either.
  await page.setViewportSize({width:390,height:844});
  assert.equal(await page.getByRole('button',{name:'New thread'}).count(),0);

  assert.deepEqual(threadPosts,[],'the page never writes a thread record');
  assert.deepEqual(errors,[]);
  console.log('thread start: threads start in Chief, and the thread list points there');
} catch (error) { console.error('PAGE ERRORS',errors); console.error((await page.locator('body').innerText()).slice(0,4000)); throw error; } finally {await browser.close();await server.close()}
