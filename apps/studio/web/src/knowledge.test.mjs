import test from "node:test";
import assert from "node:assert/strict";
import { isKnowledgeHash, knowledgeHash, knowledgeRoute, moveIndex, readKnowledgeView, saveKnowledgeView, standingLabel, knowledgeListPaths, mergeKnowledgeResults } from "./knowledge.mjs";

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

test("the List/Cards choice round-trips and falls back to List", () => {
  const values = new Map();
  const storage = { getItem: (key) => values.get(key) ?? null, setItem: (key, value) => values.set(key, value) };
  assert.equal(readKnowledgeView(storage), "list");
  assert.equal(saveKnowledgeView(storage, "cards"), true);
  assert.equal(readKnowledgeView(storage), "cards");
  assert.equal(saveKnowledgeView(storage, "tree"), false);
  assert.equal(readKnowledgeView({ getItem: () => { throw new Error("blocked"); } }), "list");
});

test("arrow keys move by row in a list and by column in a grid, stopping at the edges", () => {
  assert.equal(moveIndex("ArrowDown", 0, 3), 1);
  assert.equal(moveIndex("ArrowUp", 0, 3), 0);
  assert.equal(moveIndex("ArrowRight", 0, 3), null);
  assert.equal(moveIndex("ArrowDown", 1, 7, 3), 4);
  assert.equal(moveIndex("ArrowDown", 5, 7, 3), 5);
  assert.equal(moveIndex("ArrowRight", 2, 7, 3), 3);
  assert.equal(moveIndex("End", 0, 7, 3), 6);
  assert.equal(moveIndex("Home", 4, 7, 3), 0);
  assert.equal(moveIndex("Enter", 0, 7, 3), null);
});
