// Starting a thread again after an attempt whose answer was lost must not start a second thread:
// the retry sends the first attempt's operation ID, which the server answers with the thread it
// already created. A new request (another idea, or the same idea after a success) gets a new ID.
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

const at='2026-11-13T10:00:00Z';
const thread=(id,idea)=>({id,orgId:'org-1',projectId:'project-1',project:'Studio',version:1,runId:null,threadKind:'work',parentThreadIds:[],title:idea,brief:idea,summary:'',phase:'discovery',revision:0,stage:'Working',state:'Working',pinned:false,viewerId:'owner',teamWork:{attention:{stage:'Working',state:'Working',waitingFor:null}},lastMessage:null,messages:[{id:`${id}-opening`,authorId:'owner',author:'Owner',text:idea,at}],members:[{id:'owner',name:'Owner'}],permissions:{},records:{artifacts:[],prototypes:[],releases:[],approvals:[]},discussions:[],knowledgeProposals:[],acceptedKnowledge:[],conversationId:null});
// The server's dedupe: one thread per operation ID, refused when the ID comes back with other content.
const created=new Map();
const posts=[];
let loseNextAnswer=false;
await page.route('**/api/**',route=>reply(route,[]));
await page.route('**/auth/session',route=>reply(route,{user:{id:'owner',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'Fixture'}],projects:[{id:'project-1',orgId:'org-1',name:'Studio'}]}));
await page.route(url=>url.pathname==='/api/v1/threads',async route=>{
 if(route.request().method()!=='POST')return reply(route,[...created.values()].map(entry=>entry.thread));
 const body=route.request().postDataJSON();posts.push(body);
 let entry=created.get(body.operationId);
 if(entry&&entry.idea!==body.idea)return reply(route,{error:'Studio already used this request with different content. Reload the page and try again.'},409);
 if(!entry){entry={idea:body.idea,thread:thread(`thread-${created.size+1}`,body.idea)};created.set(body.operationId,entry);}
 // The thread is committed; the answer is lost on the way back.
 if(loseNextAnswer){loseNextAnswer=false;return route.abort('failed');}
 return reply(route,entry.thread);
});
await page.route(url=>url.pathname.startsWith('/api/v1/threads/'),route=>{
 const id=new URL(route.request().url()).pathname.split('/')[4];
 const entry=[...created.values()].find(value=>value.thread.id===id);
 return entry&&route.request().method()==='GET'?reply(route,entry.thread):reply(route,[]);
});

async function start(idea){
 await page.getByRole('button',{name:'New thread'}).first().click();
 const field=page.getByRole('combobox',{name:'What do you want to work on?'});
 await field.fill(idea);
 return field;
}
const submit=()=>page.getByRole('button',{name:'Start thread'}).click();
const opened=idea=>page.getByRole('heading',{name:idea}).first().waitFor();
try {
 await page.goto(`${server.resolvedUrls.local[0]}tests/thread-list.html`);
 await page.getByRole('button',{name:'New thread'}).first().waitFor();

 await start('Ship the release notes');
 loseNextAnswer=true;
 await submit();
 await page.locator('.chat-composer-error').waitFor();
 assert.equal(created.size,1,'the lost attempt created its thread on the server');
 await submit();
 await opened('Ship the release notes');
 assert.equal(posts.length,2);
 assert.equal(posts[1].operationId,posts[0].operationId,'the retry of the same request sends the first attempt’s operation ID');
 assert.equal(created.size,1,'the retry after a lost answer starts no second thread');

 // A new request with the same words is another thread.
 await start('Ship the release notes');
 await submit();
 await page.getByRole('button',{name:'Start thread'}).waitFor({state:'detached'});
 assert.notEqual(posts[2].operationId,posts[0].operationId,'a new request after a success gets a new operation ID');
 assert.equal(created.size,2);

 // A failed request the person then changes is a different request.
 await start('Draft the launch email');
 loseNextAnswer=true;
 await submit();
 await page.locator('.chat-composer-error').waitFor();
 await page.getByRole('combobox',{name:'What do you want to work on?'}).fill('Draft the launch email for Monday');
 await submit();
 await opened('Draft the launch email for Monday');
 assert.notEqual(posts[4].operationId,posts[3].operationId,'a changed request gets a new operation ID');
 assert.equal(created.size,4,'the changed request starts its own thread');
 assert.deepEqual(errors,[]);
 console.log('thread create retry: one thread per request across a lost answer');
} catch (error) { console.error('PAGE ERRORS',errors); console.error('POSTS',posts); console.error((await page.locator('body').innerText()).slice(0,6000)); throw error; } finally {await browser.close();await server.close()}
