import test from "node:test";
import assert from "node:assert/strict";
import { capitalize, isKnowledgeHash, knowledgeHash, knowledgeRoute, standingLabel, knowledgeListPaths, mergeKnowledgeResults, receiptChannel, receiptSentence, receiptVerb, RELATION_ORDER, relationLabel } from "./knowledge.mjs";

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

test("a receipt reads in the pill's verbs and the shared channel phrase, in Studio and on the card alike", () => {
  assert.deepEqual(["accept", "reject", "retire", "other"].map(receiptVerb), ["accepted", "rejected", "retired", "decided"]);
  assert.deepEqual(["studio", "mcp-app", "system", null].map(receiptChannel), ["in Studio", "from a card in chat", "", ""]);
  assert.equal(receiptSentence({ action: "accept", channel: "studio" }), "Accepted this version in Studio");
  assert.equal(receiptSentence({ action: "reject", channel: "mcp-app" }), "Rejected this version from a card in chat");
  assert.equal(receiptSentence({ action: "retire", channel: "system" }), "Retired this version");
});

test("a relation reads from the document's side: its own link, or another document's link back to it", () => {
  assert.deepEqual(RELATION_ORDER, ["supersedes", "constrained_by", "depends_on", "references"]);
  assert.deepEqual(RELATION_ORDER.map(rel => [relationLabel(rel, "outgoing"), relationLabel(rel, "backlink")]), [
    ["Replaces", "Replaced by"], ["Constrained by", "Constrains"], ["Depends on", "Needed by"], ["References", "Referenced by"],
  ]);
  assert.equal(relationLabel("has", "outgoing"), "");
  assert.equal(capitalize("accepted"), "Accepted");
  assert.equal(capitalize(""), "");
});
