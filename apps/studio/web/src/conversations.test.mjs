import test from "node:test";
import assert from "node:assert/strict";
import {
  reconcileConversations,
  conversationRows,
  conversationForRecord,
  conversationContent,
  decodeConversations,
  conversationMessages,
  conversationResource,
} from "./conversations.mjs";
// A list summary (`workspace/list.rs`): rows are built from summaries only.
const item = {
  id: "work",
  title: "Calculator",
  brief: "Simple maths",
  summary: "Simple maths",
  phase: "discovery",
  revision: 0,
  stage: "Shape the idea",
  state: "Needs you",
  teamWork: { attention: { stage: "Shape the idea", state: "Needs you", waitingFor: null } },
  lastMessage: null,
  discussions: [],
  records: {
    artifacts: [{ id: "brief1", kind: "brief", title: "Brief", status: "draft", reviews: [] }],
    prototypes: [{ id: "p1", threadId: "work", revision: 1, versionId: "v1", brief: "Prototype brief" }],
  },
};
const artifact = (id, extra = {}) => ({ id, kind: "checklist", title: "Checklist", status: "draft", reviews: [], ...extra });
const child = { object: null, messages: [], recordIds: [], handoff: "", id: "child", ownerId: "work", parentId: "work", title: "Child" };

test("resource conversations stay stable across versions and retain separate messages", () => {
  let graph = reconcileConversations([], [item]);
  const before = conversationForRecord(graph, "work", "artifact", "brief1");
  graph = graph.map(node => node.id === before.id ? {...node, messages: [{author: "You", text: "Check this"}]} : node);
  graph = reconcileConversations(graph, [
    {
      ...item,
      records: {
        ...item.records,
        artifacts: [
          ...item.records.artifacts,
          { id: "brief2", kind: "brief", title: "Brief v2" },
        ],
      },
    },
  ]);
  const after = conversationForRecord(graph, "work", "artifact", "brief2");
  assert.equal(before.id, after.id);
  assert.equal(after.messages.length, 1);
  assert.equal(graph[0].messages.length, 0);
});
test("new objects use selected parent without reparenting existing resources", () => {
  let graph = [...reconcileConversations([], [item]), child];
  graph = reconcileConversations(
    graph,
    [{ ...item, records: { ...item.records, artifacts: [...item.records.artifacts, artifact("custom")] } }],
    "child",
  );
  assert.equal(
    conversationForRecord(graph, "work", "artifact", "custom").parentId,
    "child",
  );
  assert.equal(
    conversationForRecord(graph, "work", "artifact", "brief1").parentId,
    "work",
  );
});
test("decoder rejects malformed, cyclic and duplicate graphs and strips unknown fields", () => {
  const graph = reconcileConversations([], [item]);
  assert.equal(decodeConversations("broken"), null);
  assert.equal(decodeConversations(JSON.stringify([...graph, graph[0]])), null);
  assert.equal(
    decodeConversations(
      JSON.stringify(graph.map((n) => ({ ...n, parentId: n.id }))),
    ),
    null,
  );
  assert.equal(
    decodeConversations(
      JSON.stringify(graph.map((n) => ({ ...n, evil: "ignored" }))),
    )[0].evil,
    undefined,
  );
});
test("prototype versions share one conversation, and the detail's release records open the release's", () => {
  const graph = reconcileConversations([], [{
    ...item,
    revision: 2,
    records: { ...item.records, prototypes: [{ id: "p1", revision: 1 }, { id: "p2", revision: 2 }] },
  }]);
  assert.equal(
    conversationForRecord(graph, "work", "prototype", "p1").id,
    conversationForRecord(graph, "work", "prototype", "p2").id,
  );
  // Approval and release records are read live with the detail; the list's graph names neither.
  const release = graph.find((node) => node.object?.kind === "release");
  assert.deepEqual(release.recordIds, ["release"]);
  assert.equal(conversationForRecord(graph, "work", "release", "approval1"), release);
  assert.equal(conversationForRecord(graph, "work", "release", "r2"), release);
  assert.equal(conversationForRecord(graph, "other", "release", "r2"), undefined);
  assert.equal(conversationForRecord(graph, "work", "artifact", "r2"), undefined);
});
test("a thread has a release conversation once it has a revision", () => {
  assert.equal(reconcileConversations([], [item]).some((node) => node.object?.kind === "release"), false);
  assert.ok(conversationForRecord(reconcileConversations([], [{ ...item, revision: 1 }]), "work", "release", "release"));
});
test("decoder rejects foreign ancestry and incomplete addressed messages", () => {
  const graph = reconcileConversations([], [item, { ...item, id: "other" }]);
  const child = graph.find((node) => node.parentId === "work");
  assert.equal(
    decodeConversations(
      graph.map((node) =>
        node.id === child.id ? { ...node, parentId: "other" } : node,
      ),
    ),
    null,
  );
  assert.equal(
    decodeConversations(
      graph.map((node) =>
        node.id === "work"
          ? {
              ...node,
              messages: [{ author: "You", text: "Hello", sourceId: "other" }],
            }
          : node,
      ),
    ),
    null,
  );
  assert.equal(decodeConversations(graph.map(node => node.id === "work" ? {...node, messages: [{author: "You", text: "x".repeat(20001)}]} : node)), null);
});
test("reconciliation rejects invalid existing graph without discarding it", () => {
  assert.throws(
    () => reconcileConversations([{ id: "invalid" }], [item]),
    /Invalid conversation graph/,
  );
});
test("highest revision wins independently of array order", () => {
  const graph = reconcileConversations(
    [],
    [
      {
        ...item,
        records: {
          ...item.records,
          artifacts: [
            { id: "new", kind: "brief", title: "New", revision: 3 },
            { id: "old", kind: "brief", title: "Old", revision: 1 },
          ],
          prototypes: [
            { id: "p3", revision: 3 },
            { id: "p1", revision: 1 },
          ],
        },
      },
    ],
  );
  assert.equal(
    conversationForRecord(graph, "work", "artifact", "old").object.recordId,
    "new",
  );
  assert.equal(
    conversationForRecord(graph, "work", "prototype", "p1").object.recordId,
    "p3",
  );
});
test("inbox rows derive resource states from the summary without changing owners", () => {
  const owner = {
    ...item,
    revision: 1,
    state: "Working",
    phase: "prototype",
    records: { ...item.records, artifacts: [artifact("custom", { status: "pending", reviews: [{ reviewerId: "u1", status: "pending" }] })] },
  };
  let graph = [...reconcileConversations([], [owner]), child];
  const original = JSON.stringify(owner);
  let rows = conversationRows(graph, [owner]);
  assert.equal(rows.find((row) => row.id === "work").state, "Working");
  assert.equal(rows.find((row) => row.object?.kind === "prototype").state, "Needs you");
  assert.equal(rows.find((row) => row.object?.key === "checklist").state, "Needs you");
  assert.equal(conversationRows(graph, [owner], "u2").find((row) => row.object?.key === "checklist").state, "Working");
  assert.equal(rows.find((row) => row.id === "child").summary, owner.title);
  graph = graph.map(node => ["child", "work"].includes(node.id) ? {...node, messages: [...node.messages, {deliveryId: "inbound", sourceId: "child", destinationId: "work", author: "You", text: "Please review"}]} : node);
  rows = conversationRows(graph, [owner]);
  assert.equal(rows.find((row) => row.id === "work").state, "Needs you");
  assert.equal(JSON.stringify(owner), original);
  const done = conversationRows(graph, [
    { ...owner, phase: "released", records: { ...owner.records, artifacts: [artifact("custom", { status: "approved" })] } },
  ]);
  assert.equal(done.find((row) => row.object?.kind === "prototype").state, "Done");
  assert.equal(done.find((row) => row.object?.kind === "release").state, "Done");
  assert.equal(done.find((row) => row.object?.key === "checklist").state, "Done");
});
test("an unopened thread's summary gives its row a question for the viewer and its prototype's row", () => {
  const summary = { ...item, revision: 1, phase: "building", stage: "Question for you", state: "Needs you" };
  const rows = conversationRows(reconcileConversations([], [summary]), [summary], "u1");
  const root = rows.find((row) => row.id === "work");
  assert.equal(root.stage, "Question for you");
  assert.equal(root.state, "Needs you");
  const prototype = rows.find((row) => row.object?.kind === "prototype");
  assert.equal(prototype.object.recordId, "p1");
  assert.equal(prototype.title, "Prototype");
  assert.equal(prototype.state, "Working");
  assert.ok(rows.some((row) => row.object?.kind === "release"));
});
test("the open conversation reads its content from the detail; its row does not", () => {
  const summary = { ...item, revision: 1, lastMessage: { id: "m2", author: "Ada", text: "Latest" } };
  const graph = reconcileConversations([], [summary]);
  graph.push({ id: "talk", ownerId: "work", parentId: "work", title: "Talk", object: null, recordIds: [], handoff: "", messages: [] });
  const transcript = [{ id: "m1", authorId: "u1", author: "Ada", text: "First", at: "2026-11-07T10:00:00Z" }, { id: "m2", authorId: "u1", author: "Ada", text: "Latest", at: "2026-11-07T10:01:00Z" }];
  const detail = {
    id: "work",
    messages: transcript,
    discussions: [{ id: "talk", messages: [{ author: "Ada", text: "In talk" }], conversationId: "agent-talk" }],
    records: {
      artifacts: [{ id: "brief1", body: "The brief's body", messages: [{ author: "Ada", text: "On the brief" }] }],
      prototypes: [{ id: "p1" }, { id: "p0" }],
      approvals: [{ id: "approval1" }],
      releases: [{ id: "release1" }],
    },
  };
  const node = (kind) => graph.find((value) => value.object?.kind === kind);
  assert.deepEqual(conversationContent(graph[0], detail).messages, transcript);
  assert.deepEqual(conversationContent(node("artifact"), detail).messages, detail.records.artifacts[0].messages);
  assert.equal(conversationContent(node("artifact"), detail).handoff, "The brief's body");
  assert.deepEqual(conversationContent(node("prototype"), detail).recordIds, ["p1", "p0"]);
  assert.deepEqual(conversationContent(node("release"), detail).recordIds, ["release", "approval1", "release1"]);
  assert.deepEqual(conversationContent(node("release"), detail).messages, transcript);
  const talk = conversationContent(graph.find((value) => value.id === "talk"), detail);
  assert.equal(talk.conversationId, "agent-talk");
  assert.equal(talk.messages[0].text, "In talk");
  // The list's graph keeps the summary's latest message only.
  assert.deepEqual(graph[0].messages.map((message) => message.text), ["Latest"]);
});
test("root transcript appends workflow and incoming messages chronologically without reload duplication", () => {
  const owner = { ...item, messages: [{ author: "You", text: "Start" }] };
  let graph = [...reconcileConversations([], [owner]), child];
  graph = graph.map(node => ["child", "work"].includes(node.id) ? {...node, messages: [...node.messages, {deliveryId: "delivery", sourceId: "child", destinationId: "work", author: "You", text: "Question"}]} : node);
  const replied = {
    ...owner,
    messages: [...owner.messages, { author: "You", text: "Answer" }],
  };
  graph = reconcileConversations(graph, [replied]);
  assert.deepEqual(
    graph[0].messages.map((m) => m.text),
    ["Start", "Question", "Answer"],
  );
  const reloaded = reconcileConversations(
    decodeConversations(JSON.stringify(graph)),
    [replied],
  );
  assert.deepEqual(reloaded[0].messages, graph[0].messages);
  assert.equal(
    conversationRows(reloaded, [{ ...replied, state: "Working" }])[0].state,
    "Working",
  );
});
test("legacy graph prepends workflow history once and retains addressed messages", () => {
  let graph = [...reconcileConversations([], [item]), child];
  graph = graph.map(node => ["child", "work"].includes(node.id) ? {...node, messages: [...node.messages, {deliveryId: "delivery", sourceId: "child", destinationId: "work", author: "You", text: "Question"}]} : node);
  graph = graph.map(({ workflowMessageCount, ...node }) => node);
  const owner = { ...item, messages: [{ author: "You", text: "Start" }] };
  const migrated = reconcileConversations(graph, [owner]);
  assert.deepEqual(
    migrated[0].messages.map((m) => m.text),
    ["Start", "Question"],
  );
  assert.deepEqual(
    reconcileConversations(migrated, [owner])[0].messages,
    migrated[0].messages,
  );
  assert.equal(
    decodeConversations(
      migrated.map((node) => ({ ...node, workflowMessageCount: -1 })),
    ),
    null,
  );
});
test("server messages keep their identity, author id, time, operation ID and forwarding address", () => {
  const message = (id, extra = {}) => ({ id, authorId: "u1", author: "Ada", text: id, at: "2026-11-02T10:00:00Z", operationId: `op-${id}`, ...extra });
  const messages = [message("m1"), message("m2", { sourceId: "other", destinationId: "work", deliveryId: "d1" })];
  const graph = reconcileConversations([], [{ ...item, messages }, { ...item, id: "other", title: "Other" }]);
  assert.deepEqual(graph[0].messages, messages);
  assert.deepEqual(decodeConversations(JSON.stringify(graph))[0].messages, messages);
});

