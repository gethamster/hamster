// The thread list loads a page at a time by cursor, reaches a linked thread beyond the loaded
// pages, shows a reopened thread's detail at once, and shows the tab's last list on reload.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { dismissedByAction, liveToastWith, noToast } from './toasts.mjs';

const server=await createServer({root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser=await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE||'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page=await browser.newPage({viewport:{width:1280,height:900}});
page.setDefaultTimeout(10000);
const errors=[];page.on('pageerror',error=>errors.push(error.message));
const reply=(route,value)=>route.fulfill({status:200,contentType:'application/json',body:JSON.stringify(value)}).catch(()=>{});
const summary=index=>({id:`t${index}`,orgId:'org-1',projectId:'project-1',project:'Studio',version:1,runId:null,title:`Thread ${index}`,brief:'',summary:'',phase:'discovery',revision:0,stage:'Working',state:'Working',pinned:false,viewerId:'owner',teamWork:{attention:{stage:'Working',state:'Working',waitingFor:null}},lastMessage:null,discussions:[],records:{artifacts:[],prototypes:[]}});
const detail=id=>{const {lastMessage:_,...fields}=summary(Number(id.slice(1)));return {...fields,messages:[{id:'m1',authorId:'owner',author:'Owner',text:`Detail of ${id}`,at:'2026-11-07T10:00:00Z'}],members:[{id:'owner',name:'Owner'}],permissions:{},records:{artifacts:[],prototypes:[],releases:[],approvals:[]},discussions:[],knowledgeProposals:[],acceptedKnowledge:[],conversationId:null};};
const TOTAL=120, lists=[], details=[];
// `failPages`: the status a page after the first answers with, or false.
let listGate=null, detailGate=null, failPages=false;
await page.route('**/api/**',route=>reply(route,[]));
await page.route('**/auth/session',route=>reply(route,{user:{id:'owner',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'Fixture'}],projects:[{id:'project-1',orgId:'org-1',name:'Studio'}]}));
await page.route(url=>url.pathname==='/api/v1/threads',async route=>{
 const url=new URL(route.request().url());lists.push(url.search);
 if(listGate)await listGate;
 if(failPages&&url.searchParams.has('cursor'))return route.fulfill({status:failPages,contentType:'application/json',body:JSON.stringify({error:failPages===403?'Fixture page refused.':'Fixture page failed.'})}).catch(()=>{});
 const start=Number(url.searchParams.get('cursor')??0), limit=Number(url.searchParams.get('limit'));
 const end=Math.min(start+limit,TOTAL);
 return reply(route,{threads:Array.from({length:end-start},(_,i)=>summary(start+i)),nextCursor:end<TOTAL?String(end):null});
});
await page.route(url=>url.pathname.startsWith('/api/v1/threads/'),async route=>{
 const id=new URL(route.request().url()).pathname.split('/').pop();details.push(id);
 if(detailGate)await detailGate;
 if(id==='missing')return route.fulfill({status:404,contentType:'application/json',body:JSON.stringify({error:'Thread not found.'})}).catch(()=>{});
 return reply(route,detail(id));
});
const row=index=>page.getByRole('button',{name:new RegExp(`^Thread ${index}\\b`)});
try {
 const base=server.resolvedUrls.local[0];
 await page.goto(`${base}tests/thread-list.html`);
 await row(0).waitFor();
 assert.match(lists[0],/limit=50/,'the first request asks for one page');
 assert.equal(await row(55).count(),0,'the first page holds 50 threads');
 assert.equal(details.length,0,'the list reads no thread detail');
 // A load the list starts itself (its button nearing the viewport) fails silently; pressing Load more
 // reports its failure as a toast, which the next good load dismisses.
 const loadMore=page.getByRole('button',{name:'Load more threads'});
 failPages=500;
 const observerFailed=page.waitForResponse(response=>response.url().includes('cursor=50')&&response.status()===500);
 await loadMore.scrollIntoViewIfNeeded();
 await observerFailed;
 await loadMore.waitFor();
 await noToast(page,'A failed observer load');
 await loadMore.click();
 await liveToastWith(page,'Fixture page failed.');
 const shownAt=Date.now();
 failPages=false;
 await loadMore.click();
 await row(55).waitFor();
 await dismissedByAction(page,'Fixture page failed.',{since:shownAt,message:'The next good load'});
 console.log('Load more: an observer failure said nothing; a pressed Load more failure toasted and the next good load dismissed it.');

 // A refused page replaces the list with its reason, in place and with no toast, even when the person pressed Load more.
 failPages=403;
 await loadMore.click();
 const refusal=page.locator('.thread-list').getByRole('alert').filter({hasText:'Fixture page refused.'});
 await refusal.waitFor();
 assert.equal(await row(0).count(),0,'the refusal replaces the listed rows');
 await page.locator('.thread-list').getByRole('button',{name:'Try again'}).waitFor();
 await noToast(page,'A refused Load more');
 failPages=false;
 await page.locator('.thread-list').getByRole('button',{name:'Try again'}).click();
 await row(0).waitFor();
 assert.equal(await refusal.count(),0,'a good poll replaces the reason');
 console.log('Load more: a refused page replaced the list with its reason and Try again, with no toast; Try again restored it.');

 await row(3).click();
 await page.getByText('Detail of t3').first().waitFor();
 await page.goBack();
 await row(3).click();
 await page.getByText('Detail of t3').first().waitFor({timeout:300});
 assert.equal(await page.getByText('Loading thread…').count(),0,'a reopened thread shows its cached detail at once');
 console.log('Paging: 50 threads first, the next page by cursor on scroll; a reopened thread showed its cached detail at once.');

 // A search covers every thread, not only the loaded pages.
 await page.goBack();
 await page.getByRole('textbox',{name:'Search threads'}).fill('Thread 117');
 await row(117).waitFor();
 await page.getByRole('textbox',{name:'Search threads'}).fill('');

 // A deep link to a thread beyond the loaded pages goes straight to the thread loading view
 // without flashing the thread list, and renders as soon as the thread detail answers.
 let releaseList, releaseDetail;
 listGate=new Promise(done=>{releaseList=done});
 detailGate=new Promise(done=>{releaseDetail=done});
 await page.goto(`${base}tests/thread-list.html#thread=t115`);
 await page.getByText('Loading thread…',{exact:true}).waitFor({state:'attached'});
 assert.equal(await page.getByRole('textbox',{name:'Search threads'}).count(),0,'a thread deep-link never flashes the thread list');
 releaseDetail();detailGate=null;
 await page.getByText('Detail of t115').first().waitFor();
 assert.equal(await page.getByRole('textbox',{name:'Search threads'}).count(),0,'thread detail renders without waiting for the list');
 releaseList();listGate=null;

 // A deep link carrying project query/hash params also opens directly without flashing the list.
 listGate=new Promise(done=>{releaseList=done});
 await page.goto(`${base}tests/thread-list.html?project=project-1#thread=t114&project=project-1`);
 await page.getByText('Detail of t114').first().waitFor();
 assert.equal(await page.getByRole('textbox',{name:'Search threads'}).count(),0,'a project-scoped thread deep-link never flashes the list');
 releaseList();listGate=null;

 // A deep link to a missing thread shows the error in place with Back to threads, never flashing the list.
 listGate=new Promise(done=>{releaseList=done});
 await page.goto(`${base}tests/thread-list.html#thread=missing`);
 await page.getByRole('alert').filter({hasText:'Thread not found.'}).waitFor();
 assert.equal(await page.getByRole('textbox',{name:'Search threads'}).count(),0,'a missing thread deep-link never flashes the list');
 releaseList();listGate=null;
 await page.getByRole('button',{name:'Back to threads'}).click();
 await row(0).waitFor();

 // A reload shows the tab's last first page while the first poll is still pending.
 let release;listGate=new Promise(done=>{release=done});
 await page.goto(`${base}tests/thread-list.html`);
 await row(0).waitFor({timeout:2000});
 release();listGate=null;
 console.log('A linked thread on page 3 opened directly with no list flash; missing thread showed an error with Back to threads; reload showed the cached list before the poll answered.');
 assert.deepEqual(errors,[]);
} catch (error) { console.error('PAGE ERRORS',errors); throw error; } finally {await browser.close();await server.close()}
