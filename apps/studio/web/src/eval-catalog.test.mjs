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
