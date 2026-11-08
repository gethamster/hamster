// The thread list polls cheap summaries and reads the open thread's full detail on its own; neither
// poll, nor the presentation poll beside them, stacks a request on one the server has not answered
// yet. A stacked GET is held by the browser behind the pending one, and the held ones reach the
// server together once it answers fast, as when an outage starts failing them.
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
const deferred=()=>{let resolve;const promise=new Promise(done=>{resolve=done});return {promise,resolve};};
async function until(condition,message,timeout=5000){
 const deadline=Date.now()+timeout;
 while(!condition()){if(Date.now()>deadline)throw new Error(message);await new Promise(done=>setTimeout(done,50));}
}

const at='2026-11-07T10:00:00Z';
const summary=(id,title,extra={})=>({id,orgId:'org-1',projectId:'project-1',project:'Studio',version:2,runId:null,threadKind:'work',parentThreadIds:[],title,brief:`${title} brief`,summary:'',phase:'discovery',revision:0,stage:'Working',state:'Working',pinned:false,viewerId:'owner',teamWork:{attention:{stage:'Working',state:'Working',waitingFor:null}},lastMessage:null,discussions:[],records:{artifacts:[],prototypes:[]},...extra});
const quiet=summary('thread-quiet','Quiet thread');
const forwarded=summary('thread-forwarded','Forwarded thread',{
 lastMessage:{id:'m-forwarded',authorId:'owner',author:'Owner',text:'Please look at the pricing',at,sourceId:'discussion-pricing',destinationId:'thread-forwarded',deliveryId:'delivery-1'},
 discussions:[{id:'discussion-pricing',ownerId:'thread-forwarded',parentId:null,title:'Pricing talk',handoff:'',pinned:false,lastMessage:null}],
});
// An execution's question for the viewer and its stored prototype version come with the summary, so its rows show them unopened.
const question=summary('thread-question','Question thread',{phase:'building',revision:1,stage:'Question for you',state:'Needs you',records:{artifacts:[],prototypes:[{id:'preview-1',threadId:'thread-question',revision:1,versionId:'version-1',brief:'Question thread brief'}]}});
const detailText='Only the full thread carries this message';
const {lastMessage:_,...quietFields}=quiet;
const quietDetail={...quietFields,teamWork:undefined,messages:[{id:'m-detail',authorId:'owner',author:'Owner',text:detailText,at}],members:[{id:'owner',name:'Owner'}],permissions:{},records:{artifacts:[],prototypes:[],releases:[],approvals:[]},discussions:[],knowledgeProposals:[],acceptedKnowledge:[],conversationId:null};
// A command's response is the thread's detail, whose statuses come from a live refresh: here they differ from the list's.
const sent={id:'m-sent',authorId:'owner',author:'Owner',text:'Ship it',at};
const commandDetail={...quietDetail,version:3,phase:'released',stage:'Released',state:'Done',teamWork:{attention:{stage:'Released',state:'Done',waitingFor:null}},lifecycle:{currentVersionId:'version-1',versions:[],questions:[],reviews:[],findings:[],release:{versionId:'version-1',policy:'manual',status:'verified',requiredReviewerIds:[]},events:[]},messages:[...quietDetail.messages,sent]};
// A recovery whose lost window holds both the thread's message and a discussion's: the divider marks the thread's own
// timeline only, as its start images and previews do.
const asideText='An aside written after the restore';
const aside={id:'discussion-quiet',ownerId:'thread-quiet',parentId:null,title:'Quiet aside',handoff:'',pinned:false};
const recoveredSummary={...quiet,version:4,discussions:[{...aside,lastMessage:null}]};
const recoveredDetail={...quietDetail,version:4,
 teamWork:{attention:{stage:'Working',state:'Working',waitingFor:null},state:'running',progress:null,workspace:null,deliveries:[],questions:[],scopeBinding:null,startImages:[],previews:[],screenshots:[],
  recovery:{generation:2,lostGeneration:1,lostSandboxId:'sandbox-1',sandboxId:'sandbox-2',restarted:false,lostReason:null,lostAt:'2026-11-07T11:00:00Z',recoveredAt:'2026-11-07T11:01:00Z',replaces:[1],filesLost:false,checkpointId:'checkpoint-1',checkpointSavedAt:'2026-11-07T09:00:00Z',restoreLostAt:'2026-11-07T11:00:00Z',captureWindowSeconds:60,captureBoundSeconds:120,withinBound:true,reconciledAt:null}},
 discussions:[{...aside,object:null,recordIds:[],conversationId:null,messages:[{id:'m-aside',authorId:'owner',author:'Owner',text:asideText,at:'2026-11-07T10:30:00Z'}]}]};
let quietListed=quiet, detailBody=quietDetail;
for(const value of [quiet,forwarded,question])assert.ok(!JSON.stringify(value).includes(detailText),'the detail-only message is in no summary');

