import test from 'node:test';
import assert from 'node:assert/strict';
import { projectThreadList, readThreadListPreference, saveThreadListPreference } from './thread-list-view.mjs';
test('tree projects shared briefs under each parent with same thread identity',()=>{
 const rows=[{id:'g',ownerId:'g',threadKind:'goal',parentThreadIds:[]},{id:'i',ownerId:'i',threadKind:'initiative',parentThreadIds:['g']},{id:'j',ownerId:'j',threadKind:'initiative',parentThreadIds:[]},{id:'b',ownerId:'b',threadKind:'work',parentThreadIds:['i','j']},{id:'a',ownerId:'b',parentId:'b',object:{kind:'artifact'}}];
 const tree=projectThreadList(rows,'tree','all');
 assert.equal(tree.filter(entry=>entry.row.id==='b').length,2);
 assert.equal(tree.filter(entry=>entry.row.id==='a').length,2);
 assert.equal(new Set(tree.map(entry=>entry.key)).size,tree.length);
 assert.deepEqual(projectThreadList(rows,'list','work').map(entry=>entry.row.id),['b']);
 assert.equal(projectThreadList(rows,'list','all').length,5);
});
test('filtered parents leave matching children reachable at root',()=>{
 assert.equal(projectThreadList([{id:'b',ownerId:'b',threadKind:'work',parentThreadIds:['missing']}],'tree','all')[0].depth,0);
});
test('preferences validate stored values and tolerate unavailable storage',()=>{
 const data=new Map(); const storage={getItem:key=>data.get(key),setItem:(key,value)=>data.set(key,value)};
 assert.deepEqual(readThreadListPreference(storage),{view:'list',type:'all'});
 assert.equal(saveThreadListPreference(storage,{view:'tree',type:'goal'}),true);
 assert.deepEqual(readThreadListPreference(storage),{view:'tree',type:'goal'});
 assert.equal(saveThreadListPreference(storage,{view:'oops',type:'goal'}),false);
 assert.deepEqual(readThreadListPreference({getItem(){throw Error();}}),{view:'list',type:'all'});
});
test('tree retains both initiative paths and ancestors when only a brief matches',()=>{
 const rows=[{id:'g',ownerId:'g',threadKind:'goal',parentThreadIds:[]},{id:'i',ownerId:'i',threadKind:'initiative',parentThreadIds:['g']},{id:'j',ownerId:'j',threadKind:'initiative',parentThreadIds:[]},{id:'b',ownerId:'b',threadKind:'work',parentThreadIds:['i','j']},{id:'a',ownerId:'b',parentId:'b',object:{kind:'artifact'}}];
 assert.deepEqual(projectThreadList(rows,'tree','work',new Set(['b'])).map(e=>e.row.id),['g','i','b','j','b']);
 assert.deepEqual(projectThreadList(rows,'tree','all',new Set(['a'])).map(e=>e.row.id),['g','i','b','a','j','b','a']);
 assert.deepEqual(projectThreadList(rows,'list','all',new Set(['a'])).map(e=>e.row.id),['a']);
});
test('denied browser localStorage getter falls back without throwing',()=>{
 const browser={get localStorage(){throw Error('denied');}};
 assert.deepEqual(readThreadListPreference(()=>browser.localStorage),{view:'list',type:'all'});
 assert.equal(saveThreadListPreference(()=>browser.localStorage,{view:'tree',type:'all'}),false);
});
test('multiple types persist and keep matching descendants reachable in tree view',()=>{
 const rows=[{id:'g',ownerId:'g',threadKind:'goal',parentThreadIds:[]},{id:'i',ownerId:'i',threadKind:'initiative',parentThreadIds:['g']},{id:'b',ownerId:'b',threadKind:'work',parentThreadIds:['i']}];
 assert.deepEqual(projectThreadList(rows,'list',['goal','work']).map(entry=>entry.row.id),['g','b']);
 assert.deepEqual(projectThreadList(rows,'tree',['work']).map(entry=>entry.row.id),['g','i','b']);
 const data=new Map(); const storage={getItem:key=>data.get(key),setItem:(key,value)=>data.set(key,value)};
 const preference={view:'list',type:['goal','work']};
 assert.equal(saveThreadListPreference(storage,preference),true);
 assert.deepEqual(readThreadListPreference(storage),preference);
 assert.equal(saveThreadListPreference(storage,{view:'list',type:['unknown']}),false);
});
