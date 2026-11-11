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

test("permission contracts register four unrun role conversations without fabricated evidence", () => {
  const definition = readFileSync(new URL("../../docs/permission-eval-contracts.md", import.meta.url), "utf8");
  const ledger = readFileSync(new URL("../../evals/permission/results.md", import.meta.url), "utf8");
  const scenarios = parseEvalCatalog(definition, ledger);
  assert.deepEqual(scenarios.map(scenario => scenario.id),
    Array.from({ length: 4 }, (_, index) => `PERM-${String(index + 1).padStart(2, "0")}`));
  const roles = ["Organization administrator", "Executor", "ACCOUNT Admin", "ACCOUNT Auditor"];
  for (const [index, scenario] of scenarios.entries()) {
    assert.ok(scenario.title.includes(roles[index]), scenario.id);
    for (const field of ["given", "when", "then", "note"]) {
      assert.ok(scenario[field].trim(), `${scenario.id}: ${field}`);
    }
    assert.equal(scenario.status, "NOT RUN", scenario.id);
    assert.deepEqual(scenario.records, [], scenario.id);
  }
  assert.match(ledger, /No model-backed runs have been performed/);
  assert.match(ledger, /cost money/);
  assert.match(ledger, /live stack/);
});

test("every permission entry exposes its owning contract's shared rules", () => {
  const definition = readFileSync(new URL("../../docs/permission-eval-contracts.md", import.meta.url), "utf8");
  const sharedRules = definition.split("\n## Contracts\n", 1)[0];
  assert.ok(sharedRules.length < definition.length, "shared rules end before the scenario contracts");
  for (const rule of ["## Setup, grading and evidence", "literal oracle", "same identity/scope",
    "| Studio role |", "| ACCOUNT role |", "postgres_builtin_role_definitions",
    "policy::tests::all_account_role_actions_match_the_approved_matrix", "postgres_admitted_teammates_use_real_day_one_handlers"]) {
    assert.ok(sharedRules.includes(rule), rule);
  }
  const artboard = readFileSync(new URL("./EvalArtboard.tsx", import.meta.url), "utf8");
  assert.ok(artboard.includes('const permissionSharedRules = permissionContracts.split("\\n## Contracts\\n", 1)[0]'));
  assert.match(artboard, /scenario\.id\.startsWith\("PERM-"\) && <details[^>]*>\s*<summary>Required shared permission rules<\/summary>\s*<MarkdownView content=\{permissionSharedRules\} frontmatter=\{false\} compact \/>/);
});

test("all five eval families have unique registered IDs", () => {
  const families = ["collaboration", "invite", "learning", "team", "permission"];
  const scenarios = families.flatMap(family => parseEvalCatalog(
    readFileSync(new URL(`../../docs/${family}-eval-contracts.md`, import.meta.url), "utf8"),
    readFileSync(new URL(`../../evals/${family}/results.md`, import.meta.url), "utf8")));
  assert.equal(scenarios.length, 72);
  assert.equal(new Set(scenarios.map(scenario => scenario.id)).size, scenarios.length);
  const registration = readFileSync(new URL("./EvalArtboard.tsx", import.meta.url), "utf8");
  assert.ok(registration.includes('import permissionContracts from "../../docs/permission-eval-contracts.md?raw"'));
  assert.ok(registration.includes('import permissionResults from "../../evals/permission/results.md?raw"'));
  assert.ok(registration.includes("...parseEvalCatalog(permissionContracts, permissionResults)"));
});
