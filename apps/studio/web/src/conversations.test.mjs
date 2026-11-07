import test from "node:test";
import assert from "node:assert/strict";
import {
  reconcileConversations,
  conversationRows,
  conversationForRecord,
  decodeConversations,
  conversationMessages,
} from "./conversations.mjs";
const item = {
  id: "work",
  title: "Calculator",
  brief: "Simple maths",
  records: {
    artifacts: [{ id: "brief1", kind: "brief", title: "Brief", body: "Maths" }],
    prototypes: [{ id: "p1" }],
    approvals: [],
    releases: [],
  },
  jobs: { artifacts: [] },
};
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
  let graph = [...reconcileConversations([], [item]), { object: null, messages: [], recordIds: [], handoff: "",
    id: "child",
    ownerId: "work",
    parentId: "work",
    title: "Child",
  }];
  graph = reconcileConversations(
    graph,
    [
      {
        ...item,
        jobs: { artifacts: [{ id: "custom", title: "Custom", body: "Hi" }] },
      },
    ],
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
test("prototype and release revisions share their contextual conversations", () => {
  const graph = reconcileConversations(
    [],
    [
      {
        ...item,
        records: {
          ...item.records,
          prototypes: [{ id: "p1" }, { id: "p2" }],
          approvals: [{ id: "a1" }],
          releases: [{ id: "r1" }, { id: "r2" }],
        },
      },
    ],
  );
  assert.equal(
    conversationForRecord(graph, "work", "prototype", "p1").id,
    conversationForRecord(graph, "work", "prototype", "p2").id,
  );
  assert.equal(
    conversationForRecord(graph, "work", "release", "a1").id,
    conversationForRecord(graph, "work", "release", "r2").id,
  );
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
test("release has a conversation before review and retains it when approved", () => {
  const working = { ...item, revision: 1 };
  const initial = reconcileConversations([], [working]);
  const pending = conversationForRecord(initial, "work", "release", "release");
  assert.ok(pending);
  const reviewed = reconcileConversations(initial, [
    {
      ...working,
      records: {
        ...working.records,
        approvals: [{ id: "approval1", revision: 1 }],
      },
    },
  ]);
  const final = conversationForRecord(reviewed, "work", "release", "approval1");
  assert.equal(final.id, pending.id);
  assert.equal(final.object.recordId, "approval1");
  assert.equal(
    conversationForRecord(reviewed, "work", "release", "release").id,
    pending.id,
  );
});
test("inbox rows derive resource states without changing owners", () => {
  const owner = {
    ...item,
    revision: 1,
    state: "Working",
    phase: "prototype",
    jobs: {
      artifacts: [{ id: "custom", title: "Checklist", status: "pending" }],
    },
  };
  let graph = reconcileConversations([], [owner]);
  graph = [...graph, { object: null, messages: [], recordIds: [], handoff: "",
    id: "child",
    ownerId: "work",
    parentId: "work",
    title: "Child",
  }];
  const original = JSON.stringify(owner);
  let rows = conversationRows(graph, [owner]);
  assert.equal(rows.find((row) => row.id === "work").state, "Working");
  assert.equal(
    rows.find((row) => row.object?.kind === "prototype").state,
    "Needs you",
  );
  assert.equal(
    rows.find((row) => row.object?.key === "custom:custom").state,
    "Needs you",
  );
  assert.equal(rows.find((row) => row.id === "child").summary, owner.title);
  graph = graph.map(node => ["child", "work"].includes(node.id) ? {...node, messages: [...node.messages, {deliveryId: "inbound", sourceId: "child", destinationId: "work", author: "You", text: "Please review"}]} : node);
  rows = conversationRows(graph, [owner]);
  assert.equal(rows.find((row) => row.id === "work").state, "Needs you");
  assert.equal(JSON.stringify(owner), original);
  const done = conversationRows(graph, [
    {
      ...owner,
      phase: "released",
      jobs: {
        artifacts: [{ id: "custom", title: "Checklist", status: "approved" }],
      },
    },
  ]);
  assert.equal(
    done.find((row) => row.object?.kind === "prototype").state,
    "Done",
  );
  assert.equal(
    done.find((row) => row.object?.kind === "release").state,
    "Done",
  );
  assert.equal(
    done.find((row) => row.object?.key === "custom:custom").state,
    "Done",
  );
});
test("root transcript appends workflow and incoming messages chronologically without reload duplication", () => {
  const owner = { ...item, messages: [{ author: "You", text: "Start" }] };
  let graph = reconcileConversations([], [owner]);
  graph = [...graph, { object: null, messages: [], recordIds: [], handoff: "",
    id: "child",
    ownerId: "work",
    parentId: "work",
    title: "Child",
  }];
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
  let graph = reconcileConversations([], [item]);
  graph = [...graph, { object: null, messages: [], recordIds: [], handoff: "",
    id: "child",
    ownerId: "work",
    parentId: "work",
    title: "Child",
  }];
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
test("server messages keep their identity, author id, time and forwarding address", () => {
  const message = (id, extra = {}) => ({ id, authorId: "u1", author: "Ada", text: id, at: "2026-11-02T10:00:00Z", ...extra });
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
    id: "work", title: "Calculator", state: "Working", stage: "Working", records: { artifacts: [] },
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
