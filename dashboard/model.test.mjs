import test from 'node:test';
import assert from 'node:assert/strict';
import { initialState, advance, selectWork, setEnvironment } from './model.mjs';
test('simulation advances immutably and keeps work within the pipeline', () => {
 const state = initialState(); const before = JSON.stringify(state); const next = advance(state);
 assert.equal(JSON.stringify(state), before); assert.equal(next.tick, state.tick + 1);
 assert.ok(next.work.every(w => w.stage >= 0 && w.stage <= 4));
 assert.ok(next.work.some((w,i) => w.progress !== state.work[i].progress));
});
test('blocked work never progresses and events remain bounded', () => {
 let state = initialState(); const blocked = state.work.find(w => w.blocked);
 for(let i=0;i<200;i++) state=advance(state);
 assert.deepEqual(state.work.find(w=>w.id===blocked.id),blocked); assert.ok(state.events.length<=8);
});
test('selection rejects unknown work and environments start independent demo timelines', () => {
 const state=initialState(); assert.equal(selectWork(state,'missing'),state);
 assert.equal(selectWork(state,'SYS-184').selected,'SYS-184');
 const next=setEnvironment(advance(state),'local'); assert.equal(next.environment,'local');assert.equal(next.tick,0);
 assert.equal(setEnvironment(state,'production'),state);
});

test('crossing 100 hands work to the next stage exactly once', () => {
  const initial = initialState();
  const state = { ...initial, work: [{ ...initial.work[0], stage: 1, progress: 97 }] };
  const next = advance(state);
  assert.equal(next.work[0].stage, 2);
  assert.equal(next.work[0].progress, 0);
  assert.equal(next.completed, state.completed);
  assert.equal(next.events[0].component, 'Sandboxes');
  assert.equal(next.events[0].message, 'SYS-187 · entered sandboxes');
  assert.equal(next.events.length, state.events.length + 1);
});

test('finishing Signals records exactly one completed cycle and restarts Discovery', () => {
  const initial = initialState();
  const state = { ...initial, work: [{ ...initial.work[0], stage: 4, progress: 98 }] };
  const next = advance(state);
  assert.equal(next.work[0].stage, 0);
  assert.equal(next.work[0].progress, 0);
  assert.equal(next.completed, state.completed + 1);
  assert.equal(next.events[0].component, 'Discovery');
  assert.equal(advance(next).completed, next.completed);
  assert.equal(advance(next).work[0].progress, 3);
});
