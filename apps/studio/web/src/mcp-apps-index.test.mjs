import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import test from "node:test";
import { JOURNEY, RULES, SURFACES, indexHash, parseIndexHash } from "./mcp-apps-index.mjs";
import { CARD_WORDS, THREAD_WORDS } from "./mcp-apps-cards.mjs";
import { readdirSync } from "node:fs";

test("a shared link restores the open surface, state and every control", () => {
  const hash = "#dev/components?surface=decision&state=accepting&mode=fullscreen&theme=dark&width=768";
  const view = parseIndexHash(hash);
  assert.deepEqual(view, { surface: "decision", state: "accepting", rules: false, mode: "fullscreen", theme: "dark", width: "768" });
  assert.equal(indexHash(view), hash);
});

test("defaults stay out of the link, and the rules are a view of the same page", () => {
  assert.equal(indexHash(parseIndexHash("#dev/components")), "#dev/components");
  assert.equal(indexHash(parseIndexHash("#dev/components?theme=dark")), "#dev/components?theme=dark");
  assert.equal(indexHash(parseIndexHash("#dev/components?view=rules")), "#dev/components?view=rules");
  assert.equal(indexHash(parseIndexHash("#dev/components?surface=thread")), "#dev/components?surface=thread&state=working");
});

test("unknown values fall back instead of breaking the page", () => {
  assert.deepEqual(parseIndexHash("#dev/components?surface=decision&state=nope&host=claude&width=12"),
    { surface: "decision", state: "proposal", rules: false, mode: "inline", theme: "light", width: "360" });
  assert.equal(parseIndexHash("#dev/components?surface=nope&state=x").surface, "");
});

test("other Studio routes are not the index", () => {
  for (const hash of ["", "#thread=1", "#knowledge&project=1", "#dev", "#dev/componentsx", "#dev/components/thread", "#settings"]) assert.equal(parseIndexHash(hash), null);
});

test("every state's fixtures and rules exist", () => {
  const rules = new Set(RULES.map(rule => rule.id));
  const decided = JSON.parse(readFileSync(new URL("./mcp-apps-decide-fixtures.json", import.meta.url), "utf8"));
  // Where a card's button labels come from: its copy tables, the card components, or the fixture it shows.
  const cardText = [JSON.stringify(CARD_WORDS), JSON.stringify(THREAD_WORDS),
    ...readdirSync(new URL("./mcp-apps/cards/", import.meta.url)).map(file => readFileSync(new URL(`./mcp-apps/cards/${file}`, import.meta.url), "utf8"))].join("\n");
  for (const surface of SURFACES) {
    const states = new Set(surface.states.map(state => state.id));
    for (const state of surface.states) {
      for (const name of Object.values(state.calls ?? {}).filter(name => name.startsWith("decide:"))) assert.ok(name.slice(7) in decided, `${surface.id}/${state.id}: ${name}`);
      // A state that clicks the card's own button names it by its label; the label must still be one the card says.
      const fixture = state.result ? readFileSync(new URL(`./mcp-apps/fixtures/${state.result}.json`, import.meta.url), "utf8") : "";
      if (state.act) assert.ok(`${cardText}\n${fixture}`.includes(`"${state.act.click}"`), `${surface.id}/${state.id}: no card button says “${state.act.click}”`);
      const files = [state.result, ...Object.values(state.calls ?? {})].filter(name => name && name !== "hold" && !name.startsWith("decide:"));
      for (const name of files) assert.ok(existsSync(new URL(`./mcp-apps/fixtures/${name}.json`, import.meta.url)), `${surface.id}/${state.id}: ${name}`);
    }
    for (const item of surface.deviates ?? []) {
      assert.ok(rules.has(item.rule), `${surface.id}: rule ${item.rule}`);
      assert.ok(!item.state || states.has(item.state), `${surface.id}: state ${item.state}`);
    }
  }
});

test("every journey cell resolves: a real card state, a generated event summary, or a server test that exists", () => {
  const summaries = JSON.parse(readFileSync(new URL("./mcp-apps/event-summaries.json", import.meta.url), "utf8"));
  const testExists = ref => {
    const [file, name] = ref.split(" ");
    return new RegExp(`#\\[(tokio::)?test[^\\]]*\\]\\s*(async\\s+)?fn ${name}\\(`).test(readFileSync(new URL(`../../server/src/${file}`, import.meta.url), "utf8"));
  };
  for (const row of JOURNEY.rows) {
    assert.equal(row.cells.length, JOURNEY.steps.length, row.name);
    if (row.test) assert.ok(testExists(row.test), `${row.name}: ${row.test}`);
    for (const cell of row.cells.filter(Boolean)) {
      if ("card" in cell) {
        const [surface, state] = cell.card.split("/");
        assert.ok(SURFACES.find(item => item.id === surface)?.states.some(item => item.id === state), `${row.name}: ${cell.card}`);
      }
      if ("event" in cell) assert.ok(cell.event in summaries, `${row.name}: ${cell.event}`);
      if ("gap" in cell) assert.ok(testExists(cell.test), `${row.name}: ${cell.test}`);
    }
  }
});
