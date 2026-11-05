import test from 'node:test';
import assert from 'node:assert/strict';
import { draftKey, createDraftStore } from './local-drafts.mjs';
const storage = () => {const values=new Map();return {getItem:key=>values.get(key)??null,setItem:(key,value)=>values.set(key,value),removeItem:key=>values.delete(key)};};
test('draft identities isolate threads, versions, actions and delimiters across reload',()=>{
 const disk=storage(), store=createDraftStore(()=>disk), key=draftKey(['thread','artifact','v1','reviewer']);
 store.set(key,'unfinished');
 assert.equal(store.get(key),'unfinished');
 assert.equal(store.get(draftKey(['thread','artifact','v2','reviewer'])),null);
 assert.notEqual(draftKey(['a:b','c']),draftKey(['a','b:c']));
 store.clear(key);assert.equal(store.get(key),null);
});
test('empty draft overrides initial text and storage failures are exposed',()=>{
 const disk=storage(),store=createDraftStore(()=>disk),key=draftKey(['review']);store.set(key,'');
 assert.equal(store.get(key),'');
 assert.throws(()=>createDraftStore(()=>({setItem(){throw Error('full')}})).set(key,'value'));
});
test('cleared review follows its saved comment while unsaved edits retain precedence', async()=>{
 const { draftValue } = await import('./local-drafts.mjs');
 assert.equal(draftValue(null,'Newly approved comment'),'Newly approved comment');
 assert.equal(draftValue('Unsubmitted edit','Newly approved comment'),'Unsubmitted edit');
 assert.equal(draftValue('','Newly approved comment'),'');
 assert.equal(draftValue(null,''),'');
});
test('two consumers share writes and clears, including external storage changes', async()=>{
 const { createDraftStore } = await import('./local-drafts.mjs');
 const disk=storage(),store=createDraftStore(()=>disk),key=draftKey(['shared']);
 const first=[],second=[];
 const stop1=store.subscribe(key,()=>first.push(store.get(key)));
 const stop2=store.subscribe(key,()=>second.push(store.get(key)));
 store.set(key,'answer');store.clear(key);
 assert.deepEqual(first,['answer',null]);assert.deepEqual(second,first);
 disk.setItem(key,'another tab');store.refresh(key);
 assert.equal(store.get(key),'another tab');assert.equal(first.at(-1),'another tab');
 stop1();stop2();
});
