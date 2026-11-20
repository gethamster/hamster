import test from "node:test";
import assert from "node:assert/strict";
import { MAX_MESSAGE_BYTES, budgetError, canSend, fitLongEdge, imagePlan, keptFiles, readyFiles } from "./attachments.mjs";
import { decodeConversations, reconcileConversations } from "./conversations.mjs";

const MB = 1024 * 1024;

test("large screenshots and photos are resized; small images and GIFs keep their bytes", () => {
  assert.equal(imagePlan({ type: "image/png", size: 3.4 * MB, width: 3024, height: 1964 }), "resize");
  assert.equal(imagePlan({ type: "image/jpeg", size: 200 * 1024, width: 4032, height: 3024 }), "resize");
  assert.equal(imagePlan({ type: "image/png", size: 200 * 1024, width: 800, height: 600 }), "keep");
  assert.equal(imagePlan({ type: "image/bmp", size: 200 * 1024, width: 800, height: 600 }), "resize");
  assert.equal(imagePlan({ type: "image/gif", size: 900 * 1024, width: 3000, height: 3000 }), "keep");
  assert.equal(imagePlan({ type: "image/gif", size: 2 * MB, width: 300, height: 300 }), "refuse");
  assert.deepEqual(fitLongEdge(3024, 1964), { width: 1568, height: 1018 });
  assert.deepEqual(fitLongEdge(800, 600), { width: 800, height: 600 });
});

test("a message's files share one budget, counted after resizing", () => {
  assert.equal(budgetError("a.pdf", 300 * 1024, 600 * 1024), null);
  assert.match(budgetError("a.pdf", 3.2 * MB, 0), /a\.pdf is 3\.2 MB; the limit is 1 MB per message/);
  assert.match(budgetError("b.pdf", 600 * 1024, 600 * 1024), /over the 1 MB limit/);
  assert.equal(budgetError("c.png", MAX_MESSAGE_BYTES, 0), null);
});

test("sending waits for uploads, is blocked by a failed file, and allows files alone", () => {
  const ready = { status: "ready" };
  assert.equal(canSend("Hello", []), true);
  assert.equal(canSend("  ", []), false);
  assert.equal(canSend("", [ready]), true);
  assert.equal(canSend("Hello", [ready, { status: "uploading" }]), false);
  assert.equal(canSend("Hello", [ready, { status: "error" }]), false);
});

test("thread messages keep their files, and only a message with files may be empty", () => {
  const files = [{ id: "f1", name: "shot.webp", mediaType: "image/webp", size: 1200 }];
  const item = {
    id: "work", title: "Calculator", brief: "Maths",
    records: { artifacts: [], prototypes: [], approvals: [], releases: [] }, jobs: { artifacts: [] },
    messages: [{ id: "m1", author: "Ada", text: "", attachments: files }, { id: "m2", author: "Ada", text: "Hi" }],
  };
  const graph = reconcileConversations([], [item]);
  const root = graph.find(node => node.id === "work");
  assert.deepEqual(root.messages[0].attachments, files);
  assert.equal(root.messages[1].attachments, undefined);
  const decoded = decodeConversations(JSON.stringify(graph));
  assert.deepEqual(decoded.find(node => node.id === "work").messages[0].attachments, files);
  const empty = structuredClone(graph);
  empty.find(node => node.id === "work").messages[0].attachments = [];
  assert.equal(decodeConversations(empty), null);
  const malformed = structuredClone(graph);
  malformed.find(node => node.id === "work").messages[0].attachments = [{ id: "f1" }];
  assert.equal(decodeConversations(malformed), null);
});

test("a draft keeps its finished uploads as server references, so they come back with its text", () => {
  const chips = [
    { key: "a", name: "notes.md", size: 5, mediaType: "text/markdown", status: "ready", id: "up-1", preview: "data:image/png;base64,AAAA" },
    { key: "b", name: "big.png", size: 900, mediaType: "image/png", status: "uploading" },
    { key: "c", name: "bad.exe", size: 9, mediaType: "application/x-msdownload", status: "error", error: "Not a supported file." },
  ];
  const kept = readyFiles(chips);
  assert.deepEqual(kept, [{ id: "up-1", name: "notes.md", mediaType: "text/markdown", size: 5 }], "an upload still going, a failed one and a preview are not kept");
  // Through session storage and back, as the conversation's view state is saved.
  assert.deepEqual(keptFiles(JSON.parse(JSON.stringify(kept))), kept);
});

test("kept files that are not well-formed references are ignored", () => {
  const file = { id: "up-1", name: "notes.md", mediaType: "text/markdown", size: 5 };
  assert.deepEqual(keptFiles(undefined), []);
  assert.deepEqual(keptFiles("up-1"), []);
  assert.deepEqual(keptFiles([file, { id: "up-2", name: "x" }]), []);
  assert.deepEqual(keptFiles([{ ...file, size: "5" }]), []);
  assert.deepEqual(keptFiles(Array.from({ length: 9 }, (_, index) => ({ ...file, id: `up-${index}` }))), []);
});
