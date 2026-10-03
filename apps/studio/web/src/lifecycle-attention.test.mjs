import test from 'node:test';
import assert from 'node:assert/strict';
import { lifecycleAttention } from './lifecycle-attention.mjs';
const base = {currentVersionId:'v2', questions:[], reviews:[], release:{status:'awaiting-approval',requiredReviewerIds:['owner']}};
test('questions are routed to recipient rather than every team member', () => {
 const lifecycle={...base,questions:[{status:'open',assigneeId:'sam'}],release:{...base.release,requiredReviewerIds:['sam']}};
 assert.equal(lifecycleAttention(lifecycle,'prototype').state,'Working');
 assert.equal(lifecycleAttention(lifecycle,'prototype','sam').stage,'Question for you');
 assert.equal(lifecycleAttention(lifecycle,'artifact'),null);
});
test('old approvals do not remove new-version attention',()=>{
 assert.equal(lifecycleAttention({...base,reviews:[{versionId:'v1',actorId:'owner',decision:'approved'}]},'release').stage,'Review needed');
});
test('deployment is working, recovery needs attention, verified is done',()=>{
 for (const [status,state] of [['deploying','Working'],['verifying','Working'],['recovery-required','Needs you'],['verified','Done']])
 assert.equal(lifecycleAttention({...base,release:{...base.release,status}},'release').state,state);
});
