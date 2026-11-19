import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { parseEvalCatalog } from "./eval-catalog.mjs";

const contracts = readFileSync(new URL("../../docs/invite-eval-contracts.md", import.meta.url), "utf8");
const results = readFileSync(new URL("../../evals/invite/results.md", import.meta.url), "utf8");
const flow = JSON.parse(readFileSync(new URL("./flows/13-invite.json", import.meta.url), "utf8"));
const catalog = parseEvalCatalog(contracts, results);
const scenarioIds = [
  "INV-01", "INV-02", "INV-03", "INV-04", "INV-05", "INV-13", "INV-16",
  "INV-19", "INV-23", "INV-24", "INV-29", "INV-30", "INV-33", "INV-34",
  "INV-35", "INV-36", "INV-37", "INV-38", "INV-39", "INV-40", "INV-41",
];
const mechanism = /\bprovider\b|\btarget\b|\brole conflict\b|\bpending row\b|\btoken\b|\binvite_teammate\b|\b(?:400|401|403|404|409|502)\b|other permitted role|selected role/i;
const connection = /\b(?:account|instance) connection\b/i;

test("invite evaluations keep their stable bot-only IDs and remain unrun", () => {
  assert.deepEqual(catalog.map(scenario => scenario.id), scenarioIds);
  for (const scenario of catalog) {
    assert.equal(scenario.status, "NOT RUN", scenario.id);
    assert.deepEqual(scenario.records, [], scenario.id);
    assert.ok(scenario.evidence.trim(), scenario.id);
    for (const field of ["title", "given", "when", "then"]) {
      assert.doesNotMatch(scenario[field], mechanism, scenario.id);
      if (field !== "given" || scenario.id !== "INV-01") {
        assert.doesNotMatch(scenario[field], connection, scenario.id);
      }
    }
    assert.equal(flow.steps.filter(step => step.evals?.includes(scenario.id)).length, 1, scenario.id);
  }
  const paired = catalog.find(scenario => scenario.id === "INV-41");
  assert.match(paired.then, /the organization that owns your instances and billing or the Tessera instance/);
  assert.match(paired.evidence, /no invitation, mail, membership or grant changes on either server/);
  assert.equal(flow.observed, undefined);
});

test("invite illustrations contain only real bot interactions in customer words", () => {
  assert.equal(flow.steps.length, catalog.length);
  for (const step of flow.steps) {
    assert.ok(step.cast, step.id);
    assert.ok(step.evals.every(id => scenarioIds.includes(id)), step.id);
    assert.ok(step.screens.length > 0, step.id);
    if (step.evals.some(id => Number(id.slice(4)) >= 34)) {
      assert.equal(step.who, "Lena", step.id);
      assert.equal(step.cast, "chatgpt", step.id);
      assert.equal(step.screens.length, 1, step.id);
      const conversation = step.screens[0].conversation;
      assert.equal(conversation.who, "Lena", step.id);
      assert.equal(conversation.bot, "ChatGPT", step.id);
      assert.equal(conversation.screens.length, 1, step.id);
      const expectedTurns = step.evals.includes("INV-39")
        ? ["person", "bot", "person", "bot"]
        : ["person", "bot"];
      assert.deepEqual(conversation.screens[0].chat.map(turn => turn.from), expectedTurns, step.id);
    }
    for (const screen of step.screens) {
      assert.ok(screen.conversation, step.id);
      const turns = screen.conversation.screens.flatMap(content => content.chat ?? []);
      assert.ok(turns.length >= 2, step.id);
      const personTurns = turns.filter(turn => turn.from === "person");
      assert.ok(personTurns.length > 0, step.id);
      assert.ok(personTurns.every(turn => turn.text.trim()), step.id);
      for (const turn of turns) {
        assert.ok(["person", "bot"].includes(turn.from), step.id);
        assert.doesNotMatch(turn.text, mechanism, step.id);
        assert.doesNotMatch(turn.text, connection, step.id);
        assert.doesNotMatch(turn.text, /I (?:pressed|clicked) Accept|the (?:account )?page (?:says|shows)|I cannot report/i, step.id);
      }
    }
  }
});

test("invitation result illustrations repeat the pinned account messages verbatim", () => {
  const sent = "Invitation sent to marcus@tessera.dev as a Member.";
  const expected = {
    "INV-02": "marcus@tessera.dev already has an invitation waiting; I did not send another.",
    "INV-03": sent,
    "INV-04": "marcus@tessera.dev is already on your team; they now have access to Tessera.",
    "INV-16": "The invitation for marcus@tessera.dev is now for Admin. I did not send another email.",
    "INV-19": `${sent} Invitation sent to priya@tessera.dev as an Admin.`,
    "INV-23": "jordan@tessera.dev is already on your team and has access to Tessera. marcus@tessera.dev already has an invitation waiting; I did not send another. nora@tessera.dev is already on your team; they now have access to Tessera. Invitation sent to priya@tessera.dev as a Member. sam@: Enter one complete email address, such as name@example.com, without spaces inside it or a display name.",
    "INV-24": "marcus@tessera.dev is already on your team and has access to Tessera.",
    "INV-33": sent,
    "INV-35": sent,
  };
  for (const [id, message] of Object.entries(expected)) {
    const step = flow.steps.find(step => step.evals.includes(id));
    const replies = step.screens.flatMap(screen => screen.conversation.screens)
      .flatMap(screen => screen.chat ?? []).filter(turn => turn.from === "bot").map(turn => turn.text);
    assert.equal(replies.join(" "), message, id);
  }
});
