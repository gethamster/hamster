import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { noToast, toastGone, toastWith } from './toasts.mjs';

const server = await createServer({root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser = await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page = await browser.newPage({viewport:{width:1280,height:920}});
await page.context().grantPermissions(['clipboard-read','clipboard-write']);
page.setDefaultTimeout(10000);
// iOS Safari zooms into a focused field under 16px; touch emulation makes the pointer coarse, as on a phone.
const touch=await page.context().newCDPSession(page);
const touchFieldSizes=async selector=>{
  await touch.send('Emulation.setTouchEmulationEnabled',{enabled:true,maxTouchPoints:1});
  try{return await page.locator(selector).evaluateAll(fields=>fields.map(field=>getComputedStyle(field).fontSize))}
  finally{await touch.send('Emulation.setTouchEmulationEnabled',{enabled:false})}
};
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
const calls=[]; const errors=[]; let deny=false; let listStatus=200; let listFailures=0; let moreStatus=200; let docStatus=200; let feedStatus=200; let actionStatus=200; let decideStatus=200; let createStatus=200; let projectsStatus=200;
page.on('pageerror',error=>errors.push(error.message));
const reply=(route,json,status=200)=>route.fulfill({status,contentType:'application/json',body:JSON.stringify(json)});
await page.route('**/auth/session',route=>reply(route,{user:{id:'user-1',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'System'}],projects:[{id:project,orgId:'org-1',name:'System'}]}));
await page.route('**/api/v1/projects?**',route=>projectsStatus===200?reply(route,[{id:project,name:'System'}]):reply(route,{},projectsStatus));
await page.route('**/api/v1/projects/*/knowledge/**',async route=>{
  const url=new URL(route.request().url());calls.push(url);
  if(deny)return reply(route,{error:'You don’t have access to this. Ask an admin of this instance for access.'},403);
  if(url.pathname.endsWith('/decisions')){
    if(decideStatus!==200)return reply(route,{error:'This proposal changed since you opened it. Refresh the page.'},decideStatus);
    const input=route.request().postDataJSON();rows.find(row=>row.id===input.fileId).standing=input.action==='accept'?'accepted':'historical';return reply(route,{fileId:input.fileId,action:input.action,reviewedRevision:input.revision,revision});
  }
  if(route.request().method()==='POST'&&url.pathname.endsWith('/knowledge/documents'))return reply(route,{error:'This project no longer accepts new knowledge.'},createStatus);
  const row=rows.find(row=>url.pathname.endsWith('/'+row.id));
  if(row&&docStatus!==200)return reply(route,{error:'Documents are being reindexed. Try again in a minute.'},docStatus);
  if(row)return reply(route,{revision,head:revision,canEdit:row.standing==='reference'||row.standing==='proposed',canDecide:true,document:{...row,content:`${row.snippet}\n\n## What this means\n\nKeep authoritative data with its owning component. Preserve project and principal identities.\n\n- Use existing authorization for each read and change.\n- Verify the affected user journey before delivery.`},links:{outgoing:[],backlinks:[],unresolved:[]},history:[{revision,path:row.path,actor:'Project owner',at:'2026-11-11T00:00:00Z'}],receipts:[]});
  if(moreStatus!==200&&Number(url.searchParams.get('offset')||0))return reply(route,{},moreStatus);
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
// `feedGate`: while set, a read of the vocabulary feed waits for it, so a test can hold it.
let feedGate=null;
const gate=()=>{let open;const promise=new Promise(resolve=>{open=resolve;});return {promise,open};};
await page.route(url=>url.pathname.startsWith('/api/v1/projects/')&&url.pathname.includes('/vocabulary'),async route=>{
  const url=new URL(route.request().url());
  if(route.request().method()==='POST'&&actionStatus===503)return reply(route,{error:'The change may have been saved. Refresh the page before trying again.'},503);
  if(route.request().method()==='POST')return actionStatus===200?reply(route,{}):reply(route,{error:'This term changed since you opened it. Refresh the page.'},actionStatus);
  if(url.pathname.endsWith('/changes')&&feedGate)await feedGate.promise;
  if(feedStatus!==200)return reply(route,feedStatus===403?{error:'You don’t have access to this. Ask an admin of this instance for access.'}:{},feedStatus);
  if(url.pathname.endsWith('/changes'))return reply(route,{changes:[change],canEdit:true});
  return reply(route,{paused:false,capture:true,lastRunAt:null,held:[],runs:[]});
});
const liveToastWith=text=>page.locator('[data-sonner-toast][data-removed="false"]').filter({hasText:text});
const painted=()=>page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
try{
  await page.goto(`${server.resolvedUrls.local[0]}tests/knowledge.html#knowledge&project=${project}`);
  await page.getByRole('table',{name:'Knowledge items'}).waitFor();
  await page.getByText('5 documents',{exact:true}).waitFor();
  assert.equal(await page.getByRole('button',{name:/The shared meaning/}).count(),0);
  // A failed Load more keeps the loaded page and reports in a toast.
  moreStatus=503;
  await page.getByRole('button',{name:'Load more',exact:true}).click();
  await toastWith(page, 'Studio is temporarily unavailable (503). Try again in a few minutes.').waitFor();
  assert.ok(await page.getByRole('button',{name:/Keep internal services private Only/}).isVisible(),'a failed Load more keeps the loaded page');
  assert.equal(await page.getByRole('button',{name:/Local development notes Start/}).count(),0);
  assert.equal(await page.getByRole('alert').count(),0,'a failed Load more replaces nothing');
  moreStatus=200;
  await page.getByRole('button',{name:'Load more',exact:true}).click();
  await page.getByRole('button',{name:/Local development notes Start/}).waitFor();
  // A short viewport scrolls the list's scroll region, leaving the library controls and the table's header row in place.
  for (const viewport of [{width:1280,height:480}, {width:390,height:600}]) {
    await page.setViewportSize(viewport);
    const scrolling = await page.locator('.knowledge-table').evaluate(table => {
      const scroller = table.closest('[data-scroll-region]');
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
    assert.ok(scrolling.tableScrolled, 'the list content has its own scroll area');
    assert.ok(scrolling.controlsStayed, 'filters remain visible while the table scrolls');
    assert.ok(scrolling.headerStayed, 'column headers remain at the top of the table while scrolling');
    assert.ok(scrolling.paneOverflow <= 1 && scrolling.pageOverflow <= 1, 'the library and page do not overflow');
    await page.locator('.knowledge-table').evaluate(table => { table.closest('[data-scroll-region]').scrollTop = 0; });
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
  await page.getByRole('button',{name:'More document actions',exact:true}).click();
  await page.getByRole('menuitem',{name:'Copy document ID',exact:true}).click();
  await toastWith(page, 'Document ID copied.').waitFor();
  assert.equal(await page.evaluate(()=>navigator.clipboard.readText()),id(1));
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
  // The decision sits on the Document tab under the one copy of the body, with no second tab to read it again on.
  await page.getByRole('button',{name:'Use as guidance',exact:true}).waitFor();
  assert.equal(await page.getByRole('button',{name:'Review proposal',exact:true}).count(),0,'no separate tab re-renders the document to decide on');
  assert.equal(await page.locator('.knowledge-document').getByText('A consistent handoff with the outcome, evidence, and remaining work.').count(),1,'the body shows once');
  // An edit not yet saved is not what a decision would record, so the decision waits for it.
  await page.getByRole('button',{name:'Document content'}).click();
  await page.getByRole('textbox',{name:'Document content'}).press('End');
  await page.keyboard.type(' Edited.');
  assert.ok(await page.getByRole('button',{name:'Use as guidance',exact:true}).isDisabled(),'an unsaved edit disables the decision');
  await page.getByRole('button',{name:'Use as guidance',exact:true}).waitFor();
  await page.waitForFunction(()=>![...document.querySelectorAll('button')].find(button=>button.textContent==='Use as guidance')?.disabled);
  // A reason over the limit is reported at the Reason field.
  const reason=page.getByRole('textbox',{name:'Reason (optional)'});
  assert.deepEqual(await touchFieldSizes('.document-review-note textarea'),['16px'],'the decision note is 16px on a touch screen');
  await reason.fill('é'.repeat(2001));
  await page.getByRole('button',{name:'Use as guidance',exact:true}).click();
  const reasonAlert=page.getByRole('alert').filter({hasText:'Keep the reason to 4,000 bytes or fewer.'});
  await reasonAlert.waitFor();
  assert.equal(await reason.getAttribute('aria-describedby'),await reasonAlert.getAttribute('id'));
  await reason.fill('');
  // A decision the server refuses is reported at the decision form, not in a toast.
  decideStatus=409;
  const refusedDecision=page.waitForResponse(response=>response.url().endsWith('/knowledge/decisions')&&response.status()===409);
  await page.getByRole('button',{name:'Use as guidance',exact:true}).click();
  await refusedDecision;
  const decisionAlert=page.getByRole('alert').filter({hasText:'This proposal changed since you opened it. Refresh the page.'});
  await decisionAlert.waitFor();
  assert.equal(await reason.getAttribute('aria-describedby'),await decisionAlert.getAttribute('id'));
  await painted();
  assert.equal(await reasonAlert.count(),0,'a new decision clears the earlier reason error');
  assert.equal(await toastWith(page, 'This proposal changed since you opened it.').count(),0,'a refused decision is not a toast');
  decideStatus=200;
  // A decision whose reload fails still shows its result, and a toast says the screen may be out of date.
  await page.waitForFunction(()=>![...document.querySelectorAll('[data-sonner-toast]')].some(toast=>toast.textContent.includes('Studio is temporarily unavailable')));
  listStatus=503;
  await page.getByRole('button',{name:'Use as guidance',exact:true}).click();
  await page.getByRole('button',{name:'Use as guidance',exact:true}).waitFor({state:'detached'});
  // Accepted guidance reads as title and body; stopping it sits in the collapsed Guidance settings.
  assert.equal(await reason.isVisible(),false,'an accepted document shows no Reason box until Guidance settings is opened');
  await page.getByRole('button',{name:'Guidance settings',exact:true}).click();
  await page.getByRole('button',{name:'Stop using as guidance',exact:true}).waitFor();
  const knowledgeReload=toastWith(page, 'Changes saved, but the latest knowledge could not be loaded. Refresh to see it.');
  await knowledgeReload.waitFor();
  assert.equal(await knowledgeReload.locator('[data-description]').innerText(),'Studio is temporarily unavailable (503). Try again in a few minutes.');
  assert.equal(await decisionAlert.count(),0,'a recorded decision clears the earlier failure');
  listStatus=200;
  // A decision whose list and document reloads both fail shows the one warning, and no document failure beside it.
  await page.waitForFunction(()=>!document.querySelector('[data-sonner-toast]'));
  listStatus=503;docStatus=500;
  const failedDocumentReload=page.waitForResponse(response=>response.url().endsWith(id(3))&&response.status()===500);
  const failedListReload=page.waitForResponse(response=>response.url().includes('/knowledge/')&&response.status()===503);
  await page.getByRole('button',{name:'Stop using as guidance',exact:true}).click();
  await failedDocumentReload;await failedListReload;
  await knowledgeReload.waitFor();
  await painted();
  assert.equal(await page.locator('[data-sonner-toast][data-removed="false"]').count(),1,'a decision whose reloads fail shows one toast');
  assert.equal(await liveToastWith('Changes saved, but the latest knowledge could not be loaded. Refresh to see it.').count(),1,'the one toast is the reload warning');
  assert.equal(await knowledgeReload.locator('[data-description]').innerText(),'Documents are being reindexed. Try again in a minute.');
  listStatus=200;docStatus=200;
  await page.getByRole('button',{name:'Knowledge',exact:true}).click();
  assert.equal(await page.getByRole('textbox',{name:'Search knowledge'}).inputValue(),'handoffs');
  await page.getByRole('button',{name:'Clear filters',exact:true}).click();
  await page.getByRole('button',{name:'Display',exact:true}).click();
  await page.getByRole('button',{name:'Cards',exact:true}).click();
  await page.keyboard.press('Escape');
  await page.getByText('5 documents',{exact:true}).waitFor();
  await page.locator('.knowledge-card').nth(3).waitFor();
  // Opening a cached document whose refetch fails keeps the document and reports in a toast.
  docStatus=500;
  const failedOpen=page.waitForResponse(response=>response.url().endsWith(id(1))&&response.status()===500);
  await page.locator('.knowledge-card').filter({hasText:'Keep internal services private'}).click();
  await failedOpen;
  await page.locator('[data-sonner-toast][data-type="error"]').filter({hasText:'Documents are being reindexed. Try again in a minute.'}).waitFor();
  assert.ok(await page.getByRole('group',{name:'Knowledge document views'}).isVisible(),'a failed refetch keeps the opened document');
  assert.equal(await page.getByRole('alert').count(),0,'a failed refetch of a shown document replaces nothing');
  docStatus=200;
  await page.getByRole('button',{name:'Knowledge',exact:true}).click();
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
  listFailures=0;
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
  // An action whose outcome is not known says so above the feed, never in a toast; the next action clears it.
  // The earlier steps' toasts expire first, so any toast seen is this action's.
  await toastGone(page,'',{timeout:6000});
  actionStatus=503;
  await notATerm.click();
  await feed.locator('.uncertain-line[role="alert"]').filter({hasText:'The change may have been saved.'}).waitFor();
  await noToast(page,'an action whose outcome is not known shows inline, not in a toast');
  // A feed read sent before an unknown outcome and answered after it leaves the line; the next read sent after it clears it.
  const vocabularyUncertain=feed.locator('.uncertain-line[role="alert"]').filter({hasText:'The change may have been saved.'});
  actionStatus=200;feedGate=gate();
  const heldRead=page.waitForRequest(request=>request.url().endsWith('/vocabulary/changes')&&request.method()==='GET');
  await notATerm.click();
  await heldRead;
  actionStatus=503;
  await notATerm.click();
  await vocabularyUncertain.waitFor();
  const heldAnswer=page.waitForResponse(response=>response.url().endsWith('/vocabulary/changes')&&response.status()===200);
  feedGate.open();feedGate=null;
  await heldAnswer;await painted();
  assert.equal(await vocabularyUncertain.count(),1,'a feed read sent before the outcome leaves its line');
  const toggleKnowledge=()=>page.evaluate(()=>document.querySelector('[data-fixture="toggle-active"]').click());
  const laterRead=page.waitForResponse(response=>response.url().endsWith('/vocabulary/changes')&&response.status()===200);
  await toggleKnowledge();await painted();await toggleKnowledge();
  await laterRead;
  await vocabularyUncertain.waitFor({state:'detached'});
  // An action that fails toasts and leaves no inline alert.
  actionStatus=409;
  await notATerm.click();
  await toastWith(page, 'This term changed since you opened it. Refresh the page.').waitFor();
  assert.equal(await page.getByRole('alert').count(),0,'an action failure is a toast only');
  // A correction the server refuses is reported at its form.
  await feed.getByRole('button',{name:'Correct',exact:true}).click();
  assert.deepEqual(await touchFieldSizes('form.vocabulary-correct input, form.vocabulary-correct textarea'),['16px','16px','16px','16px'],'the correction form is 16px on a touch screen');
  await feed.getByRole('button',{name:'Save correction',exact:true}).click();
  const correctAlert=feed.getByRole('alert').filter({hasText:'This term changed since you opened it. Refresh the page.'});
  await correctAlert.waitFor();
  assert.equal(await feed.locator('form.vocabulary-correct').getAttribute('aria-describedby'),await correctAlert.getAttribute('id'));
  // A correction whose outcome is not known is said at its form too, as on main: no toast and no line above the feed.
  actionStatus=503;
  await feed.getByRole('button',{name:'Save correction',exact:true}).click();
  const correctUncertain=feed.locator('form.vocabulary-correct').getByRole('alert').filter({hasText:'The change may have been saved.'});
  await correctUncertain.waitFor();
  assert.equal(await feed.locator('form.vocabulary-correct').getAttribute('aria-describedby'),await correctUncertain.getAttribute('id'));
  assert.equal(await feed.locator('.uncertain-line').count(),0,'a correction’s unknown outcome is not shown above the feed');
  assert.equal(await toastWith(page,'The change may have been saved.').count(),0,'a correction’s unknown outcome does not toast');
  actionStatus=409;
  await feed.getByRole('button',{name:'Cancel',exact:true}).click();
  // A successful action dismisses the earlier action failure.
  await notATerm.click();
  const actionFailure=liveToastWith('This term changed since you opened it. Refresh the page.');
  await actionFailure.waitFor();
  actionStatus=200;
  const succeededAction=page.waitForResponse(response=>response.url().endsWith('/not-a-term')&&response.status()===200);
  const reloadedFeed=page.waitForResponse(response=>response.url().endsWith('/vocabulary/changes')&&response.status()===200);
  await notATerm.click();
  await succeededAction;await reloadedFeed;
  // Dismissal must land well before the toast's own 4-second timer would remove it.
  await actionFailure.waitFor({state:'detached',timeout:2000});
  // A reload that fails after a successful action keeps the feed exactly as it was,
  // and a toast says the feed may be out of date.
  await page.waitForFunction(()=>![...document.querySelectorAll('[data-sonner-toast]')].some(toast=>toast.textContent.includes('Studio is temporarily unavailable')));
  feedStatus=503;
  const entriesBefore=await feed.getByRole('listitem').count();
  const failedReload=page.waitForResponse(response=>response.url().includes('/vocabulary/changes')&&response.status()===503);
  await notATerm.click();
  await failedReload;
  const vocabularyReload=toastWith(page, 'Change saved, but the latest vocabulary changes could not be loaded. Refresh to see them.');
  await vocabularyReload.waitFor();
  assert.equal(await vocabularyReload.locator('[data-description]').innerText(),'Studio is temporarily unavailable (503). Try again in a few minutes.');
  assert.equal(await feed.getByRole('listitem').count(),entriesBefore,'a failed reload adds no entry the server did not return');
  assert.equal(await feed.getByRole('button',{name:'Owner marked as not a term Project',exact:true}).count(),0,'the client makes no feed entry of its own');
  assert.ok(await feedItem.isVisible(),'a failed reload keeps the feed on screen');
  assert.equal(await feed.getByRole('status').filter({hasText:'Learning is on.'}).count(),1);
  assert.equal(await page.getByRole('alert').count(),0,'a failed reload with the feed on screen replaces nothing');
  // A reload that is refused drops the feed and shows the refusal in its place.
  feedStatus=403;
  await notATerm.click();
  await feed.getByRole('alert').filter({hasText:'You don’t have access to this. Ask an admin of this instance for access.'}).waitFor();
  assert.equal(await feedItem.count(),0,'a refusal drops the feed');
  assert.equal(await feed.getByRole('status').count(),0,'a refusal drops the learning status');
  feedStatus=200;
  await page.getByRole('button',{name:'Close vocabulary changes',exact:true}).click();
  // Import problems and a refused create are reported at the Knowledge editor's form, not in a toast.
  await page.getByRole('button',{name:'Add knowledge',exact:true}).click();
  const editor=page.locator('form.knowledge-editor');
  const importInput=editor.locator('input[type=file]');
  const editorAlert=editor.getByRole('alert');
  await importInput.setInputFiles({name:'notes.pdf',mimeType:'application/pdf',buffer:Buffer.from('%PDF')});
  await editorAlert.filter({hasText:'Choose a Markdown or text document.'}).waitFor();
  await importInput.setInputFiles({name:'notes.md',mimeType:'text/markdown',buffer:Buffer.from([0xff,0xfe,0xfd])});
  await editorAlert.filter({hasText:'Save the file as UTF-8 and try again.'}).waitFor();
  await page.evaluate(()=>{const read=File.prototype.arrayBuffer;File.prototype.arrayBuffer=function(){File.prototype.arrayBuffer=read;return Promise.reject(new DOMException('The file could not be read.','NotReadableError'));};});
  await importInput.setInputFiles({name:'notes.md',mimeType:'text/markdown',buffer:Buffer.from('# Notes')});
  await editorAlert.filter({hasText:'Studio couldn’t finish that. Refresh the page.'}).waitFor();
  assert.equal(await editor.getAttribute('aria-describedby'),await editorAlert.getAttribute('id'));
  await painted();
  assert.equal(await toastWith(page, 'Studio couldn’t finish that.').count(),0,'a file-read failure is not a toast');
  await importInput.setInputFiles({name:'Handoff notes.md',mimeType:'text/markdown',buffer:Buffer.from('Every handoff names its outcome.')});
  await editor.getByText('Every handoff names its outcome.').waitFor();
  assert.equal(await editorAlert.count(),0,'a good import clears the earlier problem');
  createStatus=422;
  const refusedCreate=page.waitForResponse(response=>response.url().endsWith('/knowledge/documents')&&response.request().method()==='POST');
  await editor.getByRole('button',{name:'Add',exact:true}).click();
  await refusedCreate;
  await editorAlert.filter({hasText:'This project no longer accepts new knowledge.'}).waitFor();
  assert.equal(await editor.getAttribute('aria-describedby'),await editorAlert.getAttribute('id'));
  await painted();
  assert.equal(await toastWith(page, 'This project no longer accepts new knowledge.').count(),0,'a refused create is not a toast');
  createStatus=200;
  await editor.getByRole('button',{name:'Close knowledge',exact:true}).click();
  // A project fetch that fails while the session's projects are on screen keeps the library and shows nothing.
  projectsStatus=503;
  const failedProjects=page.waitForResponse(response=>response.url().includes('/api/v1/projects?')&&response.status()===503);
  await page.reload();
  await failedProjects;
  await page.getByText('5 documents',{exact:true}).waitFor();
  await painted();
  assert.equal(await page.getByRole('alert').count(),0,'a failed project fetch with projects on screen shows nothing');
  projectsStatus=200;
  deny=true;
  await page.getByRole('textbox',{name:'Search knowledge'}).fill('private');
  await page.getByRole('alert').waitFor();
  assert.equal(await page.locator('.knowledge-card').count(),0,'access errors hide stale content');
  assert.deepEqual(errors,[]);
  console.log('Knowledge filtering, pagination, cache reuse, review invalidation, URL state, responsive icons, failure placement and access errors passed.');
}finally{await browser.close();await server.close();}
