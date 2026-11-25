import test from 'node:test';
import assert from 'node:assert/strict';
import { readThreadGroup, saveThreadGroup, readListLayout, saveListLayout } from './list-preferences.mjs';
test('artifact layouts default to Pills and restore every valid choice', () => {
  let value = null;
  const storage = {getItem:()=>value,setItem:(_, next)=>{value=next;}};
  assert.equal(readListLayout(storage),'cloud');
  for (const layout of ['grid','list','cloud']) {
    assert.equal(saveListLayout(storage,layout),true);
    assert.equal(readListLayout(storage),layout);
  }
  assert.equal(saveListLayout(storage,'unknown'),false);
  value='unknown'; assert.equal(readListLayout(storage),'cloud');
});
test('unavailable storage safely falls back to Pills', () => {
  const storage={getItem(){throw Error();},setItem(){throw Error();}};
  assert.equal(readListLayout(storage),'cloud');
  assert.equal(saveListLayout(storage,'list'),false);
});
test('knowledge grid and table preferences remain separate from artifacts', () => {
  const values = new Map();
  const storage = {getItem:key=>values.get(key),setItem:(key,value)=>values.set(key,value)};
  assert.equal(readListLayout(storage,'studio.knowledge-layout','grid'),'grid');
  assert.equal(saveListLayout(storage,'table','studio.knowledge-layout'),true);
  assert.equal(readListLayout(storage,'studio.knowledge-layout','grid'),'table');
  assert.equal(readListLayout(storage),'cloud');
});
test('the Threads list groups by Status until the person chooses otherwise, and remembers it', () => {
  const values = new Map();
  const storage = {getItem:key=>values.get(key),setItem:(key,value)=>values.set(key,value)};
  assert.equal(readThreadGroup(storage),'Status');
  assert.equal(saveThreadGroup(storage,'None'),true);
  assert.equal(readThreadGroup(storage),'None');
  assert.equal(saveThreadGroup(storage,'Type'),false);
  assert.equal(readThreadGroup({getItem(){throw Error();}}),'Status');
});
