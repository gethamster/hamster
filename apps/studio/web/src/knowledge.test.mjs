import test from "node:test";
import assert from "node:assert/strict";
import { isKnowledgeHash, knowledgeHash, knowledgeRoute, standingLabel, statusLabel, knowledgeListPath, knowledgeFilters, receiptSentence, plainExcerpt, normalizeDisplay, neighborDocument, listedDocuments, waitingOnNames, documentThreads, STANDING_GROUPS, LIST_STANDINGS } from "./knowledge.mjs";

test("waiting on names the viewer as you, first, and nobody as null", () => {
  const ana = { memberId: "ana", name: "Ana Ruiz" }, ben = { memberId: "ben", name: "Ben Okafor" }, cy = { memberId: "cy", name: "Cy Lee" };
  assert.equal(waitingOnNames([ana, ben], "ana"), "you and Ben Okafor");
  assert.equal(waitingOnNames([ben, ana, cy], "ana"), "you, Ben Okafor and Cy Lee");
  assert.equal(waitingOnNames([ben], "ana"), "Ben Okafor");
  assert.equal(waitingOnNames([], "ana"), null);
});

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

test("Share says what it asks", async () => {
  const { shareWords } = await import("./knowledge.mjs");
  assert.equal(shareWords("proposed", "Ana").done, "Asked Ana to review.");
  assert.equal(shareWords("accepted", "Ana").done, "Shared with Ana.");
});

test("a file's frontmatter gives its kind and standing", async () => {
  const { documentFacts } = await import("./knowledge.mjs");
  assert.deepEqual(documentFacts("---\ntype: decision\ntitle: 'A thread''s panel'\nsupabuild:\n  status: proposed\n---\nBody"), { type: "decision", standing: "proposed" });
  assert.deepEqual(documentFacts("---\ntype: note\n---\nBody"), { type: "note", standing: "reference" });
  assert.deepEqual(documentFacts("Body"), { type: null, standing: "reference" });
});

test("excerpts are one plain line", () => {
  assert.equal(plainExcerpt("Use **Archive** for [old docs](https://x.y) and `code`.\n\n> quoted"), "Use Archive for old docs and code. quoted");
  assert.equal(plainExcerpt("Set `NODE_ENV`, keep ~40 connections and drop ~~the _old_ file~~."), "Set NODE_ENV, keep ~40 connections and drop the old file.");
  assert.equal(plainExcerpt("Set APP__PORT and A___B, __never__ _x__y_."), "Set APP__PORT and A___B, never x__y.");
  assert.equal(plainExcerpt("Sort by `_id` in `__init__`, _never_ by `**kwargs`."), "Sort by _id in __init__, never by **kwargs.");
  assert.equal(plainExcerpt("\\` then **bold** and `_id` \uE00012\uE000"), "\\ then bold and _id \uE00012\uE000");
  assert.equal(plainExcerpt("`# notes` stay.\n\n> See [`_id`](https://x.y)"), "# notes stay. See _id");
  assert.equal(plainExcerpt(null), "");
});

test("display choices fall back to the defaults", () => {
  assert.deepEqual(normalizeDisplay(null), { sort: "updated", group: "None", excerpts: true });
  assert.deepEqual(normalizeDisplay({ sort: "title", group: "Type", excerpts: false }), { sort: "title", group: "Type", excerpts: false });
  assert.equal(normalizeDisplay({ sort: "bogus" }).sort, "updated");
  assert.equal(normalizeDisplay({ group: "Owner" }).group, "None");
  assert.equal(normalizeDisplay({ groupByType: true }).group, "Type", "an earlier saved on/off choice carries over");
});

test("j and k move through the rows and stop at the ends", () => {
  const ids = ["a", "b", "c"];
  assert.equal(neighborDocument(ids, null, 1), "a");
  assert.equal(neighborDocument(ids, null, -1), "c");
  assert.equal(neighborDocument(ids, "a", 1), "b");
  assert.equal(neighborDocument(ids, "c", 1), "c");
  assert.equal(neighborDocument(ids, "a", -1), "a");
  assert.equal(neighborDocument([], "a", 1), null);
});

test("rows group by type label in order", () => {
  const items = [{ id: 1, type: "note" }, { id: 2, type: "decision" }, { id: 3, type: "note" }];
  assert.deepEqual(listedDocuments(items, false), [{ label: null, items }]);
  assert.deepEqual(listedDocuments(items, true).map(g => [g.label, g.items.map(i => i.id)]), [["Decision", [2]], ["Note", [1, 3]]]);
});

test("the list path asks for the updated order only when chosen", () => {
  const filters = { query: "", standings: [], types: [], includeSystem: false };
  assert.ok(knowledgeListPath(project, filters, { offset: 0 }, "updated").includes("sort=updated"));
  assert.ok(!knowledgeListPath(project, filters).includes("sort="));
});

test("the Changes proposed panel says what changed, title first", async () => {
  const { pendingChangeLines, reasonItems } = await import("./knowledge.mjs");
  assert.deepEqual(pendingChangeLines({ linesAdded: 0, linesRemoved: 0, sections: ["title"], titleBefore: "Debounced (5 s quiet)", titleAfter: "Debounced (8 s quiet)" }),
    ["Title: “Debounced (5 s quiet)” → “Debounced (8 s quiet)”"]);
  assert.deepEqual(pendingChangeLines({ linesAdded: 3, linesRemoved: 1, sections: ["Payload", "Opt out"] }),
    ["Sections changed: Payload, Opt out", "3 lines added, 1 removed"]);
  assert.deepEqual(pendingChangeLines(null), []);
  assert.deepEqual(reasonItems("Amended: Every webhook batches.\n\nAmended: Live run.\n\nTitle: says 8 s."),
    ["Every webhook batches.", "Live run.\n\nTitle: says 8 s."]);
  assert.deepEqual(reasonItems("Title says 8 s."), ["Title says 8 s."]);
});

test("a document names the threads it came from, with how each contributed", () => {
  assert.deepEqual(documentThreads([
    { threadId: "t 1", title: "Openshell storage", role: "proposed" },
    { threadId: "t2", title: "", role: "revised" },
    { threadId: "t3", title: "Later", role: "brought" },
    { title: "no id" },
  ]), [
    { threadId: "t 1", title: "Openshell storage", href: "/#thread=t+1", note: null },
    { threadId: "t2", title: "Untitled thread", href: "/#thread=t2", note: "revised" },
    { threadId: "t3", title: "Later", href: "/#thread=t3", note: "brought in" },
  ]);
  assert.deepEqual(documentThreads(undefined), []);
});

test("knowledge list and document queries keep a 30s-60s stale window", async () => {
  const { KNOWLEDGE_LIST_STALE_TIME_MS, KNOWLEDGE_DOCUMENT_STALE_TIME_MS } = await import("./knowledge.mjs");
  assert.ok(KNOWLEDGE_LIST_STALE_TIME_MS >= 30_000 && KNOWLEDGE_LIST_STALE_TIME_MS <= 60_000);
  assert.ok(KNOWLEDGE_DOCUMENT_STALE_TIME_MS >= 30_000 && KNOWLEDGE_DOCUMENT_STALE_TIME_MS <= 60_000);
});
