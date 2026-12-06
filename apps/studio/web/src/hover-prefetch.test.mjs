import assert from "node:assert/strict";
import test from "node:test";
import { createDebouncedPrefetch, DEFAULT_PREFETCH_DELAY_MS } from "./hover-prefetch.mjs";

function fakeClock() {
  let now = 0;
  let nextId = 1;
  const timers = new Map();
  return {
    setTimer(fn, ms) {
      const id = nextId++;
      timers.set(id, { fn, at: now + ms });
      return id;
    },
    clearTimer(id) {
      timers.delete(id);
    },
    advance(ms) {
      now += ms;
      for (const [id, entry] of [...timers.entries()]) {
        if (entry.at <= now) {
          timers.delete(id);
          entry.fn();
        }
      }
    },
    pendingCount() {
      return timers.size;
    },
  };
}

test("default prefetch debounce is within 80-120ms", () => {
  assert.ok(DEFAULT_PREFETCH_DELAY_MS >= 80 && DEFAULT_PREFETCH_DELAY_MS <= 120);
});

test("rapid pointer sweep across 15 rows fires zero prefetch requests", () => {
  const clock = fakeClock();
  const fired = [];
  const prefetch = createDebouncedPrefetch({
    delayMs: 100,
    setTimer: clock.setTimer,
    clearTimer: clock.clearTimer,
  });

  for (let i = 0; i < 15; i++) {
    prefetch.schedule(`row-${i}`, () => fired.push(`row-${i}`));
    clock.advance(15);
    prefetch.cancel(`row-${i}`);
  }
  clock.advance(500);
  assert.deepEqual(fired, []);
  assert.equal(clock.pendingCount(), 0);
});

test("pausing on one row past debounce fires exactly once for that row", () => {
  const clock = fakeClock();
  const fired = [];
  const prefetch = createDebouncedPrefetch({
    delayMs: 100,
    setTimer: clock.setTimer,
    clearTimer: clock.clearTimer,
  });

  prefetch.schedule("row-1", () => fired.push("row-1"));
  clock.advance(50);
  prefetch.schedule("row-2", () => fired.push("row-2"));
  clock.advance(99);
  assert.deepEqual(fired, []);
  clock.advance(1);
  assert.deepEqual(fired, ["row-2"]);
});

test("cancel for a different key does not cancel the active target; dispose cancels any", () => {
  const clock = fakeClock();
  const fired = [];
  const prefetch = createDebouncedPrefetch({
    delayMs: 100,
    setTimer: clock.setTimer,
    clearTimer: clock.clearTimer,
  });

  prefetch.schedule("row-a", () => fired.push("row-a"));
  prefetch.cancel("row-b");
  clock.advance(100);
  assert.deepEqual(fired, ["row-a"]);

  prefetch.schedule("row-c", () => fired.push("row-c"));
  prefetch.dispose();
  clock.advance(200);
  assert.deepEqual(fired, ["row-a"]);
});
