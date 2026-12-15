import test from "node:test";
import assert from "node:assert/strict";
import {
  CHIEF_STREAM_WATCHDOG_MS,
  createChiefStreamRecovery,
  isStreamSilent,
} from "./chief-stream-recovery.mjs";
import { CHIEF_SLOW_NOTICE_MS, formatChiefProgressLabel } from "./chief-progress.ts";
import { observeChiefResponse, chiefResponsePresentation } from "../agent-events.ts";
import { THREAD_ACTIVITY_FRESHNESS_MS } from "../thread-activity.mjs";

const flush = () => new Promise(resolve => setImmediate(resolve));

function createClock(start = 1_000_000) {
  let current = start;
  let nextId = 1;
  const timers = new Map();
  return {
    now: () => current,
    setTimer(fn, ms) {
      const id = nextId++;
      timers.set(id, { at: current + Math.max(0, ms), fn });
      return id;
    },
    clearTimer(id) {
      timers.delete(id);
    },
    get activeTimers() {
      return timers.size;
    },
    async advance(ms) {
      const target = current + ms;
      while (true) {
        let earliestId = null;
        let earliest = null;
        for (const [id, entry] of timers.entries()) {
          if (entry.at <= target && (!earliest || entry.at < earliest.at)) {
            earliestId = id;
            earliest = entry;
          }
        }
        if (!earliest) break;
        current = earliest.at;
        timers.delete(earliestId);
        earliest.fn();
        await flush();
      }
      current = target;
    },
  };
}

test("isStreamSilent detects missing or stale timestamps", () => {
  assert.equal(isStreamSilent(null, 20_000, 15_000), true);
  assert.equal(isStreamSilent(10_000, 24_999, 15_000), false);
  assert.equal(isStreamSilent(10_000, 25_000, 15_000), true);
});

test("visibilitychange reconciles a wedged NDJSON stream and clears 'Taking longer than usual…' when turn.completed is in the snapshot", async () => {
  const clock = createClock();
  const doc = new EventTarget();
  doc.hidden = false;

  const sessionId = "session-1";
  let observation = observeChiefResponse(
    [
      { type: "session.started", data: { sessionId } },
      { type: "turn.started", data: { sessionId, turnId: "turn-1" } },
    ],
    undefined,
    sessionId,
  );
  let contact = { down: false, receivedAt: clock.now(), accessStatus: null };
  let activeStream = new AbortController();
  let snapshots = 0;
  let panelRefreshes = 0;
  let reopened = 0;

  const isWaiting = () => {
    const lifecycle = observation.sessionId ? observation.sessions.get(observation.sessionId) : undefined;
    return Boolean(lifecycle && !lifecycle.terminal && !lifecycle.waiting && lifecycle.active.size > 0);
  };

  const recovery = createChiefStreamRecovery({
    isHidden: () => doc.hidden,
    isWaiting,
    hasActiveDelivery: () => false,
    getStream: () => activeStream,
    getLastContactAt: () => contact.receivedAt,
    refreshPanels: () => { panelRefreshes++; },
    load: async () => {},
    readSnapshot: async () => {
      snapshots++;
      const completedEvents = [
        { type: "session.started", data: { sessionId } },
        { type: "turn.started", data: { sessionId, turnId: "turn-1" } },
        { type: "message.completed", data: { sessionId, turnId: "turn-1", message: "Done!" } },
        { type: "turn.completed", data: { sessionId, turnId: "turn-1" } },
      ];
      observation = observeChiefResponse(completedEvents, observation, sessionId);
      contact = { ...contact, receivedAt: clock.now() };
      return { id: "conv-1", agentSessionId: sessionId, events: completedEvents };
    },
    openStream: () => { reopened++; },
    abortStream: controller => {
      controller.abort();
      if (activeStream === controller) activeStream = null;
    },
    now: clock.now,
    setTimer: clock.setTimer,
    clearTimer: clock.clearTimer,
  });

  doc.addEventListener("visibilitychange", recovery.resume);
  recovery.noteStreamActivity(clock.now());
  recovery.syncWaiting();

  // Before switching back: the turn is active and past 15s shows "Taking longer than usual (20s)…".
  const beforeStatus = chiefResponsePresentation(observation, contact, clock.now());
  assert.equal(beforeStatus.working, true);
  assert.equal(
    formatChiefProgressLabel(beforeStatus.label, CHIEF_SLOW_NOTICE_MS + 5_000),
    "Taking longer than usual (20s)…",
  );

  // User switches to another tab; watchdog pauses while hidden.
  doc.hidden = true;
  doc.dispatchEvent(new Event("visibilitychange"));
  assert.equal(clock.activeTimers, 0, "watchdog pauses while tab is hidden");

  await clock.advance(20_000);
  assert.equal(snapshots, 0, "no snapshot reads while hidden");

  // User switches back to this tab (same focused window: visibilitychange only, no window.focus).
  // The NDJSON stream is still non-aborted (wedged half-open socket).
  assert.equal(activeStream.signal.aborted, false);
  doc.hidden = false;
  doc.dispatchEvent(new Event("visibilitychange"));
  await flush();

  assert.equal(panelRefreshes, 1, "visibilitychange refreshes panels");
  assert.equal(snapshots, 1, "visibilitychange triggers snapshot reconciliation even with non-aborted stream");
  assert.equal(isWaiting(), false, "snapshot turn.completed clears waiting state");
  const afterStatus = chiefResponsePresentation(observation, contact, clock.now());
  assert.equal(afterStatus.working, false, "working indicator clears immediately");
  assert.equal(reopened, 0, "no need to reopen stream once turn is resolved");
  assert.equal(clock.activeTimers, 0, "watchdog stays cleared once turn completes");

  doc.removeEventListener("visibilitychange", recovery.resume);
  recovery.stop();
});

