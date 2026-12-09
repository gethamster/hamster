import assert from "node:assert/strict";
import test from "node:test";
import { QueryClient } from "@tanstack/react-query";
import { mergeAgentHistory } from "../agent-events.ts";
import {
  canApplyConversationResponse,
  evictCachedConversationSnapshot,
  readCachedConversationSnapshot,
  updateCachedConversationEvents,
  writeCachedConversationSnapshot,
} from "./chief-snapshot-cache.mjs";

const msg = (id, text) => ({
  type: "message.received",
  meta: { id, at: "2026-12-09T03:00:00.000Z" },
  data: { sequence: 1, turnId: `turn-${id}`, message: text },
});

const reply = (id, text) => ({
  type: "message.completed",
  meta: { id, at: "2026-12-09T03:00:01.000Z" },
  data: { sequence: 1, turnId: `turn-${id}`, stepIndex: 0, message: text },
});

test("cached snapshots are strictly isolated by org, project, user, and conversationId", () => {
  const qc = new QueryClient();
  writeCachedConversationSnapshot(
    qc,
    "org-1",
    "proj-1",
    "user-1",
    "conv-a",
    { id: "conv-a", title: "Alpha", events: [msg("a1", "Hello A")] },
    mergeAgentHistory,
  );
  writeCachedConversationSnapshot(
    qc,
    "org-1",
    "proj-1",
    "user-1",
    "conv-b",
    { id: "conv-b", title: "Beta", events: [msg("b1", "Hello B")] },
    mergeAgentHistory,
  );

  assert.equal(readCachedConversationSnapshot(qc, "org-1", "proj-1", "user-1", "conv-a")?.title, "Alpha");
  assert.equal(readCachedConversationSnapshot(qc, "org-1", "proj-1", "user-1", "conv-b")?.title, "Beta");
  assert.equal(readCachedConversationSnapshot(qc, "org-2", "proj-1", "user-1", "conv-a"), undefined);
  assert.equal(readCachedConversationSnapshot(qc, "org-1", "proj-2", "user-1", "conv-a"), undefined);
  assert.equal(readCachedConversationSnapshot(qc, "org-1", "proj-1", "user-2", "conv-a"), undefined);
  assert.equal(readCachedConversationSnapshot(qc, "org-1", "proj-1", "user-1", null), undefined);
});

test("stale-while-revalidate snapshot write preserves newer streamed events and monotonic cursor", () => {
  const qc = new QueryClient();
  const initialEvents = [msg("a1", "First ask"), reply("a2", "Streamed reply")];
  updateCachedConversationEvents(qc, "org-1", "proj-1", "user-1", "conv-a", {
    events: initialEvents,
    streamCursor: { sessionId: "sess-1", nextIndex: 5 },
    agentSessionId: "sess-1",
  });

  // A slightly older snapshot from the server lacks the streamed reply and has an older cursor index.
  const merged = writeCachedConversationSnapshot(
    qc,
    "org-1",
    "proj-1",
    "user-1",
    "conv-a",
    {
      id: "conv-a",
      title: "First ask",
      events: [msg("a1", "First ask")],
      streamCursor: { sessionId: "sess-1", nextIndex: 2 },
      agentSessionId: "sess-1",
    },
    mergeAgentHistory,
  );

  assert.equal(merged.events.length, 2, "streamed reply must not be dropped by older snapshot");
  assert.deepEqual(merged.streamCursor, { sessionId: "sess-1", nextIndex: 5 });

  // A new runtime session resets the cursor to the incoming session's cursor.
  const replaced = writeCachedConversationSnapshot(
    qc,
    "org-1",
    "proj-1",
    "user-1",
    "conv-a",
    {
      id: "conv-a",
      events: initialEvents,
      streamCursor: { sessionId: "sess-2", nextIndex: 1 },
      agentSessionId: "sess-2",
    },
    mergeAgentHistory,
  );
  assert.deepEqual(replaced.streamCursor, { sessionId: "sess-2", nextIndex: 1 });
});

test("evictCachedConversationSnapshot removes only the targeted conversation", () => {
  const qc = new QueryClient();
  writeCachedConversationSnapshot(qc, "org-1", "proj-1", "user-1", "conv-a", { id: "conv-a", events: [msg("a1", "A")] });
  writeCachedConversationSnapshot(qc, "org-1", "proj-1", "user-1", "conv-b", { id: "conv-b", events: [msg("b1", "B")] });

  evictCachedConversationSnapshot(qc, "org-1", "proj-1", "user-1", "conv-a");

  assert.equal(readCachedConversationSnapshot(qc, "org-1", "proj-1", "user-1", "conv-a"), undefined);
  assert.equal(readCachedConversationSnapshot(qc, "org-1", "proj-1", "user-1", "conv-b")?.id, "conv-b");
});

test("canApplyConversationResponse rejects stale out-of-order responses during rapid switching", async () => {
  const qc = new QueryClient();
  let generation = 0;
  let activeConversationId = null;
  let renderedConversationId = null;
  let renderedEvents = [];

  const switchTo = id => {
    generation += 1;
    activeConversationId = id;
    const cached = readCachedConversationSnapshot(qc, "org-1", "proj-1", "user-1", id);
    renderedConversationId = id;
    renderedEvents = cached?.events ?? [];
    return { expectedGeneration: generation, expectedConversationId: id, controller: new AbortController() };
  };

  // Rapidly switch A -> B -> C, where A resolves last (out-of-order) and B is aborted.
  const reqA = switchTo("conv-a");
  const reqB = switchTo("conv-b");
  reqB.controller.abort();
  const reqC = switchTo("conv-c");

  const applyResponse = (req, snapshot) => {
    if (!canApplyConversationResponse({
      signal: req.controller.signal,
      expectedGeneration: req.expectedGeneration,
      currentGeneration: generation,
      expectedConversationId: req.expectedConversationId,
      currentConversationId: activeConversationId,
    })) {
      return false;
    }
    writeCachedConversationSnapshot(qc, "org-1", "proj-1", "user-1", snapshot.id, snapshot, mergeAgentHistory);
    renderedConversationId = snapshot.id;
    renderedEvents = snapshot.events;
    return true;
  };

  // C finishes first and applies.
  assert.equal(applyResponse(reqC, { id: "conv-c", events: [msg("c1", "Message C")] }), true);
  // B (aborted + stale gen) is rejected.
  assert.equal(applyResponse(reqB, { id: "conv-b", events: [msg("b1", "Message B")] }), false);
  // A (not aborted, but stale gen & mismatched conversationId) arrives last and is rejected.
  assert.equal(applyResponse(reqA, { id: "conv-a", events: [msg("a1", "Message A")] }), false);

  assert.equal(renderedConversationId, "conv-c");
  assert.deepEqual(renderedEvents.map(ev => ev.data.message), ["Message C"]);
  // Stale responses did not pollute the cache or overwrite C.
  assert.equal(readCachedConversationSnapshot(qc, "org-1", "proj-1", "user-1", "conv-a"), undefined);
  assert.equal(readCachedConversationSnapshot(qc, "org-1", "proj-1", "user-1", "conv-c")?.events.length, 1);
});
