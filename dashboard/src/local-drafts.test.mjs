import test from 'node:test';
import assert from 'node:assert/strict';
import { draftKey, readDraft, writeDraft, clearDraft } from './local-drafts.mjs';
const storage = () => {const values=new Map();return {getItem:key=>values.get(key)??null,setItem:(key,value)=>values.set(key,value),removeItem:key=>values.delete(key)};};
test('draft identities isolate threads, versions, actions and delimiters across reload',()=>{
 const store=storage(), key=draftKey(['thread','artifact','v1','reviewer']);
 writeDraft(store,key,'unfinished');
 assert.equal(readDraft(store,key),'unfinished');
 assert.equal(readDraft(store,draftKey(['thread','artifact','v2','reviewer'])),'');
 assert.notEqual(draftKey(['a:b','c']),draftKey(['a','b:c']));
 clearDraft(store,key);assert.equal(readDraft(store,key,'saved comment'),'saved comment');
});
test('empty draft overrides initial text and storage failures are exposed',()=>{
 const store=storage(),key=draftKey(['review']);writeDraft(store,key,'');
 assert.equal(readDraft(store,key,'previous comment'),'');
 assert.throws(()=>writeDraft({setItem(){throw Error('full')}},key,'value'));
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
