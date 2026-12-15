import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { cardModel } from "./mcp-apps-cards.mjs";
import { shapedResult } from "./mcp-apps-fixtures.mjs";
import { cardStatus, cardThread, cardTimeline } from "./thread-card-timeline.mjs";

const ORIGIN = "https://studio.example";
const fixture = name => shapedResult(readFileSync(new URL(`./mcp-apps/fixtures/${name}.shaped.json`, import.meta.url), "utf8"),
  { origin: ORIGIN, project: "p-1", walkthrough: [] });
const card = name => cardModel("thread", fixture(name));
const told = timeline => timeline.events.map(({ event, index }) => [index, event.kind, event.kind === "question" ? event.question : event.text]);

test("the full page tells the read's conversation as Studio's timeline: people's words in time, the lines around them", () => {
  const thread = card("thread-conversation");
  const timeline = cardTimeline(thread.read, thread.media.images);
  assert.deepEqual(timeline.messages.map(message => [message.author, message.at]), [
    ["Priya Raman", "2026-12-02T09:05:00Z"],
    ["Theo Lindqvist", "2026-12-02T09:24:00Z"],
    ["Marco Bellini", "2026-12-02T10:05:00Z"],
    ["Ana Sousa", "2026-12-02T10:45:00Z"],
  ]);
  assert.equal(timeline.earlier, false);
  assert.deepEqual(told(timeline), [
    [0, "origin", "Started from Priya Raman's conversation with Chief"],
    [1, "person", "Theo Lindqvist joined from a local session on acme/tessera-app theo/green-get-started"],
    [3, "change", "Theo Lindqvist"],
    [4, "question", "Should the pricing banner keep the pale blue behind the green button, or switch to white?"],
  ]);
  const [origin] = timeline.events.map(placed => placed.event);
  assert.equal(origin.kind === "origin" && origin.conversationId, null, "nothing opens a conversation with Chief from the card");
  const question = timeline.events.at(-1).event;
  assert.equal(question.kind === "question" && question.waitingFor, "Priya Raman");
  assert.deepEqual(timeline.media.map(placed => [placed.index, placed.card.by, placed.card.rows.flat().map(tile => tile.src.slice(0, 22))]),
    [[2, "Priya Raman", ["data:image/jpeg;base64"]]]);
});

test("the full page unfolds the server's folded runs, so Studio's timeline folds them itself", () => {
  const added = (n, name) => ({ entryId: `a${n}`, kind: "participant_added", at: `2026-12-02T09:0${n}:00Z`, summary: `${name} was added`, by: { memberId: "m", name: "Priya Raman" }, level: "system" });
  const read = {
    threadId: "t", title: "A thread",
    conversation: [{ kind: "folded", level: "system", at: "2026-12-02T09:01:00Z", summary: "4 people added", entries: [1, 2, 3, 4].map(n => added(n, `Person ${n}`)) }],
  };
  assert.equal(cardThread(read).conversation.length, 4);
  assert.deepEqual(told(cardTimeline(read, [])).map(([, , text]) => text), ["Person 1 was added", "Person 2 was added", "Person 3 was added", "Person 4 was added"]);
});

test("a read holding only the newest entries says older ones exist; a just-started thread tells where it started", () => {
  assert.equal(cardTimeline({ threadId: "t", earlier: "2026-12-02T09:00:00Z", conversation: [] }, []).earlier, true);
  const thin = card("thread-working");
  const timeline = cardTimeline(thin.read, thin.media.images);
  assert.deepEqual([timeline.earlier, timeline.messages.length, timeline.media.length], [false, 0, 0]);
  assert.deepEqual(timeline.events.map(({ event }) => event.text), ["Started from Lena Okafor's conversation with Chief", "Delivery sandbox started"]);
});

test("media the card has no inline copy of, and live views, stay out of the page", () => {
  const read = {
    threadId: "t",
    media: [
      { id: "i-1", kind: "image", caption: "Kept", at: "2026-12-02T09:00:00Z", by: "Priya Raman", source: "upload" },
      { id: "i-2", kind: "image", caption: "No copy", at: "2026-12-02T09:00:30Z", by: "Priya Raman", source: "upload" },
      { id: "h-1", kind: "html", caption: "A chart", at: "2026-12-02T09:01:00Z", by: "Priya Raman", source: "upload" },
    ],
  };
  const inline = [{ id: "i-1", src: "data:image/png;base64,AAAA", video: "" }, { id: "h-1", src: "data:image/png;base64,BBBB", video: "" }];
  const { media } = cardTimeline(read, inline);
  assert.deepEqual(media.map(placed => [placed.card.count, placed.card.rows.flat().map(tile => [tile.key, tile.src])]), [[1, [["i-1", "data:image/png;base64,AAAA"]]]]);
});

test("the full page keeps the status Studio shows above its composer, and none once the work is done", () => {
  const working = cardStatus(card("thread-working").read);
  assert.deepEqual(working, { animate: true, label: "Running the cutover checklist · Rollback command written and tested against the 25% step." });
  assert.equal(cardStatus(card("thread-conversation").read).label.startsWith("Waiting for an answer · "), true);
  assert.deepEqual(cardStatus(card("thread-delivered").read), { animate: false, label: "" });
  assert.deepEqual(cardStatus({ threadId: "t" }), { animate: false, label: "" });
});
