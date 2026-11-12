import test from 'node:test';
import assert from 'node:assert/strict';
import { pollActivity } from './activity-poll.mjs';

// A browser-shaped window and document whose timers the test drives.
function browser(t) {
  t.mock.timers.enable({ apis: ['setInterval'] });
  const window = new EventTarget();
  window.setInterval = (...args) => setInterval(...args);
  window.clearInterval = timer => clearInterval(timer);
  const document = new EventTarget();
  document.hidden = false;
  globalThis.window = window;
  globalThis.document = document;
  t.after(() => { delete globalThis.window; delete globalThis.document; });
  return {
    window,
    document,
    hide(hidden) { document.hidden = hidden; document.dispatchEvent(new Event('visibilitychange')); },
    tick: () => t.mock.timers.tick(3000),
  };
}

// Records the order of invalidations, generations and reads; a read stays pending until released.
function recorder() {
  const log = [];
  const signals = [];
  const pending = [];
  return {
    log,
    signals,
    pending,
    invalidate: () => log.push('invalidate'),
    generation: signal => {
      const id = signals.push(signal);
      log.push(`generation ${id}`);
      return () => new Promise(resolve => { log.push(`read ${id}`); pending.push(resolve); });
    },
  };
}
const flush = () => new Promise(resolve => setImmediate(resolve));

test('a live poll invalidates before each generation, refreshes every 3 s while visible, and keeps one read in flight', async t => {
  const page = browser(t);
  const reads = recorder();
  const stop = pollActivity({ live: true, ...reads, begin: refresh => { void refresh(); } });
  assert.deepEqual(reads.log, ['invalidate', 'generation 1', 'read 1']);
  page.tick();
  assert.deepEqual(reads.log.slice(3), [], 'A pending read is not sent again');
  reads.pending.shift()();
  await flush();
  page.tick();
  assert.deepEqual(reads.log.slice(3), ['read 1']);
  page.hide(true);
  assert.equal(reads.signals[0].aborted, true, 'Hiding aborts the generation');
  assert.equal(reads.log.at(-1), 'invalidate', 'Hiding invalidates the freshness boundary');
  page.tick();
  assert.equal(reads.log.at(-1), 'invalidate', 'A hidden tab does not poll');
  page.hide(false);
  assert.deepEqual(reads.log.slice(-3), ['invalidate', 'generation 2', 'read 2'], 'Returning starts a new generation');
  stop();
});

test('focus and online replace a pending generation with a fresh guard', async t => {
  const page = browser(t);
  const reads = recorder();
  const stop = pollActivity({ live: true, ...reads, begin: refresh => { void refresh(); } });
  for (const [index, event] of ['focus', 'online'].entries()) {
    page.window.dispatchEvent(new Event(event));
    assert.equal(reads.signals[index].aborted, true, `${event} aborts the pending generation`);
    assert.deepEqual(reads.log.slice(-3), ['invalidate', `generation ${index + 2}`, `read ${index + 2}`],
      `${event} reads again although the aborted read never settled`);
  }
  stop();
});

test('an inactive poll reads once, even hidden, and ignores the timer, wake and visibility', t => {
  const page = browser(t);
  page.document.hidden = true;
  const reads = recorder();
  const stop = pollActivity({ live: false, ...reads, begin: refresh => { void refresh(); } });
  assert.deepEqual(reads.log, ['invalidate', 'generation 1', 'read 1']);
  page.tick();
  page.window.dispatchEvent(new Event('focus'));
  page.hide(false);
  page.hide(true);
  assert.deepEqual(reads.log, ['invalidate', 'generation 1', 'read 1']);
  stop();
  assert.equal(reads.signals[0].aborted, true);
});

test('a queued first read is dropped when its generation ends, and stopping removes timer and listeners', async t => {
  const page = browser(t);
  const reads = recorder();
  const begin = (refresh, signal) => { queueMicrotask(() => { if (!signal.aborted) void refresh(); }); };
  const stop = pollActivity({ live: true, ...reads, begin });
  stop();
  await flush();
  assert.deepEqual(reads.log, ['invalidate', 'generation 1'], 'The queued read of a stopped poll never runs');
  assert.equal(reads.signals[0].aborted, true);
  page.tick();
  page.window.dispatchEvent(new Event('focus'));
  page.window.dispatchEvent(new Event('online'));
  page.hide(true);
  page.hide(false);
  assert.deepEqual(reads.log, ['invalidate', 'generation 1'], 'No timer or listener survives stop');
});
