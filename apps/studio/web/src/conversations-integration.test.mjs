import test from "node:test";
import assert from "node:assert/strict";
import {
  reconcileConversations,
  conversationForRecord,
  decodeConversations,
} from "./conversations.mjs";
const opening = [
  { author: "You", text: "Calculator" },
  { author: "Discovery · demo", text: "Who is this for, and what would make the first version useful?" },
  { author: "System · demo", text: "Prototype ready. Try it, leave feedback, or review the release." },
];
const revisions = (count) => Array.from({ length: count }, (_, index) => index + 1);
// A thread at `revision`, with an implementation, test evidence and a prototype for each revision.
const calculator = (revision = 1, messages = []) => ({
  id: "calculator",
  title: "Calculator",
  brief: "Calculator",
  revision,
  messages: [...opening, ...messages],
  records: {
    artifacts: revisions(revision).flatMap((r) => [
      { id: `calculator:implementation:${r}`, kind: "implementation", title: `Implementation · v${r}`, revision: r },
      { id: `calculator:evidence:${r}`, kind: "evidence", title: `Test evidence · v${r}`, revision: r },
    ]),
    prototypes: revisions(revision).map((r) => ({ id: `calculator:prototype:${r}`, revision: r, brief: "Calculator" })),
  },
});

test("a custom artifact created inside nested resource discussion retains that parent", () => {
  let owner = calculator();
  let graph = reconcileConversations([], [owner]);
  const resource = conversationForRecord(
    graph,
    owner.id,
    "prototype",
    owner.records.prototypes[0].id,
  );
  graph = [...graph, { object: null, messages: [], recordIds: [], handoff: "",
    id: "accessibility",
    ownerId: owner.id,
    parentId: resource.id,
    title: "Accessibility",
    handoff: "Check keyboard use",
  }];
  owner = {...owner,records:{...owner.records,artifacts:[...owner.records.artifacts,{id:"fixture-artifact",kind:"checklist",title:"Keyboard checklist",status:"pending",reviews:[]}]}};
  graph = reconcileConversations(graph, [owner], "accessibility");
  const custom = conversationForRecord(
    graph,
    owner.id,
    "artifact",
    "fixture-artifact",
  );
  assert.equal(custom.parentId, "accessibility");
  assert.equal(
    graph.find((node) => node.id === "accessibility").parentId,
    resource.id,
  );
  assert.deepEqual(decodeConversations(JSON.stringify(graph)), graph);
});

test("a revision keeps contextual conversation and artifact history", () => {
  let owner = calculator();
  let graph = reconcileConversations([], [owner]);
  const original = conversationForRecord(
    graph,
    owner.id,
    "prototype",
    owner.records.prototypes[0].id,
  );
  graph = graph.map(node => node.id === original.id ? {...node, messages: [{author: "You", text: "Keep the keypad readable"}]} : node);
  const oldEvidence = owner.records.artifacts.find(
    (record) => record.kind === "evidence",
  );
  owner = calculator(2, [{ author: "You", text: "Make the numbers bigger" }]);
  graph = reconcileConversations(graph, [owner]);
  const newest = conversationForRecord(
    graph,
    owner.id,
    "prototype",
    owner.records.prototypes.at(-1).id,
  );
  assert.equal(newest.id, original.id);
  assert.equal(newest.messages[0].text, "Keep the keypad readable");
  const evidence = owner.records.artifacts
    .filter((record) => record.kind === "evidence")
    .at(-1);
  assert.notEqual(evidence.id, oldEvidence.id);
  assert.equal(
    conversationForRecord(graph, owner.id, "artifact", oldEvidence.id).id,
    conversationForRecord(graph, owner.id, "artifact", evidence.id).id,
  );
  assert.equal(newest.object.recordId, owner.records.prototypes.at(-1).id);
});

test("addressed message leaves the thread untouched and reply appends chronologically", () => {
  const review = { author: "System · demo", text: "Revision 1 is ready for release review." };
  let owner = calculator(1, [review]);
  let graph = reconcileConversations([], [owner]);
  const release = graph.find((node) => node.object?.kind === "release");
  const snapshot = JSON.stringify(owner);
  graph = graph.map(node => [release.id, owner.id].includes(node.id) ? {...node, messages: [...node.messages, {deliveryId: "request-review", sourceId: release.id, destinationId: owner.id, author: "You", text: "Confirm this release"}]} : node);
  graph = reconcileConversations(graph, [owner]);
  assert.equal(JSON.stringify(owner), snapshot);
  owner = calculator(2, [review, { author: "You", text: "Please revise the labels first" }]);
  graph = reconcileConversations(graph, [owner]);
  const messages = graph.find((node) => node.id === owner.id).messages;
  const incoming = messages.findIndex(
    (message) => message.deliveryId === "request-review",
  );
  assert.equal(messages[incoming + 1].text, "Please revise the labels first");
  assert.deepEqual(
    reconcileConversations(decodeConversations(JSON.stringify(graph)), [
      owner,
    ]),
    graph,
  );
});