test("wedged stream past freshness threshold aborts and reconnects when snapshot shows turn still active", async () => {
  const clock = createClock();
  let hidden = false;
  let activeStream = new AbortController();
  const originalStream = activeStream;
  let snapshots = 0;
  let reopened = 0;
  let lastContactAt = clock.now();

  const recovery = createChiefStreamRecovery({
    isHidden: () => hidden,
    isWaiting: () => true,
    hasActiveDelivery: () => false,
    getStream: () => activeStream,
    getLastContactAt: () => lastContactAt,
    refreshPanels: () => {},
    load: async () => {},
    readSnapshot: async () => {
      snapshots++;
      lastContactAt = clock.now();
      return { id: "conv-1", agentSessionId: "session-1", streamCursor: { sessionId: "session-1", nextIndex: 12 } };
    },
    openStream: () => {
      reopened++;
      activeStream = new AbortController();
    },
    abortStream: controller => {
      controller.abort();
      if (activeStream === controller) activeStream = null;
    },
    now: clock.now,
    setTimer: clock.setTimer,
    clearTimer: clock.clearTimer,
  });

  recovery.noteStreamActivity(clock.now());
  hidden = true;
  recovery.resume();
  await clock.advance(THREAD_ACTIVITY_FRESHNESS_MS + 1_000);

  hidden = false;
  recovery.resume();
  await flush();

  assert.equal(snapshots, 1);
  assert.equal(originalStream.signal.aborted, true, "silent wedged stream is aborted");
  assert.equal(reopened, 1, "fresh NDJSON stream is opened from updated cursor");
  assert.notEqual(activeStream, originalStream);
  assert.equal(clock.activeTimers, 1, "watchdog is armed for the reconnected stream");

  recovery.stop();
});

test("inactivity watchdog reconciles after 45s of silence while visible and resets on incoming stream bytes", async () => {
  const clock = createClock();
  let activeStream = new AbortController();
  const originalStream = activeStream;
  let waiting = true;
  let snapshots = 0;
  let reopened = 0;

  const recovery = createChiefStreamRecovery({
    isHidden: () => false,
    isWaiting: () => waiting,
    hasActiveDelivery: () => false,
    getStream: () => activeStream,
    getLastContactAt: () => clock.now(),
    refreshPanels: () => {},
    load: async () => {},
    readSnapshot: async () => {
      snapshots++;
      return { id: "conv-1", agentSessionId: "session-1" };
    },
    openStream: () => {
      reopened++;
      activeStream = new AbortController();
    },
    abortStream: controller => {
      controller.abort();
      if (activeStream === controller) activeStream = null;
    },
    now: clock.now,
    setTimer: clock.setTimer,
    clearTimer: clock.clearTimer,
  });

  recovery.noteStreamActivity(clock.now());
  recovery.syncWaiting();

  // Stream bytes arrive at 30s -> resets watchdog timer.
  await clock.advance(30_000);
  assert.equal(snapshots, 0);
  recovery.noteStreamActivity(clock.now());

  // Another 30s passes (60s total, 30s since last bytes) -> still no watchdog fire.
  await clock.advance(30_000);
  assert.equal(snapshots, 0);

  // Remaining 15s of silence hits CHIEF_STREAM_WATCHDOG_MS (45s) -> reconciles, aborts, and reconnects.
  await clock.advance(CHIEF_STREAM_WATCHDOG_MS - 30_000);
  assert.equal(snapshots, 1, "watchdog fires after 45s of silence");
  assert.equal(originalStream.signal.aborted, true, "silent stream aborted by watchdog");
  assert.equal(reopened, 1, "watchdog reopens stream while turn is still active");

  // Once the turn finishes, watchdog clears cleanly.
  waiting = false;
  recovery.syncWaiting();
  assert.equal(clock.activeTimers, 0);
  recovery.stop();
});
