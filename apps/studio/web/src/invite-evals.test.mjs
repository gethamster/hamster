import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { parseEvalCatalog } from "./eval-catalog.mjs";

const contracts = readFileSync(new URL("../../docs/invite-eval-contracts.md", import.meta.url), "utf8");
const results = readFileSync(new URL("../../evals/invite/results.md", import.meta.url), "utf8");
const flow = JSON.parse(readFileSync(new URL("./flows/13-invite.json", import.meta.url), "utf8"));
const catalog = parseEvalCatalog(contracts, results);
const botIds = [1, 2, 3, 4, 5, 12, 13, 16, 19, 20, 23, 24, 29, 30]
  .map(number => `INV-${String(number).padStart(2, "0")}`);
const mechanism = /\bprovider\b|\btarget\b|\brole conflict\b|\bpending row\b|\btoken\b|\binvite_teammate\b|\b(?:400|401|403|404|409|502)\b|other permitted role|selected role/i;
const connection = /\b(?:account|instance) connection\b/i;

test("invite evaluations keep their stable bot-only IDs and remain unrun", () => {
  assert.deepEqual(catalog.map(scenario => scenario.id), botIds);
  for (const scenario of catalog) {
    assert.equal(scenario.status, "NOT RUN", scenario.id);
    assert.deepEqual(scenario.records, [], scenario.id);
    assert.ok(scenario.evidence.trim(), scenario.id);
    for (const field of ["title", "given", "when", "then"]) {
      assert.doesNotMatch(scenario[field], mechanism, scenario.id);
      if (field !== "given" || !["INV-01", "INV-12"].includes(scenario.id)) {
        assert.doesNotMatch(scenario[field], connection, scenario.id);
      }
    }
    assert.equal(flow.steps.filter(step => step.evals?.includes(scenario.id)).length, 1, scenario.id);
  }
  assert.equal(flow.observed, undefined);
});

test("invite illustrations contain only real bot interactions in customer words", () => {
  assert.equal(flow.steps.length, catalog.length);
  for (const step of flow.steps) {
    assert.ok(step.cast, step.id);
    assert.ok(step.evals.every(id => botIds.includes(id)), step.id);
    assert.ok(step.screens.length > 0, step.id);
    for (const screen of step.screens) {
      assert.ok(screen.conversation, step.id);
      const turns = screen.conversation.screens.flatMap(content => content.chat ?? []);
      assert.ok(turns.length >= 2, step.id);
      for (const turn of turns) {
        assert.doesNotMatch(turn.text, mechanism, step.id);
        assert.doesNotMatch(turn.text, connection, step.id);
        assert.doesNotMatch(turn.text, /I (?:pressed|clicked) Accept|the (?:account )?page (?:says|shows)|I cannot report/i, step.id);
      }
    }
  }
});
