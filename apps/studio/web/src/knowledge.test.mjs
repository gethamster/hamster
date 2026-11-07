import test from "node:test";
import assert from "node:assert/strict";
import { isKnowledgeHash, knowledgeHash, knowledgeRoute, standingLabel, knowledgeListPaths, mergeKnowledgeResults, receiptSentence, STANDING_GROUPS } from "./knowledge.mjs";

const project = "0e6a1c9e-5b8f-4c62-9d55-3a0c0c6f2a11";
const doc = "7b1d2f3e-1111-4222-8333-944455566677";

test("routes round-trip and reject non-UUID identifiers", () => {
  const hash = knowledgeHash({ project, doc });
  assert.ok(isKnowledgeHash(`#${hash}`));
  assert.deepEqual(knowledgeRoute(`#${hash}`), { project, doc, revision: null });
  assert.deepEqual(knowledgeRoute("#knowledge&project=../x&doc=1"), { project: null, doc: null, revision: null });
  assert.equal(isKnowledgeHash("#thread=abc"), false);
});

test("standing labels distinguish guidance from proposals and history", () => {
  assert.equal(standingLabel("accepted"), "Accepted guidance");
  assert.equal(standingLabel("proposed"), "Proposal");
  assert.equal(standingLabel("historical"), "Historical");
  assert.equal(standingLabel("other"), "Reference");
});
test("multiple knowledge statuses query the selected union and merge ranked results", () => {
  const paths=knowledgeListPaths(project,"two words",["accepted","reference","accepted"]);
  assert.equal(paths.length,2);
  assert.ok(paths[0].endsWith("search?q=two+words&standing=accepted"));
  assert.ok(paths[1].endsWith("search?q=two+words&standing=reference"));
  assert.deepEqual(knowledgeListPaths(project,"",[]),[`/api/v1/projects/${project}/knowledge/documents`]);
  const results=mergeKnowledgeResults([{results:[{id:"a",score:1}]},{results:[{id:"b",score:3},{id:"a",score:1}]}],true);
  assert.deepEqual(results.map(item=>item.id),["b","a"]);
});

test("a receipt reads in Studio's Activity words, with the card channel named", () => {
  assert.equal(receiptSentence({ action: "accept", channel: "studio" }), "Accepted this version as project guidance");
  assert.equal(receiptSentence({ action: "retire", channel: "system" }), "Stopped using this version as project guidance");
  assert.equal(receiptSentence({ action: "reject", channel: "mcp-app" }), "Rejected this proposal from a card in chat");
});

test("the standings' group labels are the Knowledge list's", () => {
  assert.deepEqual(STANDING_GROUPS, [["accepted", "Accepted guidance"], ["proposed", "Proposals"], ["historical", "Historical"], ["reference", "Reference"]]);
});
