import test from "node:test";
import assert from "node:assert/strict";
import { isKnowledgeHash, knowledgeHash, knowledgeRoute, standingLabel, statusLabel, knowledgeListPath, knowledgeFilters, receiptSentence, STANDING_GROUPS, LIST_STANDINGS } from "./knowledge.mjs";

const project = "0e6a1c9e-5b8f-4c62-9d55-3a0c0c6f2a11";
const doc = "7b1d2f3e-1111-4222-8333-944455566677";

test("routes round-trip and reject non-UUID identifiers", () => {
  const hash = knowledgeHash({ project, doc });
  assert.ok(isKnowledgeHash(`#${hash}`));
  assert.deepEqual(knowledgeRoute(`#${hash}`), { project, doc, version: null, pinned: false });
  assert.deepEqual(knowledgeRoute("#knowledge&project=../x&doc=1"), { project: null, doc: null, version: null, pinned: false });
  assert.equal(isKnowledgeHash("#thread=abc"), false);
});

test("a pinned revision opens the current version; only a version link names one", () => {
  // The decision.requested link Edwin opened on 24 Nov 2026.
  const old = "#knowledge&project=6347876f-a50f-4660-8610-786d3694b582&doc=cbf9e11e-1f1f-405e-9d7e-15d8221d7caf&revision=5da60d5a-ab5a-4d4e-80a8-b80caa2d9cc2";
  assert.deepEqual(knowledgeRoute(old), { project: "6347876f-a50f-4660-8610-786d3694b582", doc: "cbf9e11e-1f1f-405e-9d7e-15d8221d7caf", version: null, pinned: true });
  const version = knowledgeHash({ project, doc, version: doc });
  assert.equal(new URLSearchParams(version).has("revision"), false);
  assert.deepEqual(knowledgeRoute(`#${version}`), { project, doc, version: doc, pinned: false });
});

test("standing labels distinguish guidance from proposals and history", () => {
  assert.equal(standingLabel("accepted"), "Accepted");
  assert.equal(standingLabel("proposed"), "Proposed");
  assert.equal(standingLabel("historical"), "No longer in force");
  assert.equal(standingLabel("historical", "retired"), "Archived");
  assert.equal(standingLabel("historical", "superseded"), "Superseded");
  assert.equal(standingLabel("historical", "accepted"), "No longer in force");
  assert.equal(statusLabel("retired"), "Archived");
  assert.equal(statusLabel("proposed"), "Proposed");
  assert.equal(standingLabel("other"), "Reference");
});
test("filters round-trip in document links and page requests pin their revision", () => {
  const filters = { query: "two words", standings: ["reference", "accepted"], types: ["decision"], includeSystem: true };
  const parsed = knowledgeFilters(knowledgeHash({ project, doc, filters }));
  assert.deepEqual(parsed, { ...filters, standings: ["accepted", "reference"] });
  const path = knowledgeListPath(project, filters, { offset: 50, revision: doc });
  const url = new URL(path, "http://localhost");
  assert.equal(url.searchParams.get("standing"), "accepted,reference");
  assert.equal(url.searchParams.get("includeSystem"), "true");
  assert.equal(url.searchParams.get("revision"), doc);
  assert.equal(url.searchParams.get("offset"), "50");
  assert.equal(knowledgeFilters("#knowledge").includeSystem, false);
});

test("a receipt reads in Studio's Activity words, with the card channel named", () => {
  assert.equal(receiptSentence({ action: "accept", channel: "studio" }), "Accepted this version");
  assert.equal(receiptSentence({ action: "retire", channel: "system" }), "Archived this version");
  assert.equal(receiptSentence({ action: "reject", channel: "mcp-app" }), "Rejected this version from a card in chat");
});

test("the standings' group labels are the Knowledge list's", () => {
  assert.deepEqual(STANDING_GROUPS, [["accepted", "Accepted"], ["proposed", "Proposed"], ["historical", "No longer in force"], ["reference", "Reference"]]);
});

test("the Knowledge list offers no historical status, and an old link cannot ask for one", () => {
  assert.deepEqual(LIST_STANDINGS.map(([standing]) => standing), ["accepted", "proposed", "reference"]);
  assert.deepEqual(knowledgeFilters("#knowledge&standing=historical").standings, []);
  assert.deepEqual(knowledgeFilters("#knowledge&standing=historical,accepted").standings, ["accepted"]);
});

test("a document reads as one kind and standing badge, and Share says what it asks", async () => {
  const { kindAndStanding, shareWords } = await import("./knowledge.mjs");
  assert.equal(kindAndStanding("decision", "proposed"), "Decision · Proposed");
  assert.equal(kindAndStanding(null, "reference"), "Document · Reference");
  assert.equal(shareWords("proposed", "Ana").done, "Asked Ana to review.");
  assert.equal(shareWords("accepted", "Ana").done, "Shared with Ana.");
});

test("a file's frontmatter gives its kind and standing", async () => {
  const { documentFacts } = await import("./knowledge.mjs");
  assert.deepEqual(documentFacts("---\ntype: decision\ntitle: 'A thread''s panel'\nsupabuild:\n  status: proposed\n---\nBody"), { type: "decision", standing: "proposed" });
  assert.deepEqual(documentFacts("---\ntype: note\n---\nBody"), { type: "note", standing: "reference" });
  assert.deepEqual(documentFacts("Body"), { type: null, standing: "reference" });
});
