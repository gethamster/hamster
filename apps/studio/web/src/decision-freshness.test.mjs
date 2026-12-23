import test from "node:test";
import assert from "node:assert/strict";
import { awaitsDecision, changeNotice, decidedElsewhere, settledLine } from "./decision-freshness.mjs";
import { dateAndTime } from "./reader-dates.mjs";

const max = "69af003d-30a3-4454-b630-4ef581bcc05e";
const edwin = "b36e6888-6843-43b4-a83d-2ce0755ca8cc";
const doc = "7ae44a52-0000-4000-8000-000000000001";

function view({ standing = "proposed", status = standing, body = "Set up updates.", receipts = [], history = [], pending } = {}) {
  return {
    revision: "r", head: "r", canDecide: true,
    document: { id: doc, path: "decisions/updates.md", revision: "r", title: "Updates onboarding", standing, status, content: `---\ntype: decision\n---\n${body}` },
    links: { outgoing: [], backlinks: [], unresolved: [] }, history, receipts, pending,
  };
}
const accepted = (actorId, actor) => ({ id: "a", action: "accept", reviewedRevision: "r", revision: "r2", rationale: "", actor, actorId, at: "2026-11-25T20:24:00Z", superseded: [], channel: "studio" });

test("a proposal, or accepted text with pending changes, waits for a decision", () => {
  assert.equal(awaitsDecision(view()), true);
  assert.equal(awaitsDecision(view({ standing: "accepted" })), false);
  assert.equal(awaitsDecision(view({ standing: "accepted", pending: { id: "p", revision: "r", content: "x" } })), true);
});

test("a decided document names who decided it and when, never asks again", () => {
  const line = settledLine(view({ standing: "accepted", receipts: [accepted(edwin, "Edwin Chow")] }), max);
  assert.equal(line, `Edwin Chow accepted this on ${dateAndTime("2026-11-25T20:24:00Z")}.`);
  assert.match(settledLine(view({ standing: "accepted", receipts: [accepted(max, "Max Tuzzolino")] }), max), /^You accepted this/);
  assert.equal(settledLine(view({ receipts: [accepted(edwin, "Edwin Chow")] }), max), null, "a proposal is not settled");
  const rejected = { ...accepted(edwin, "Edwin Chow"), action: "reject" };
  assert.match(settledLine(view({ standing: "historical", status: "rejected", receipts: [rejected] }), max), /^Edwin Chow rejected this/);
  // Replaced by another document: that receipt is about the replacement, so the badge stays.
  const replaced = { ...accepted(edwin, "Edwin Chow"), superseded: [doc] };
  assert.equal(settledLine(view({ standing: "historical", status: "superseded", receipts: [replaced] }), max), null);
});

test("a change by someone else to a waiting proposal says who made it", () => {
  const before = view();
  const after = view({ body: "Set up updates first.", history: [{ revision: "r2", path: "p", actor: "Edwin Chow", actorId: edwin, at: "2026-11-25T20:23:00Z" }] });
  assert.equal(changeNotice(before, after, max), "Edwin Chow updated this. Showing the latest.");
  assert.equal(changeNotice(before, after, edwin), null, "your own edit needs no notice");
  assert.equal(changeNotice(before, view(), max), null, "nothing changed");
  assert.equal(changeNotice(before, view({ standing: "accepted" }), max), null, "decided: the settled line says it");
});

test("a proposal decided by someone else while open is settled for the viewer", () => {
  const now = view({ standing: "accepted", receipts: [accepted(edwin, "Edwin Chow")] });
  assert.equal(decidedElsewhere(view(), now, max), true);
  assert.equal(decidedElsewhere(view(), view({ standing: "accepted", receipts: [accepted(max, "Max")] }), max), false);
  assert.equal(decidedElsewhere(now, now, max), false, "opened already decided: its own controls stay");
});
