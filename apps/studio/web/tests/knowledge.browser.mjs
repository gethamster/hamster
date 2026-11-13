import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser = await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page = await browser.newPage({viewport:{width:1280,height:920}});
page.setDefaultTimeout(10000);
const project='11111111-1111-4111-8111-111111111111';
const revision='22222222-2222-4222-8222-222222222222';
const id=n=>`33333333-3333-4333-8333-${String(n).padStart(12,'0')}`;
const rows=[
  ['Keep internal services private','Decision','accepted','Only the authenticated, user-facing host is exposed publicly.'],
  ['Knowledge review and acceptance','Reference','reference','How proposals become guidance that agents can follow.'],
  ['Make project handoffs easier to follow across long-running work','Proposal','proposed','A consistent handoff with the outcome, evidence, and remaining work.'],
  ['Studio owns durable workspace state','Decision','accepted','Ownership of project state, authorization, and conversation history.'],
  ['Local development notes','Reference','reference','Start a local environment and verify the affected user journey.'],
  ['Project','term','reference','The shared meaning of a project and its identity.'],
].map(([title,type,standing,snippet],i)=>({id:id(i+1),title,type,standing,snippet,revision,path:`documents/${i+1}.md`}));
const calls=[]; const errors=[]; let deny=false; let listStatus=200; let listFailures=0; let feedStatus=200; let actionStatus=200;
page.on('pageerror',error=>errors.push(error.message));
const reply=(route,json,status=200)=>route.fulfill({status,contentType:'application/json',body:JSON.stringify(json)});
await page.route('**/auth/session',route=>reply(route,{user:{id:'user-1',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'System'}],projects:[{id:project,orgId:'org-1',name:'System'}]}));
await page.route('**/api/v1/projects?**',route=>reply(route,[{id:project,name:'System'}]));
await page.route('**/api/v1/projects/*/knowledge/**',async route=>{
  const url=new URL(route.request().url());calls.push(url);
  if(deny)return reply(route,{error:'You don’t have access to this. Ask an organization admin for access.'},403);
  if(url.pathname.endsWith('/decisions')){
    const input=route.request().postDataJSON();rows.find(row=>row.id===input.fileId).standing=input.action==='accept'?'accepted':'historical';return reply(route,{});
  }
  const row=rows.find(row=>url.pathname.endsWith('/'+row.id));
  if(row)return reply(route,{revision,head:revision,canEdit:row.standing==='reference',canDecide:true,document:{...row,content:`${row.snippet}\n\n## What this means\n\nKeep authoritative data with its owning component. Preserve project and principal identities.\n\n- Use existing authorization for each read and change.\n- Verify the affected user journey before delivery.`},links:{outgoing:[],backlinks:[],unresolved:[]},history:[{revision,path:row.path,actor:'Project owner',at:'2026-11-11T00:00:00Z'}],receipts:[]});
  if(listStatus!==200){listFailures++;return reply(route,{},listStatus);}
  let found=rows.filter(row=>url.searchParams.get('includeSystem')==='true'||row.type!=='term');
  const types=url.searchParams.get('type')?.split(',');if(types)found=found.filter(row=>types.includes(row.type.toLowerCase()));
  const statuses=url.searchParams.get('standing')?.split(',');if(statuses)found=found.filter(row=>statuses.includes(row.standing));
  const query=url.searchParams.get('q')?.toLowerCase();if(query)found=found.filter(row=>(row.title+' '+row.snippet).toLowerCase().includes(query));
  const offset=Number(url.searchParams.get('offset')||0);
  if(offset)assert.equal(url.searchParams.get('revision'),revision);
  const slice=found.slice(offset,offset+4);
  return reply(route,{revision,types:['decision','proposal','reference','term'],total:found.length,nextOffset:offset+4<found.length?offset+4:null,[query?'results':'documents']:slice});
});
const change={id:id(90),termId:id(6),operation:'create',origin:'agent',summary:{preferred:'Project',definition:'The shared meaning of a project.'},evidenceCount:0,at:'2026-11-11T00:00:00Z',by:'System vocabulary'};
await page.route(url=>url.pathname.startsWith('/api/v1/projects/')&&url.pathname.includes('/vocabulary'),route=>{
  const url=new URL(route.request().url());
  if(route.request().method()==='POST')return actionStatus===200?reply(route,{}):reply(route,{error:'This term changed since you opened it. Refresh the page.'},actionStatus);
  if(feedStatus!==200)return reply(route,feedStatus===403?{error:'You don’t have access to this. Ask an organization admin for access.'}:{},feedStatus);
  if(url.pathname.endsWith('/changes'))return reply(route,{changes:[change],canEdit:true});
  return reply(route,{paused:false,capture:true,lastRunAt:null,held:[],runs:[]});
});
const toastWith=text=>page.locator('[data-sonner-toast]').filter({hasText:text});
const painted=()=>page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
try{
  await page.goto(`${server.resolvedUrls.local[0]}tests/knowledge.html#knowledge&project=${project}`);
  await page.getByRole('table',{name:'Knowledge items'}).waitFor();
  await page.getByText('5 documents',{exact:true}).waitFor();
  assert.equal(await page.getByRole('button',{name:/The shared meaning/}).count(),0);
  await page.getByRole('button',{name:'Load more',exact:true}).click();
  await page.getByRole('button',{name:/Local development notes Start/}).waitFor();
  // A short viewport must scroll the table, leaving the library controls in place.
  for (const viewport of [{width:1280,height:480}, {width:390,height:600}]) {
    await page.setViewportSize(viewport);
    const scrolling = await page.locator('.knowledge-table').evaluate(table => {
      const scroller = table.parentElement;
      const library = table.closest('[data-panel-id="library"]');
      const controls = library.querySelector('.list-panel-toolbar');
      const top = controls.getBoundingClientRect().top;
      scroller.scrollTop = scroller.scrollHeight;
      return {
        tableScrolled: scroller.scrollTop > 0,
        controlsStayed: controls.getBoundingClientRect().top === top,
        headerStayed: Math.abs(table.tHead.getBoundingClientRect().top - scroller.getBoundingClientRect().top) < 1,
        paneOverflow: library.querySelector('.pane-content').scrollHeight - library.querySelector('.pane-content').clientHeight,
        pageOverflow: document.documentElement.scrollHeight - window.innerHeight,
      };
    });
    assert.ok(scrolling.tableScrolled, 'the table has its own scroll area');
    assert.ok(scrolling.controlsStayed, 'filters remain visible while the table scrolls');
    assert.ok(scrolling.headerStayed, 'column headers remain at the top of the table while scrolling');
    assert.ok(scrolling.paneOverflow <= 1 && scrolling.pageOverflow <= 1, 'the library and page do not overflow');
    await page.locator('.knowledge-table').evaluate(table => { table.parentElement.scrollTop = 0; });
    if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-scroll-${viewport.width}.png`});
  }
  await page.setViewportSize({width:1280,height:920});
  const alignment = await page.locator('.knowledge-table-title').evaluateAll(buttons=>buttons.map(button=>{
    const icon=button.querySelector('.knowledge-icon svg').getBoundingClientRect();
    const title=button.querySelector('.knowledge-title-content > span');
    return Math.abs(icon.y+icon.height/2-title.getBoundingClientRect().y-parseFloat(getComputedStyle(title).lineHeight)/2);
  }));
  assert.ok(alignment.every(offset=>offset<1), 'icons align to the first title line');
  if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-table.png`});
  const open=page.getByRole('button',{name:/Keep internal services private Only/});
  await open.focus();await open.click();
  await page.getByRole('group',{name:'Knowledge document views'}).waitFor();
  assert.equal(calls.filter(url=>url.pathname.endsWith(id(1))).length,1,'focus prefetch and opening share one request');
  await page.getByRole('button',{name:'Links',exact:true}).click();
  await page.getByText('No linked documents.').waitFor();
  await page.getByRole('button',{name:'Document',exact:true}).click();
  await page.mouse.move(0,0);
  if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-reader.png`});
  await page.getByRole('button',{name:'Knowledge',exact:true}).click();
  await open.click();
  await page.getByRole('group',{name:'Knowledge document views'}).waitFor();
  assert.equal(calls.filter(url=>url.pathname.endsWith(id(1))).length,1,'reopening uses the fresh document cache');
  await page.getByRole('button',{name:'Knowledge',exact:true}).click();
  await page.getByRole('checkbox',{name:'Include system knowledge'}).check();
  await page.getByText('6 documents',{exact:true}).waitFor();
  await page.getByRole('combobox',{name:'Filter knowledge type'}).click();
  await page.getByRole('option',{name:'Vocabulary',exact:true}).click();
  await page.keyboard.press('Escape');
  await page.getByText('1 document',{exact:true}).waitFor();
  assert.ok(page.url().includes('type=term'));
  await page.getByRole('button',{name:'Clear filters',exact:true}).click();
  await page.getByRole('checkbox',{name:'Include system knowledge'}).uncheck();
  const before=calls.filter(url=>url.pathname.endsWith('/search')).length;
  await page.getByRole('textbox',{name:'Search knowledge'}).fill('handoffs');
  await page.getByText('1 document',{exact:true}).waitFor();
  assert.equal(calls.filter(url=>url.pathname.endsWith('/search')).length,before+1);
  await page.getByRole('button',{name:/Make project handoffs easier/}).click();
  await page.getByRole('button',{name:'Review proposal',exact:true}).click();
  await page.getByRole('button',{name:'Use as guidance',exact:true}).click();
  await page.getByRole('button',{name:'Guidance',exact:true}).waitFor();
  await page.getByRole('button',{name:'Knowledge',exact:true}).click();
  assert.equal(await page.getByRole('textbox',{name:'Search knowledge'}).inputValue(),'handoffs');
  await page.getByRole('button',{name:'Clear filters',exact:true}).click();
  await page.getByRole('button',{name:'Display',exact:true}).click();
  await page.getByRole('button',{name:'Cards',exact:true}).click();
  await page.keyboard.press('Escape');
  await page.getByText('5 documents',{exact:true}).waitFor();
  await page.locator('.knowledge-card').nth(3).waitFor();
  await page.mouse.move(0,0);
  if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-cards.png`});
  // First-line icon alignment is measured, including a wrapping title.
  await page.setViewportSize({width:390,height:844});
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
  for(const element of await page.locator('.knowledge-icon svg').all()) {
    const box=await element.boundingBox();if(box)assert.equal(Math.round(box.width),16);
  }
  if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-mobile.png`});
  await page.locator('html').evaluate(el=>el.classList.add('dark'));
  await page.waitForFunction(()=>{const c=getComputedStyle(document.querySelector('.knowledge-card')).backgroundColor;return c===getComputedStyle(document.documentElement).getPropertyValue('--card').trim()});
  if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-dark.png`,animations:'disabled'});
  await page.getByRole('textbox',{name:'Search knowledge'}).fill('no matching document');
  await page.getByText('No matching knowledge. Change or clear the filters.').waitFor();
  await page.getByRole('button',{name:'Clear filters',exact:true}).click();
  await page.getByText('5 documents',{exact:true}).waitFor();
  await page.setViewportSize({width:1280,height:920});
  // A focus refetch that fails while the list is on screen keeps the list and shows nothing.
  listStatus=503;
  await page.evaluate(()=>window.dispatchEvent(new Event('visibilitychange')));
  await page.waitForFunction(()=>document.querySelector('.knowledge-result-count')?.textContent.includes('Updating'));
  await page.getByText('5 documents',{exact:true}).waitFor();
  assert.ok(listFailures>=2,'the refetch and its retry both failed');
  assert.ok(await page.locator('.knowledge-card').count()>0,'a failed refetch keeps the list on screen');
  assert.equal(await page.getByRole('alert').count(),0,'a failed refetch with the list on screen shows nothing');
  listStatus=200;
  const feed=page.locator('section.vocabulary-changes');
  const feedItem=feed.getByRole('button',{name:'System vocabulary learned Project',exact:true});
  const notATerm=feed.getByRole('button',{name:'Not a term',exact:true});
  // A first load that fails shows the reason in place of the feed.
  feedStatus=503;
  await page.getByRole('button',{name:'Vocabulary changed',exact:true}).click();
  await feed.getByRole('alert').filter({hasText:'Studio is temporarily unavailable (503). Try again in a few minutes.'}).waitFor();
  assert.equal(await feedItem.count(),0);
  feedStatus=200;
  await page.getByRole('button',{name:'Close vocabulary changes',exact:true}).click();
  await page.getByRole('button',{name:'Vocabulary changed',exact:true}).click();
  await feedItem.waitFor();
  // An action that fails toasts and leaves no inline alert.
  actionStatus=409;
  await notATerm.click();
  await toastWith('This term changed since you opened it. Refresh the page.').waitFor();
  assert.equal(await page.getByRole('alert').count(),0,'an action failure is a toast only');
  actionStatus=200;
  // A reload after an action that fails while the feed is on screen keeps the feed and shows nothing.
  feedStatus=503;
  const failedReload=page.waitForResponse(response=>response.url().includes('/vocabulary/changes')&&response.status()===503);
  await notATerm.click();
  await failedReload;await painted();
  assert.ok(await feedItem.isVisible(),'a failed reload keeps the feed on screen');
  assert.equal(await feed.getByRole('status').filter({hasText:'Learning is on.'}).count(),1);
  assert.equal(await page.getByRole('alert').count(),0,'a failed reload with the feed on screen shows nothing');
  assert.equal(await toastWith('Studio is temporarily unavailable').count(),0,'a reload never toasts');
  // A reload that is refused drops the feed and shows the refusal in its place.
  feedStatus=403;
  await notATerm.click();
  await feed.getByRole('alert').filter({hasText:'You don’t have access to this. Ask an organization admin for access.'}).waitFor();
  assert.equal(await feedItem.count(),0,'a refusal drops the feed');
  assert.equal(await feed.getByRole('status').count(),0,'a refusal drops the learning status');
  feedStatus=200;
  await page.getByRole('button',{name:'Close vocabulary changes',exact:true}).click();
  deny=true;
  await page.getByRole('textbox',{name:'Search knowledge'}).fill('private');
  await page.getByRole('alert').waitFor();
  assert.equal(await page.locator('.knowledge-card').count(),0,'access errors hide stale content');
  assert.deepEqual(errors,[]);
  console.log('Knowledge filtering, pagination, cache reuse, review invalidation, URL state, responsive icons, failure placement and access errors passed.');
}finally{await browser.close();await server.close();}
