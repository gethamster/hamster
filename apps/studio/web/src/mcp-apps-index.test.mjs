import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import test from "node:test";
import { JOURNEY, RULES, SURFACES, indexHash, parseIndexHash } from "./mcp-apps-index.mjs";

test("a shared link restores the surface, state and every control", () => {
  const hash = "#dev/components/decision?state=accepting&host=claude&mode=fullscreen&theme=dark&width=768";
  const view = parseIndexHash(hash);
  assert.deepEqual(view, { page: "surface", surface: "decision", state: "accepting", host: "claude", mode: "fullscreen", theme: "dark", width: "768" });
  assert.equal(indexHash(view), hash);
});

test("defaults stay out of the link, and the journey, grid and rules have their own paths", () => {
  assert.equal(indexHash(parseIndexHash("#dev/components")), "#dev/components");
  assert.equal(indexHash(parseIndexHash("#dev/components?theme=dark")), "#dev/components?theme=dark");
  assert.equal(indexHash(parseIndexHash("#dev/components/rules")), "#dev/components/rules");
  assert.equal(indexHash(parseIndexHash("#dev/components/grid?width=768")), "#dev/components/grid?width=768");
  assert.equal(parseIndexHash("#dev/components").page, "journey");
  assert.equal(indexHash(parseIndexHash("#dev/components/thread")), "#dev/components/thread?state=working");
});

test("unknown values fall back instead of breaking the page", () => {
  assert.deepEqual(parseIndexHash("#dev/components/decision?state=nope&host=gemini&width=12"),
    { page: "surface", surface: "decision", state: "proposal", host: "chatgpt", mode: "inline", theme: "light", width: "360" });
  assert.equal(parseIndexHash("#dev/components/nope").page, "journey");
});

test("other Studio routes are not the index", () => {
  for (const hash of ["", "#thread=1", "#knowledge&project=1", "#dev", "#dev/componentsx", "#settings"]) assert.equal(parseIndexHash(hash), null);
});

test("every state's fixtures, flows and rules exist", () => {
  const rules = new Set(RULES.map(rule => rule.id));
  const decided = JSON.parse(readFileSync(new URL("./mcp-apps-decide-fixtures.json", import.meta.url), "utf8"));
  for (const surface of SURFACES) {
    const states = new Set(surface.states.map(state => state.id));
    for (const state of surface.states) {
      for (const name of Object.values(state.calls ?? {}).filter(name => name.startsWith("decide:"))) assert.ok(name.slice(7) in decided, `${surface.id}/${state.id}: ${name}`);
      const files = [state.result, ...Object.values(state.calls ?? {})].filter(name => name && name !== "hold" && !name.startsWith("decide:"));
      for (const name of files) assert.ok(existsSync(new URL(`./mcp-apps/fixtures/${name}.json`, import.meta.url)), `${surface.id}/${state.id}: ${name}`);
    }
    for (const flow of surface.flows ?? []) for (const id of flow.states) assert.ok(states.has(id), `${surface.id} flow ${flow.id}: ${id}`);
    for (const item of surface.deviates ?? []) {
      assert.ok(rules.has(item.rule), `${surface.id}: rule ${item.rule}`);
      assert.ok(!item.state || states.has(item.state), `${surface.id}: state ${item.state}`);
    }
  }
});

test("every journey row covers every step, and every card cell names a real state", () => {
  for (const row of JOURNEY.hosts) {
    assert.equal(row.cells.length, JOURNEY.steps.length, row.name);
    for (const cell of row.cells.filter(cell => "card" in cell)) {
      const [surface, state] = cell.card.split("/");
      assert.ok(SURFACES.find(item => item.id === surface)?.states.some(item => item.id === state), `${row.name}: ${cell.card}`);
    }
  }
});
