import test from 'node:test';
import assert from 'node:assert/strict';
import { projectThreadList, readThreadListPreference, saveThreadListPreference } from './thread-list-view.mjs';
const rows=[{id:'g',ownerId:'g',threadKind:'goal',parentThreadIds:[]},{id:'i',ownerId:'i',threadKind:'initiative',parentThreadIds:['g']},{id:'j',ownerId:'j',threadKind:'initiative',parentThreadIds:[]},{id:'b',ownerId:'b',threadKind:'work',parentThreadIds:['i','j']},{id:'a',ownerId:'b',parentId:'b',object:{kind:'artifact'}}];
test('thread list shows each conversation once regardless of its parents',()=>{
 assert.deepEqual(projectThreadList(rows,'all').map(entry=>entry.row.id),['g','i','j','b','a']);
 assert.deepEqual(projectThreadList(rows,'work').map(entry=>entry.row.id),['b']);
 assert.deepEqual(projectThreadList(rows,'all',new Set(['a'])).map(entry=>entry.row.id),['a']);
 assert.deepEqual(projectThreadList(rows,['goal','work']).map(entry=>entry.row.id),['g','b']);
});
test('saved tree preferences become lists without losing type filters',()=>{
 const data=new Map([['studio.thread-list',JSON.stringify({view:'tree',type:['goal','work']})]]);
 const storage={getItem:key=>data.get(key),setItem:(key,value)=>data.set(key,value)};
 assert.deepEqual(readThreadListPreference(storage),{view:'list',type:['goal','work']});
 assert.equal(saveThreadListPreference(storage,{view:'tree',type:'all'}),false);
 const next={view:'list',type:['work']};
 assert.equal(saveThreadListPreference(storage,next),true);
 assert.deepEqual(readThreadListPreference(storage),next);
 assert.equal(saveThreadListPreference(storage,{view:'list',type:['unknown']}),false);
});
test('invalid or unavailable storage falls back without throwing',()=>{
 assert.deepEqual(readThreadListPreference({getItem:()=>null}),{view:'list',type:'all'});
 assert.deepEqual(readThreadListPreference({getItem:()=>JSON.stringify({view:'oops',type:'work'})}),{view:'list',type:'all'});
 const browser={get localStorage(){throw Error('denied');}};
 assert.deepEqual(readThreadListPreference(()=>browser.localStorage),{view:'list',type:'all'});
 assert.equal(saveThreadListPreference(()=>browser.localStorage,{view:'list',type:'all'}),false);
});
