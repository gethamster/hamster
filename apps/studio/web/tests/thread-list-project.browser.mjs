// The thread list asks the server for the open project's threads only. When another project of the
// organization holds the newest threads (Signals opening incident threads in bulk), the open project
// still lists a full first page, Closed threads included, and loads the rest by cursor.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { waitForThreads } from './thread-rows.mjs';

const server=await createServer({root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser=await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE||'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page=await browser.newPage({viewport:{width:1280,height:900}});
page.setDefaultTimeout(10000);
const errors=[];page.on('pageerror',error=>errors.push(error.message));
const reply=(route,value)=>route.fulfill({status:200,contentType:'application/json',body:JSON.stringify(value)}).catch(()=>{});
const closedStatus={key:'closed',label:'Finished',detail:'Finished',waitingOn:null,action:null,closed:{reason:'finished',note:null}};
const summary=(index,projectId)=>{
 const closed=projectId==='project-1'&&index%3===0;
 return {id:`${projectId}-t${index}`,orgId:'org-1',projectId,project:projectId==='project-1'?'System':'Operations',version:1,runId:null,
  title:`${projectId==='project-1'?'System':'Ops'} thread ${index}`,brief:'',summary:'',phase:'discovery',revision:0,stage:'Working',state:'Working',pinned:false,viewerId:'owner',
  teamWork:{attention:{stage:'Working',state:'Working',waitingFor:null,...(closed?{key:'stopped',status:closedStatus}:{})}},lastMessage:null,discussions:[],records:{artifacts:[],prototypes:[]},
  updatedAt:new Date(Date.UTC(2026,11,3)-index*60000-(projectId==='project-1'?3600000:0)).toISOString()};
};
// The organization's threads, newest first: 60 Operations threads, then 120 System threads.
const ALL=[...Array.from({length:60},(_,i)=>summary(i,'project-2')),...Array.from({length:120},(_,i)=>summary(i,'project-1'))];
const lists=[];
await page.route('**/api/**',route=>reply(route,[]));
await page.route('**/auth/session',route=>reply(route,{user:{id:'owner',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'Fixture'}],
 projects:[{id:'project-1',orgId:'org-1',name:'System'},{id:'project-2',orgId:'org-1',name:'Operations'}]}));
await page.route(url=>url.pathname==='/api/v1/threads',route=>{
 const url=new URL(route.request().url());lists.push(url.searchParams);
 const project=url.searchParams.get('projectId');
 const matching=project?ALL.filter(item=>item.projectId===project):ALL;
 const start=Number(url.searchParams.get('cursor')??0), limit=Number(url.searchParams.get('limit'));
 const end=Math.min(start+limit,matching.length);
 return reply(route,{threads:matching.slice(start,end),nextCursor:end<matching.length?String(end):null});
});
const rows=page.locator('.thread-list tbody tr.list-row');
const thread=(name,index)=>page.getByRole('button',{name:new RegExp(`^${name} thread ${index}\\b`)});
try {
 await page.goto(`${server.resolvedUrls.local[0]}tests/thread-list.html#threads`);
 await thread('System',1).waitFor();
 assert.equal(lists[0].get('projectId'),'project-1','the list asks for the open project only');
 assert.equal(lists[0].get('limit'),'50');
 // The page opens on open threads; All statuses brings the Closed ones back below.
 await page.getByRole('combobox', { name: 'Filter thread status', exact: true }).click();
 await page.getByRole('option', { name: 'All statuses', exact: true }).click();
 await page.keyboard.press('Escape');
 await thread('System',49).waitFor();
 assert.equal(await page.getByRole('button',{name:/^Ops thread/}).count(),0,'another project\'s threads are not listed');
 assert.ok(await page.locator('.thread-list').getByText('Finished',{exact:true}).count()>0,'All statuses lists Closed threads');
 console.log(`First page: ${await rows.count()} System threads with Closed ones, none from the other project.`);

 // The rest of the project loads by cursor, to the last thread.
 const loadMore=page.getByRole('button',{name:'Load more threads'});
 for(let tries=0;tries<20&&await loadMore.count();tries++){await loadMore.click().catch(()=>{});await page.waitForTimeout(150);}
 const listed=await waitForThreads(page,120,'every one of the project\'s 120 threads is listed');
 assert.deepEqual(listed,Array.from({length:120},(_,i)=>`System thread ${i}`),'the project\'s own threads, newest first');
 assert.ok(lists.every(params=>params.get('projectId')==='project-1'),'every page and poll asks for the open project');
 console.log('Load more: all 120 System threads listed; every request named the project.');

 // Another project lists its own threads instead.
 await page.evaluate(()=>localStorage.setItem('studio.project:["owner","org-1"]','project-2'));
 await page.reload();
 await thread('Ops',0).waitFor();
 assert.equal(await page.getByRole('button',{name:/^System thread/}).count(),0,'the other project\'s cached rows are not shown');
 assert.equal(lists.at(-1).get('projectId'),'project-2');
 console.log('Another project lists only its own threads.');
 assert.deepEqual(errors,[]);
} catch (error) { console.error('PAGE ERRORS',errors); throw error; } finally {await browser.close();await server.close()}
