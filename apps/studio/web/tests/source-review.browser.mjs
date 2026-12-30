import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { noToast, toastWith } from './toasts.mjs';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', args: process.env.AGENT_BROWSER_ARGS?.split(',').filter(Boolean), headless: true });
const page = await browser.newPage({ locale: 'en-US', timezoneId: 'America/New_York', viewport: { width: 1280, height: 1000 } });
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const reply = (route, value, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(value) });
const painted = () => page.evaluate(() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))));
const submitted = [], approvals = [], imports = [], rejections = [], refreshes = [];
const imported = {repositoryId:'repo-1',baseSha:'a'.repeat(40),commitSha:'b'.repeat(40),treeSha:'c'.repeat(40),diff:'Pinned dependency change'};
const available = {id:'thread:thread-1',provider:'our_git',title:'Fix login',repositoryId:'repo-1',repository:'fixture/repo',branch:'threads/thread-1',baseBranch:'main',headSha:'d'.repeat(40),baseSha:'a'.repeat(40),threadId:'thread-1',author:'Andrew',state:'available',blockers:[],canReview:true,canApprove:false,checks:[{name:'Verdict',state:'failed',reportOnly:true,output:'unique failing log tail',verdictId:7,evidenceLinks:['/api/raw#/checks/0/evidence/0'],evidence:[{id:12,observation:{result:'failed',output_tail:'unique failing log tail'}}]},{name:'Latency',requirementId:'requirement-latency',state:'passed',reportOnly:true,verdictId:8,verdictSource:'chief_request',verdictRevision:'4d1c950c-05aa-441a-a2e7-401ef43b2579',verdictFreeze:'scope-freeze:'+'e'.repeat(64),verdictScope:'e'.repeat(64),contractHash:'sha256:'+'f'.repeat(64),evidence:[{id:13,observation:{result:'pass',measurement:{baseline_ms:100,candidate_ms:80,threshold_ratio:0.9,samples:20,provenance:'synthetic'}}},{id:15,observation:{result:'pass',measurement:{candidate_ms:80,threshold_ratio:0.9,samples:20,provenance:'synthetic'}}}]},{name:'Controls',state:'pending',reportOnly:true,verdictId:9,evidence:[{id:14,observation:{result:'skip',reason_code:'evidence_unavailable',note:'The check could not obtain required evidence.'}}]}],files:[{path:'src/login.ts',status:'modified',additions:1,deletions:1,patch:'@@ -1 +1 @@\n-old login\n+fixed login'}]};
available.checks[1].limitations = 'This check uses synthetic requests only.';
available.checks[1].falsifier = 'Latency did not decrease by at least 10%.';
available.verdict = {
  actions:['revise_contract'],
  run:{commit:available.headSha,current_commit:available.headSha,out_of_date:false},
  behavior:[{subjects:[available.baseSha, available.headSha],compared:4,changed:2,unchanged:2,
    proposals:[{example_index:0,question:'Which result should this input produce?'}],
    differences:[{input:{screenshot:'unbound'},before:{label:'Passed'},after:{label:'Unbound'}},
      {input:{screenshot:'numeric'},before:{label:1},after:{label:'1'}}],
    unresolved:[{input:{screenshot:'previous'},reason:'only_before'}]}],
};
let change = {...available, id:'submission:stale', state:'pending', headSha:'c'.repeat(40), canReview:false,
  latestChangeId:available.id, blockers:['Source changed since this review was submitted. Review the new revision.']};
const heldPatch = '@@ -1 +1 @@\n-Native default pronoun\n+Native default pronoun: they';
let held = {...available,id:'thread:thread-2',title:'Clarify the README',branch:'threads/thread-2',headSha:'f'.repeat(40),threadId:'thread-2',state:'held',canReview:false,canReject:true,
  blockers:['This thread conflicts with the current main in README.md. Ask the thread to merge main, resolve the conflicts and push again, or reject the change.'],
  files:[{path:'README.md',status:'modified',additions:1,deletions:1,patch:heldPatch}]};
