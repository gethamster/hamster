import assert from 'node:assert/strict';
import { threadSnapshot } from './thread-activity-fixture.mjs';
import { mkdir, writeFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server=await createServer({root:fileURLToPath(new URL('..',import.meta.url)),server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser=await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE||'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const page=await browser.newPage();page.setDefaultTimeout(10000);
const project='11111111-1111-4111-8111-111111111111';
const revision='22222222-2222-4222-8222-222222222222';
const id=n=>`33333333-3333-4333-8333-${String(n).padStart(12,'0')}`;
const knowledge=[{id:id(1),title:'Alpha document',type:'note',standing:'reference',path:'notes/alpha.md',revision},{id:id(2),title:'Zulu decision',type:'decision',standing:'proposed',path:'decisions/zulu.md',revision}];
const threads=[{id:'thread-a',title:'Alpha thread',creator:'Owner',creatorId:'owner',stage:'In progress',state:'Working',updatedAt:'2026-11-24T23:00:00Z'},{id:'thread-z',title:'Zulu thread',creator:'Contributor',creatorId:'contributor',stage:'Open',state:'Open',updatedAt:'2026-11-24T22:00:00Z'}].map(row=>({...row,orgId:'org',projectId:project,project:'System',version:1,phase:'discovery',revision:0,brief:row.title,summary:'',pinned:false,teamWork:{attention:{stage:row.stage,state:row.state,waitingFor:null}},records:{artifacts:[],prototypes:[]},discussions:[],lastMessage:null}));
const conversation={id:'44444444-4444-4444-8444-444444444444',orgId:'org',projectId:project,scope:'personal',title:'Alpha conversation',startedBy:'studio',client:null,createdAt:'2026-11-24T23:00:00Z',firstAsk:'Alpha conversation',produced:[],waiting:0,endedQuestions:0,state:'active',agentSessionId:null,events:[],pendingMessages:[]};
let empty=false,longProposal=false;const errors=[];page.on('pageerror',error=>errors.push(error.message));
const reply=(route,json)=>route.fulfill({status:200,json}).catch(()=>{});
await page.route('**/api/**',route=>{
 const url=new URL(route.request().url()),path=url.pathname;
 if(path==='/api/v1/threads')return reply(route,empty?[]:threads);
 if(path==='/api/v1/threads/thread-a')return reply(route,{...threadSnapshot({delegated:false}),id:'thread-a',title:'Alpha thread',projectId:project});
 if(path===`/api/v1/conversations/${conversation.id}`)return reply(route,conversation);
 if(path===`/api/v1/conversations/${conversation.id}/stream`)return route.fulfill({status:200,contentType:'application/x-ndjson',body:''}).catch(()=>{});
 // Setup is done, so Chief opens without its getting-started guide.
 if(path.endsWith('/first-run'))return reply(route,{sourceConnected:true,localAgentConnected:true,codingSubscription:false,hostedCoding:true,ourGitAvailable:false,ourGitCreationAvailable:false});
 if(path==='/api/v1/projects')return reply(route,[{id:project,name:'System',orgId:'org',canReadGit:true}]);
 const document=knowledge.find(item=>path.endsWith(`/knowledge/documents/${item.id}`));
 if(document)return reply(route,{revision,head:revision,canEdit:false,canDecide:document.standing==='proposed',document:{...document,content:document.standing==='proposed'?longProposal?Array.from({length:40},(_,i)=>`Paragraph ${i+1}.`).join('\n\n'):'Use the shared work drawer on phones. Keep the list in place when opening a document.':'Shared pane geometry document.'},history:[],receipts:[],links:{outgoing:[],backlinks:[],unresolved:[]},sharedWith:[]});
 if(path.includes('/telemetry'))return reply(route,{items:[]});
 if(path.endsWith('/knowledge/documents'))return reply(route,{revision,documents:empty?[]:knowledge,types:['note','decision'],total:empty?0:knowledge.length,nextOffset:null});
 if(path.endsWith('/releases/changes'))return reply(route,{changes:[]});
 if(path.includes('intelligence/presentation'))return reply(route,{});
 if(path.endsWith('/outbound-connections'))return reply(route,{requests:[]});
 return reply(route,[]);
});
await page.route('**/auth/session',route=>reply(route,{user:{id:'owner',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org',name:'System',canManageOrganization:true}],projects:[{id:project,name:'System',orgId:'org',canReadGit:true}]}));
const base=server.resolvedUrls.local[0];let navigation=0;
const shot=async name=>{if(process.env.LAYOUT_SCREENSHOTS){await mkdir(process.env.LAYOUT_SCREENSHOTS,{recursive:true});await page.screenshot({path:`${process.env.LAYOUT_SCREENSHOTS}/${name}.png`,animations:'disabled'});}};
const theme=dark=>page.locator('html').evaluate((el,dark)=>el.classList.toggle('dark',dark),dark);
const geometry=()=>page.locator('.list-panel:visible').evaluate(root=>{
 const heading=root.querySelector('h1'),toolbar=root.querySelector('.list-panel-toolbar'),table=root.querySelector('table');
 const bounds=el=>{const r=el.getBoundingClientRect();return {x:r.x,y:r.y,width:r.width,height:r.height};};
 const type=el=>{const s=getComputedStyle(el);return [s.fontFamily,s.fontSize,s.fontWeight,s.lineHeight];};
 return {heading:bounds(heading),headingType:type(heading),toolbar:bounds(toolbar),table:table&&bounds(table),headers:[...(table?table.querySelectorAll('th'):[])].map(th=>({type:type(th),buttonType:th.querySelector('button')?type(th.querySelector('button')):null,height:bounds(th).height,padding:['paddingTop','paddingRight','paddingBottom','paddingLeft'].map(k=>getComputedStyle(th)[k])})),rows:[...(table?table.tBodies[0].rows:[])].map(row=>bounds(row).height)};
});
// Chief and a thread put their title in the chat column: at the height of a list page's title, at the composer's left edge.
const inChatColumn=async(state,y)=>{
 const title=await page.locator('.page-header:visible h1').boundingBox(),composer=await page.locator('.reorderable-panel[data-panel-id="chat"]:visible .chat-composer').boundingBox();
 assert.ok(Math.abs(title.y-y)<1&&Math.abs(title.x-composer.x)<1,`${state}: the title is at the page title's height and the composer's left edge: ${JSON.stringify({title,composer,y})}`);
 return title;
};
const centered=async message=>{
 const text=page.getByText(message,{exact:true});await text.waitFor();
 const offset=await text.evaluate(el=>{const root=el.closest('.list-panel-items').getBoundingClientRect(),p=el.closest('[data-slot=empty]').parentElement.getBoundingClientRect(),r=el.closest('[data-slot=empty]').getBoundingClientRect();if(p.height<root.height/2)return [Infinity,Infinity];return [Math.abs(root.x+root.width/2-r.x-r.width/2),Math.abs(p.y+p.height/2-r.y-r.height/2)];});
 assert.ok(offset.every(value=>value<2),`${message} centers in the remaining content area: ${offset}`);
};
try {
 for(const width of [1100,900]){
  await page.setViewportSize({width,height:900});empty=false;
  await page.goto(`${base}tests/thread-list.html?layout=${++navigation}#threads`);await page.getByRole('button',{name:'Alpha thread',exact:true}).waitFor();
  const share=await page.locator('.thread-list table').evaluate(table=>table.querySelector('tr.list-row').cells[0].getBoundingClientRect().width/table.getBoundingClientRect().width);
  assert.ok(share>=0.4,`At ${width}px the title column keeps at least 40% of the table: ${share}`);
  await shot(`threads-${width}-light`);
 }
 for(const viewport of [{width:1440,height:1000},{width:390,height:844}])for(const dark of [false,true]){
  await page.setViewportSize(viewport);empty=false;
  await page.goto(`${base}tests/thread-list.html?layout=${++navigation}#threads`);await page.getByRole('button',{name:'Alpha thread',exact:true}).waitFor();await theme(dark);
  const add=page.locator('.thread-inbox .page-actions button');assert.equal(await add.locator('svg.lucide-plus').count(),1);
  assert.equal(await add.evaluate(el=>{let opacity=1;for(let node=el;node;node=node.parentElement)opacity*=Number(getComputedStyle(node).opacity);return opacity;}),1,'add remains bright at rest');
  const threadHeading=await page.locator('.thread-inbox h1').evaluate(el=>{const r=el.getBoundingClientRect();return [r.x,r.y]});
  let a;if(viewport.width>700)a=await geometry();
  if(viewport.width<700){
   // A phone row stacks: the title on its own full-width line, then status and time on the next.
   const mobile=await page.locator('.thread-list tbody tr.list-row').evaluateAll(rows=>rows.map(row=>{const r=row.getBoundingClientRect(),[title,status]=[...row.cells].map(cell=>cell.getBoundingClientRect()),time=row.querySelector('time')?.getBoundingClientRect();return {row:r.width,title:title.width,below:status.top>=title.bottom-1,timeBeside:!time||Math.abs(time.top+time.height/2-status.top-status.height/2)<4};}));
   assert.ok(mobile.length&&mobile.every(row=>row.title>=row.row-17&&row.below&&row.timeBeside),`Thread phone rows stack title, then status and time: ${JSON.stringify(mobile)}`);
   assert.deepEqual(await page.locator('.thread-list th:visible').allInnerTexts(),[]);
   await page.getByRole('button',{name:'Display',exact:true}).click();await page.getByRole('group',{name:'Sort threads'}).getByRole('button',{name:'Title',exact:true}).click();
   assert.equal(await page.locator('.thread-list .list-row-title').first().innerText(),'Alpha thread','Phone rows sort from Display');await page.keyboard.press('Escape');

  }
  await shot(`threads-${viewport.width}-${dark?'dark':'light'}`);
  if(viewport.width>700){
   await page.getByRole('button',{name:'Title',exact:true}).click();assert.equal(await page.locator('.thread-list .list-row-title').first().innerText(),'Alpha thread');
   await page.getByRole('button',{name:'Title',exact:true}).click();assert.equal(await page.locator('.thread-list .list-row-title').first().innerText(),'Zulu thread');
   await page.getByRole('button',{name:'Owner',exact:true}).click();assert.equal(await page.locator('.thread-list .list-row-title').first().innerText(),'Zulu thread');
  }
  await page.goto(`${base}tests/thread-list.html?layout=${++navigation}#knowledge&project=${project}`);await page.getByRole('button',{name:'Alpha document',exact:true}).waitFor();await theme(dark);
  if(a){const b=await geometry();assert.deepEqual(b.headingType,a.headingType,'page titles share typography');for(const key of ['x','y'])assert.ok(Math.abs(a.heading[key]-b.heading[key])<1,'page headings share their inset');assert.ok(Math.abs(a.toolbar.y-b.toolbar.y)<1&&true,'toolbars use the same gutters and vertical rhythm');for(const m of [a]){assert.ok(m.headers.every(h=>h.height===a.headers[0].height&&h.height>=40&&h.padding.every(p=>p==='8px')),'header height and padding are shared');assert.ok(m.headers.every(h=>JSON.stringify(h.type)===JSON.stringify(m.headers[0].type)&&JSON.stringify(h.buttonType)===JSON.stringify(h.type)),'sort controls and plain headings share exact typography');assert.ok(m.rows.every(height=>height===a.rows[0]&&height>=40),'one-line rows share the same height');}}
  await shot(`knowledge-${viewport.width}-${dark?'dark':'light'}`);
  empty=true;
  await page.goto(`${base}tests/thread-list.html?layout=${++navigation}#knowledge&project=${project}`);await centered('No knowledge here yet. Add a document to get started.');await theme(dark);await shot(`knowledge-empty-${viewport.width}-${dark?'dark':'light'}`);
  await page.goto(`${base}tests/thread-list.html?layout=${++navigation}#threads`);await centered('No threads yet. Threads start when you ask Chief.');await theme(dark);await shot(`threads-empty-${viewport.width}-${dark?'dark':'light'}`);
  // Chief opens as a blank chat: a centered start with the composer in it, and only its tools in the header.
  await page.goto(`${base}tests/thread-list.html?layout=${++navigation}#system`);await page.getByRole('textbox',{name:'Message Chief'}).waitFor();await theme(dark);
  const chiefTools=()=>page.locator('.page-header:visible').evaluate(header=>[...header.querySelectorAll('button')].map(el=>{const r=el.getBoundingClientRect();return [el.getAttribute('aria-label'),r.x,r.y,r.width,r.height]}));
  const tools=await chiefTools();assert.deepEqual(tools.map(tool=>tool[0]),['Search','New chat'],'A blank chat has only its tools in the header');
  assert.equal(await page.getByRole('button',{name:'New chat',exact:true}).locator('svg.lucide-plus').count(),1);
  const start=page.getByRole('heading',{name:'Start a thread',exact:true});await start.waitFor();
  // The start block and the area around it each keep the same room at their end, so the text sits a little above the middle.
  const startOffset=await start.evaluate(el=>{const section=el.closest('.conversation'),area=section.getBoundingClientRect(),r=el.parentElement.getBoundingClientRect();return [Math.abs(area.x+area.width/2-r.x-r.width/2),Math.abs((area.y+area.bottom-parseFloat(getComputedStyle(section).paddingBottom))/2-r.y-r.height/2)];});
  assert.ok(startOffset.every(value=>value<2),`A blank chat centers its start above the room at its end: ${startOffset}`);
  await shot(`chief-start-${viewport.width}-${dark?'dark':'light'}`);
  await page.getByRole('textbox',{name:'Message Chief'}).fill('Preserve this draft across search');
  await page.getByRole('button',{name:'Search',exact:true}).click();const search=page.getByRole('dialog');await search.getByRole('combobox').waitFor();
  await page.keyboard.press('Escape');await search.waitFor({state:'detached'});
  const toolsAfter=await chiefTools();assert.deepEqual(toolsAfter,tools,`Chief tools remain fixed when search opens and closes: ${JSON.stringify(tools)} became ${JSON.stringify(toolsAfter)}`);assert.equal(await page.getByRole('textbox',{name:'Message Chief'}).inputValue(),'Preserve this draft across search');
  await page.goto(`${base}tests/thread-list.html?layout=${++navigation}#system&conversation=${conversation.id}`);await page.getByRole('heading',{level:1,name:conversation.title,exact:true}).waitFor();await theme(dark);
  await inChatColumn('Chief',threadHeading[1]);
  assert.deepEqual(await chiefTools(),tools,'Chief tools keep their place in a conversation');
  await shot(`chief-conversation-${viewport.width}-${dark?'dark':'light'}`);
  await page.goto(`${base}tests/thread-list.html?layout=${++navigation}#releases?project=${project}`);await centered('No source changes to review.');await theme(dark);await shot(`releases-empty-${viewport.width}-${dark?'dark':'light'}`);
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true,'pages do not overflow horizontally');
 }
 // Primary headings keep their accepted anchor while secondary frames share a compact top inset.
 const paneGeometry=[];
 const settled=async()=>{await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));await page.waitForFunction(()=>!document.getAnimations().some(animation=>animation instanceof CSSTransition&&animation.playState==='running'));};
 // The page's own width: a browser with classic scrollbars keeps room for one beside it (`scrollbar-gutter`), a phone does not.
 const pageWidth=()=>page.evaluate(()=>document.body.getBoundingClientRect().width);
 const headingPosition=()=>page.locator('.page-header:visible h1').evaluate(el=>{const r=el.getBoundingClientRect();return {x:r.x,y:r.y};});
 const dockedGutters=async(secondaryId,moveLabel,name,dark)=>{
  const root=page.locator('.reorderable-panels.is-split:visible').first();
  const measure=()=>root.evaluate(root=>{
   const primary=root.querySelector('[data-surface="page"]'),secondary=[...root.querySelectorAll(':scope > .reorderable-panel')].find(el=>el!==primary);
   const content=primary.querySelector(':scope > .pane-content'),style=getComputedStyle(content),p=content.getBoundingClientRect(),s=secondary.getBoundingClientRect();
   return {left:secondary.dataset.position==='0',gap:secondary.dataset.position==='0'?p.left+parseFloat(style.paddingLeft)-s.right:s.left-p.right+parseFloat(style.paddingRight),titleY:primary.querySelector('h1').getBoundingClientRect().y};
  });
  const right=await measure();assert.equal(right.left,false);assert.ok(right.gap>=24,'Right-docked panel leaves a comfortable gutter before page content');
  const handle=()=>root.getByRole('button',{name:moveLabel,exact:true});
  await handle().focus();await page.keyboard.press('ArrowLeft');
  await root.locator(`[data-panel-id="${secondaryId}"][data-position="0"]`).waitFor();await settled();
  const left=await measure();assert.equal(left.left,true);assert.ok(Math.abs(left.gap-right.gap)<1,'Page-to-panel gutter is the same with the panel docked left or right');assert.equal(left.titleY,right.titleY,'Docking preserves the page title top position');
  await page.getByRole('heading',{level:1}).click();await page.mouse.move(0,0);await shot(`pane-${name}-left-${dark?'dark':'light'}`);
  await handle().focus();await page.keyboard.press('ArrowRight');await root.locator(`[data-panel-id="${secondaryId}"][data-position="1"]`).waitFor();await settled();
  const restored=await measure();assert.ok(Math.abs(restored.gap-right.gap)<1,'Restoring the panel keeps the shared gutter');
 };
 await page.addInitScript(()=>{if(location.search.includes('panes=true')){sessionStorage.clear();localStorage.removeItem('studio-thread-panel:owner');}});
 for(const viewport of [{width:1440,height:1000},{width:390,height:844}])for(const dark of [false,true]){
  await page.setViewportSize(viewport);empty=false;
  const expected=viewport.width>700?{x:259,y:41}:{x:21,y:61};
  const anchored=async state=>{await settled();const actual=await headingPosition();assert.ok(Math.abs(actual.x-expected.x)<1&&Math.abs(actual.y-expected.y)<1,`${state}: title remains at its accepted anchor ${JSON.stringify({actual,expected})}`);if(!dark)paneGeometry.push({state,width:viewport.width,heading:actual});};
  // A thread's title moves with its chat column when the work panel opens or closes, at the same height.
  const threadAnchored=async state=>{await settled();const {x,y}=await inChatColumn(state,expected.y);if(!dark)paneGeometry.push({state,width:viewport.width,heading:{x,y}});};
  await page.goto(`${base}tests/thread-list.html?panes=true&layout=${++navigation}#thread=thread-a`);
  await page.getByText('Thread detail loaded',{exact:true}).waitFor();await theme(dark);await settled();
  const work=page.locator('[data-panel-id="page"]:visible');
  if(viewport.width>700){
   await work.waitFor();await threadAnchored('thread-open');
   const workTop=await work.evaluate(el=>el.getBoundingClientRect().y);assert.equal(workTop,21,'The desktop work frame uses the compact shared top inset');
   if(!dark)paneGeometry.push({state:'thread-work-frame',width:viewport.width,top:workTop});
   await shot(`pane-thread-open-${viewport.width}-${dark?'dark':'light'}`);
   await dockedGutters('page','Move Artifacts pane','thread',dark);
   await work.getByRole('button',{name:'Close page',exact:true}).click();
  }
  await page.getByRole('button',{name:'Open work panel',exact:true}).waitFor();await threadAnchored('thread-closed');
  await shot(`pane-thread-closed-${viewport.width}-${dark?'dark':'light'}`);
  if(viewport.width<700){
   await page.getByRole('button',{name:'Open work panel',exact:true}).click();const drawer=page.getByRole('dialog',{name:'Thread work',exact:true});await drawer.waitFor();await settled();
   const bounds=await drawer.boundingBox();assert.ok(Math.abs(bounds.x-8)<1&&Math.abs(bounds.y-48)<1&&Math.abs(bounds.width-(await pageWidth()-16))<1,'The phone drawer has the inset frame below navigation');
   const inset=await drawer.locator('.work-drawer-content').evaluate(el=>{const style=getComputedStyle(el);return [style.paddingTop,style.paddingRight,style.paddingBottom,style.paddingLeft];});assert.deepEqual(inset,['12px','12px','12px','12px'],'The shared drawer owns every inset');
   await shot(`pane-thread-open-${viewport.width}-${dark?'dark':'light'}`);await drawer.getByRole('button',{name:'Close page',exact:true}).click();await drawer.waitFor({state:'hidden'});await threadAnchored('thread-drawer-closed');
  }
  await page.goto(`${base}tests/thread-list.html?panes=true&layout=${++navigation}#knowledge&project=${project}`);
  await page.getByRole('button',{name:'Alpha document',exact:true}).waitFor();await theme(dark);await anchored('knowledge-closed');await shot(`pane-knowledge-closed-${viewport.width}-${dark?'dark':'light'}`);
  await page.getByRole('button',{name:'Alpha document',exact:true}).click();await page.getByText('Shared pane geometry document.',{exact:true}).waitFor();await settled();
  // On a phone a document opens full screen, with a way back to the list.
  const documentSurface=page.locator(viewport.width>700?'[data-panel-id="document"]:visible':'.knowledge-fullscreen:visible');
  const documentTop=await documentSurface.evaluate(el=>el.getBoundingClientRect().y);
  assert.equal(documentTop,viewport.width>700?21:expected.y,'Knowledge uses the shared docked frame, or the page itself on a phone');
  if(viewport.width>700)await anchored('knowledge-open');else{
   const bounds=await documentSurface.boundingBox();assert.ok(Math.abs(bounds.x-expected.x)<1&&Math.abs(bounds.width-(await pageWidth()-2*expected.x))<1,'A phone document has the page inset on both sides');
   assert.equal(await documentSurface.getByRole('heading',{level:1}).count(),0,'A phone document has no extra page heading');
  }
  if(!dark)paneGeometry.push({state:'knowledge-document-frame',width:viewport.width,top:documentTop});
  await shot(`pane-knowledge-open-${viewport.width}-${dark?'dark':'light'}`);
  if(viewport.width>700)await dockedGutters('document','Move Knowledge document pane','knowledge',dark);
  await page.getByRole('button',{name:viewport.width<700?'Back to knowledge':'Close knowledge',exact:true}).click();if(viewport.width<700){await documentSurface.waitFor({state:'hidden'});assert.equal(await page.getByRole('button',{name:'Alpha document',exact:true}).evaluate(el=>el===document.activeElement),true,'Closing Knowledge returns focus to its list row');}await anchored('knowledge-returned');
  if(viewport.width<700){
   await page.getByRole('button',{name:'Add knowledge',exact:true}).click();
   await documentSurface.getByRole('textbox',{name:'Document title',exact:true}).waitFor();
   await page.getByRole('button',{name:'Back to knowledge',exact:true}).click();await documentSurface.waitFor({state:'hidden'});await anchored('knowledge-new-cancelled');
   assert.equal(await page.getByRole('button',{name:'Add knowledge',exact:true}).evaluate(el=>el===document.activeElement),true,'Cancelling a new document returns focus to Add, even after reading a document');
   await page.getByRole('button',{name:'Zulu decision',exact:true}).click();
   await documentSurface.waitFor();
   await documentSurface.getByRole('region',{name:'Document review',exact:true}).getByText('Proposed',{exact:true}).waitFor();
   await shot(`pane-knowledge-proposal-${viewport.width}-${dark?'dark':'light'}`);
   // The review footer is the last thing in the page card, however little or much the document holds.
   const review=documentSurface.getByRole('region',{name:'Document review',exact:true});
   const footerAtEnd=async when=>{
    const {footer,end}=await review.evaluate(el=>{const shell=document.querySelector('.page-shell'),style=getComputedStyle(shell);return {footer:el.getBoundingClientRect().bottom,end:shell.getBoundingClientRect().bottom-parseFloat(style.paddingBottom)-parseFloat(style.borderBottomWidth)};});
    assert.ok(Math.abs(footer-end)<1&&footer<=viewport.height,`The document review footer stays at the bottom of the screen ${when}: ${footer} of ${end}`);
   };
   await footerAtEnd('for a short proposal');
   await documentSurface.getByRole('button',{name:'Share',exact:true}).click();
   const peopleSearch=page.getByRole('combobox',{name:'Search people…',exact:true});await peopleSearch.waitFor();await page.waitForFunction(()=>document.activeElement?.getAttribute('aria-label')==='Search people…');await settled();
   assert.equal(await peopleSearch.evaluate(el=>el===document.activeElement),true,'Knowledge Share focuses its nested people search');
   await page.keyboard.press('Escape');await peopleSearch.waitFor({state:'hidden'});assert.equal(await documentSurface.isVisible(),true,'The first Escape closes Share before the document');
   await page.keyboard.press('Escape');await documentSurface.waitFor({state:'hidden'});
   assert.equal(await page.getByRole('button',{name:'Zulu decision',exact:true}).evaluate(el=>el===document.activeElement),true,'Escape returns focus to the document row');
   longProposal=true;await page.goto(`${base}tests/thread-list.html?panes=true&layout=${++navigation}#knowledge&project=${project}&doc=${id(2)}`);await theme(dark);
   const lastLine=page.getByText('Paragraph 40.',{exact:true});await lastLine.waitFor();
   await footerAtEnd('for a long proposal');
   await shot(`pane-knowledge-proposal-long-${viewport.width}-${dark?'dark':'light'}`);
   await lastLine.scrollIntoViewIfNeeded();await footerAtEnd('while the proposal scrolls');
   const line=await lastLine.boundingBox(),bar=await review.boundingBox();assert.ok(line.y+line.height<=bar.y,'The end of a long proposal is read above the footer');
   longProposal=false;
  }
  await page.goto(`${base}tests/thread-list.html?panes=true&layout=${++navigation}#signals&project=${project}&view=incidents`);await page.getByRole('heading',{name:'Signals',exact:true}).waitFor();await theme(dark);await anchored('signals-primary');
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true,'Shared pane geometry fits the viewport');
 }
 if(process.env.LAYOUT_SCREENSHOTS)await writeFile(`${process.env.LAYOUT_SCREENSHOTS}/pane-geometry.json`,JSON.stringify(paneGeometry,null,2));
 console.log('Pane title and frame geometry:',JSON.stringify(paneGeometry));
 // Creation controls retain contrast inside each shared muted toolbar, including disabled state.
 await page.evaluate(async()=>{
  const React=(await import('/node_modules/.vite/deps/react.js')).default;
  const {createRoot}=(await import('/node_modules/.vite/deps/react-dom_client.js')).default;
  const {PageAddAction}=await import('/src/components/PageAddAction.tsx');
  const {PanelAddAction}=await import('/src/components/PanelAddAction.tsx');
  const {PeoplePickerAction}=await import('/src/components/PeoplePickerAction.tsx');
  const h=React.createElement,mount=document.createElement('div');mount.id='creation-actions-check';document.body.append(mount);
  createRoot(mount).render(h('div',{className:'reorderable-panel'},['docked-page-heading','page-actions','panel-muted-actions'].map(className=>h('div',{key:className,className},
   h(PageAddAction,{label:`New ${className}`,disabled:true,onClick:()=>{}}),
   h(PanelAddAction,{label:`Add ${className}`,open:false,compact:true,disabled:true,onToggle:()=>{}}),
   h(PeoplePickerAction,{trigger:'Add person',triggerLabel:`Add person ${className}`,compact:true,popupLabel:'Add person',searchLabel:'Search people',orgId:'org',marked:[],markLabel:'Added',onPick:()=>{}})
  ))));
 });
 await page.locator('#creation-actions-check button').first().waitFor();
 await page.mouse.move(0,0);
 for(const dark of [false,true]){
  await theme(dark);
  const controls=await page.locator('#creation-actions-check button').evaluateAll(buttons=>buttons.map(el=>{let opacity=1;for(let node=el;node;node=node.parentElement)opacity*=Number(getComputedStyle(node).opacity);return {opacity,plus:!!el.querySelector('.lucide-plus')};}));
  assert.equal(controls.length,9);assert.ok(controls.every(control=>control.opacity===1&&control.plus),'all creation controls stay bright at rest, including disabled controls and people pickers');
 }
 assert.deepEqual(errors,[]);console.log('Shared list layout: matching gutters, row/header sizing, header typography, working sorts, bright add actions and centered empty states passed at desktop/phone widths in both themes.');
} catch(error) {console.error((await page.locator('body').innerText()).slice(0,3500));console.error(errors);throw error;} finally {await browser.close();await server.close();}
