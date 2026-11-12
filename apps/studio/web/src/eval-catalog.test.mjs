import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { parseEvalCatalog } from "./eval-catalog.mjs";

const contracts = readFileSync(new URL("../../docs/collaboration-eval-contracts.md", import.meta.url), "utf8");
const results = readFileSync(new URL("../../evals/collaboration/results.md", import.meta.url), "utf8");
const evidenceSections = JSON.parse(readFileSync(new URL("./collaboration-evidence.json", import.meta.url), "utf8"));

test("every BDD contract has its current recorded status and complete scenario", () => {
  const scenarios = parseEvalCatalog(contracts, results, evidenceSections);
  const ids = [...contracts.matchAll(/^### (COL-\d{2}) — /gm)].map(match => match[1]);
  assert.deepEqual(scenarios.map(item => item.id), ids);
  assert.equal(new Set(ids).size, ids.length);
  for (const scenario of scenarios) {
    for (const keyword of ["Given", "When", "Then"]) assert.ok(scenario.content.includes(`**${keyword}**`), `${scenario.id} ${keyword}`);
    for (const phase of ["given", "when", "then", "evidence"]) assert.ok(scenario[phase].length > 0, `${scenario.id} ${phase}`);
    assert.ok(scenario.note.length > 0, scenario.id);
    assert.ok(scenario.records.length > 0, `${scenario.id}: mapped verification records`);
    for (const record of scenario.records) {
      assert.ok(record.content.length > 0, `${scenario.id}: ${record.title}`);
      assert.ok(results.includes(record.content), `${scenario.id}: evidence is read verbatim from the ledger`);
    }
  }

});

test("historical evidence tables cannot replace the current checklist status", () => {
  const definition = "### COL-01 — Example\n\n**Given** a state.\n**When** an action happens.\n**Then** a result follows.";
  const ledger = "## Scenario checklist\n\n| COL-01 | PARTIAL | Current evidence |\n\n## Older run\n\n| COL-01 | FAIL | Superseded evidence |\n";
  assert.equal(parseEvalCatalog(definition, ledger)[0].status, "PARTIAL");
});

test("mechanical success awaiting semantic adjudication remains PENDING", () => {
  const definition = "### PERM-99 — Example\n\n**Given** a state.\n**When** an action happens.\n**Then** a result follows.";
  const ledger = "## Scenario checklist\n\n| PERM-99 | PENDING | Mechanical checks passed; semantic verdict pending |\n";
  const scenario = parseEvalCatalog(definition, ledger)[0];
  assert.equal(scenario.status, "PENDING");
  assert.equal(scenario.note, "Mechanical checks passed; semantic verdict pending");
});

test("permission contracts register seven role conversations with ledger-owned status and no fabricated evidence", () => {
  const definition = readFileSync(new URL("../../docs/permission-eval-contracts.md", import.meta.url), "utf8");
  const ledger = readFileSync(new URL("../../evals/permission/results.md", import.meta.url), "utf8");
  const scenarios = parseEvalCatalog(definition, ledger);
  const evidence = JSON.parse(readFileSync(new URL("../../evals/permission/evidence.json", import.meta.url), "utf8"));
  assert.deepEqual(scenarios.map(({ id, status }) => ({ id, status })),
    evidence.cases.map(({ id, status }) => ({ id, status })));
  assert.deepEqual(scenarios.map(scenario => scenario.id),
    Array.from({ length: 7 }, (_, index) => `PERM-${String(index + 1).padStart(2, "0")}`));
  for (const scenario of scenarios) {
    for (const field of ["given", "when", "then"]) {
      assert.ok(scenario[field].trim(), `${scenario.id}: ${field}`);
    }
    const status = ledger.match(new RegExp(`^\\| ${scenario.id} \\| (PASS|PARTIAL|PENDING|NOT RUN|FAIL|BLOCKED) \\|`, "m"))?.[1];
    assert.ok(status, `${scenario.id}: owning checklist row`);
    assert.equal(scenario.status, status, scenario.id);
    assert.equal(Object.hasOwn(scenario, "note"), false, scenario.id);
    assert.deepEqual(scenario.records, [], `${scenario.id}: records require explicit source mappings, not status inference`);
  }
});

test("every permission entry exposes its owning contract's shared rules", () => {
  const definition = readFileSync(new URL("../../docs/permission-eval-contracts.md", import.meta.url), "utf8");
  const sharedRules = definition.split("\n## Permission-item coverage inventory\n", 1)[0];
  assert.ok(sharedRules.length < definition.length, "shared rules end before coverage and scenario-specific requirements");
  for (const rule of ["## Setup, grading and evidence", "### Setup and grading", "### Evidence required"]) {
    assert.ok(sharedRules.includes(rule), rule);
  }
});

test("all five eval families have unique registered IDs", () => {
  const families = ["collaboration", "invite", "learning", "team", "permission"];
  const scenarios = families.flatMap(family => parseEvalCatalog(
    readFileSync(new URL(`../../docs/${family}-eval-contracts.md`, import.meta.url), "utf8"),
    readFileSync(new URL(`../../evals/${family}/results.md`, import.meta.url), "utf8")));
  assert.equal(scenarios.length, 75);
  assert.equal(new Set(scenarios.map(scenario => scenario.id)).size, scenarios.length);
});