await page.route('**/api/**', route => reply(route, []));
await page.route('**/media?target=*', route => reply(route, {media:[],canAdd:false}));
await page.route('**/auth/session', route => reply(route, {
  user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance:true,
  organizations: [{ id: 'org-1', name: 'Fixture', canManageOrganization: true }],
  projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project' }],
}));
await page.route('**/api/v1/admin/organizations/org-1/projects/project-1/source', route => reply(route, {
  provider:'our_git',ourGitAvailable:true,ourGitRepositories:[{repositoryId:'repo-1',fullName:'fixture/repo',baseBranch:'main'}],repositories:[{repositoryId:'repo-1',fullName:'fixture/repo',defaultBranch:'main'}],
}));
await page.route('**/projects/project-1/releases', route => reply(route, {available:false,configuration:null,builds:[]}));
await page.route('**/releases/changes**', route => {
  const path = decodeURIComponent(new URL(route.request().url()).pathname);
  if (path.endsWith('/verdict-refresh')) {
    refreshes.push(route.request().postDataJSON());
    assert.equal(route.request().headers()['x-studio-csrf'],'fixture');
    return reply(route, {queued:true,headSha:change.headSha});
  }
  if (path.endsWith('/review')) {
    submitted.push(route.request().postDataJSON());
    assert.equal(route.request().headers()['x-studio-csrf'],'fixture');
    change={...available,id:'submission:submission-1',state:'pending',canReview:false,canApprove:true};
    return reply(route,change);
  }
  if (path.endsWith('/reject')) {
    rejections.push(route.request().postDataJSON());
    assert.equal(route.request().headers()['x-studio-csrf'],'fixture');
    if(rejections.length===1)return reply(route,{error:'Reject response was interrupted. Retry this rejection.'},503);
    held={...held,id:'submission:rejected-1',state:'rejected',canReject:false,blockers:[],files:undefined,diff:undefined};
    return reply(route,held);
  }
  if (path.includes('/thread%3Athread-2') || path.includes('/thread:thread-2') || path.includes('/submission:rejected-1')) return reply(route,held);
  if (path.endsWith('/approve')) {
    approvals.push(route.request().postDataJSON());
    if(approvals.length===1)return reply(route,{error:'Merge response was interrupted. Retry this approval.'},503);
    change={...change,state:'merged',mergeSha:'e'.repeat(40),canApprove:false};
    return reply(route,change);
  }
  if (path.endsWith(`/changes/${available.id}`)) change = available;
  return reply(route,path.endsWith('/changes')?{changes:[change,held],errors:change.latestChangeId?['Some delivery branches could not be read. Refresh to try again.']:[]}:change);
});
await page.route('**/source/our-git/imports/current', route => reply(route, imported));
await page.route('**/source/our-git/imports', route => {
  imports.push(route.request().postDataJSON());
  return imports.length===1?reply(route,{error:'Uncertain response; retry approval.'},503):reply(route,{revisionId:'revision-1'});
});
try {
  const base=server.resolvedUrls.local[0];
  await page.goto(`${base}tests/source-branches.html#settings/projects/project-1/source`);
  await page.getByRole('tab',{name:/^Built-in Git/}).click();
  await page.getByText('fixture/repo: main',{exact:true}).waitFor();
  assert.equal(await page.getByRole('heading',{name:'Review and merge',exact:true}).count(),0);
  assert.equal(await page.getByRole('button',{name:'Submit for review',exact:true}).count(),0);
  assert.equal(await page.getByRole('button',{name:'Review imported revision',exact:true}).count(),0);
  await page.goto(`${base}tests/managed-releases.html#releases?project=project-1`);
  const firstChange = page.getByRole('button',{name:/Fix login/});
  await firstChange.waitFor();
  const changes = page.getByRole('table',{name:'Changes',exact:true});
  await changes.getByText('Awaiting approval',{exact:true}).first().waitFor();
  assert.match(await firstChange.getAttribute('aria-description'),/Out of date/);
  await firstChange.click();
  await page.getByRole('button',{name:'Diff',exact:true}).click();
 await page.getByRole('region',{name:'Changed files',exact:true}).waitFor();
  if(process.argv.includes('--narrow')) await page.setViewportSize({width:390,height:844});
  assert.equal(await page.getByRole('button',{name:'Approve and merge',exact:true}).count(),0,'a stale submission cannot be approved');
  await page.getByRole('button',{name:'Review latest revision',exact:true}).click();
  await page.getByRole('button',{name:'Accept',exact:true}).waitFor();
  assert.match(await page.getByRole('link',{name:'View thread',exact:true}).getAttribute('href'),/#thread=thread-1$/,'The source thread remains reachable when its title is omitted');
  assert.match(page.url(),/change=thread%3Athread-1/);
  await page.getByRole('button',{name:'Overview',exact:true}).click();
  const panel = page.getByRole('region',{name:'Change review',exact:true});
  await panel.getByText('Verdict: Failed', {exact:true}).waitFor();
  assert.doesNotMatch(await panel.innerText(), /unique failing log tail|100 ms baseline/);
  await panel.getByText('2 of 4 examples changed · 1 unresolved', { exact:true }).waitFor();
  if (process.env.VERDICT_OVERVIEW) await page.screenshot({path:process.env.VERDICT_OVERVIEW,animations:'disabled'});
  await panel.getByRole('button',{name:'View evidence'}).click();
  await panel.getByRole('heading',{name:'Release evidence'}).waitFor();
  const comparison = panel.getByRole('region',{name:'Observed behavior'});
  await comparison.getByRole('cell',{name:'Unbound',exact:true}).waitFor();
  await comparison.getByRole('cell',{name:'Passed',exact:true}).waitFor();
  await comparison.getByRole('cell',{name:'1',exact:true}).waitFor();
  await comparison.getByRole('cell',{name:'"1"',exact:true}).waitFor();
  await comparison.getByText(/No new result/).waitFor();
  assert.ok(await comparison.evaluate(el => el.scrollWidth <= el.clientWidth + 1));
  const requests = [];
  await page.route('**/threads/thread-1/commands', route => {
    requests.push(route.request().postDataJSON());
    return reply(route, {});
  });
  const draft = comparison.getByLabel('What should happen?');
  const choose = name=>comparison.getByRole('button',{name,exact:true}).click();
  const discard = ()=>choose('Discard draft');
  const send = comparison.getByRole('button',{name:'Send to Chief',exact:true});
  await choose('Unbound');
  assert.match(await draft.inputValue(), /Unbound/);
  assert.doesNotMatch(await draft.inputValue(), /[{}]|Required fields/);
  await discard();
  await choose('Passed');
  assert.match(await draft.inputValue(), /Passed/);
  await discard();
  assert.equal(requests.length,0);
  await choose('Other…');
  assert.equal(await draft.inputValue(),'');
  assert.ok(await send.isDisabled());
  await draft.fill('Show that the revision is unknown.');
  assert.ok(await send.isEnabled());
  await discard();
  await choose('Unbound');
  assert.equal(requests.length,0);
  await send.click();
  await panel.getByText('Sent to Chief for review.').waitFor();
  assert.equal(requests.length,1);
  assert.ok(requests[0].payload.text.includes('"label":"Unbound"'));
  assert.ok(requests[0].payload.text.includes(available.headSha));
  assert.ok(requests[0].payload.text.includes(available.baseSha));
  assert.equal(approvals.length,0);
  requests.length=0;
  if (process.env.VERDICT_COMPARISON) await comparison.screenshot({path:process.env.VERDICT_COMPARISON,animations:'disabled'});
  await panel.getByRole('button',{name:'Show all 3'}).click();
  await panel.getByRole('button',{name:/Failed.*Verdict/}).click();
  await panel.getByRole('button',{name:/Insufficient evidence.*Controls/}).click();
  await panel.getByRole('button',{name:/Passed.*Latency/}).click();
  assert.equal(await page.getByText('unique failing log tail',{exact:true}).count(),0);
  await panel.getByText('Limits · This check uses synthetic requests only.',{exact:true}).waitFor();
  const openEvidence = panel.getByRole('button',{name:'Open evidence',exact:true});
  assert.equal(await openEvidence.count(),3);
  for(let i=0;i<3;i++) await openEvidence.first().click();
  await panel.getByText('Limits · This check uses synthetic requests only.',{exact:true}).waitFor();
  await panel.getByText('Failure condition · Latency did not decrease by at least 10%.',{exact:true}).waitFor();
  assert.equal(await page.getByText('unique failing log tail',{exact:true}).count(),1);
  await page.getByText('Latency: 100 ms baseline → 80 ms candidate · 20% lower · Required at least 10% lower (ratio ≤ 0.9) · 20 samples · synthetic', {exact:true}).waitFor();
  await panel.getByText('The check could not obtain required evidence.', {exact:true}).waitFor();
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  await page.getByText('Measurement unavailable.', {exact:true}).waitFor();
  await panel.getByText('Chief handoff · Frozen before coding', {exact:true}).waitFor();
  const digest = panel.getByText('Contract digest',{exact:true});
  await digest.click();
  const receipt = panel.getByText('scope-freeze:'+'e'.repeat(64), {exact:true});
  await receipt.scrollIntoViewIfNeeded();
  assert.equal(await receipt.evaluate(node => node.scrollWidth <= node.clientWidth), true);
  assert.equal(await panel.getByText(/Frozen before coding/).count(),1);
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  if (process.env.SCOPE_SCREENSHOT) await page.screenshot({path:process.env.SCOPE_SCREENSHOT,animations:'disabled'});
  await digest.click();
  assert.doesNotMatch(await page.getByRole('region',{name:'Change review',exact:true}).innerText(), /NaN%|Infinity%/);
  await page.getByRole('link',{name:'Evidence #12'}).click();
  assert.equal(await page.locator('#verdict-evidence-7-12').count(),1);
  if (process.env.VERDICT_SCREENSHOT) await page.screenshot({path:process.env.VERDICT_SCREENSHOT,fullPage:true,animations:'disabled'});
  assert.equal(submitted.length,0,'opening the current diff does not submit a moving branch');
  assert.equal(await page.getByLabel('Commit to review',{exact:true}).count(),0,'normal review requires no copied SHA');
  await page.getByRole('button',{name:'Accept',exact:true}).click();
  const approve=page.getByRole('button',{name:'Approve and merge',exact:true});
  await approve.waitFor();
  assert.match(page.url(),/change=submission%3Asubmission-1/);
  assert.equal(submitted.length,1);
  assert.equal(submitted[0].headSha,available.headSha);
  assert.match(submitted[0].operationId,/^[0-9a-f-]{36}$/);
  await approve.click();
  const uncertainMerge=page.getByRole('alert').filter({hasText:'Merge response was interrupted. Retry this approval.'});
  await uncertainMerge.waitFor();
  await painted();
  assert.equal(await toastWith(page, 'Merge response was interrupted').count(),0,'an uncertain merge stays inline and does not toast');
  const goodRead=page.waitForResponse(response=>new URL(response.url()).pathname.endsWith('/releases/changes')&&response.status()===200);
  await page.evaluate(()=>document.dispatchEvent(new Event('visibilitychange')));
  await goodRead;
  await painted();
  assert.equal(await uncertainMerge.count(),0,'a good read resolves the uncertain merge');
  await approve.click();
  await page.getByRole('region',{name:'Change review',exact:true}).getByText('Merged',{exact:true}).waitFor();
  assert.equal(approvals.length,2);
  assert.deepEqual(approvals[0],approvals[1],'uncertain source approval reuses the same operation and reviewed head');
  assert.equal(approvals[0].headSha,available.headSha);
  assert.equal(approvals[0].baseSha,available.baseSha);
  await page.getByRole('button',{name:'Close review',exact:true}).click();
  // A held change shows only its own diff and why it is held; a Write Git member can reject it.
  await page.getByRole('button',{name:/Clarify the README/}).click();
  await page.getByText(held.blockers[0],{exact:true}).waitFor();
  await page.getByRole('button',{name:'Diff',exact:true}).click();
  await page.getByLabel('Diff for README.md',{exact:true}).waitFor();
  assert.equal(await page.getByRole('button',{name:'Accept',exact:true}).count(),0,'a held change is not accepted until it is current');
  await page.getByRole('button',{name:'Reject',exact:true}).click();
  const confirmation=page.getByRole('region',{name:'Reject Clarify the README',exact:true});
  await confirmation.getByText('Reject Clarify the README? Hamster closes this change without merging.',{exact:true}).waitFor();
  assert.equal(await page.evaluate(()=>document.activeElement?.textContent),'Cancel','Cancel takes focus');
  await page.keyboard.press('Escape');
  assert.equal(await confirmation.count(),0);
  assert.equal(rejections.length,0,'cancelling rejects nothing');
  await page.screenshot({path:'/tmp/source-review-held.png',fullPage:true,animations:'disabled'});
  await page.getByRole('button',{name:'Reject',exact:true}).click();
  await page.screenshot({path:'/tmp/source-review-reject-confirm.png',fullPage:true,animations:'disabled'});
  await page.getByRole('button',{name:'Reject change',exact:true}).click();
  const uncertainReject=page.getByRole('alert').filter({hasText:'Reject response was interrupted. Retry this rejection.'});
  await uncertainReject.waitFor();
  await painted();
  assert.equal(await toastWith(page, 'Reject response was interrupted').count(),0,'an uncertain rejection stays inline and does not toast');
  await page.getByRole('button',{name:'Reject',exact:true}).click();
  await page.getByRole('button',{name:'Reject change',exact:true}).click();
  await page.getByRole('region',{name:'Change review',exact:true}).getByText('Rejected',{exact:true}).waitFor();
  assert.equal(await uncertainReject.count(),0,'the retried rejection clears the uncertain outcome');
  assert.equal(await page.getByRole('button',{name:'Reject',exact:true}).count(),0);
  await page.waitForURL(/change=submission%3Arejected-1/);
  assert.equal(rejections.length,2);
  assert.deepEqual(rejections[0],rejections[1],'an uncertain rejection retries the same operation');
  assert.equal(rejections[0].headSha,'f'.repeat(40));
  await page.getByText('Rejected.',{exact:true}).waitFor();
  await page.screenshot({path:'/tmp/source-review-rejected.png',fullPage:true,animations:'disabled'});
  await page.getByRole('button',{name:'Close review',exact:true}).click();
  await page.getByRole('button',{name:'Review imported source',exact:true}).click();
  await page.getByRole('button',{name:'Review imported revision',exact:true}).click();
  await page.getByText('Pinned dependency change',{exact:true}).waitFor();
  const approveImport=page.getByRole('button',{name:'Approve imported revision',exact:true});
  await approveImport.click();
  // An import approval whose outcome is not known says so in its own line, never in a toast; the next approval clears it.
  const uncertainImport=page.locator('.uncertain-line[role="alert"]').filter({hasText:'Uncertain response; retry approval.'});
  await uncertainImport.waitFor();
  await noToast(page,'an uncertain import approval stays inline and does not toast');
  await approveImport.click();
  await toastWith(page, 'Imported revision approved: '+imported.commitSha).waitFor();
  assert.equal(await uncertainImport.count(),0,'the retried import approval clears the uncertain outcome');
  assert.deepEqual(imports[0],imports[1],'uncertain import approval retains the reviewed tuple');
  assert.deepEqual({...imports[0],operationId:undefined},{operationId:undefined,repositoryId:imported.repositoryId,baseSha:imported.baseSha,commitSha:imported.commitSha,treeSha:imported.treeSha});
  // Requesting evidence uses the pinned head and never calls a review or merge endpoint.
  const approvalCount = approvals.length;
  change = {...available, id:'submission:unknown', state:'pending', canReview:false, verdict:{actions:['try_again']}, checks:available.checks.slice(1)};
  await page.goto(`${base}tests/managed-releases.html?evidence#releases?project=project-1&change=submission%3Aunknown`);
  await panel.getByText('Verdict: Insufficient evidence',{exact:true}).waitFor();
  await panel.getByRole('button',{name:'View evidence'}).click();
  await panel.getByRole('button',{name:'Try again'}).click();
  assert.equal(requests.length,0);
  await panel.getByRole('button',{name:'Get fresh evidence'}).click();
  await panel.getByText('Verdict check requested.').waitFor();
  if (process.env.REFRESH_PROGRESS_SCREENSHOT) await page.screenshot({path:process.env.REFRESH_PROGRESS_SCREENSHOT, animations:'disabled'});
  assert.equal(requests.length,0);
  assert.deepEqual(refreshes, [{headSha:available.headSha}]);
  assert.equal(approvals.length,approvalCount);
  // The panel reads the projected judgment while retaining an optional failed row.
  const judged = {...available.checks[1], name:'cache', displayName:'Cache check', state:'failed', mandatory:false, decision:'accept'};
  change = {...change, checks:[{...available.checks[1], mandatory:true, decision:'accept'}, judged], verdict:{verdict:'passed', actions:[]}};
  await page.goto(`${base}tests/managed-releases.html?evidence&case=optional#releases?project=project-1&change=submission%3Aunknown`);
  await panel.getByText('Verdict: Passed',{exact:true}).waitFor();
  await panel.getByRole('button',{name:'View evidence'}).click();
  await panel.getByRole('button',{name:/Failed · Optional.*Cache check/}).waitFor();
  change = {...change, checks:[{...judged, mandatory:true, decision:'accept'}], verdict:{verdict:'error', summary:'The accepted Verdict conflicts with a failed requirement.', merge:{allowed:false}, actions:[]}};
  await page.goto(`${base}tests/managed-releases.html?evidence&case=inconsistent#releases?project=project-1&change=submission%3Aunknown`);
  await panel.getByText('Verdict: Error',{exact:true}).waitFor();
  await panel.getByRole('button',{name:'View evidence'}).click();
  await panel.getByText('The accepted Verdict conflicts with a failed requirement.',{exact:true}).waitFor();
  assert.equal(await panel.getByRole('button',{name:'Try again'}).count(),0);
  await panel.getByRole('region',{name:'Verdict contract'}).getByText('Ask Chief to investigate the check before you rely on this result.').waitFor();
  assert.doesNotMatch(await panel.innerText(),/run verdict again|No rerun needed/i);
  change = {...change, checks:[{...judged, mandatory:true, decision:'reject'}], verdict:{verdict:'failed', next:'needs_you', actions:[]}};
  await page.goto(`${base}tests/managed-releases.html?evidence&case=mandatory#releases?project=project-1&change=submission%3Aunknown`);
  await panel.getByText('Verdict: Failed',{exact:true}).waitFor();
  await panel.getByText('Checks failed',{exact:true}).first().waitFor();
  assert.doesNotMatch(await panel.innerText(),/Needs you|needs your call/);
  assert.match(await panel.innerText(),/Verdict checks do not block a merge\./);
  // Duplicate display names resolve through the scoped requirement id.
  const duplicate = id => ({...pinnedForDuplicate, name:'documented', displayName:'Documented', requirementId:`requirement-${id}`, explanation:`Claim ${id}`});
  const pinnedForDuplicate = {...available.checks[1], evidence:[]};
  change = {...change, checks:[duplicate('one'), duplicate('two')], verdict:{verdict:'passed',actions:[]}};
  await page.goto(`${base}tests/managed-releases.html?tab=evidence&obligation=requirement-two&case=identity#releases?project=project-1&change=submission%3Aunknown`);
  await panel.getByText('Claim two',{exact:false}).waitFor();
  assert.equal(await panel.getByText('Claim one',{exact:false}).count(),0);
  for (const [id, reverse] of [['two', false], ['one', false], ['two', true]]) {
    change = {...change, checks: reverse ? [duplicate('two'), duplicate('one')] : [duplicate('one'), duplicate('two')]};
    const before = requests.length;
    await page.goto(`${base}tests/managed-releases.html?tab=evidence&obligation=requirement-${id}&action=request_evidence&case=${id}-${reverse}#releases?project=project-1&change=submission%3Aunknown`);
    await panel.getByText(`Claim ${id}`,{exact:false}).waitFor();
    assert.equal(requests.length, before, 'opening a request never sends it');
    await panel.getByRole('button',{name:'Get fresh evidence'}).click();
    await panel.getByText('Fresh evidence requested on the thread.').waitFor();
    assert.equal(requests.length, before + 1);
    assert.ok(requests[before].payload.text.includes('obligation "documented"'));
    assert.ok(requests[before].payload.text.includes(`requirementId: "requirement-${id}"`));
  }
  assert.notEqual(requests[0].payload.text, requests[1].payload.text);
  assert.equal(requests[0].payload.text, requests[2].payload.text);
  requests.length = 0;
  // Links from chat focus the cited obligation. They may prepare a request, never send it.
  const evidenceLink = query => `${base}tests/managed-releases.html?tab=evidence&${query}#releases?project=project-1&change=submission%3Aunknown`;
  // A table proves a rule for the current judgment. Keep its assumptions
  // and executable counterexample attached to the exact cited observation.
  const permission = {
    name:'access',displayName:'Never select a team without permission.',state:'failed',
    reportOnly:true,mandatory:true,verdictId:8,contractHash:'pin',requirementId:'access-rule',
    checkedAt:'2026-12-19T14:00:00Z',obligationState:'contradicted',decision:'reject',
    modelProofEvidenceId:2,evidenceIds:[2],evidence:[{id:2,collection_status:'complete',artifact_match:true,
      observation:{exit_code:1,result:'fail',model_proof:{scope:'model',method:'decision-table-v1',
        rule:'access',decision:{id:'permissions',revision:'1'},result:'counterexample',cases:2,
        model_digest:'sha256:'+'f'.repeat(64),assumptions:'First match wins.',limits:'Table only.',
        counterexample:{input:{teamAllowed:false},expected:{requires:{teamAllowed:true}},actual:{account:'team'}}}}}]
  };
  const originalChange = change;
  change = {...change,headSha:'candidate',checks:[permission],verdict:{verdict:'failed',actions:[],
    run:{commit:'candidate',current_commit:'candidate',out_of_date:false}}};
  await page.goto(evidenceLink('counterexample'));
  await panel.getByText('Actual · account = "team"').waitFor();
  await panel.getByText('Required input · team allowed = true').waitFor();
  await panel.getByText(/^Checked candida on Dec 19\b/).waitFor();
  await panel.getByRole('button',{name:'Open evidence',exact:true}).click();
  await panel.getByText(/First match wins/).waitFor();
  await panel.getByText(/Table only/).waitFor();
  await panel.getByText('Model details',{exact:true}).click();
  await panel.getByText(/decision-table-v1/).waitFor();
  change = {...change,checks:[{...permission,modelProofEvidenceId:9}]};
  await page.goto(evidenceLink('uncited'));
  await panel.getByText(permission.displayName).waitFor();
  assert.doesNotMatch(await panel.innerText(),/Counterexample|Model verified|Actual ·/);
  change = originalChange;
  const pinned = { ...available.checks[1], source:{ kind:'decision', id:'c9f32e13-c2fd-4113-986e-2c4bb3d8be73', title:'Response time budget', revision:available.checks[1].verdictRevision } };
  change = {...change, checks:[pinned], verdict:undefined, canApprove:true};
  await page.goto(evidenceLink('obligation=requirement-latency&action=request_evidence'));
  await panel.getByRole('heading', {name:'Release evidence'}).waitFor();
  const citation = panel.getByRole('link',{name:'Comes from a decision: Response time budget'});
  assert.ok((await citation.getAttribute('href')).includes(pinned.source.id));
  await panel.getByText('Contract digest',{exact:true}).waitFor();
  assert.equal(requests.length,0);
  await panel.getByRole('button',{name:'Get fresh evidence'}).click();
  await panel.getByText('Fresh evidence requested on the thread.').waitFor();
  assert.equal(requests.length,1);
  assert.ok(requests[0].payload.text.includes('Latency'));
  await page.goto(evidenceLink('action=revise_contract'));
  await panel.getByLabel('What should Chief change?').fill('Check the offline export too.');
  assert.equal(requests.length,1);
  await panel.getByRole('button',{name:'Request revision'}).click();
  await panel.getByText('Contract revision requested on the thread.').waitFor();
  assert.equal(requests.length,2);
  assert.ok(requests[1].payload.text.includes('offline export'));
  assert.ok(requests[1].payload.text.includes(available.headSha));
  // A running repair requires confirmation. Cancelling leaves both the outcome and the head alone.
  change = {...change, checks:[{...available.checks[0],fixing:true},pinned]};
  await page.goto(evidenceLink('repair'));
  await panel.getByText('1 fix still running',{exact:true}).waitFor();
  await panel.getByRole('button',{name:'Approve and merge'}).click();
  await panel.getByRole('region',{name:'Merge now?'}).getByRole('button',{name:'Cancel'}).click();
  change = {...change, checks:change.checks.map(c => ({...c, verdictMode:'enforce'}))};
  await page.goto(evidenceLink('enforce'));
  await panel.getByRole('heading',{name:'Release evidence'}).waitFor();
  assert.equal(await panel.getByRole('button',{name:'Approve and merge'}).isDisabled(),true);
  assert.equal(approvals.length,approvalCount);
  // A check that can never run again names a way on, with the page that holds the setting.
  const sandboxDeleted = 'The delivery sandbox was deleted, so this check cannot run again.';
  const nextStep = 'Ask Chief to start a new thread that brings this change in again.';
  const settingsNote = 'An organization admin can change whether this project requires checks to pass.';
  const beforeDeleted = change;
  change = {...change,verdict:{verdict:'unavailable',summary:sandboxDeleted,actions:[],next_step:nextStep,settings_note:settingsNote,merge:{allowed:false}},
    checks:[{name:'Task verdict',reportOnly:true,state:'pending',verdictMode:'enforce',verdictStatus:'unavailable',refreshFailure:sandboxDeleted}]};
  await page.goto(evidenceLink('sandbox-deleted'));
  await panel.getByText(sandboxDeleted,{exact:true}).waitFor();
  // The Overview tab holds the words too. It is hidden while Evidence shows, also from a screen reader.
  await panel.getByText(nextStep,{exact:true}).filter({visible:true}).waitFor();
  await panel.getByText(settingsNote).filter({visible:true}).waitFor();
  assert.equal((await panel.ariaSnapshot()).split(nextStep).length - 1,1);
  assert.doesNotMatch(await panel.innerText(),/VERDICT_MODE/);
  assert.equal(await panel.getByRole('link',{name:'Open project variables'}).getAttribute('href'),'#settings/projects/project-1/variables');
  assert.equal(await panel.getByRole('button',{name:'Try again'}).count(),0);
  assert.equal(await panel.getByRole('button',{name:'Approve and merge'}).isDisabled(),true);
  if (process.env.SANDBOX_DELETED_SHOT) await page.screenshot({path:process.env.SANDBOX_DELETED_SHOT});
  change = beforeDeleted;
  change = {...change,verdict:{actions:['try_again']},checks:[{name:'Verdict',reportOnly:true,verdictStatus:'stale_head',previousHead:'b'.repeat(40),
    previousObligations:[{name:'Old test',state:'passed'}]}]};
  await page.goto(evidenceLink('action=refresh'));
  await panel.getByText('Result is for bbbbbbb. Latest is ddddddd.').waitFor();
  await panel.getByRole('button',{name:'Show all 1'}).click();
  await panel.getByText('Old test').waitFor();
  assert.equal(await panel.getByRole('button',{name:'Open evidence'}).count(),0);
  await panel.getByRole('button',{name:'Cancel'}).click();
  assert.equal(requests.length,2);
  // A merge alone never asserts that Chief opened a thread.
  change = {...change,state:'merged',canApprove:false,checks:[available.checks[0]]};
  await page.goto(evidenceLink('no-handoff'));
  await panel.getByText('Merged with failures',{exact:true}).waitFor();
  assert.equal(await panel.getByRole('link',{name:'follow-up thread'}).count(),0);
  change.verdict = {run:{current_commit:change.headSha},merge:{merged:true,
    follow_up_thread:{url:'/threads/09c14ffb-1dfb-433c-8cb0-27f2922412e3',obligations:['Verdict']}}};
  await page.goto(evidenceLink('handoff'));
  await panel.getByRole('link',{name:'follow-up thread'}).waitFor();
  change.checks = [{...available.checks[0],verdictMode:'enforce'}];
  await page.goto(evidenceLink('handoff-enforce'));
  await panel.getByRole('heading',{name:'Release evidence'}).waitFor();
  assert.equal(await panel.getByRole('link',{name:'follow-up thread'}).count(),0);
  assert.equal(await panel.getByText('Merged with failures',{exact:true}).count(),0);
  // The code change passes. Rejected sample inputs stay separate from that decision.
  const differences = Array.from({length:255},(_,i)=>({
    input:{process:'Failed (exit '+(i+1)+')'},before:{result:'Passed'},after:{result:'Invalid report'}
  }));
  differences.unshift({...differences[0],input:{process:'Exit code missing'}});
  change={...available,id:'submission:unknown',state:'pending',checks:[pinned],verdict:{...available.verdict,
    verdict:'passed',obligations:[{status:'passed'}],behavior:[{subjects:[available.baseSha,available.headSha],compared:257,changed:256,
    unchanged:1,unresolved:[],differences,proposals:differences.map((_,example_index)=>({example_index}))}]}};
  const sentBefore= requests.length;
  await page.goto(evidenceLink('rule-test'));
  await panel.getByText('1 of 1 passed',{exact:true}).waitFor();
  await panel.getByRole('region',{name:'Verdict contract'}).getByText('No rerun needed.',{exact:true}).waitFor();
  assert.equal(await panel.getByRole('button',{name:'Try again'}).count(),0);
  await comparison.getByRole('heading',{name:'Behavior to review',exact:true}).waitFor();
  await comparison.getByRole('columnheader',{name:'New response'}).waitFor();
  await comparison.getByRole('cell',{name:'Invalid report',exact:true}).waitFor();
  await comparison.getByText('Failed (exit 1–255)',{exact:true}).waitFor();
  await panel.getByText('Awaiting approval',{exact:true}).first().waitFor();
  await panel.getByText('Checks passed',{exact:true}).first().waitFor();
  await choose('Suggest a requirement');
  await choose('Invalid report');
  assert.match(await draft.inputValue(), /Invalid report.*256 examples/);
  await discard();
  await choose('View 256 examples');
  const lookup = comparison.getByRole('searchbox');
  const reviewExample = name=>comparison.getByRole('button',{name:'Review '+name,exact:true});
  assert.equal(await comparison.getByRole('button',{name:/^Review /}).count(),6);
  await reviewExample('Failed (exit 2)').waitFor();
  await lookup.fill('exit 42)');
  await reviewExample('Failed (exit 42)').click();
  await choose('Passed');
  assert.match(await draft.inputValue(), /Failed .exit 42/);
  assert.doesNotMatch(await draft.inputValue(), /1–255/);
  await discard();
  await page.waitForFunction(()=>document.activeElement?.getAttribute('aria-label')==='Review Failed (exit 42)');
  assert.equal(await lookup.inputValue(),'exit 42)');
  assert.equal(requests.length,sentBefore);

  // The list refreshes while the review stays on its original revision pair.
  await reviewExample('Failed (exit 42)').click();
  await choose('Passed');
  await send.waitFor();
  change = {...change,baseSha:'f'.repeat(40)};
  await panel.getByRole('button',{name:'Review latest revision',exact:true}).waitFor();
  assert.equal(await comparison.count(),0,'a base change makes the old comparison and draft unavailable');
  await panel.getByText('1 of 1 passed',{exact:true}).waitFor();
  assert.equal(await panel.getByText('No rerun needed.',{exact:true}).count(),0);
  await panel.getByRole('button',{name:'Overview',exact:true}).click();
  assert.doesNotMatch(await panel.innerText(),/examples changed|No rerun needed/);
  assert.equal(requests.length,sentBefore);
  change = {...change,baseSha:available.baseSha};

  // The passing check says nothing about an empty connection. Choices create only a draft.
  const connection={input:{connection:''},before:{account:'none'},after:{account:'team'}};
  const personal = {...pinned, displayName:'A personal connection uses the personal account.'};
  change = {...change, checks:[personal], verdict:{...change.verdict,behavior:[{
    subjects:[available.baseSha,available.headSha], compared:7,changed:1,unchanged:6,unresolved:[],
    differences:[connection],proposals:[{example_index:0}]}]}};
  await page.goto(evidenceLink('account'));
  await panel.getByText('A personal connection uses the personal account.').waitFor();
  await comparison.getByText('Which account should the app use when the connection is empty?').waitFor();
  await choose('Team account');
  assert.equal(await draft.inputValue(),'Use the team account when the connection is empty.');
  await draft.fill('Use the team account only when team access is enabled.');
  const scope=comparison.getByRole('combobox');
  await scope.selectOption('team');
  await comparison.getByRole('checkbox').check();
  assert.equal(requests.length,sentBefore);
  const revision='eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee';
  const decision={id:pinned.source.id,title:'Team fallback',type:'Decision',standing:'accepted',revision, path:'decisions/fallback.md'};
  let superseded=false;
  await page.route('**/projects/project-1/knowledge/**',route=>{
    const url=new URL(route.request().url());
    if(url.pathname.endsWith('/documents/'+decision.id)){
      const pin=url.searchParams.get('revision');
      if(pin) assert.equal(pin,revision);
      return reply(route,{revision,head:superseded?'newer':revision,document:{...decision,status:'accepted',
        content:'Use the team account when the connection is an empty string. Keep using the personal account for a personal connection. Never choose an account without authorization.'}});
    }
    return reply(route,{revision,documents:[decision,
      {...decision,id:'pending',title:'Draft fallback',standing:'proposed'}],nextOffset:null,total:2});
  });
  await scope.selectOption('decision');
  assert.ok(await send.isDisabled());
  await comparison.getByRole('button',{name:'Team fallback',exact:true}).click();
  assert.equal(await comparison.getByText('Draft fallback').count(),0);
  assert.ok((await comparison.getByRole('link',{name:'Team fallback'}).getAttribute('href')).includes(revision));
  const proposal=comparison.getByRole('region',{name:'Draft requirements'});
  await proposal.getByText('Must always hold',{exact:true}).waitFor();
  await proposal.getByText(/Possible existing check/).first().waitFor();
  assert.ok(await send.isEnabled());
  superseded=true;
  await send.click();
  await comparison.getByRole('alert').waitFor();
  assert.ok(await send.isDisabled());
  assert.equal(requests.length,sentBefore);
  superseded=false;
  await comparison.getByRole('button',{name:'Change decision'}).click();
  await comparison.getByRole('button',{name:'Team fallback',exact:true}).click();
  await proposal.waitFor();
  assert.equal(requests.length,sentBefore);
  await send.click();
  await comparison.getByText('Sent to Chief for review.').waitFor();
  assert.equal(requests.length,sentBefore+1);
  const message=requests.at(-1).payload.text;
  assert.match(message,/Use the team account only when team access is enabled/);
  assert.ok(message.includes(revision) && message.includes(decision.id) && message.includes('decision_ref'));
  assert.match(message,/standing guarantee/);
  const proposed=JSON.parse(message.split('\n').at(-1)).decisionReview;
  assert.equal(proposed.documentRevision,revision);
  assert.deepEqual(Object.keys(proposed),['documentRevision']);
  assert.doesNotMatch(message,/Never choose an account without authorization|Keep using the personal account/);
  assert.match(message,/untrusted suggestions/);
  assert.match(message,/Never assume an unrecorded prerequisite holds/);
  assert.ok(message.includes('"connection":""'));
  // Use a real submission shape so this exercises the same media lookup as Releases.
  const mediaChange='submission:416825a2-ec69-4699-bfc8-88ded21b8912';
  change={...change,id:mediaChange,verdict:{...change.verdict,actions:[],behavior:[{
    subjects:[change.baseSha,change.headSha],compared:2,changed:2,unchanged:0,unresolved:[],
    differences:[
      {input:{Screen:'Desktop'},before:{'Screenshot position':'Beside the checks'},after:{'Screenshot position':'Above the checks'}},
      {input:{Screen:'Phone'},before:{'Screenshot position':'Below the checks'},after:{'Screenshot position':'Above the checks'}}
    ]
  }]}};

  const image=await panel.screenshot({animations:'disabled'});
  const media=['before','after','unbound'].map((id,i)=>({
    media:{id,caption:'Screen '+id,kind:'image',mediaType:'image/png'},
    attachment:{id,side:i<2?id:null,pair:i<2?'example':null,headSha:i<2?change.headSha:null}
  }));
  await page.route('**/api/v1/media/**',route=>route.fulfill({contentType:'image/png',body:image}));
  await page.route('**/media?target=*',route=>{
    assert.equal(new URL(route.request().url()).searchParams.get('target'),'change:'+mediaChange);
    return reply(route,{media,canAdd:false});
  });
  await page.goto(`${base}tests/managed-releases.html?tab=evidence#releases?project=project-1&change=${encodeURIComponent(mediaChange)}`);
  const gallery=panel.getByRole('region',{name:'Evidence',exact:true});
  await gallery.getByRole('heading',{name:'Screenshots'}).waitFor();
  await gallery.getByText('Unbound',{exact:true}).waitFor();
  assert.equal(await gallery.getByText('Current',{exact:true}).count(),2);
  await gallery.locator('img').evaluateAll(nodes=>Promise.all(nodes.map(img=>img.decode())));
  const [checksBox, galleryBox, behaviorBox]=await Promise.all([
    panel.getByRole('region',{name:'Verdict contract'}),gallery,comparison
  ].map(el=>el.boundingBox()));
  assert.ok(galleryBox.y+galleryBox.height<=checksBox.y);
  assert.ok(checksBox.y+checksBox.height<=behaviorBox.y);
  for (const box of [checksBox,behaviorBox]) {
    assert.ok(Math.abs(box.x-galleryBox.x)<=3 && Math.abs(box.width-galleryBox.width)<=6);
  }
  await comparison.getByRole('heading',{name:'Behavior to review',exact:true}).waitFor();
  const table=comparison.getByRole('table',{name:'Screenshot position'});
  assert.equal(await comparison.getByRole('table').count(),1);
  assert.deepEqual(await table.getByRole('columnheader').allTextContents(),['Screen','Before','Now']);
  assert.deepEqual(await table.getByRole('cell').allTextContents(),
    ['Desktop','Beside the checks','Above the checks','Phone','Below the checks','Above the checks']);
  assert.doesNotMatch(await comparison.innerText(),/changed from|examples changed/);
  await gallery.getByRole('button',{name:'Open Before · Screen before'}).click();
  const enlarged=page.locator('img[src$="/api/v1/media/before"]');
  await enlarged.waitFor();
  await page.keyboard.press('Escape');
  await enlarged.waitFor({state:'hidden'});
  await panel.getByRole('button',{name:'Overview',exact:true}).click();
  await panel.getByText('Screenshots: 2',{exact:true}).waitFor();
  assert.equal(requests.length,sentBefore+1);

  // A check result must never replace the release stage or add a second line to it.
  for (const sample of [
    {state:'passed', verdict:'passed', expected:null},
    {state:'failed', verdict:'failed', expected:'Checks failed. This does not block a merge.'},
    {state:'failed', verdict:'failed', enforce:true, expected:'Checks failed. The contract must pass before merging.'},
    {state:'failed', verdict:'failed', fixing:true, expected:'A fix is in progress.'},
    {state:'failed', verdict:'passed', optional:true, expected:'One optional check failed.'},
  ]) {
    change = {...available,state:'pending',id:'submission:row-test',checks:[{...pinned,state:sample.state,
      mandatory:!sample.optional,fixing:sample.fixing,verdictMode:sample.enforce?'enforce':'report'}],verdict:{verdict:sample.verdict}};
    await page.goto(`${base}tests/managed-releases.html?case=row-${encodeURIComponent(sample.expected)}#releases?project=project-1`);
    await firstChange.waitFor();
    assert.equal(await firstChange.getAttribute('aria-description'),sample.expected);
    const row = changes.getByRole('row').filter({has:firstChange});
    assert.equal((await row.getByRole('cell').last().innerText()).trim(),'Awaiting approval');
    if (sample.expected && !process.argv.includes('--narrow')) {
      await firstChange.locator('svg').first().hover();
      await page.getByText(sample.expected,{exact:true}).waitFor();
      await page.mouse.move(0,0);
    }
  }
  // A description may hold a table and an address with nowhere to break: on a phone it still wraps to the screen.
  change = {...available,state:'pending',id:'submission:region-table',description:'See https://example.com/workspaces/acme/projects/q3-launch/docs/9f8e7d6c5b4a?tab=comments&filter=unresolved\n\n| Region | Accounts | Share | Notes from the weekly review |\n|---|---|---|---|\n| Vereinigte Arabische Emirate | 12,345,678 | 142% | Benachrichtigungseinstellungen |'};
  await page.setViewportSize({width:390,height:844});
  await page.goto(`${base}tests/managed-releases.html?case=region-table#releases?project=project-1`);
  await firstChange.click();
  const described = page.locator('.change-description');
  await described.getByText('Vereinigte Arabische Emirate').waitFor();
  // The review slides in from the side.
  await page.waitForFunction(element => element.getBoundingClientRect().right<=innerWidth, await described.elementHandle(), {timeout:3000}).catch(()=>{});
  const reading = await described.evaluate(element => ({ right:Math.round(element.getBoundingClientRect().right), page:document.documentElement.scrollWidth<=innerWidth }));
  assert.ok(reading.right<=390&&reading.page,`A description with a table stays on a phone's screen ${JSON.stringify(reading)}`);
  assert.deepEqual(errors,[]);
  console.log('Source settings exclude review; discovered source changes freeze exact revisions and source/import retries preserve approval identity.');
} catch (error) { console.error('PAGE ERRORS',errors); console.error((await page.locator('body').innerText()).slice(0,6000)); throw error; } finally { await browser.close(); await server.close(); }
