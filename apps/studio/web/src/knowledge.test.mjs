import test from "node:test";
import assert from "node:assert/strict";
import { isKnowledgeHash, knowledgeHash, knowledgeRoute, standingLabel } from "./knowledge.mjs";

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
