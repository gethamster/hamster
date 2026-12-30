import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { toastWith } from './toasts.mjs';
import { KNOWLEDGE_LIST_STALE_TIME_MS } from '../src/knowledge.mjs';

const server = await createServer({root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser = await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page = await browser.newPage({viewport:{width:1280,height:920}});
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
const previousRevision='22222222-2222-4222-8222-222222222221';
const contractSnapshot='22222222-2222-4222-8222-222222222223';
const oldSnapshot='22222222-2222-4222-8222-222222222220';
const id=n=>`33333333-3333-4333-8333-${String(n).padStart(12,'0')}`;
const rows=[
  ['Keep internal services private','Decision','accepted','Only the authenticated, user-facing host is exposed publicly.'],
  ['Knowledge review and acceptance','Reference','reference','How proposals become guidance that agents can follow.'],
  ['Make project handoffs easier to follow across long-running work, so whoever picks up a thread next sees the outcome, the evidence and what is left','Proposal','proposed','A consistent handoff with the outcome, evidence, and remaining work.'],
  ['Studio owns durable workspace state','Decision','accepted','Ownership of project state, authorization, and conversation history.'],
  ['Local development notes','Reference','reference','Start a local environment and verify the affected user journey.'],
  ['Project','term','reference','The shared meaning of a project and its identity.'],
].map(([title,type,standing,snippet],i)=>({id:id(i+1),title,type,standing,snippet,revision,path:`documents/${i+1}.md`,...(i===1&&{updatedAt:new Date(Date.now()-130*60_000).toISOString()})}));
const calls=[]; const errors=[]; const creates=[]; const edits=[]; const decisions=[]; let deny=false; let listStatus=200; let listFailures=0; let moreStatus=200; let docStatus=200; let decideStatus=200; let createStatus=200; let projectsStatus=200; let patchHeld=null; let patchRefused=false;
page.on('pageerror',error=>errors.push(error.message));
const reply=(route,json,status=200)=>route.fulfill({status,contentType:'application/json',body:JSON.stringify(json)});
await page.route('**/auth/session',route=>reply(route,{user:{id:'user-1',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'System'}],projects:[{id:project,orgId:'org-1',name:'System'}]}));
await page.route('**/api/v1/projects?**',route=>projectsStatus===200?reply(route,[{id:project,name:'System'}]):reply(route,{},projectsStatus));
await page.route('**/api/v1/projects/*/knowledge/**',async route=>{
  const url=new URL(route.request().url());calls.push(url);
  if(deny)return reply(route,{error:'You don’t have access to this. Ask an admin of this instance for access.'},403);
  if(url.pathname.endsWith('/decisions')){
    if(decideStatus!==200)return reply(route,{error:'This proposal changed since you opened it. Refresh the page.'},decideStatus);
    const input=route.request().postDataJSON();decisions.push(input);const row=rows.find(row=>row.id===input.fileId);
    // The server accepts Reject on an accepted version and records its canonical retirement.
    const action=input.action==='reject'&&row?.standing==='accepted'?'retire':input.action;
    if(row){row.standing=action==='accept'?'accepted':'historical';row.status={accept:'accepted',reject:'rejected',retire:'retired'}[action];}
    return reply(route,{fileId:input.fileId,action,reviewedRevision:input.revision,revision,
      buildStatus:input.build?.destination==='local'?'Build queued for your local agent.':undefined});
  }
  if(route.request().method()==='POST'&&url.pathname.endsWith('/knowledge/documents')){
    const input=route.request().postDataJSON();creates.push(input);
    if(createStatus===422)return reply(route,{error:'This project no longer accepts new knowledge.'},422);
    if(!rows.some(row=>row.id===input.id))rows.push({id:input.id,title:input.title,type:'note',standing:'reference',snippet:input.content,content:input.content,revision,path:`notes/${input.id}.md`});
    if(createStatus===503)return reply(route,{error:'The save may have completed. Retry to check before changing the document.'},503);
    return reply(route,{id:input.id});
  }
  const row=rows.find(row=>url.pathname.endsWith('/'+row.id));
  if(row&&route.request().method()==='PATCH'){
    const input=route.request().postDataJSON();edits.push(input);
    if(patchHeld){await patchHeld;return reply(route,{error:'The save may have completed. Retry to check.'},503);}
    if(patchRefused)return reply(route,{error:'This edit was refused.'},400);
    row.title=input.title;row.content=input.content;row.snippet=input.content;
    return reply(route,{revision});
  }
  if(row&&docStatus!==200)return reply(route,{error:'Documents are being reindexed. Try again in a minute.'},docStatus);
  const discussion=row?.id===id(1)?[
    {entryId:'review',at:'2026-11-11T01:00:00Z',kind:'comment',body:'The newer rule changes the public host.',data:{evidence:id(4)}},
    {entryId:'earlier',at:'2026-11-10T00:00:00Z',kind:'comment',body:'Already addressed.',data:{evidence:id(4)}},
    {entryId:'ordinary',at:'2026-11-11T02:00:00Z',kind:'comment',body:'Ordinary comment.',data:{}},
  ]:[];
  if(row && url.searchParams.get('revision')===oldSnapshot) return reply(route,{
    revision:oldSnapshot,head:revision,document:{...row,revision:oldSnapshot,content:'Guidance outside the history window.'}
  });
  if(row)return reply(route,{revision:url.searchParams.get('revision')??revision,head:revision,historyComplete:true,discussion,
    contractUses:row.id===id(1)?[{title:'Restrict the deployment endpoint',obligation:'Check private access',status:'needs_evidence',revision:contractSnapshot,documentRevision:previousRevision,url:`/projects/${project}/changes/submission:${id(20)}?tab=evidence&obligation=check%2Faccess`}]:[],
    build:row.standing==='proposed'||row.id===id(4)?{threadId:id(8),local:row.id===id(3)}:undefined,
    canEdit:row.standing==='reference'||row.standing==='proposed',canDecide:row.id!==id(1),document:{...row,content:row.id===id(1)&&url.searchParams.get('revision')===previousRevision?'Previous guidance.':row.content??`${row.snippet}\n\n## What this means\n\nKeep authoritative data with its owning component. Preserve project and principal identities.\n\n- Use existing authorization for each read and change.\n- Verify the affected user journey before delivery.`},pending:row.id===id(4)?{id:id(40),revision,content:'Proposed updated ownership.'}:undefined,links:{outgoing:[],backlinks:[],unresolved:[]},history:[{revision,path:row.path,actor:'Project owner',actorId:'user-1',at:'2026-11-11T00:00:00Z'},...([id(1),id(4)].includes(row.id)?[{revision:previousRevision,path:row.path,actor:'Contributor',actorId:'user-2',at:'2026-11-10T00:00:00Z'}]:[])],receipts:[]});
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
const liveToastWith=text=>page.locator('[data-sonner-toast][data-removed="false"]').filter({hasText:text});
const painted=()=>page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
async function documentStatus(state, label, buttons) {
  const footer=page.locator('.knowledge-document footer');
  await footer.getByText(label,{exact:true}).waitFor();
  assert.equal(await page.locator('[data-testid=document-byline] [data-kind]').filter({hasText:new RegExp(`^${label}$`)}).count(),0,'the byline does not repeat the footer label');
  assert.deepEqual(await footer.getByRole('button').allTextContents(),buttons,'the status footer preserves authorized decisions only');
  for(const viewport of [{width:1280,height:920},{width:390,height:844}]) {
    await page.setViewportSize(viewport);await painted();
    for(const dark of [false,true]) {
      await page.locator('html').evaluate((element,dark)=>element.classList.toggle('dark',dark),dark);await painted();
      const before=await footer.boundingBox();
      assert.ok(before.y>=0&&before.y+before.height<=viewport.height,'the status stays in the viewport');
      const body=page.locator('.knowledge-document-body');
      await body.evaluate(element=>{element.querySelector('.inline-document-body').style.minHeight='2000px';element.scrollTop=element.scrollHeight;});
      assert.equal((await footer.boundingBox()).y,before.y,'status and decisions remain fixed during document scrolling');
      await body.evaluate(element=>{element.querySelector('.inline-document-body').style.minHeight='';element.scrollTop=0;});
      assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true,'status and actions fit a phone');
      if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-status-${state}-${viewport.width}-${dark?'dark':'light'}.png`,animations:'disabled'});
    }
  }
  await page.locator('html').evaluate(element=>element.classList.remove('dark'));
  await page.setViewportSize({width:1280,height:920});await painted();
}
try{
  await page.goto(`${server.resolvedUrls.local[0]}tests/knowledge.html#knowledge&project=${project}`);
  await page.getByRole('list',{name:'Knowledge items'}).waitFor();
  await page.locator('.knowledge-table-title').first().waitFor();
  assert.equal(await page.getByRole('textbox',{name:'Search knowledge'}).getAttribute('placeholder'),'Search');
  assert.equal(await page.getByRole('checkbox').count(),0);
  assert.equal(await page.getByRole('button',{name:'Vocabulary changed'}).count(),0);
  assert.equal(await page.locator('.knowledge-result-count').count(),0);
  assert.equal(await page.getByRole('columnheader',{name:'Type',exact:true}).count(),0);
  assert.equal(await page.getByRole('button',{name:'Knowledge review and acceptance',exact:true}).locator('xpath=ancestor::li').locator('.knowledge-standing').count(),0,'ordinary reference knowledge has no review-status badge');
  assert.equal(await page.locator('.knowledge-updated').first().innerText(),'2h ago','an age is written as on the Threads page');
  const dotAfterLabel=await page.locator('.knowledge-standing .status-pill').first().evaluate(pill=>{const dot=pill.querySelector('[aria-hidden=true]');const range=document.createRange();range.selectNode(pill.firstChild);return dot.getBoundingClientRect().left>=range.getBoundingClientRect().right;});
  assert.ok(dotAfterLabel,'the review dot follows its status label');
  const plusOpacity=await page.getByRole('button',{name:'Add knowledge',exact:true}).evaluate(el=>{let opacity=1;for(let node=el;node;node=node.parentElement)opacity*=Number(getComputedStyle(node).opacity);return opacity;});
  assert.equal(plusOpacity,1,'the plus stays bright at rest');
  assert.equal(await page.getByRole('button',{name:/^Project$/}).count(),0);
  // A failed Load more keeps the loaded page and reports in a toast.
  moreStatus=503;
  await page.getByRole('button',{name:'Load more',exact:true}).click();
  await toastWith(page, 'Hamster is temporarily unavailable. Try again in a few minutes.').waitFor();
  assert.ok(await page.getByRole('button',{name:/Keep internal services private/}).isVisible(),'a failed Load more keeps the loaded page');
  assert.equal(await page.getByRole('button',{name:/Local development notes/}).count(),0);
  assert.equal(await page.getByRole('alert').count(),0,'a failed Load more replaces nothing');
  moreStatus=200;
  await page.getByRole('button',{name:'Load more',exact:true}).click();
  await page.getByRole('button',{name:/Local development notes/}).waitFor();
  // A short viewport scrolls the list's scroll region, leaving the library controls and the table's header row in place.
  for (const viewport of [{width:1280,height:300}, {width:390,height:300}]) {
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
        paneOverflow: library.querySelector('.pane-content').scrollHeight - library.querySelector('.pane-content').clientHeight,
        pageOverflow: document.documentElement.scrollHeight - window.innerHeight,
      };
    });
    assert.ok(scrolling.tableScrolled, 'the list content has its own scroll area');
    assert.ok(scrolling.controlsStayed, 'filters remain visible while the table scrolls');
    assert.ok(scrolling.paneOverflow <= 1 && scrolling.pageOverflow <= 1, 'the library and page do not overflow');
    await page.locator('.knowledge-table').evaluate(table => { table.closest('[data-scroll-region]').scrollTop = 0; });
    if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-scroll-${viewport.width}.png`});
  }
  await page.setViewportSize({width:390,height:844});await painted();
  // A long title stops after two lines with an ellipsis, as on the Threads list, and shows in full on hover.
  const longTitle=await page.locator('.knowledge-title').filter({hasText:'Make project handoffs'}).evaluate(el=>({
    lines:Math.round(el.clientHeight/parseFloat(getComputedStyle(el).lineHeight)),cut:el.scrollHeight>el.clientHeight,hover:el.title}));
  assert.deepEqual(longTitle,{lines:2,cut:true,hover:rows[2].title},'a long title stops after two lines');
  await page.setViewportSize({width:1280,height:920});
  const alignment = await page.locator('.knowledge-table-title').evaluateAll(buttons=>buttons.map(button=>{
    const icon=button.querySelector('.knowledge-icon svg').getBoundingClientRect();
    const title=button.querySelector('.knowledge-title-content > span');
    return Math.abs(icon.y+icon.height/2-title.getBoundingClientRect().y-parseFloat(getComputedStyle(title).lineHeight)/2);
  }));
  assert.ok(alignment.every(offset=>offset<1), 'icons align to the first title line');
  if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-table.png`});
  const open=page.getByRole('button',{name:/Keep internal services private/});
  await open.focus();await open.click();
  await page.getByRole('group',{name:'Knowledge document views'}).waitFor();
  await documentStatus('readonly','Accepted',[]);
  const contracts=page.getByRole('region',{name:'Used in contracts'});
  await contracts.getByText('Needs evidence',{exact:true}).waitFor();
  assert.equal(await contracts.getByRole('link',{name:/Check private access/}).getAttribute('href'),`/projects/${project}/changes/submission:${id(20)}?tab=evidence&obligation=check%2Faccess`);
  assert.match(await contracts.getByRole('link',{name:'v1'}).getAttribute('href'),new RegExp(`version=${contractSnapshot}$`));
  const reviewNote=page.getByRole('button',{name:/A rule may be out of date/});
  assert.equal(await reviewNote.count(),1,'only review notes on the current wording prompt the reader');
  await reviewNote.click();
  await page.getByText('The newer rule changes the public host.').waitFor();
  await page.getByRole('button',{name:'Open later decision'}).waitFor();
  await reviewNote.click();
  assert.deepEqual(await page.getByRole('group',{name:'Knowledge document views'}).getByRole('button').allTextContents(),['Document','Links','Activity','People','Versions'],'the document tabs keep Document, Links, Activity, People, Versions');
  const documentAlignment=await page.locator('.knowledge-document').evaluate(root=>{
    const tab=root.querySelector('.page-tabs button');const title=root.querySelector('.inline-document-title');const byline=root.querySelector('[data-testid=document-byline]');
    const inset=element=>element.getBoundingClientRect().left+parseFloat(getComputedStyle(element).paddingLeft);
    return [Math.abs(title.getBoundingClientRect().left-inset(tab)),Math.abs(title.getBoundingClientRect().left-inset(byline))];
  });
  assert.ok(documentAlignment.every(offset=>offset<1),'document title aligns with tab and byline text');
  assert.equal(await page.locator('.knowledge-table tr[data-state=selected]').count(),0,'opening knowledge does not leave a selected row background');
  assert.equal(calls.filter(url=>url.pathname.endsWith(id(1))&&!url.searchParams.has('revision')).length,1,'focus prefetch and opening share one request');
  await page.waitForFunction(()=>!document.querySelector('[data-sonner-toast]'));
  // Populated tabs share row insets across desktop/phone and both themes.
  for(const viewport of [{width:1280,height:920},{width:390,height:844}]) {
    await page.setViewportSize(viewport);
    for(const dark of [false,true]) {
      await page.locator('html').evaluate((el,dark)=>el.classList.toggle('dark',dark),dark);
      await page.getByRole('group',{name:'Knowledge document views'}).getByRole('button',{name:'Document',exact:true}).click();
      assert.ok(await contracts.isVisible());
      if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-contracts-${viewport.width}-${dark?'dark':'light'}.png`,animations:'disabled'});
      // The pane drops its own close once it is stacked, a render after the resize.
      await page.locator('.knowledge-document-toolbar button[aria-label="Close knowledge"]').waitFor({state:viewport.width<=700?'detached':'attached'});
      const toolbarActions = await page.locator('.knowledge-document-toolbar').evaluate(root => {
        const share = root.querySelector('button[aria-label="Share"]');
        const close = root.querySelector('button[aria-label="Close knowledge"]');
        const size = el => { const r=el.getBoundingClientRect();return {width:r.width,height:r.height}; };
        return {share:size(share),close:close&&size(close),shareText:share.innerText,shareIcon:!!share.querySelector('svg.lucide-share2, svg.lucide-share-2'),shareBorder:getComputedStyle(share).borderColor,closeBorder:close&&getComputedStyle(close).borderColor};
      });
      if(viewport.width<=700) assert.equal(toolbarActions.close,null,'a phone closes the document with Back to knowledge, not a second X');
      else assert.deepEqual(toolbarActions.share,toolbarActions.close,'Share and Close use the same square icon-button size');
      assert.equal(toolbarActions.share.width,toolbarActions.share.height,'Share keeps a circular icon-button shape');
      assert.equal(toolbarActions.shareText,'','Share has no hidden text-button padding or visible label');
      assert.ok(toolbarActions.shareIcon,'The compact Share trigger retains the Share icon');
      if(viewport.width>700) assert.equal(toolbarActions.shareBorder,toolbarActions.closeBorder,'Toolbar icon buttons use the same quiet border treatment');
      for(const tab of ['People','Activity']) {
        await page.getByRole('button',{name:tab,exact:true}).click();
        assert.equal(await page.locator('.knowledge-document footer').count(),0,'document status and decisions stay out of other views');
        const rows=page.locator('.knowledge-document-body [role=listitem]');await rows.first().waitFor();
        if(tab==='People') {
          const spacing=await rows.evaluateAll(rows=>rows.map(row=>{
            const style=getComputedStyle(row);const body=row.closest('.knowledge-document-body').getBoundingClientRect();
            const media=row.querySelector('[data-slot=item-media]').getBoundingClientRect();
            return {padding:[style.paddingTop,style.paddingRight,style.paddingBottom,style.paddingLeft],inset:media.x-body.x};
          }));
          assert.ok(spacing.every(row=>row.padding.every(value=>value==='8px')&&Math.abs(row.inset-8)<=1),'People uses the shared document row inset');
        } else {
          const rail=page.getByRole('list',{name:'Document activity'});
          const geometry=await rail.evaluate(run=>{
            const body=run.closest('.knowledge-document-body').getBoundingClientRect();
            return {inset:run.querySelector('time').getBoundingClientRect().x-body.x, rails:[...run.querySelectorAll('.timeline-event-icon')].map(icon=>icon.getBoundingClientRect().x)};
          });
          assert.ok(Math.abs(geometry.inset-8)<1&&geometry.rails.every(x=>Math.abs(x-geometry.rails[0])<1),'Activity uses one shared dated rail at the document inset');
          assert.equal(await rail.locator('time').first().getAttribute('datetime'),'2026-11-11T01:00:00Z');
        }
        assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true,'tabs fit the viewport');
        if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-${tab.toLowerCase()}-${viewport.width}-${dark?'dark':'light'}.png`,animations:'disabled'});
      }
    }
  }
  await page.locator('html').evaluate(el=>el.classList.remove('dark'));
  await page.setViewportSize({width:1280,height:920});
  await page.getByRole('button',{name:'Links',exact:true}).click();
  await page.getByRole('status').filter({hasText:'No linked documents.'}).waitFor();
  const emptyLinks=await page.getByText('No linked documents.').evaluate(el=>{const text=el.getBoundingClientRect();const scroller=el.closest('.knowledge-document-body');const body=scroller.getBoundingClientRect();const end=parseFloat(getComputedStyle(scroller).paddingRight);return {font:parseFloat(getComputedStyle(el).fontSize),x:Math.abs(text.x+text.width/2-body.x-(body.width-end)/2),y:Math.abs(text.y+text.height/2-body.y-body.height/2)};});
  assert.ok(emptyLinks.font>=16&&emptyLinks.x<2&&emptyLinks.y<2,'empty Links is readable and centered in the document column (the scroller reaches the panel edge past it)');
  if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-links-empty.png`,animations:'disabled'});
  await page.getByRole('button',{name:'Document',exact:true}).click();
  await contracts.getByRole('link',{name:'v1'}).click();
  await page.getByRole('list',{name:'Versions',exact:true}).waitFor();
  assert.equal(await page.locator('.knowledge-document footer').count(),0,'versions keep their own selected-version status');
  assert.equal(await page.getByRole('list',{name:'Versions',exact:true}).getByRole('button',{name:/v1/}).getAttribute('aria-current'),'true','the project snapshot selects the edit in force when it was pinned');
  await page.getByRole('region',{name:'Selected version'}).getByText('Previous guidance.',{exact:true}).waitFor();
  await contracts.getByText('Check private access',{exact:true}).waitFor();
  assert.equal(await contracts.getByRole('link',{name:'v1'}).count(),0,'a version does not link to itself');
  await page.evaluate(pin=>{location.hash=location.hash.replace(/version=[^&]+/,'version='+pin);},oldSnapshot);
  await page.getByRole('region',{name:'Selected version'}).getByText('Guidance outside the history window.',{exact:true}).waitFor();
  assert.equal(await contracts.count(),0,'a direct snapshot read does not borrow a different citation');
  await page.getByRole('list',{name:'Versions',exact:true}).getByRole('button',{name:/v2/}).click();
  await page.getByRole('region',{name:'Selected version'}).getByText('Only the authenticated, user-facing host is exposed publicly.',{exact:true}).waitFor();
  assert.equal(await contracts.count(),0,'a different decision revision does not inherit this citation');
  assert.equal(await page.getByRole('button',{name:'Full text',exact:true}).count(),0,'versions open directly to the document without a second set of tabs');
  await page.getByRole('button',{name:'Compare with previous',exact:true}).click();
  await page.getByLabel('Changes from the previous version').waitFor();
  await page.getByRole('button',{name:'Show document',exact:true}).click();
  assert.equal(await page.getByRole('dialog').count(),0,'versions stay inside the document pane');
  if(process.env.KNOWLEDGE_SCREENSHOTS){await page.waitForFunction(()=>!document.querySelector('[data-sonner-toast]'));await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-versions.png`});}
  await page.getByRole('button',{name:'Document',exact:true}).click();
  await page.mouse.move(0,0);
  if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-reader.png`});
  await page.getByRole('button',{name:'Close knowledge',exact:true}).click();
  await open.click();
  await page.getByRole('group',{name:'Knowledge document views'}).waitFor();
  assert.equal(calls.filter(url=>url.pathname.endsWith(id(1))&&!url.searchParams.has('revision')).length,1,'reopening uses the fresh document cache');
  await page.getByRole('button',{name:'Close knowledge',exact:true}).click();
  await page.getByRole('button',{name:'Knowledge review and acceptance',exact:true}).click();
  await documentStatus('reference','Reference',[]);
  assert.equal(await contracts.count(),0,'an unrelated document has no contract list');
  assert.equal(await page.locator('.knowledge-document [data-testid=document-byline]').count(),0,'a Reference document with no proposer or waiting line shows no byline');
  await page.getByRole('button',{name:'Close knowledge',exact:true}).click();
  await page.getByRole('combobox',{name:'Filter knowledge type'}).click();
  await page.getByRole('option',{name:'Vocabulary',exact:true}).click();
  await page.keyboard.press('Escape');
  await page.getByRole('button',{name:/^Project$/}).waitFor();
  assert.ok(page.url().includes('type=term'));
  await page.getByRole('button',{name:'Clear filters',exact:true}).click();
  await page.locator('.knowledge-table-title').first().waitFor();
  const before=calls.filter(url=>url.pathname.endsWith('/search')).length;
  const searched=page.waitForResponse(response=>new URL(response.url()).pathname.endsWith('/search')&&new URL(response.url()).searchParams.get('q')==='handoffs');
  await page.getByRole('textbox',{name:'Search knowledge'}).fill('handoffs');
  await searched;
  await page.getByRole('button',{name:/Make project handoffs easier/}).waitFor();
  assert.equal(calls.filter(url=>url.pathname.endsWith('/search')).length,before+1);
  await page.getByRole('button',{name:/Make project handoffs easier/}).click();
  // Review actions stay visible independently of a long proposal's scroll position.
  await page.getByRole('button',{name:'Accept',exact:true}).waitFor();
  await documentStatus('proposal','Proposed',['Add reason','Reject','Accept','Accept & build','Accept & build locally']);
  assert.equal(await page.getByRole('button',{name:'Review proposal',exact:true}).count(),0,'no separate tab re-renders the document to decide on');
  assert.equal(await page.locator('.knowledge-document').getByText('A consistent handoff with the outcome, evidence, and remaining work.').count(),1,'the body shows once');
  for(const viewport of [{width:1280,height:720},{width:390,height:844}]) {
    await page.setViewportSize(viewport);
    if(viewport.width<700)await page.locator('.knowledge-fullscreen').waitFor();
    else await page.locator('.knowledge-panels').evaluate(el=>new Promise(resolve=>{const check=()=>el.classList.contains('is-split')?resolve():requestAnimationFrame(check);check();}));
    await painted();
    const body=page.locator('.knowledge-document-body');
    await body.evaluate(el=>{el.querySelector('.inline-document-body').style.minHeight='2000px';});
    const before=await page.getByRole('region',{name:'Document review'}).boundingBox();
    assert.ok(before.y>=0&&before.y+before.height<=viewport.height,'review actions start inside the viewport');
    await body.evaluate(el=>{el.scrollTop=el.scrollHeight;});
    const after=await page.getByRole('region',{name:'Document review'}).boundingBox();
    assert.equal(after.y,before.y,'review actions stay fixed while reading');
    assert.ok(await page.evaluate(()=>document.documentElement.scrollHeight<=innerHeight+1),'the document pane does not make the page scroll');
    await body.evaluate(el=>{el.querySelector('.inline-document-body').style.minHeight='';el.scrollTop=0;});
    if(process.env.KNOWLEDGE_SCREENSHOTS){await page.waitForFunction(()=>!document.querySelector('[data-sonner-toast]'));await painted();await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-proposal-${viewport.width}.png`,animations:'disabled'});}
  }
  await page.setViewportSize({width:1280,height:920});
  // An edit not yet saved is not what a decision would record, so the decision waits for it.
  await page.getByRole('button',{name:'Document content'}).click();
  await page.getByRole('textbox',{name:'Document content'}).press('End');
  await page.keyboard.type(' Edited.');
  assert.ok(await page.getByRole('button',{name:'Accept',exact:true}).isDisabled(),'an unsaved edit disables the decision');
  await page.getByRole('button',{name:'Accept',exact:true}).waitFor();
  await page.waitForFunction(()=>![...document.querySelectorAll('button')].find(button=>button.textContent==='Accept')?.disabled);
  assert.equal(await page.getByRole('textbox',{name:'Reason (optional)'}).count(),0,'the optional reason stays out of the reading surface');
  await page.getByRole('button',{name:'Add reason',exact:true}).click();
  const review=page.getByRole('region',{name:'Document review'});
  assert.equal(await page.getByRole('button',{name:'Accept',exact:true}).count(),1,'the action appears once, with no confirmation popover');
  if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-review-action.png`,animations:'disabled'});
  // A reason over the limit is reported at the Reason field.
  const reason=page.getByRole('textbox',{name:'Reason (optional)'});
  assert.deepEqual(await touchFieldSizes('.document-review-note textarea'),['16px'],'the decision note is 16px on a touch screen');
  await reason.fill('é'.repeat(2001));
  await review.getByRole('button',{name:'Accept',exact:true}).click();
  const reasonAlert=page.getByRole('alert').filter({hasText:'Keep the reason to 4,000 bytes or fewer.'});
  await reasonAlert.waitFor();
  assert.equal(await reason.getAttribute('aria-describedby'),await reasonAlert.getAttribute('id'));
  await reason.fill('Checked the sources.');
  await review.getByRole('button',{name:'Hide reason',exact:true}).click();
  // A decision someone else got to first (409) reloads the document to show the latest, keeps the typed
  // reason, and does not show the server's raw sentence, at the form or in a toast.
  decideStatus=409;
  const refusedDecision=page.waitForResponse(response=>response.url().endsWith('/knowledge/decisions')&&response.status()===409);
  const reread=page.waitForResponse(response=>response.request().method()==='GET'&&response.url().includes('/knowledge/')&&!response.url().includes('/decisions'));
  await review.getByRole('button',{name:'Accept',exact:true}).click();
  await refusedDecision;
  await reread;
  await page.waitForFunction(()=>![...document.querySelectorAll('button')].find(button=>button.textContent==='Accept')?.disabled);
  await painted();
  assert.equal(await page.getByText('This proposal changed since you opened it.').count(),0,'a conflict shows the latest document, not the server sentence');
  assert.equal(await toastWith(page, 'This proposal changed since you opened it.').count(),0,'a refused decision is not a toast');
  assert.equal(await reasonAlert.count(),0,'a new decision clears the earlier reason error');
  await review.getByRole('button',{name:'Add reason',exact:true}).click();
  assert.equal(await reason.inputValue(),'Checked the sources.','the typed reason stays after a conflict');
  await reason.fill('');
  await review.getByRole('button',{name:'Hide reason',exact:true}).click();
  decideStatus=200;
  // A decision whose reload fails still shows its result, and a toast says the screen may be out of date.
  await page.waitForFunction(()=>![...document.querySelectorAll('[data-sonner-toast]')].some(toast=>toast.textContent.includes('Hamster is temporarily unavailable')));
  listStatus=503;
  await review.getByRole('button',{name:'Accept & build locally',exact:true}).click();
  await review.getByText('Build queued for your local agent.',{exact:true}).waitFor();
  assert.deepEqual(decisions.at(-1).build,{threadId:id(8),destination:'local'});
  await review.getByRole('button',{name:'Accept',exact:true}).waitFor({state:'detached'});
  // An accepted document keeps the same footer with Archive alone and its reason closed.
  await review.getByRole('button',{name:'Archive',exact:true}).waitFor();
  assert.equal(await reason.isVisible(),false,'an accepted document keeps its optional reason closed');
  assert.equal(await page.getByRole('button',{name:'Guidance settings',exact:true}).count(),0);
  assert.equal(await page.getByText('Stopping keeps its history.',{exact:true}).count(),0);
  const knowledgeReload=toastWith(page, 'Changes saved, but the latest knowledge could not be loaded. Refresh to see it.');
  await knowledgeReload.waitFor();
  // Move off the footer so hovering over the warning does not pause its timer.
  await page.mouse.move(0,0);
  assert.equal(await knowledgeReload.locator('[data-description]').innerText(),'Hamster is temporarily unavailable. Try again in a few minutes.');
  assert.equal(await page.getByRole('alert').filter({hasText:'The decision was not recorded.'}).count(),0,'a recorded decision shows no decision failure');
  listStatus=200;
  // A decision whose list and document reloads both fail shows the one warning, and no document failure beside it.
  await page.waitForFunction(()=>!document.querySelector('[data-sonner-toast]'));
  await documentStatus('accepted','Accepted',['Add reason','Archive']);
  await page.getByText('Proposal accepted as guidance',{exact:true}).waitFor();
  for(const viewport of [{width:1280,height:920},{width:390,height:844}]) {
    await page.setViewportSize(viewport);await painted();
    const footer=await review.boundingBox();
    assert.ok(footer.y>=0&&footer.y+footer.height<=viewport.height,'accepted Archive stays visible');
    if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-accepted-${viewport.width}.png`,animations:'disabled'});
  }
  await page.setViewportSize({width:1280,height:920});
  await review.getByRole('button',{name:'Add reason',exact:true}).click();
  await reason.fill('This version no longer applies.');
  listStatus=503;docStatus=500;
  const failedDocumentReload=page.waitForResponse(response=>response.url().endsWith(id(3))&&response.status()===500);
  const failedListReload=page.waitForResponse(response=>response.url().includes('/knowledge/')&&response.status()===503);
  // Archive asks once, in the reason area, before it sends the decision.
  await review.getByRole('button',{name:'Archive',exact:true}).click();
  await review.getByText('It leaves the list and search. Its history is kept.',{exact:true}).waitFor();
  assert.deepEqual(await review.getByRole('button').allTextContents(),['Cancel','Archive'],'the confirm offers Cancel and Archive only');
  assert.equal(await reason.inputValue(),'This version no longer applies.','the reason stays while confirming');
  await review.getByRole('button',{name:'Cancel',exact:true}).click();
  assert.deepEqual(await review.getByRole('button').allTextContents(),['Add reason','Archive'],'Cancel returns to the plain footer');
  assert.equal(decisions.at(-1).action,'accept','Cancel sends nothing');
  await review.getByRole('button',{name:'Archive',exact:true}).click();
  await review.getByRole('button',{name:'Archive',exact:true}).click();
  await failedDocumentReload;await failedListReload;
  await knowledgeReload.waitFor();
  await painted();
  assert.equal(await page.locator('[data-sonner-toast][data-removed="false"]').count(),1,'a decision whose reloads fail shows one toast');
  assert.equal(await liveToastWith('Changes saved, but the latest knowledge could not be loaded. Refresh to see it.').count(),1,'the one toast is the reload warning');
  assert.equal(await knowledgeReload.locator('[data-description]').innerText(),'Documents are being reindexed. Try again in a minute.');
  assert.deepEqual({...decisions.at(-1),operationId:undefined},{operationId:undefined,fileId:id(3),revision,action:'reject',rationale:'This version no longer applies.'},'Archive decides the current accepted document with its reviewed revision and reason');
  assert.equal(rows.find(row=>row.id===id(3)).standing,'historical');
  listStatus=200;docStatus=200;
  await page.mouse.move(0,0);
  await page.waitForFunction(()=>!document.querySelector('[data-sonner-toast]'));
  await documentStatus('historical','Archived',[]);
  await page.getByRole('button',{name:'Close knowledge',exact:true}).click();
  assert.equal(await page.getByRole('textbox',{name:'Search knowledge'}).inputValue(),'handoffs');
  await page.getByRole('button',{name:'Clear filters',exact:true}).click();
  await page.getByRole('button',{name:'Display',exact:true}).click();
  assert.equal(await page.getByRole('button',{name:'Cards',exact:true}).count(),0,'the display menu has no card view');
  for(const name of ['Group by','Sort by','Excerpts'])assert.ok(await page.getByText(name,{exact:true}).first().isVisible(),`display menu offers ${name}`);
  assert.equal(await page.getByRole('button',{name:'None',exact:true}).getAttribute('aria-pressed'),'true','grouping starts at None');
  await page.getByRole('button',{name:'Type',exact:true}).click();
  await page.locator('.knowledge-group').first().waitFor();
  await page.getByRole('button',{name:'None',exact:true}).click();
  assert.equal(await page.locator('.knowledge-group').count(),0);
  await page.keyboard.press('Escape');
  await page.getByRole('group',{name:'Group knowledge'}).waitFor({state:'detached'});
  await page.locator('.knowledge-table-title').nth(3).waitFor();
  assert.equal(await page.locator('.knowledge-card').count(),0,'no card view');
  for(const row of await page.locator('.knowledge-table-title').all()) {
    assert.equal(await row.locator('.knowledge-icon').count(),1,'the type icon stays beside its title');
    assert.equal(await row.locator('.knowledge-excerpt').count(),1,'each row shows an excerpt');
  }
  const firstTitle=page.locator('.knowledge-title').first();
  assert.equal(await firstTitle.evaluate(el=>el.scrollWidth<=el.clientWidth),true,'titles wrap, never run off sideways');
  // j and k step through the rows and Esc closes the pane.
  await page.keyboard.press('j');
  await page.getByRole('group',{name:'Knowledge document views'}).waitFor();
  const opened=await page.evaluate(()=>location.hash);
  await page.keyboard.press('j');
  await page.waitForFunction(h=>location.hash!==h,opened);
  // In the title and text of the open document they are letters. Taking them out again leaves the document as it was.
  for(const label of ['Document title','Document content']) {
    await page.getByRole('button',{name:label,exact:true}).click();
    const box=page.getByRole('textbox',{name:label,exact:true});
    const saved=await box.textContent();
    await page.keyboard.type('jk');
    assert.equal(await box.textContent(),`${saved}jk`,`j and k are typed in ${label}`);
    await page.keyboard.press('Backspace');
    await page.keyboard.press('Backspace');
    await page.keyboard.press('Tab');
    await box.waitFor({state:'detached'});
  }
  await page.keyboard.press('k');
  await page.waitForFunction(h=>location.hash===h,opened);
  await page.keyboard.press('Escape');
  await page.getByRole('group',{name:'Knowledge document views'}).waitFor({state:'detached'});
  assert.ok(!(await page.evaluate(()=>location.hash)).includes('doc='),'Esc leaves the document out of the address');
  // A document read earlier stays on screen when reading it again fails.
  await page.getByRole('button',{name:'Keep internal services private',exact:true}).click();
  await page.getByRole('group',{name:'Knowledge document views'}).waitFor();
  await page.getByRole('button',{name:'Close knowledge',exact:true}).click();
  docStatus=500;
  await page.getByRole('button',{name:'Keep internal services private',exact:true}).click();
  await page.getByRole('group',{name:'Knowledge document views'}).waitFor();
  assert.ok(await page.getByRole('group',{name:'Knowledge document views'}).isVisible(),'a failed refetch keeps the opened document');
  assert.equal(await page.getByRole('alert').count(),0,'a failed refetch of a shown document replaces nothing');
  docStatus=200;
  await page.getByRole('button',{name:'Close knowledge',exact:true}).click();
  await page.mouse.move(0,0);
  if(process.env.KNOWLEDGE_SCREENSHOTS){await page.waitForFunction(()=>!document.querySelector('[data-sonner-toast]'));await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-list.png`});}
  // First-line icon alignment is measured, including a wrapping title.
  await page.setViewportSize({width:390,height:844});
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
  for(const element of await page.locator('.knowledge-icon svg').all()) {
    const box=await element.boundingBox();if(box)assert.equal(Math.round(box.width),16);
  }
  if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-mobile.png`});
  await page.locator('html').evaluate(el=>el.classList.add('dark'));
  if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-dark.png`,animations:'disabled'});
  await page.getByRole('textbox',{name:'Search knowledge'}).fill('no matching document');
  await page.getByText('No matching knowledge. Change or clear the filters.').waitFor();
  await page.getByRole('button',{name:'Clear filters',exact:true}).click();
  await page.locator('.knowledge-table-title').first().waitFor();
  await page.setViewportSize({width:1280,height:920});
  // A focus refetch that fails while the list is on screen keeps the list and shows nothing.
  await page.clock.setSystemTime(Date.now() + KNOWLEDGE_LIST_STALE_TIME_MS + 1);
  listFailures=0;
  listStatus=503;
  const failedRefetch=page.waitForResponse(response=>response.url().includes('/knowledge/')&&response.status()===503);
  await page.evaluate(()=>window.dispatchEvent(new Event('visibilitychange')));
  await failedRefetch;
  await page.waitForResponse(response=>response.url().includes('/knowledge/')&&response.status()===503);
  assert.ok(listFailures>=2,'the refetch and its retry both failed');
  assert.ok(await page.locator('.knowledge-table-title').count()>0,'a failed refetch keeps the list on screen');
  assert.equal(await page.getByRole('alert').count(),0,'a failed refetch with the list on screen shows nothing');
  listStatus=200;
  // A pending revision has one review footer; its accepted document has no second rejection action.
  await page.getByRole('button',{name:'Studio owns durable workspace state',exact:true}).click();
  const statusOnlyPrevious=page.waitForResponse(response=>response.url().includes(id(4))&&response.url().includes(previousRevision));
  await page.getByRole('button',{name:'Versions',exact:true}).click();
  await statusOnlyPrevious;
  await page.getByRole('region',{name:'Selected version'}).getByText('Ownership of project state, authorization, and conversation history.',{exact:true}).waitFor();
  assert.equal(await page.getByRole('button',{name:'Compare with previous',exact:true}).count(),0,'status-only versions show the document without a comparison control');
  assert.equal(await page.getByText('The text did not change. Only the status changed.',{exact:true}).count(),0);
  if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-versions-status-only.png`,animations:'disabled'});
  await page.getByRole('button',{name:'Document',exact:true}).click();
  await page.getByRole('region',{name:'Changes proposed'}).waitFor();
  await page.getByRole('button',{name:'View diff',exact:true}).click();
  await page.getByRole('region',{name:'Changes proposed'}).getByText(/Proposed updated ownership[.]/).waitFor();
  await documentStatus('pending','Proposed changes',['Add reason','Reject','Accept','Accept & build']);
  await page.getByText(/No local agent is connected/).waitFor();
  await page.getByRole('region',{name:'Document review'}).getByRole('button',{name:'Add reason',exact:true}).click();
  const reasonIds=await page.getByRole('textbox',{name:'Reason (optional)'}).evaluateAll(fields=>fields.map(field=>field.id));
  assert.equal(reasonIds.length,1,'there is one optional reason for the pending revision');
  assert.equal(await page.getByRole('button',{name:'Reject',exact:true}).count(),1);
  assert.equal(await page.getByRole('button',{name:'Accept',exact:true}).count(),1);
  const pendingDecision=page.waitForRequest(request=>request.url().endsWith('/knowledge/decisions')&&request.method()==='POST');
  await page.getByRole('region',{name:'Document review'}).getByRole('button',{name:'Reject',exact:true}).click();
  assert.equal((await pendingDecision).postDataJSON().fileId,id(40),'the footer decides the pending revision instead of its accepted document');
  await page.getByRole('button',{name:'Close knowledge',exact:true}).click();
  // New knowledge saves on leaving its fields, without an Add or Import action in the editor.
  createStatus=422;
  await page.getByRole('button',{name:'Add knowledge',exact:true}).click();
  const editor=page.locator('form.knowledge-editor');
  const editorInset=await editor.evaluate(el=>{const pane=el.closest('.pane-content');return parseFloat(getComputedStyle(pane).paddingLeft);});
  assert.equal(editorInset,12,'new knowledge uses the shared compact panel inset');
  // Nested editor scrolling must not clip its toolbar's icon controls.
  for(const viewport of [{width:1280,height:920},{width:390,height:844}]) {
    await page.setViewportSize(viewport);await painted();
    for(const dark of [true,false]) {
      await page.locator('html').evaluate((element,dark)=>element.classList.toggle('dark',dark),dark);await painted();
      if(process.env.KNOWLEDGE_SCREENSHOTS)await page.screenshot({path:`${process.env.KNOWLEDGE_SCREENSHOTS}/knowledge-new-toolbar-${viewport.width}-${dark?'dark':'light'}.png`,animations:'disabled'});
      const controls=await editor.getByRole('button').evaluateAll(buttons=>buttons.filter(button=>button.querySelector('svg')).map(button=>{
        const rect=button.getBoundingClientRect();
        const clipped=[];
        for(let parent=button.parentElement;parent;parent=parent.parentElement){
          const style=getComputedStyle(parent);const box=parent.getBoundingClientRect();
          if(/auto|scroll|hidden|clip/.test(style.overflowX)&&(rect.left<box.left-.5||rect.right>box.right+.5))clipped.push('horizontal');
          if(/auto|scroll|hidden|clip/.test(style.overflowY)&&(rect.top<box.top-.5||rect.bottom>box.bottom+.5))clipped.push('vertical');
        }
        const points=[[rect.left+rect.width/2,rect.top+2],[rect.right-2,rect.top+rect.height/2],[rect.left+rect.width/2,rect.bottom-2],[rect.left+2,rect.top+rect.height/2]];
        return {label:button.getAttribute('aria-label'),clipped,hitEdges:points.every(([x,y])=>button.contains(document.elementFromPoint(x,y)))};
      }));
      assert.equal(controls.length,2,'The new document keeps its Document and Close controls');
      assert.ok(controls.every(control=>!control.clipped.length&&control.hitEdges),`${viewport.width}px toolbar icons are fully visible and clickable: ${JSON.stringify(controls)}`);
      await editor.getByRole('button',{name:'Document',exact:true}).click();
      assert.equal(await editor.getByRole('button',{name:'Document',exact:true}).getAttribute('aria-pressed'),'true');
    }
  }
  await page.locator('html').evaluate(element=>element.classList.remove('dark'));
  await page.setViewportSize({width:1280,height:920});await page.locator('.knowledge-panels.is-split').waitFor();await painted();
  await editor.getByRole('button',{name:'Close knowledge',exact:true}).click();
  await editor.waitFor({state:'hidden'});
  await page.getByRole('button',{name:'Add knowledge',exact:true}).click();
  await editor.waitFor();
  const editorAlert=editor.getByRole('alert');
  assert.equal(await editor.getByRole('button',{name:'Add',exact:true}).count(),0);
  assert.equal(await editor.locator('input[type=file]').count(),0);
  await editor.getByRole('textbox',{name:'Document title',exact:true}).fill('Automatic knowledge');
  await editor.getByRole('button',{name:'Document content',exact:true}).click();
  await editor.getByRole('textbox',{name:'Document content',exact:true}).fill('Saved without a submit button.');
  await editor.getByRole('textbox',{name:'Document content',exact:true}).press('Tab');
  await editorAlert.filter({hasText:'This project no longer accepts new knowledge.'}).waitFor();
  assert.equal(await editor.getAttribute('aria-describedby'),await editorAlert.getAttribute('id'));
  // A committed response that was lost retries its original operation and creates no duplicate.
  createStatus=503;
  await editor.getByRole('button',{name:'Retry',exact:true}).click();
  await editorAlert.filter({hasText:'The save may have completed.'}).waitFor();
  const uncertainCreate=creates.at(-1);
  createStatus=200;
  await editor.getByRole('button',{name:'Retry',exact:true}).click();
  await page.getByRole('group',{name:'Knowledge document views'}).waitFor();
  assert.equal(creates.at(-1).operationId,uncertainCreate.operationId);
  assert.equal(rows.filter(row=>row.id===uncertainCreate.id).length,1);
  await page.getByRole('button',{name:'Document content',exact:true}).click();
  await page.getByRole('textbox',{name:'Document content',exact:true}).fill('Later edits also save automatically.');
  const edited=page.waitForResponse(response=>response.request().method()==='PATCH'&&response.url().includes(uncertainCreate.id));
  await page.getByRole('textbox',{name:'Document content',exact:true}).press('Tab');
  await edited;
  assert.equal(edits.at(-1).content,'Later edits also save automatically.');
  // A cleared title or text says what is missing, sends nothing, and saving carries on once it is back.
  const documentAlert=page.locator('.knowledge-document').getByRole('alert');
  const field=async(label,value)=>{
    const box=page.getByRole('textbox',{name:label,exact:true});
    if(!await box.count())await page.getByRole('button',{name:label,exact:true}).click();
    await box.fill(value);
  };
  const marked=(role,label)=>page.getByRole(role,{name:label,exact:true}).evaluate(box=>[box.getAttribute('aria-invalid'),document.getElementById(box.getAttribute('aria-describedby'))?.textContent??null]);
  const editsBefore=edits.length;
  await field('Document title','');
  await documentAlert.filter({hasText:'Enter a title.'}).waitFor();
  assert.equal(await documentAlert.getByRole('button',{name:'Retry',exact:true}).count(),0);
  assert.equal(await documentAlert.getByRole('button',{name:'Discard my changes',exact:true}).count(),1);
  assert.equal(edits.length,editsBefore,'nothing is sent without a title');
  assert.deepEqual(await marked('textbox','Document title'),['true','Enter a title.']);
  assert.deepEqual(await marked('button','Document content'),[null,null],'only the missing field is marked');
  const renamed=page.waitForResponse(response=>response.request().method()==='PATCH'&&response.url().includes(uncertainCreate.id));
  await page.keyboard.insertText('Renamed knowledge');
  await documentAlert.waitFor({state:'detached'});
  assert.deepEqual(await marked('textbox','Document title'),[null,null]);
  await renamed;
  assert.equal(edits.at(-1).title,'Renamed knowledge');
  // Safari ends the composition before the key arrives, so only keyCode 229 says the Enter was the input method's.
  const titleBox=page.getByRole('textbox',{name:'Document title',exact:true});
  await titleBox.evaluate(box=>{
    for(const type of ['compositionstart','compositionend'])box.dispatchEvent(new CompositionEvent(type,{bubbles:true}));
    box.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',keyCode:229,bubbles:true,cancelable:true}));
  });
  await painted();
  assert.equal(await titleBox.count(),1,'an Enter that confirms an input method choice stays in the title');
  await titleBox.press('Enter');
  await titleBox.waitFor({state:'detached'});
  await field('Document content','');
  await page.getByRole('textbox',{name:'Document content',exact:true}).press('Tab');
  await documentAlert.filter({hasText:'Enter document content.'}).waitFor();
  assert.deepEqual(await marked('button','Document content'),[null,'Enter document content.'],'a field that is left keeps its message');
  await field('Document content','Later edits also save automatically.');
  await documentAlert.waitFor({state:'detached'});
  // Discard brings the saved words back on screen.
  for(const [label,saved,message] of [['Document title','Renamed knowledge','Enter a title.'],['Document content','Later edits also save automatically.','Enter document content.']]){
    await field(label,'');
    await documentAlert.filter({hasText:message}).waitFor();
    assert.deepEqual(await marked('textbox',label),['true',message]);
    await documentAlert.getByRole('button',{name:'Discard my changes',exact:true}).click();
    await documentAlert.waitFor({state:'detached'});
    assert.equal((await page.getByRole('button',{name:label,exact:true}).innerText()).trim(),saved);
    assert.deepEqual(await marked('button',label),[null,null]);
  }
  await field('Document title','x'.repeat(201));
  await documentAlert.filter({hasText:'Keep the title under 200 characters and the document under 256 KB.'}).waitFor();
  assert.equal(await documentAlert.getByRole('button',{name:'Retry',exact:true}).count(),1);
  // With an error showing, a cleared title sends nothing and the error stays, in the field and on leaving it.
  const clearTitleUnder=async message=>{
    const sent=edits.length;
    await field('Document title','');
    await page.getByRole('textbox',{name:'Document title',exact:true}).press('Tab');
    await page.waitForTimeout(1200);
    await documentAlert.filter({hasText:message}).waitFor();
    assert.equal(edits.length,sent,'a cleared title is never sent');
  };
  const discard=async()=>{
    await documentAlert.getByRole('button',{name:'Discard my changes',exact:true}).click();
    await documentAlert.waitFor({state:'detached'});
  };
  await clearTitleUnder('Keep the title under 200 characters and the document under 256 KB.');
  await discard();
  assert.equal(edits.length,editsBefore+1,'only the new title was sent');
  patchRefused=true;
  await field('Document title','Refused title');
  await documentAlert.filter({hasText:'This edit was refused.'}).waitFor();
  await clearTitleUnder('This edit was refused.');
  patchRefused=false;
  await discard();
  // A save whose answer was lost keeps its error and its lock over a cleared title, also after Retry.
  let answer;patchHeld=new Promise(resolve=>{answer=resolve});
  const lost=page.waitForRequest(request=>request.method()==='PATCH');
  await field('Document title','Sent title');
  await lost;
  await field('Document title','');
  answer();
  const uncertain=documentAlert.filter({hasText:'The save may have completed. Retry to check.'});
  await uncertain.waitFor();
  const sent=edits.length;
  const stillLocked=async()=>{
    await page.waitForTimeout(1200);
    await uncertain.waitFor();
    assert.equal(await page.getByRole('textbox',{name:'Document title',exact:true}).count()+await page.getByRole('button',{name:'Document title',exact:true}).count(),0,'the title stays locked');
    assert.equal(edits.length,sent,'nothing more is sent');
  };
  await stillLocked();
  await documentAlert.getByRole('button',{name:'Retry',exact:true}).click();
  await stillLocked();
  patchHeld=null;
  await discard();
  // When editing ends while a title is missing, the saved document shows, with nothing about the draft.
  const decided=rows.find(row=>row.id===uncertainCreate.id);decided.standing='proposed';
  await page.reload();
  await field('Document title','');
  await documentAlert.filter({hasText:'Enter a title.'}).waitFor();
  decided.standing='accepted';
  await page.locator('.knowledge-document').getByRole('heading',{name:'Renamed knowledge',exact:true}).waitFor({timeout:20000});
  assert.equal(await documentAlert.count(),0);
  decided.standing='reference';
  await page.reload();
  await documentAlert.getByRole('button',{name:'Discard my changes',exact:true}).click();
  await documentAlert.waitFor({state:'detached'});
  // A document that has no title and is only read says nothing.
  const untitled=rows.find(row=>row.id===uncertainCreate.id);untitled.title='';
  await page.reload();
  await page.locator('.knowledge-document').getByText('Untitled',{exact:true}).waitFor();
  await page.waitForTimeout(1200);
  assert.equal(await documentAlert.count(),0);
  untitled.title='Renamed knowledge';
  await page.getByRole('button',{name:'Close knowledge',exact:true}).click();
  // A project fetch that fails while the session's projects are on screen keeps the library and shows nothing.
  projectsStatus=503;
  const failedProjects=page.waitForResponse(response=>response.url().includes('/api/v1/projects?')&&response.status()===503);
  await page.reload();
  await failedProjects;
  await page.locator('.knowledge-table-title').first().waitFor();
  await painted();
  assert.equal(await page.getByRole('alert').count(),0,'a failed project fetch with projects on screen shows nothing');
  projectsStatus=200;
  deny=true;
  await page.getByRole('textbox',{name:'Search knowledge'}).fill('private');
  await page.getByRole('alert').waitFor();
  assert.equal(await page.locator('.knowledge-table-title').count(),0,'access errors hide stale content');
  assert.deepEqual(errors,[]);
  console.log('Knowledge filtering, pagination, cache reuse, review invalidation, URL state, responsive icons, failure placement and access errors passed.');
}finally{await browser.close();await server.close();}
