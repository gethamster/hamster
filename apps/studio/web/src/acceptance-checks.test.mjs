import test from 'node:test';
import assert from 'node:assert/strict';
import {acceptanceChecks} from './acceptance-checks.mjs';
const thread={id:'DEMO-CALCULATOR'};
test('bundled passing receipt displays specific checks',()=>{
 const checks=acceptanceChecks(thread,{preview:{checks:[{id:'acceptance',status:'passed'}]}});
 assert.equal(checks.length,4);assert.ok(checks.every(c=>c.status==='passed'));
});
test('failed receipt never expands into invented passing checks',()=>{
 const checks=acceptanceChecks(thread,{preview:{checks:[{id:'acceptance',status:'failed',evidence:'Decimal failure'}]}});
 assert.equal(checks.length,1);assert.equal(checks[0].status,'failed');assert.equal(checks[0].evidence,'Decimal failure');
});
test('specific incoming checks remain unchanged',()=>{
 const checks=[{id:'smoke',label:'Startup',status:'pending'}];
 assert.equal(acceptanceChecks(thread,{preview:{checks}}),checks);
});
