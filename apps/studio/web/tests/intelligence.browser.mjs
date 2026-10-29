// Actual authenticated Foundry services, explicitly synthetic records, no mocked product endpoints.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
const base=(process.env.STUDIO_PUBLIC_ORIGIN ?? process.env.FOUNDRY_PUBLIC_ORIGIN);
const token=(process.env.STUDIO_SMOKE_TOKEN ?? process.env.FOUNDRY_SMOKE_TOKEN);
const identity=(process.env.STUDIO_SMOKE_IDENTITY ?? process.env.FOUNDRY_SMOKE_IDENTITY);
assert.ok(base&&token&&identity?.startsWith('intelligence-'),'Use isolated intelligence qualification credentials.');
const browser=await chromium.launch({executablePath:process.env.CHROME_EXECUTABLE||'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true});
const context=await browser.newContext({baseURL:base,viewport:{width:1440,height:1000}});
const errors=[];
try {
  const login=await context.request.post('/auth/smoke',{headers:{Origin:base,'X-Foundry-Smoke-Token':token},data:{identity,name:'Synthetic Alice (qualification)'}});
  assert.equal(login.status(),200);
  const session=await(await context.request.get('/auth/session')).json();
  const orgId=session.organizations[0].id;
  const send=async(path,data)=>{
    const response=await context.request.post(path,{headers:{Origin:base,'X-Foundry-CSRF':session.csrfToken},data});
    const value=await response.json();assert.equal(response.status(),200,`${path}: ${JSON.stringify(value)}`);return value;
  };
  const operate=(capability,resourceId,args)=>send('/api/v1/intelligence/operations',{orgId,resourceId,capability,arguments:args});
  const suffix=crypto.randomUUID();
  const goal=await operate('goals.put',orgId,{parentId:orgId,kind:'goal',title:`Synthetic browser goal ${suffix}`,body:'Visible persisted goal for browser qualification.',state:'active',operationId:crypto.randomUUID()});
  const page=await context.newPage();page.on('pageerror',error=>errors.push(error.message));
  await page.goto('/');
  await page.getByRole('button',{name:new RegExp(`Synthetic browser goal ${suffix}`)}).click();
  await page.getByRole('heading',{name:goal.title,exact:true}).waitFor();
  assert.ok(await page.getByText('Visible persisted goal for browser qualification.',{exact:true}).isVisible());
  await page.reload();await page.getByRole('heading',{name:goal.title,exact:true}).waitFor();
  await page.getByRole('button',{name:'Back to threads',exact:true}).click();
  await page.getByRole('textbox',{name:'Search threads',exact:true}).fill(`no-match-${suffix}`);
  await page.getByText('No matching threads.',{exact:true}).waitFor();
  await page.getByRole('button',{name:'Reset filters',exact:true}).click();
  const grant=await operate('automation.grant.create',goal.id,{targetId:goal.id,action:'knowledge.read',operationId:crypto.randomUUID(),expiresAt:new Date(Date.now()+7*86400000).toISOString(),maxInvocations:2,tokenBudget:1000,maxAttempts:1});
  const routine=await operate('routine.create',goal.id,{grantId:grant.id,targetId:goal.id,action:'knowledge.read',timezone:'America/Los_Angeles',localTime:'09:00',weekdays:[1,2,3,4,5,6,7],arguments:{prompt:'Read the synthetic browser goal.'},maxTokens:100,maxAttempts:1,operationId:crypto.randomUUID()});
  await page.getByRole('button',{name:/^Account menu for /}).click();
  await page.getByRole('menuitem',{name:'Settings',exact:true}).click();
  await page.getByRole('button',{name:'Routines',exact:true}).click();
  await page.getByRole('heading',{name:'Routines',exact:true}).waitFor();
  const row=page.getByRole('listitem').filter({hasText:goal.title});
  await row.getByRole('button',{name:'Pause',exact:true}).click();
  await row.getByRole('button',{name:'Resume',exact:true}).waitFor();
  await page.getByRole('button',{name:'Close settings',exact:true}).click();
  const invocation=await operate('invocation.create',goal.id,{grantId:grant.id,targetId:goal.id,targetVersion:goal.version,action:'knowledge.read',operationId:crypto.randomUUID(),arguments:{id:goal.id},workRef:{},maxTokens:100,maxAttempts:1,deadline:new Date(Date.now()+3600000).toISOString()});
  const question=`Synthetic decision ${suffix}`;
  const decision=await operate('decision.create',goal.id,{invocationId:invocation.id,respondentId:session.user.id,kind:'clarification',question,operationId:crypto.randomUUID(),expiresAt:new Date(Date.now()+1800000).toISOString()});
  await page.getByRole('button',{name:new RegExp(`Synthetic browser goal ${suffix}`)}).click();
  await page.getByText(question,{exact:true}).waitFor();
  const decisionRow=page.getByRole('listitem').filter({hasText:question});
  await decisionRow.getByRole('textbox',{name:'Answer decision',exact:true}).fill('Synthetic authenticated answer');
  await decisionRow.getByRole('button',{name:'Answer',exact:true}).click();
  await page.getByText(question,{exact:true}).waitFor({state:'hidden'});
  const replied=await operate('decision.get',goal.id,{id:decision.id});
  assert.ok(['answered','consumed'].includes(replied.state));
  await page.goto('/#system');
  await page.getByRole('button',{name:'Conversation history',exact:true}).click();
  await page.getByRole('heading',{name:'Chief',exact:true}).waitFor();
  await page.getByRole('button',{name:'Conversation history',exact:true}).click();
  await page.getByRole('textbox',{name:'Message Chief',exact:true}).waitFor();
  // Native question qualification uses a real pending same-session request supplied by the owning runtime canary.
  if((process.env.STUDIO_SMOKE_INPUT_CONVERSATION_ID ?? process.env.FOUNDRY_SMOKE_INPUT_CONVERSATION_ID)){
    const id=(process.env.STUDIO_SMOKE_INPUT_CONVERSATION_ID ?? process.env.FOUNDRY_SMOKE_INPUT_CONVERSATION_ID);
    await page.evaluate(({id,user,org})=>sessionStorage.setItem(`foundry:${user}:${org}:chief`,id),{id,user:session.user.id,org:orgId});
    await page.reload();
    const actual=await(await context.request.get(`/api/v1/conversations/${id}/inputs`)).json();
    const input=actual.inputs.find(value=>value.kind==='question'&&value.canReply);
    assert.ok(input,'A real authenticated native question must be pending.');
    const nativeRow=page.getByRole('listitem').filter({hasText:input.prompt});
    await nativeRow.getByRole('textbox',{name:'Answer Chief',exact:true}).fill('Synthetic native continuation answer');
    await nativeRow.getByRole('button',{name:'Answer',exact:true}).click();
    await page.getByText(input.prompt,{exact:true}).waitFor({state:'hidden'});
    const latest=await(await context.request.get(`/api/v1/conversations/${id}/inputs`)).json();
    assert.ok(!latest.inputs.some(value=>value.inputRequestId===input.inputRequestId&&value.canReply));
  }
  await operate('automation.grant.revoke',goal.id,{id:grant.id});
  assert.deepEqual(errors,[]);
  console.log(JSON.stringify({ok:true,goalId:goal.id,routineId:routine.id,decisionId:decision.id,checks:['persisted-goal-navigation','routine-pause','assigned-decision-answer','chief-history'],nativeInput:!!(process.env.STUDIO_SMOKE_INPUT_CONVERSATION_ID ?? process.env.FOUNDRY_SMOKE_INPUT_CONVERSATION_ID)}));
}finally{await context.close();await browser.close();}
