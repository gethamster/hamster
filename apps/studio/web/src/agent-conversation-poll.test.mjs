import test from "node:test";
import assert from "node:assert/strict";
import { startAgentConversation } from "./agent-conversation-poll.mjs";
import { agentMessages, mergeAgentHistory, eventKey, agentStreamStart, STOPPED_TURN } from "./agent-events.ts";
import { isAccessRefusal, userMessage } from "./api-errors.mjs";
import { agentFailureReason } from "./agent-delivery.mjs";

function createHarness({ hidden = false, conversationResponse = { events: [] } } = {}) {
  let isHidden = hidden;
  let intervalCallback = null;
  let intervalCleared = false;
  const visibilityListeners = new Set();
  const requests = [];
  let streamResolve = null;
  let streamEventHandler = null;
  const published = [];

  const nextResponse = typeof conversationResponse === "function"
    ? conversationResponse
    : () => conversationResponse;

  const controller = startAgentConversation({
    id: "conv-1",
    request: async (url) => {
      requests.push(url);
      return nextResponse(requests.length);
    },
    consumeNdjson: (_url, onEvent) => {
      streamEventHandler = onEvent;
      return new Promise((resolve) => {
        streamResolve = resolve;
      });
    },
    mergeAgentHistory,
    agentMessages,
    eventKey,
    agentStreamStart,
    agentFailureReason,
    stoppedTurn: STOPPED_TURN,
    isAccessRefusal,
    userMessage,
    onMessages: (messages) => published.push(messages),
    onLoaded: () => {},
    onBefore: () => {},
    onFailedTurn: () => {},
    onRefusal: () => {},
    isHidden: () => isHidden,
    addVisibilityListener: (fn) => visibilityListeners.add(fn),
    removeVisibilityListener: (fn) => visibilityListeners.delete(fn),
    setIntervalFn: (fn) => {
      intervalCallback = fn;
      return 1;
    },
    clearIntervalFn: () => {
      intervalCleared = true;
    },
  });

  const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

  return {
    controller,
    requests,
    published,
    flush,
    tick: () => intervalCallback?.(),
    setHidden: (next) => {
      isHidden = next;
      for (const fn of visibilityListeners) fn();
    },
    emitStreamEvent: (event) => streamEventHandler?.(event),
    endStream: () => {
      const resolve = streamResolve;
      streamResolve = null;
      resolve?.();
    },
    get intervalCleared() { return intervalCleared; },
    get visibilityListenerCount() { return visibilityListeners.size; },
  };
}

test("useAgentConversation pauses 3s polling while streaming and resumes after stream disconnect", async () => {
  const harness = createHarness({
    conversationResponse: (call) => ({
      events: [],
      agentSessionId: call === 1 ? "sess-1" : null,
    }),
  });
  await harness.flush();
  assert.equal(harness.requests.length, 1, "initial snapshot read runs once");

  // While streaming is active, 3s interval ticks must not poll.
  harness.tick();
  harness.tick();
  await harness.flush();
  assert.equal(harness.requests.length, 1, "no polling while NDJSON stream is active");

  // Stream disconnects: fallback polling resumes on next interval tick.
  harness.endStream();
  await harness.flush();
  harness.tick();
  await harness.flush();
  assert.equal(harness.requests.length, 2, "polling resumes after stream disconnect");

  harness.controller.stop();
  assert.equal(harness.intervalCleared, true);
  assert.equal(harness.visibilityListenerCount, 0);
});

test("useAgentConversation pauses 3s polling while document.hidden and resumes on visibilitychange", async () => {
  const harness = createHarness({ hidden: true });
  await harness.flush();
  assert.equal(harness.requests.length, 1, "initial snapshot read runs once");

  // Hidden tab: interval ticks do not poll.
  harness.tick();
  harness.tick();
  await harness.flush();
  assert.equal(harness.requests.length, 1, "no polling while document.hidden is true");

  // Tab becomes visible: immediately polls to catch up, and interval resumes.
  harness.setHidden(false);
  await harness.flush();
  assert.equal(harness.requests.length, 2, "polls immediately on visibilitychange to visible");

  harness.tick();
  await harness.flush();
  assert.equal(harness.requests.length, 3, "interval polling resumes while visible");

  harness.controller.stop();
});

test("useAgentConversation does not poll on visibilitychange while actively streaming", async () => {
  const harness = createHarness({
    hidden: true,
    conversationResponse: { events: [], agentSessionId: "sess-1" },
  });
  await harness.flush();
  assert.equal(harness.requests.length, 1);

  harness.setHidden(false);
  await harness.flush();
  assert.equal(harness.requests.length, 1, "visibilitychange does not poll while streaming");

  harness.controller.stop();
});

test("useAgentConversation appends streamed deltas incrementally and deduplicates repeated events", async () => {
  const harness = createHarness({
    conversationResponse: {
      agentSessionId: "sess-1",
      events: [
        { type: "session.started", data: { sessionId: "sess-1" }, meta: { id: "e1" } },
        { type: "message.received", data: { turnId: "t1", message: "Hi" }, meta: { id: "e2" } },
      ],
    },
  });
  await harness.flush();
  const initialUserMessage = harness.published.at(-1)[0];
  assert.equal(initialUserMessage.text, "Hi");

  harness.emitStreamEvent({ type: "message.appended", data: { turnId: "t1", stepIndex: 0, messageDelta: "Hello" }, meta: { id: "e3" } });
  const afterFirstDelta = harness.published.at(-1);
  harness.emitStreamEvent({ type: "message.appended", data: { turnId: "t1", stepIndex: 0, messageDelta: " world" }, meta: { id: "e4" } });
  // Duplicate event id is ignored.
  harness.emitStreamEvent({ type: "message.appended", data: { turnId: "t1", stepIndex: 0, messageDelta: " world" }, meta: { id: "e4" } });

  const latest = harness.published.at(-1);
  assert.equal(latest.length, 2);
  assert.equal(latest[0], afterFirstDelta[0], "unchanged earlier message preserves reference across streamed deltas");
  assert.equal(latest[1].text, "Hello world");

  harness.controller.stop();
});