test("a message Chief did not receive keeps its original command for a retry", () => {
  const undelivered = { operationId: "op-1", expectedVersion: 3, action: "message", payload: { text: "Add export" } };
  const messages = [{ id: "m1", authorId: "u1", author: "Ada", text: "Add export", at: "2026-11-05T10:00:00Z", undelivered }];
  const graph = reconcileConversations([], [{ ...item, messages }]);
  assert.deepEqual(graph[0].messages[0].undelivered, undelivered);
  assert.deepEqual(decodeConversations(JSON.stringify(graph))[0].messages[0].undelivered, undelivered);
  const bad = [{ ...graph[0], messages: [{ ...messages[0], undelivered: { action: "message" } }] }];
  assert.equal(decodeConversations(JSON.stringify(bad)), null);
});

test("a list summary's forwarded latest message still marks its root and discussion rows", () => {
  const forwarded = (id, sourceId, destinationId) => ({ id, authorId: "u1", author: "Ada", text: "Please review", at: "2026-11-07T10:00:00Z", sourceId, destinationId, deliveryId: `d-${id}` });
  const summary = {
    ...item, state: "Working", stage: "Working", records: { artifacts: [], prototypes: [] },
    lastMessage: forwarded("m1", "talk", "work"),
    discussions: [{ id: "talk", ownerId: "work", parentId: null, title: "Pricing", handoff: "", pinned: false, lastMessage: forwarded("m2", "work", "talk") }],
  };
  const graph = reconcileConversations([], [summary]);
  for (const discussion of summary.discussions)
    graph.push({ ...discussion, ownerId: summary.id, parentId: summary.id, object: null, recordIds: [], messages: conversationMessages(discussion) });
  const rows = conversationRows(graph, [summary], "u1");
  for (const id of ["work", "talk"]) {
    const row = rows.find((value) => value.id === id);
    assert.equal(row.state, "Needs you");
    assert.equal(row.stage, "New message");
  }
  assert.deepEqual(conversationMessages({ id: "quiet", lastMessage: null }), []);
});
test("a message is sent to the resource its conversation is about: the thread for its own, prototype and release conversations", () => {
  const node = (id, object) => ({ id, ownerId: "t1", parentId: id === "t1" ? null : "t1", object });
  assert.equal(conversationResource(node("t1", null)), "t1");
  assert.equal(conversationResource(node("d1", null)), "d1");
  assert.equal(conversationResource(node("p1", { kind: "prototype", key: "prototype", recordId: "x" })), "t1");
  assert.equal(conversationResource(node("r1", { kind: "release", key: "release", recordId: "x" })), "t1");
  assert.equal(conversationResource(node("a1", { kind: "artifact", key: "a", recordId: "doc9" })), "doc9");
  assert.throws(() => conversationResource(undefined), /no longer available/);
});
