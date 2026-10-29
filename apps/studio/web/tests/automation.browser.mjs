// Authenticate the existing synthetic proposer; authorize only the actual saved bounded proposal.
import assert from 'node:assert/strict';
import {chromium} from 'playwright';
const base=(process.env.STUDIO_PUBLIC_ORIGIN ?? process.env.FOUNDRY_PUBLIC_ORIGIN),identity=(process.env.STUDIO_SMOKE_IDENTITY ?? process.env.FOUNDRY_SMOKE_IDENTITY),token=(process.env.STUDIO_SMOKE_TOKEN ?? process.env.FOUNDRY_SMOKE_TOKEN);
const id=(process.env.STUDIO_SMOKE_AUTOMATION_ID ?? process.env.FOUNDRY_SMOKE_AUTOMATION_ID),conversationId=(process.env.STUDIO_SMOKE_CONVERSATION_ID ?? process.env.FOUNDRY_SMOKE_CONVERSATION_ID);
assert.ok(base&&identity?.startsWith('intelligence-')&&token&&id&&conversationId);
const browser=await chromium.launch({executablePath:'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const context=await browser.newContext({baseURL:base,viewport:{width:1440,height:1000}});
try{
 const login=await context.request.post('/auth/smoke',{headers:{Origin:base,'X-Foundry-Smoke-Token':token},data:{identity,name:'Synthetic Alice (qualification)'}});assert.equal(login.status(),200);
 const session=await(await context.request.get('/auth/session')).json();const orgId=session.organizations[0].id;
 const read=async()=>{const response=await context.request.post('/api/v1/intelligence/operations',{headers:{Origin:base,'X-Foundry-CSRF':session.csrfToken},data:{orgId,capability:'automation.get',arguments:{id}}});assert.equal(response.status(),200);return response.json();};
 const proposed=await read();assert.equal(proposed.assignedTo,session.user.id);assert.ok(['pending','authorized'].includes(proposed.state));if(proposed.state==='pending')assert.equal(proposed.canAuthorize,true);
 assert.equal(proposed.proposal.action,'agent.invoke');assert.equal(proposed.proposal.budgetKind,'bounded_calls');assert.equal(proposed.proposal.maxInvocations,1);assert.equal(proposed.proposal.maxAttempts,1);assert.equal(proposed.proposal.maxModelCalls,5);assert.equal(proposed.proposal.maxInputBytes,131072);assert.equal(proposed.proposal.maxOutputBytes,65536);
 const page=await context.newPage();const errors=[];page.on('pageerror',e=>errors.push(e.message));await page.goto('/#system');
 await page.evaluate(({user,org,id})=>sessionStorage.setItem(`foundry:${user}:${org}:chief`,id),{user:session.user.id,org:orgId,id:conversationId});await page.reload();
 if(proposed.state==='authorized'){
 await page.getByRole('textbox',{name:'Message Chief',exact:true}).waitFor();assert.equal(await page.getByText('Authorize work',{exact:true}).count(),0);assert.ok(proposed.workRef?.id);console.log(JSON.stringify({ok:true,requestId:id,conversationId,grantId:proposed.grantId,workRef:proposed.workRef,checks:['persisted-authorized-work','no-repeat-authorization']}));
 }else{
 const row=page.getByRole('listitem').filter({has:page.getByText('Authorize work',{exact:true})});await row.waitFor();
 assert.ok(await row.getByText(/5 model calls each/).isVisible());await row.getByText('Authorization scope',{exact:true}).click();
 assert.ok(await row.getByText(/131,072 input bytes.*65,536 output bytes/).isVisible());
 for(const source of proposed.approvedReadSources||[]){assert.ok(await row.getByText(`${source.name} · v${source.version} · Read only`,{exact:true}).isVisible());}
 const replyPromise=page.waitForResponse(response=>response.url().endsWith('/api/v1/intelligence/operations')&&response.request().postDataJSON()?.capability==='automation.authorize');
 await row.getByRole('button',{name:'Authorize',exact:true}).click();const reply=await replyPromise;assert.equal(reply.status(),200);const receipt=await reply.json();
 const approved=await read();assert.equal(approved.state,'authorized');assert.ok(approved.grantId);assert.ok(approved.workRef?.id||receipt.workRef?.id);
 await page.getByText('Authorize work',{exact:true}).waitFor({state:'hidden'});assert.deepEqual(errors,[]);
 console.log(JSON.stringify({ok:true,requestId:id,conversationId,grantId:approved.grantId,workRef:approved.workRef,receipt,checks:['actual-native-proposal','authenticated-assigned-proposer','exact-bound-card','durable-authorized-work']}));
 }
}finally{await context.close();await browser.close();}
