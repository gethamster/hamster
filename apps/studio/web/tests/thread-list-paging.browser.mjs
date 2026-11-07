// The thread list loads a page at a time by cursor, reaches a linked thread beyond the loaded
// pages, shows a reopened thread's detail at once, and shows the tab's last list on reload.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server=await createServer({root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser=await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE||'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page=await browser.newPage({viewport:{width:1280,height:900}});
page.setDefaultTimeout(10000);
const errors=[];page.on('pageerror',error=>errors.push(error.message));
const reply=(route,value)=>route.fulfill({status:200,contentType:'application/json',body:JSON.stringify(value)}).catch(()=>{});
const summary=index=>({id:`t${index}`,orgId:'org-1',projectId:'project-1',project:'Studio',version:1,runId:null,threadKind:'work',parentThreadIds:[],title:`Thread ${index}`,brief:'',summary:'',phase:'discovery',revision:0,stage:'Working',state:'Working',pinned:false,viewerId:'owner',teamWork:{attention:{stage:'Working',state:'Working',waitingFor:null}},lastMessage:null,discussions:[],records:{artifacts:[],prototypes:[]}});
const detail=id=>{const {lastMessage:_,...fields}=summary(Number(id.slice(1)));return {...fields,messages:[{id:'m1',authorId:'owner',author:'Owner',text:`Detail of ${id}`,at:'2026-11-07T10:00:00Z'}],members:[{id:'owner',name:'Owner'}],permissions:{},records:{artifacts:[],prototypes:[],releases:[],approvals:[]},discussions:[],knowledgeProposals:[],acceptedKnowledge:[],conversationId:null};};
const TOTAL=120, lists=[], details=[];
let listGate=null;
await page.route('**/api/**',route=>reply(route,[]));
await page.route('**/auth/session',route=>reply(route,{user:{id:'owner',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'Fixture'}],projects:[{id:'project-1',orgId:'org-1',name:'Studio'}]}));
await page.route(url=>url.pathname==='/api/v1/threads',async route=>{
 const url=new URL(route.request().url());lists.push(url.search);
 if(listGate)await listGate;
 const start=Number(url.searchParams.get('cursor')??0), limit=Number(url.searchParams.get('limit'));
 const end=Math.min(start+limit,TOTAL);
 return reply(route,{threads:Array.from({length:end-start},(_,i)=>summary(start+i)),nextCursor:end<TOTAL?String(end):null});
});
await page.route(url=>url.pathname.startsWith('/api/v1/threads/'),route=>{const id=new URL(route.request().url()).pathname.split('/').pop();details.push(id);return reply(route,detail(id));});
const row=index=>page.getByRole('button',{name:new RegExp(`^Thread ${index}\\b`)});
try {
 const base=server.resolvedUrls.local[0];
 await page.goto(`${base}tests/thread-list.html`);
 await row(0).waitFor();
 assert.match(lists[0],/limit=50/,'the first request asks for one page');
 assert.equal(await row(55).count(),0,'the first page holds 50 threads');
 assert.equal(details.length,0,'the list reads no thread detail');
 await page.getByRole('button',{name:'Load more threads'}).scrollIntoViewIfNeeded();
 await row(55).waitFor();
 assert.ok(lists.some(search=>search.includes('cursor=50')),'scrolling loads the next page by cursor');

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

 // A link to a thread on the third page loads pages until it appears.
 await page.goto(`${base}tests/thread-list.html#thread=t115`);
 await page.getByText('Detail of t115').first().waitFor();
 assert.ok(lists.some(search=>search.includes('cursor=100')),'a linked thread beyond the loaded pages loads them');

 // A reload shows the tab's last first page while the first poll is still pending.
 let release;listGate=new Promise(done=>{release=done});
 await page.goto(`${base}tests/thread-list.html`);
 await row(0).waitFor({timeout:2000});
 release();listGate=null;
 console.log('A linked thread on page 3 loaded; a reload showed the cached list before the poll answered.');
 assert.deepEqual(errors,[]);
} catch (error) { console.error('PAGE ERRORS',errors); throw error; } finally {await browser.close();await server.close()}