const reads={list:0,detail:0,presentation:0,commands:0};
let listGate=null, detailGate=null, presentationGate=null;
await page.route('**/api/**',route=>reply(route,[]));
await page.route('**/api/v1/intelligence/presentation**',async route=>{
 reads.presentation++;
 const gate=presentationGate;if(gate)await gate.promise;
 return reply(route,{});
});
await page.route('**/auth/session',route=>reply(route,{user:{id:'owner',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'Fixture'}],projects:[{id:'project-1',orgId:'org-1',name:'Studio'}]}));
await page.route(url=>url.pathname==='/api/v1/threads',async route=>{
 if(route.request().method()!=='GET')return reply(route,[]);
 reads.list++;
 const gate=listGate;if(gate)await gate.promise;
 return reply(route,[quietListed,forwarded,question]);
});
await page.route(url=>url.pathname.startsWith('/api/v1/threads/'),async route=>{
 if(route.request().method()==='POST'&&route.request().url().endsWith(`/api/v1/threads/${quiet.id}/commands`)){reads.commands++;return reply(route,commandDetail);}
 if(route.request().method()!=='GET')return reply(route,[]);
 assert.equal(new URL(route.request().url()).pathname,`/api/v1/threads/${quiet.id}`,'only the open thread is read in full');
 reads.detail++;
 const gate=detailGate;if(gate)await gate.promise;
 return reply(route,detailBody);
});
try {
 const base=server.resolvedUrls.local[0];
 await page.goto(`${base}tests/thread-list.html`);
 const forwardedRow=page.getByRole('button',{name:/Forwarded thread/});
 await forwardedRow.waitFor();
 await page.getByRole('button',{name:/Pricing talk/}).waitFor();
 assert.equal(await forwardedRow.locator('.list-row-trailing').innerText(),'New message','a summary’s forwarded latest message marks its row');
 assert.equal(reads.detail,0,'the list reads no thread detail');
 const questionRow=page.getByRole('button',{name:/^Question thread/});
 assert.equal(await questionRow.locator('.list-row-trailing').innerText(),'Question for you','an unopened thread’s summary gives its row the question for the viewer');
 assert.equal(await page.getByRole('button',{name:/^Prototype/}).count(),1,'an unopened thread’s stored prototype version gives it a prototype row');
 assert.equal(await page.getByRole('button',{name:/^Release/}).count(),1,'a thread with a revision has a release row');
 const quietRow=page.getByRole('button',{name:/^Quiet thread/});
 assert.equal(await quietRow.locator('.list-row-trailing').innerText(),'In progress');

 listGate=deferred();presentationGate=deferred();
 const beforeHold=reads.list, presentationBeforeHold=reads.presentation;
 await until(()=>reads.list>beforeHold&&reads.presentation>presentationBeforeHold,'the list and presentation polls run every 3 seconds');
 const held=reads.list, presentationHeld=reads.presentation;
 await page.waitForTimeout(7000);
 assert.equal(reads.list,held,'no list request is issued while the previous one is pending');
 assert.equal(reads.presentation,presentationHeld,'no presentation request is issued while the previous one is pending');
 listGate.resolve();listGate=null;presentationGate.resolve();presentationGate=null;
 await until(()=>reads.list>held&&reads.presentation>presentationHeld,'the list and presentation polls resume once the pending requests answer');
 console.log('List and presentation polls: 0 additional requests across 7 seconds while one was pending; polling resumed after it answered.');

 detailGate=deferred();
 await page.getByRole('button',{name:/Quiet thread/}).click();
 await until(()=>reads.detail>=1,'opening a thread reads its detail');
 await page.getByText('Loading thread…',{exact:true}).waitFor({state:'attached'});
 await page.waitForTimeout(7000);
 assert.equal(reads.detail,1,'no detail request is issued while the previous one is pending');
 assert.equal(await page.getByText(detailText).count(),0);
 detailGate.resolve();detailGate=null;
 await page.getByText(detailText).first().waitFor();
 await until(()=>reads.detail>1,'the detail poll resumes once the pending request answers');
 console.log('Detail poll: 1 request across 7 seconds while it was pending; the full thread rendered after it answered.');

 // Rows read summaries only: the open thread's detail, and a command's response with live statuses, leave its row as listed.
 await page.getByRole('combobox',{name:'Message the thread'}).fill(sent.text);
 await page.getByRole('button',{name:'Send message'}).click();
 await until(()=>reads.commands===1,'the message is sent as a command');
 await page.getByText(sent.text,{exact:true}).first().waitFor();
 await page.goBack();
 await quietRow.waitFor();
 await page.waitForTimeout(3500);
 assert.equal(await quietRow.locator('.list-row-trailing').innerText(),'In progress','opening a thread and a command’s response do not change its row’s status');
 assert.equal(await questionRow.locator('.list-row-trailing').innerText(),'Question for you');
 assert.equal(await page.getByRole('button',{name:/^Prototype/}).count(),1,'the command’s detail adds no rows');
 console.log('Rows: an unopened thread showed its question and prototype; opening a thread and a command left its row as listed.');

 // Closing a thread aborts its pending detail read; reopening it reads the detail again at once instead of waiting on the aborted one.
 detailGate=deferred();
 const beforeReopen=reads.detail;
 await quietRow.click();
 await until(()=>reads.detail>beforeReopen,'opening the thread reads its detail');
 const abandoned=reads.detail;
 await page.goBack();
 await quietRow.waitFor();
 await quietRow.click();
 await until(()=>reads.detail>abandoned,'reopening the thread while its previous detail is pending reads it again',2000);
 detailGate.resolve();detailGate=null;
 await page.getByText(detailText).first().waitFor();
 console.log('Detail poll: reopening a thread while its aborted detail was pending read it again at once.');

 quietListed=recoveredSummary;detailBody=recoveredDetail;
 const divider=page.locator('.recovery-divider');
 await divider.first().waitFor();
 assert.equal(await divider.count(),1,'the thread’s own timeline marks where work was lost');
 await page.goBack();
 await page.getByRole('button',{name:/Quiet aside/}).click();
 await page.getByText(asideText,{exact:true}).first().waitFor();
 assert.equal(await divider.count(),0,'a discussion’s timeline has no lost-work divider');
 console.log('Recovery divider: shown in the thread, not in its discussion.');

 await page.waitForTimeout(500);
 assert.deepEqual(errors,[]);
 console.log('Thread list summaries, the open thread’s detail and the list, detail and presentation poll guards passed.');
} catch (error) { console.error('PAGE ERRORS',errors); console.error((await page.locator('body').innerText()).slice(0,6000)); throw error; } finally {await browser.close();await server.close()}
