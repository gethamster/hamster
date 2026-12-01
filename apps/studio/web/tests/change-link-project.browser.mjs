// A change link that names the wrong project still opens the change in its own project, and a
// change that is nowhere the member can read says so plainly, with no Try again that cannot work.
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
const reply=(route,value,status=200)=>route.fulfill({status,contentType:'application/json',body:JSON.stringify(value)});
const found={id:'submission:moved',provider:'our_git',title:'Keep the review indicator',repositoryId:'r1',repository:'system',branch:'fix',baseBranch:'main',headSha:'a'.repeat(40),state:'pending',blockers:[],canReview:true,canApprove:true,checks:[],files:[]};
await page.route('**/api/**',route=>reply(route,[]));
await page.route('**/projects/*/media?**',route=>reply(route,{media:[],canAdd:false}));
await page.route('**/auth/session',route=>reply(route,{user:{id:'owner',name:'Owner'},csrfToken:'fixture',organizations:[{id:'org-1',name:'Fixture',canManageOrganization:true}],projects:[{id:'platform',orgId:'org-1',name:'Platform'},{id:'system',orgId:'org-1',name:'System'}]}));
await page.route('**/projects/*/source',route=>reply(route,{provider:'our_git'}));
await page.route('**/projects/*/releases**',route=>{
 const path=decodeURIComponent(new URL(route.request().url()).pathname);
 if(path.endsWith('/changes'))return reply(route,{changes:path.includes('/system/')?[found]:[]});
 if(path.endsWith('/system/releases/changes/submission:moved'))return reply(route,found);
 if(path.includes('/changes/'))return reply(route,{error:'The requested item was not found.'},404);
 return reply(route,{available:false,configuration:null,builds:[]});
});
await page.route('**/organizations/org-1/releases/changes/**',route=>{
 const path=decodeURIComponent(new URL(route.request().url()).pathname);
 return path.endsWith('/submission:moved/project')?reply(route,{projectId:'system'}):reply(route,{error:'The requested item was not found.'},404);
});
const shot=process.env.SCREENSHOT_DIR;
try{
 await page.goto(`${server.resolvedUrls.local[0]}tests/managed-releases.html#releases?project=platform&change=${encodeURIComponent('submission:moved')}`);
 const review=page.getByRole('region',{name:'Change review'});
 await review.getByText('Keep the review indicator').first().waitFor();
 const route=new URLSearchParams(new URL(page.url()).hash.split('?')[1]);
 assert.equal(route.get('project'),'system');
 assert.equal(route.get('change'),'submission:moved');
 if(shot)await page.screenshot({path:`${shot}/after-wrong-project.png`});

 await page.goto(`${server.resolvedUrls.local[0]}tests/managed-releases.html#releases?project=platform&change=${encodeURIComponent('submission:gone')}`);
 await page.reload();
 await page.getByText('This change wasn’t found in this project.').waitFor();
 assert.equal(await page.getByRole('button',{name:'Try again',exact:true}).count(),0);
 if(shot)await page.screenshot({path:`${shot}/after-not-found.png`});
 assert.deepEqual(errors,[]);
 console.log('change link project: ok');
}finally{await browser.close();await server.close();}
