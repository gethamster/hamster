import test from "node:test";
import assert from "node:assert/strict";
import { createThread, transition } from "./workflow.mjs";
import { jobsFor } from "./jobs.mjs";
import {
  reconcileConversations,
  conversationForRecord,
  decodeConversations,
} from "./conversations.mjs";
const prototype = () =>
  transition(
    transition(createThread("Calculator", "calculator"), "build", "owner"),
    "complete",
    "owner",
  );

test("real custom artifact created inside nested resource discussion retains that parent", () => {
  let owner = prototype();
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
  owner = {...owner,jobs:{...jobsFor(owner),artifacts:[{id:"fixture-artifact",title:"Keyboard checklist",body:"Check Enter and Escape",approverId:"owner",status:"pending",at:"2026-10-01T16:00:00.000Z"}]}};
  graph = reconcileConversations(graph, [owner], "accessibility");
  const custom = conversationForRecord(
    graph,
    owner.id,
    "artifact",
    jobsFor(owner).artifacts[0].id,
  );
  assert.equal(custom.parentId, "accessibility");
  assert.equal(
    graph.find((node) => node.id === "accessibility").parentId,
    resource.id,
  );
  assert.deepEqual(decodeConversations(JSON.stringify(graph)), graph);
});

test("real revision transitions preserve contextual conversation and artifact history", () => {
  let owner = prototype();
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
  owner = transition(owner, "message", "owner", "Make the numbers bigger");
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
  assert.equal(
    conversationForRecord(graph, owner.id, "artifact", oldEvidence.id).id,
    conversationForRecord(graph, owner.id, "artifact", evidence.id).id,
  );
  assert.equal(newest.object.recordId, owner.records.prototypes.at(-1).id);
});

test("addressed message leaves real approvals untouched and reply appends chronologically", () => {
  let owner = transition(prototype(), "review", "owner");
  let graph = reconcileConversations([], [owner]);
  const release = graph.find((node) => node.object?.kind === "release");
  const snapshot = JSON.stringify(owner);
  graph = graph.map(node => [release.id, owner.id].includes(node.id) ? {...node, messages: [...node.messages, {deliveryId: "request-review", sourceId: release.id, destinationId: owner.id, author: "You", text: "Confirm this release"}]} : node);
  assert.equal(JSON.stringify(owner), snapshot);
  assert.equal(owner.approvedRevision, 1);
  assert.equal(owner.records.approvals[0].status, "pending");
  owner = transition(
    owner,
    "message",
    "owner",
    "Please revise the labels first",
  );
  graph = reconcileConversations(graph, [owner]);
  const messages = graph.find((node) => node.id === owner.id).messages;
  const incoming = messages.findIndex(
    (message) => message.deliveryId === "request-review",
  );
  assert.equal(messages[incoming + 1].text, "Please revise the labels first");
  assert.equal(owner.revision, 2);
  assert.equal(owner.approvedRevision, null);
  assert.deepEqual(
    reconcileConversations(decodeConversations(JSON.stringify(graph)), [
      owner,
    ]),
    graph,
  );
});
