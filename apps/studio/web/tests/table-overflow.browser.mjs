// Content never spills into the next column: with long labels, nothing inside a table cell draws outside that
// cell's box, at any table width. Runs on the Threads list (grouped and not); add other shared tables here.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium, firefox, webkit } from 'playwright';
import { createServer } from 'vite';

const server=await createServer({root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const engine=process.env.ENGINE;
const browser=engine==='webkit'?await webkit.launch():engine==='firefox'?await firefox.launch():await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE||'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page=await browser.newPage();page.setDefaultTimeout(10000);
const project='11111111-1111-4111-8111-111111111111';
const LONG=process.env.LONG||'Waiting on Jeremiah Harvey and Demo teammate for a very long review';
const statuses=[
 {key:'waiting',label:LONG,detail:'Proposed knowledge for a decision that nobody has accepted yet, with a long reason line',action:{kind:'nudge',recipientId:'x',recipientName:'Jeremiah Harvey'}},
 {key:'needs_you',label:'Needs you',detail:null,action:null},
 {key:'done',label:'Done',detail:'A long reason line that also must stay inside its own Detail column',action:null},
];
const threads=statuses.map((status,n)=>({id:`thread-${n}`,title:`A thread with a rather long title that wraps onto a second line and then truncates after that ${n}`,creator:'Jeremiah Harvey',creatorId:'owner',stage:'In progress',state:'Working',updatedAt:'2026-11-24T23:00:00Z',orgId:'org',projectId:project,project:'System',version:1,phase:'discovery',revision:0,brief:'b',summary:'',pinned:false,teamWork:{attention:{stage:'In progress',state:'Working',waitingFor:null,status}},records:{artifacts:[],prototypes:[]},discussions:[],lastMessage:null}));
const filler=Array.from({length:60},(_,n)=>({...threads[1],id:`filler-${n}`,title:`Filler thread ${n}`,updatedAt:`2026-11-25T${String(10+n%12).padStart(2,'0')}:00:00Z`}));
threads.push(...filler);
const errors=[];page.on('pageerror',error=>errors.push(error.message));
const reply=(route,json)=>route.fulfill({status:200,json}).catch(()=>{});
await page.route('**/api/**',route=>{const path=new URL(route.request().url()).pathname;
 if(path==='/api/v1/threads')return reply(route,threads);
 if(path==='/api/v1/projects')return reply(route,[{id:project,name:'System',orgId:'org',canReadGit:true}]);
 return reply(route,[]);});
await page.route('**/auth/session',route=>reply(route,{user:{id:'owner',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org',name:'System',canManageOrganization:true}],projects:[{id:project,name:'System',orgId:'org',canReadGit:true}]}));
const base=server.resolvedUrls.local[0];let navigation=0;
/** Every element inside a cell must sit within the cell's box; returns the ones that do not. */
const spills=()=>page.locator('.thread-list table').evaluate(table=>{
 const out=[];
 for(const cell of table.querySelectorAll('td')){
  const box=cell.getBoundingClientRect();if(!box.width)continue;
  for(const el of cell.querySelectorAll('*')){const r=el.getBoundingClientRect();if(!r.width)continue;
   if(r.right>box.right+0.5||r.left<box.left-0.5)out.push(`${el.tagName}.${String(el.className).slice(0,40)} "${(el.textContent||'').slice(0,30)}" right ${Math.round(r.right)} > cell ${Math.round(box.right)}`);}
  if(cell.scrollWidth>cell.clientWidth+1)out.push(`cell scrolls: ${cell.scrollWidth}>${cell.clientWidth}`);
 }
 const t=table.getBoundingClientRect(),wrap=table.parentElement.getBoundingClientRect();if(t.right>wrap.right+0.5)out.push(`table wider than its wrapper: ${t.right}>${wrap.right}`);
 return out;});
try{
 const widths=process.env.SWEEP?Array.from({length:60},(_,i)=>1000+i*30):[2124,1800,1400,1100,900];
 for(const group of ['None','Status'])for(const width of widths){
  await page.setViewportSize({width,height:900});
  await page.addInitScript(g=>{try{localStorage.setItem('studio.thread-group',g)}catch{}},group);
  await page.goto(`${base}tests/thread-list.html?overflow=${++navigation}`);
  // All statuses, so the Done row with its long Detail line is listed and checked too.
  await page.getByRole('combobox',{name:'Filter thread status',exact:true}).click();
  await page.getByRole('option',{name:'All statuses',exact:true}).click();
  await page.keyboard.press('Escape');
  await page.locator('.thread-list tr.list-row').first().waitFor();
  if(process.env.SHOTS)await page.screenshot({path:`${process.env.SHOTS}/threads-${group}-${width}.png`});
  await page.locator('.thread-list tr.list-row',{hasText:'Waiting on'}).last().scrollIntoViewIfNeeded();await page.mouse.wheel(0,100000);await page.waitForTimeout(300);
  const found=await spills();
  assert.deepEqual(found,[],`Group ${group} at ${width}px: content spills out of its cell:\n${found.join('\n')}`);
  const pill=page.locator('.status-pill',{hasText:'Waiting on'}).first();
  assert.equal(await pill.locator('[title]').first().getAttribute('title'),LONG,'the full label is the tooltip');
 }
 // Other shared tables: any plain Badge in a TableCell truncates inside its column too.
 await page.setViewportSize({width:900,height:700});await page.goto(`${base}tests/thread-list.html?overflow=${++navigation}#system`);
 await page.evaluate(async()=>{
  const React=(await import('/node_modules/.vite/deps/react.js')).default;
  const {createRoot}=(await import('/node_modules/.vite/deps/react-dom_client.js')).default;
  const {Badge}=await import('/src/components/ui/badge.tsx');
  const {Table,TableBody,TableRow,TableCell}=await import('/src/components/ui/table.tsx');
  const h=React.createElement,mount=document.createElement('div');mount.id='badge-table';mount.style.cssText='width:360px;position:fixed;top:0;left:0;background:white;z-index:9999';document.body.append(mount);
  createRoot(mount).render(h(Table,{className:'thread-list-check'},h(TableBody,null,h(TableRow,null,h(TableCell,null,'Short'),h(TableCell,null,h(Badge,null,'A label that is much longer than its column can hold')),h(TableCell,null,h(Badge,null,'Another very long label'))))));
 });
 await page.locator('#badge-table td').first().waitFor();
 const badgeSpills=await page.locator('#badge-table table').evaluate(table=>[...table.querySelectorAll('td')].flatMap(cell=>{const box=cell.getBoundingClientRect();return [...cell.querySelectorAll('*')].filter(el=>el.getBoundingClientRect().right>box.right+0.5).map(el=>el.textContent);}));
 assert.deepEqual(badgeSpills,[],'plain Badges in table cells stay inside their cell');
 assert.ok(await page.locator('#badge-table [title]').count()>=2,'truncated badges carry their full text as a tooltip');
 assert.deepEqual(errors,[]);console.log('Table overflow: no cell content leaves its cell at 1400, 1100 and 900px, grouped or not.');
}catch(error){console.error((await page.locator('body').innerText()).slice(0,2000));throw error;}finally{await browser.close();await server.close();}

