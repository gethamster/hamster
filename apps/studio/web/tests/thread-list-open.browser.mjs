// The Threads page opens on open threads: it loads pages until one is open, says how far it read once it has read 500 threads
// on its own, and the status filter brings every finished thread back.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { waitForThreads } from './thread-rows.mjs';

const server=await createServer({root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser=await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE||'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const reply=(route,value)=>route.fulfill({status:200,contentType:'application/json',body:JSON.stringify(value)}).catch(()=>{});
const label={done:'Done',closed:'Closed',in_progress:'In progress'};
/** A list of `total` threads, newest first, each with the status `statusOf(index)` gives. */
async function open(total,statusOf){
 const context=await browser.newContext({viewport:{width:1280,height:900}});
 const page=await context.newPage();
 page.setDefaultTimeout(20000);
 const errors=[], lists=[], control={fail:false, failPoll:false, hold:null, reached:null};page.on('pageerror',error=>errors.push(error.message));
 const summary=index=>{const key=statusOf(index);return {id:`t${index}`,orgId:'org-1',projectId:'project-1',project:'Studio',version:1,runId:null,title:`Thread ${index}`,brief:'',summary:'',phase:'discovery',revision:0,stage:label[key],state:label[key],pinned:false,viewerId:'owner',teamWork:{attention:{stage:label[key],state:label[key],waitingFor:null,status:{key,label:label[key]}}},lastMessage:null,discussions:[],records:{artifacts:[],prototypes:[]}};};
 await page.route('**/api/**',route=>reply(route,[]));
 await page.route('**/auth/session',route=>reply(route,{user:{id:'owner',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'Fixture'}],projects:[{id:'project-1',orgId:'org-1',name:'Studio'}]}));
 await page.route(url=>url.pathname==='/api/v1/threads',async route=>{
  const url=new URL(route.request().url());lists.push(url.search);
  if(control.hold){control.reached?.();await control.hold}
  if(control.fail&&url.searchParams.has('cursor'))return route.fulfill({status:500,contentType:'application/json',body:JSON.stringify({error:'Fixture page failed.'})}).catch(()=>{});
  // The first, cursorless poll alone, which is the read a cached list makes before any page is asked for.
  if(control.failPoll&&!url.searchParams.has('cursor'))return route.fulfill({status:500,contentType:'application/json',body:JSON.stringify({error:'Fixture poll failed.'})}).catch(()=>{});
  const start=Number(url.searchParams.get('cursor')??0), end=Math.min(start+Number(url.searchParams.get('limit')),total);
  return reply(route,{threads:Array.from({length:end-start},(_,i)=>summary(start+i)),nextCursor:end<total?String(end):null});
 });
 return {page,errors,lists,control,close:()=>context.close()};
}
const row=(page,index)=>page.getByRole('button',{name:new RegExp(`^Thread ${index}\\b`)});
const status=page=>page.getByRole('combobox',{name:'Filter thread status',exact:true});
const loadMore=page=>page.getByRole('button',{name:'Load more threads',exact:true});
const scannedPages=lists=>lists.filter(search=>search.includes('cursor='));
async function pick(page,name){await status(page).click();await page.getByRole('option',{name,exact:true}).click();await page.keyboard.press('Escape');}
try{
 const base=server.resolvedUrls.local[0];
 {
  // 300 finished threads, then the only 50 open ones: the page keeps loading, and says so, until it reaches them.
  const {page,errors,lists,control,close}=await open(350,index=>index>=300?'in_progress':index%2?'done':'closed');
  let release;control.hold=new Promise(done=>{release=done});
  const reached=new Promise(done=>{control.reached=done});
  const started=Date.now();
  await page.goto(`${base}tests/thread-list.html#threads`);
  // The first page is held here, so the case reads the pulse while the page is in hand and never races it.
  await reached;
  await page.getByText('Loading threads…').first().waitFor();
  assert.equal(await page.getByText('No open threads.').count(),0,'nothing says the list is empty while it is still loading');
  release();control.hold=null;control.reached=null;
  await row(page,300).waitFor();
  const requests=lists.length, ms=Date.now()-started;
  const pages=scannedPages(lists);
  assert.equal(new Set(pages).size,pages.length,'the open scan asks for each page once');
  assert.equal(pages.length,6,'the 6 further pages the 350 threads hold');
  assert.equal(await row(page,0).count(),0,'finished threads stay hidden');
  assert.equal(await page.getByText('No open threads.').count(),0);
  console.log(`Open list over 300 finished threads: first open row after ${requests} list requests in ${ms} ms.`);
  assert.deepEqual(errors,[]);await close();
 }
 {
  // 500 finished threads first: the scan stops at its own bound, says how far it read, and Load more reads on.
  const {page,errors,lists,close}=await open(750,index=>index>=700?'in_progress':index%2?'done':'closed');
  const started=Date.now();
  await page.goto(`${base}tests/thread-list.html#threads`);
  await page.getByText('No open threads in the latest 500.',{exact:true}).waitFor();
  const requests=lists.length, ms=Date.now()-started;
  const pages=scannedPages(lists);
  assert.equal(new Set(pages).size,pages.length,'the open scan asks for each page once');
  assert.equal(pages.length,9,'the 9 further pages 500 threads hold, and not the 14 more the list has');
  assert.equal(await page.getByText('Loading threads…').count(),0,'the scan stopped at the limit');
  assert.equal(await page.getByText('No open threads.',{exact:true}).count(),0,'a list that has not ended is not empty');
  assert.equal(await row(page,0).count(),0,'finished threads stay hidden');
  console.log(`Open list at the 500 limit: the scan stopped after ${requests} list requests in ${ms} ms.`);
  // Load more asks for one more page, the list says how far it read now, and the scan does not run on by itself.
  const before=scannedPages(lists).length;
  await loadMore(page).click();
  await page.getByText('No open threads in the latest 550.',{exact:true}).waitFor();
  await page.waitForTimeout(500);
  assert.equal(scannedPages(lists).length,before+1,'only the page the person asked for');
  console.log('Load more beside the cap read one page; the list said it read 550, and the scan stayed stopped.');
  assert.deepEqual(errors,[]);await close();
 }
 {
  // Exactly 500 finished threads: the list ends there, so it reads as empty, without the limit sentence above it.
  const {page,errors,close}=await open(500,index=>index%2?'done':'closed');
  await page.goto(`${base}tests/thread-list.html#threads`);
  await page.getByText('No open threads.',{exact:true}).waitFor();
  assert.equal(await page.getByText('No open threads in the latest 500.').count(),0,'an ended list never reads as stopped short');
  assert.equal(await page.getByRole('button',{name:'Show all statuses',exact:true}).count(),1,'one way back to every status');
  console.log('A list that ends at 500 finished threads read as empty once, with no limit sentence and one way back.');
  assert.deepEqual(errors,[]);await close();
 }
 {
  // A search past the limit reads on into every page, so its own sentence says what the search found, not the limit's.
  const {page,errors,close}=await open(600,index=>index%2?'done':'closed');
  await page.goto(`${base}tests/thread-list.html#threads`);
  await page.getByText('No open threads in the latest 500.',{exact:true}).waitFor();
  await page.getByRole('textbox',{name:'Search threads'}).fill('nothing matches this');
  await page.getByText('No matching open threads.',{exact:true}).waitFor();
  assert.equal(await page.getByText('No open threads in the latest 500.').count(),0,'a search is not a list that stopped short');
  console.log('A search past the limit read every page and said what it found; the limit sentence went.');
  assert.deepEqual(errors,[]);await close();
 }
 {
  // Only finished threads: the list ends, says so, and offers every status.
  const {page,errors,close}=await open(120,index=>index%2?'done':'closed');
  await page.goto(`${base}tests/thread-list.html#threads`);
  await page.getByText('No open threads.',{exact:true}).waitFor();
  assert.equal(await page.getByText('No threads yet. Threads start when you ask Chief.').count(),0,'a team with finished threads is not a new team');
  // A search within Open that finds nothing offers every status too.
  await page.getByRole('textbox',{name:'Search threads'}).fill('Thread 11');
  await page.getByText('No matching open threads.',{exact:true}).waitFor();
  await page.getByRole('button',{name:'Show all statuses',exact:true}).click();
  await row(page,11).waitFor();
  await page.getByRole('textbox',{name:'Search threads'}).fill('');
  assert.ok((await waitForThreads(page,120,'every status lists every thread')).includes('Thread 119'));
  console.log('Only finished threads: "No open threads." once the list ended; a search offered Show all statuses, which listed them.');
  assert.deepEqual(errors,[]);await close();
 }
 {
  // Open has a second page; picking Done then loads every Done thread, none skipped.
  const {page,errors,close}=await open(160,index=>index%2?'done':'in_progress');
  await page.goto(`${base}tests/thread-list.html#threads`);
  await row(page,0).waitFor();
  await loadMore(page).waitFor();
  await pick(page,'Done');
  const done=await waitForThreads(page,80,'every Done thread is listed');
  assert.deepEqual(done,Array.from({length:80},(_,i)=>`Thread ${i*2+1}`),'every Done thread, newest first, and no other');
  assert.equal(await row(page,0).count(),0);
  console.log('Open with a second page, then Done: all 80 Done threads listed.');
  assert.deepEqual(errors,[]);await close();
 }
 {
  // A page the scan fails on shows its reason and Try again in place, never as an empty list.
  const {page,errors,control,close}=await open(350,index=>index>=300?'in_progress':index%2?'done':'closed');
  control.fail=true;
  await page.goto(`${base}tests/thread-list.html#threads`);
  const reason=page.locator('.thread-list').getByRole('alert').filter({hasText:'Fixture page failed.'});
  await reason.waitFor();
  assert.equal(await page.getByText('No open threads.').count(),0,'a failed page never reads as an empty list');
  control.fail=false;
  await page.locator('.thread-list').getByRole('button',{name:'Try again',exact:true}).click();
  // The press clears the reason before it asks for the page, so a reason still here means the press was lost, not that the scan stalled.
  await reason.waitFor({state:'detached'});
  await row(page,300).waitFor();
  assert.equal(await reason.count(),0,'a good load replaces the reason');
  console.log('A failed page during the open scan showed its reason and Try again in place; Try again reached the open threads.');
  assert.deepEqual(errors,[]);await close();
 }
 {
  // A page the person loads beside the failure answers it: the reason goes, and the scan reads on to the open threads.
  const {page,errors,control,close}=await open(350,index=>index>=300?'in_progress':index%2?'done':'closed');
  control.fail=true;
  await page.goto(`${base}tests/thread-list.html#threads`);
  const reason=page.locator('.thread-list').getByRole('alert').filter({hasText:'Fixture page failed.'});
  await reason.waitFor();
  control.fail=false;
  // The failed page's own load settles first: while a page is in flight the button is disabled, so this waits for the
  // enabled one rather than pressing beside it.
  await page.locator('button:enabled', {hasText: 'Load more threads'}).click();
  await row(page,300).waitFor();
  assert.equal(await reason.count(),0,'a good load clears the reason it passed');
  assert.equal(await page.getByText('Fixture page failed.').count(),0);
  console.log('Load more beside a failed page cleared the reason and the scan read on to the open threads.');
  assert.deepEqual(errors,[]);await close();
 }
 {
  // A reload whose cache holds only finished threads says it is loading, never a blank table.
  const {page,errors,control,close}=await open(120,index=>index%2?'done':'closed');
  await page.goto(`${base}tests/thread-list.html#threads`);
  await page.getByText('No open threads.',{exact:true}).waitFor();
  let release;control.hold=new Promise(done=>{release=done});
  const reached=new Promise(done=>{control.reached=done});
  await page.reload();
  // The list's request is held here, which is the state the pulse is for, so the case waits on the request itself and never on the text.
  await reached;
  await page.getByText('Loading threads…').first().waitFor();
  release();control.hold=null;control.reached=null;
  await page.getByText('No open threads.',{exact:true}).waitFor();
  console.log('A reload whose cache holds only finished threads showed the loading pulse, then the empty state.');
  assert.deepEqual(errors,[]);await close();
 }
 {
  // A cached reload whose first, cursorless poll fails without a refusal says why, with Try again, where the cached finished rows would be.
  const {page,errors,control,close}=await open(120,index=>index%2?'done':'closed');
  await page.goto(`${base}tests/thread-list.html#threads`);
  await page.getByText('No open threads.',{exact:true}).waitFor();
  control.failPoll=true;
  await page.reload();
  const reason=page.locator('.thread-list').getByRole('alert').filter({hasText:'Fixture poll failed.'});
  await reason.waitFor();
  assert.equal(await page.getByText('No open threads.',{exact:true}).count(),0,'a failed reload is not a list that ended');
  control.failPoll=false;
  await page.locator('.thread-list').getByRole('button',{name:'Try again',exact:true}).click();
  await reason.waitFor({state:'detached'});
  await page.getByText('No open threads.',{exact:true}).waitFor();
  assert.equal(await reason.count(),0,'a good load replaces the reason');
  console.log('A cached reload whose first poll failed said why with Try again, and Try again reached the empty state.');
  assert.deepEqual(errors,[]);await close();
 }
 {
  // Reset filters returns to Open, not to every status.
  const {page,errors,close}=await open(120,index=>index%2?'done':'in_progress');
  await page.goto(`${base}tests/thread-list.html#threads`);
  await row(page,0).waitFor();
  await pick(page,'Done');
  await row(page,1).waitFor();
  await page.getByRole('textbox',{name:'Search threads'}).fill('nothing matches this');
  await page.getByText('No matching threads.',{exact:true}).waitFor();
  await page.getByRole('button',{name:'Reset filters',exact:true}).click();
  await row(page,0).waitFor();
  assert.equal(await row(page,1).count(),0,'finished threads stay hidden after Reset filters');
  assert.equal((await status(page).innerText()).trim(),'Status: Open','the status filter reads Open again');
  console.log('Reset filters returned to Open: the open threads listed and the Done ones stayed hidden.');
  assert.deepEqual(errors,[]);await close();
 }
} finally {await browser.close();await server.close();}
