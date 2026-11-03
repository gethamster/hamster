import test from "node:test";
import assert from "node:assert/strict";
import {
  reconcileConversations,
  conversationRows,
  conversationForRecord,
  createConversation,
  appendConversationMessage,
  sendConversationMessage,
  encodeConversations,
  decodeConversations,
  loadConversations,
  saveConversations,
  conversationsStorageKey,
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
  graph = appendConversationMessage(graph, before.id, "Check this");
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
test("deep children preserve parents and messages are explicit and idempotent", () => {
  let graph = reconcileConversations([], [item]);
  for (let n = 0; n < 4; n++)
    graph = createConversation(graph, {
      id: `child${n}`,
      ownerId: "work",
      parentId: n ? `child${n - 1}` : "work",
      title: `Child ${n}`,
      handoff: "Focus",
    });
  const original = graph;
  graph = sendConversationMessage(graph, {
    id: "delivery1",
    sourceId: "child3",
    destinationId: "work",
    text: "Ready",
  });
  assert.equal(original.find((n) => n.id === "work").messages.length, 0);
  assert.equal(graph.find((n) => n.id === "child2").messages.length, 0);
  assert.equal(
    graph.find((n) => n.id === "work").messages[0].sourceId,
    "child3",
  );
  assert.deepEqual(
    sendConversationMessage(graph, {
      id: "delivery1",
      sourceId: "child3",
      destinationId: "work",
      text: "Ready",
    }),
    graph,
  );
  assert.equal(
    decodeConversations(encodeConversations(graph)).length,
    graph.length,
  );
  assert.throws(() =>
    createConversation(graph, {
      id: "bad",
      ownerId: "work",
      parentId: "missing",
      title: "Bad",
    }),
  );
});
test("new objects use selected parent without reparenting existing resources", () => {
  let graph = createConversation(reconcileConversations([], [item]), {
    id: "child",
    ownerId: "work",
    parentId: "work",
    title: "Child",
  });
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
test("storage refuses overwriting malformed data and preserves a backup", () => {
  const map = new Map([[conversationsStorageKey, "broken"]]);
  const storage = {
    getItem: (k) => map.get(k) ?? null,
    setItem: (k, v) => map.set(k, v),
  };
  assert.deepEqual(loadConversations(storage), []);
  assert.equal(map.get(conversationsStorageKey), "broken");
  assert.equal(
    saveConversations(storage, reconcileConversations([], [item])),
    false,
  );
  assert.equal(map.get(conversationsStorageKey + ":backup"), "broken");
  assert.equal(map.get(conversationsStorageKey), "broken");
  map.delete(conversationsStorageKey);
  assert.equal(
    saveConversations(storage, reconcileConversations([], [item])),
    true,
  );
  assert.equal(loadConversations(storage)[0].id, "work");
  assert.equal(
    saveConversations(
      {
        getItem() {
          throw Error("blocked");
        },
      },
      [],
    ),
    false,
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
  assert.throws(() =>
    appendConversationMessage(graph, "work", "x".repeat(20001)),
  );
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
  graph = createConversation(graph, {
    id: "child",
    ownerId: "work",
    parentId: "work",
    title: "Child",
  });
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
  graph = sendConversationMessage(graph, {
    id: "inbound",
    sourceId: "child",
    destinationId: "work",
    text: "Please review",
  });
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
  graph = createConversation(graph, {
    id: "child",
    ownerId: "work",
    parentId: "work",
    title: "Child",
  });
  graph = sendConversationMessage(graph, {
    id: "delivery",
    sourceId: "child",
    destinationId: "work",
    text: "Question",
  });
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
    decodeConversations(encodeConversations(graph)),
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
  graph = createConversation(graph, {
    id: "child",
    ownerId: "work",
    parentId: "work",
    title: "Child",
  });
  graph = sendConversationMessage(graph, {
    id: "delivery",
    sourceId: "child",
    destinationId: "work",
    text: "Question",
  });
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
  assert.deepEqual(decodeConversations(encodeConversations(graph))[0].messages, messages);
});
