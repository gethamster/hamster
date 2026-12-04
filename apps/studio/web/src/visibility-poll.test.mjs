import test from 'node:test';
import assert from 'node:assert/strict';
import { createVisibilityPoller, startVisibilityPoll } from './visibility-poll.mjs';

function browser(t) {
  t.mock.timers.enable({ apis: ['setInterval'] });
  let activeIntervals = 0;
  const window = new EventTarget();
  window.setInterval = (...args) => {
    activeIntervals++;
    return setInterval(...args);
  };
  window.clearInterval = timer => {
    if (timer !== undefined) {
      activeIntervals = Math.max(0, activeIntervals - 1);
      clearInterval(timer);
    }
  };
  const document = new EventTarget();
  document.hidden = false;
  globalThis.window = window;
  globalThis.document = document;
  t.after(() => {
    delete globalThis.window;
    delete globalThis.document;
  });
  return {
    document,
    get activeIntervals() { return activeIntervals; },
    hide(hidden) {
      document.hidden = hidden;
      document.dispatchEvent(new Event('visibilitychange'));
    },
    tick: ms => t.mock.timers.tick(ms),
  };
}

const flush = () => new Promise(resolve => setImmediate(resolve));

test('pauses interval timer while hidden and immediately refreshes on visibility resume', async t => {
  const page = browser(t);
  let calls = 0;
  let hides = 0;
  const stop = startVisibilityPoll({
    intervalMs: 5000,
    run: () => { calls++; },
    onHide: () => { hides++; },
  });

  assert.equal(calls, 1, 'runs immediately while visible');
  assert.equal(page.activeIntervals, 1, 'starts interval timer while visible');
  await flush();

  page.tick(5000);
  await flush();
  assert.equal(calls, 2, 'ticks while visible');

  page.hide(true);
  assert.equal(hides, 1, 'invokes onHide when tab becomes hidden');
  assert.equal(page.activeIntervals, 0, 'clears interval timer while hidden');

  page.tick(25000);
  await flush();
  assert.equal(calls, 2, 'never fetches while hidden');

  page.hide(false);
  await flush();
  assert.equal(calls, 3, 'immediately refreshes when returning to tab');
  assert.equal(page.activeIntervals, 1, 'restarts interval timer when visible again');

  page.tick(5000);
  await flush();
  assert.equal(calls, 4, 'continues ticking after resume');

  stop();
  assert.equal(page.activeIntervals, 0, 'clears timer on stop');
  page.hide(true);
  page.hide(false);
  page.tick(10000);
  assert.equal(calls, 4, 'no fetches after stop');
});

test('defers initial fetch and timer when mounted while hidden', async t => {
  const page = browser(t);
  page.document.hidden = true;
  let calls = 0;
  const stop = startVisibilityPoll({
    intervalMs: 3000,
    run: () => { calls++; },
  });

  assert.equal(calls, 0, 'does not fetch when mounted in a hidden tab');
  assert.equal(page.activeIntervals, 0, 'does not start timer while hidden');

  page.tick(9000);
  await flush();
  assert.equal(calls, 0);

  page.hide(false);
  assert.equal(calls, 1, 'fetches immediately once tab becomes visible');
  assert.equal(page.activeIntervals, 1, 'starts timer once visible');

  stop();
});

test('prevents overlapping in-flight fetches across ticks and visibility resumes', async t => {
  const page = browser(t);
  let started = 0;
  const resolvers = [];
  const { stop, trigger } = createVisibilityPoller({
    intervalMs: 3000,
    run: () => new Promise(resolve => {
      started++;
      resolvers.push(resolve);
    }),
  });

  assert.equal(started, 1);
  page.tick(3000);
  trigger();
  page.hide(true);
  page.hide(false);
  assert.equal(started, 1, 'single-flight prevents overlapping fetches while first request is pending');

  resolvers.shift()();
  await flush();

  page.tick(3000);
  assert.equal(started, 2, 'allows next fetch once previous completes');
  stop();
});

test('poll: false refreshes on visibility resume without starting an interval timer and aborts on stop', async t => {
  const page = browser(t);
  let calls = 0;
  let observedSignal;
  const stop = startVisibilityPoll({
    intervalMs: 3000,
    poll: false,
    run: signal => {
      calls++;
      observedSignal = signal;
    },
  });

  assert.equal(calls, 1);
  assert.equal(page.activeIntervals, 0, 'no interval created when poll is false');
  await flush();

  page.tick(15000);
  await flush();
  assert.equal(calls, 1);

  page.hide(true);
  page.hide(false);
  await flush();
  assert.equal(calls, 2, 'visibility resume triggers a refresh even when poll is false');
  assert.equal(page.activeIntervals, 0);

  assert.equal(observedSignal.aborted, false);
  stop();
  assert.equal(observedSignal.aborted, true, 'stop aborts the signal');
});
