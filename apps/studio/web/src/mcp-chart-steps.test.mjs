import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import test from "node:test";
import { indexHash } from "./mcp-apps-index.mjs";
import { buildChartStepPanels } from "./mcp-chart-steps.mjs";
import { buildToolIndex, toolKey } from "./mcp-surface-index.mjs";

const directory = new URL("./flows/", import.meta.url);
const load = name => JSON.parse(readFileSync(new URL(name, directory), "utf8"));
const overview = load("overview.json");
const catalog = load("mcp-surface.json");
const flowFiles = Object.fromEntries(readdirSync(directory).filter(name => /^\d+-.+\.json$/.test(name)).map(name => [`./flows/${name}`, load(name)]));
const cards = overview.strips.flatMap(strip => strip.boxes);
const links = Object.fromEntries(cards.filter(card => card.link).map(card => {
  const flow = flowFiles[`./flows/${card.link.file}`];
  return [card.id, indexHash({ tab: "flows", sub: "web", artboard: flow.id, flow: flow.id,
    step: flow.steps.findIndex(step => step.id === card.link.step) + 1, platform: "", splices: false })];
}));
const toolIndex = buildToolIndex(catalog, flowFiles);
const options = { overview, catalog, flowFiles, toolIndex, links };
const panels = buildChartStepPanels(options);

// These are chart IDs, deliberately independent of copy and display order.
const noTie = ["B2", "B3", "C4", "C5", "D3", "D7"];

test("all 29 strip cards retain authored identity, actor and exact journey destinations", () => {
  assert.equal(cards.length, 29);
  assert.deepEqual(Object.keys(panels), cards.map(card => card.id));
  assert.equal(cards.filter(card => card.link).length, 20);
  for (const card of cards) {
    const panel = panels[card.id];
    assert.equal(panel.cardId, card.id);
    assert.equal(panel.label, card.label);
    assert.equal(panel.actor, overview.actors.find(actor => actor.id === card.actor).label);
    assert.equal(panel.tieLevel, noTie.includes(card.id) ? "none" : "calls", card.id);
    if (card.link) {
      const flow = flowFiles[`./flows/${card.link.file}`];
      assert.deepEqual(panel.journey, { flow: flow.id, step: card.link.step,
        index: flow.steps.findIndex(step => step.id === card.link.step) + 1, href: links[card.id] });
      if (!catalog.chartWires.some(wire => wire.card === card.id)) {
        assert.strictEqual(panel.calls, toolIndex.byStep[`${flow.id}#${card.link.step}`]);
      }
    } else {
      assert.equal(panel.journey, undefined, `${card.id}: coverage never invents navigation`);
      const expected = [...new Set(catalog.chartWires.filter(wire => wire.card === card.id).flatMap(wire => wire.evidence.map(item => item.operation)))];
      assert.deepEqual(panel.calls.tools.map(toolKey), expected, card.id);
    }
    assert.equal(panel.opens, Boolean(card.link || !noTie.includes(card.id)), card.id);
  }
});

test("labels and chart reordering do not change ID-based joins", () => {
  const changed = structuredClone(overview);
  changed.strips.reverse();
  for (const card of changed.strips.flatMap(strip => strip.boxes)) card.label = `Renamed ${card.id}`;
  for (const strip of changed.strips) strip.boxes.reverse();
  const actual = buildChartStepPanels({ ...options, overview: changed });
  for (const card of cards) assert.deepEqual(actual[card.id], { ...panels[card.id], label: `Renamed ${card.id}` });
});

test("only strip boxes build panels even when a transitional summary row is present", () => {
  const changed = { ...overview, steps: [{ id: "summary-only", label: "Not a strip", actor: "you" }] };
  assert.deepEqual(buildChartStepPanels({ ...options, overview: changed }), panels);
  const { steps, ...stripsOnly } = overview;
  assert.deepEqual(buildChartStepPanels({ ...options, overview: stripsOnly }), panels);
});

test("linked person-only cards open without inventing calls; plain cards remain closed", () => {
  assert.equal(panels.B3.opens, true);
  assert.equal(panels.B3.tieLevel, "none");
  assert.deepEqual(panels.B3.calls, { tools: [], missing: [] });
  for (const id of ["B2", "C4", "C5", "D3"]) {
    assert.equal(panels[id].opens, false);
    assert.equal(panels[id].journey, undefined);
  }
});

test("unlinked call-only cards use canonical evidence in first-use wire order", () => {
  const panel = panels.B9;
  assert.equal(panel.opens, true);
  assert.equal(panel.journey, undefined);
  assert.equal(panel.actor, overview.actors.find(actor => actor.id === "bot").label);
  assert.deepEqual(panel.calls.tools.map(toolKey), ["instance:read source/repositories", "instance:update source/repositories"]);
  assert.strictEqual(panel.calls.tools[0], catalog.operations.find(operation => toolKey(operation) === toolKey(panel.calls.tools[0])));
});

test("explicit card wires override linked calls without changing the exact destination", () => {
  const key = `${panels.B11.journey.flow}#${panels.B11.journey.step}`;
  const effective = { tools: [catalog.operations[0]], missing: toolIndex.byStep[`${panels.D7.journey.flow}#${panels.D7.journey.step}`].missing, unresolved: ["unknown authored call"] };
  const actual = buildChartStepPanels({ ...options, toolIndex: { ...toolIndex, byStep: { ...toolIndex.byStep, [key]: effective } } });
  assert.deepEqual(actual.B11.calls.tools.map(toolKey), ["account:get_instance"]);
  assert.strictEqual(actual.B11.calls.missing, effective.missing);
  assert.strictEqual(actual.B11.calls.unresolved, effective.unresolved);
  assert.deepEqual(actual.B11.journey, panels.B11.journey);
  const fallbackCatalog = { ...catalog, chartWires: catalog.chartWires.filter(wire => wire.card !== "B11") };
  assert.strictEqual(buildChartStepPanels({ ...options, catalog: fallbackCatalog, toolIndex: {
    ...toolIndex, byStep: { ...toolIndex.byStep, [key]: effective },
  } }).B11.calls, effective);
});

test("D7 exposes the canonical missing deployment call without inventing an operation", () => {
  assert.deepEqual(panels.D7.calls.tools, []);
  assert.deepEqual(panels.D7.calls.missing.map(item => item.name), ["Report a deployment"]);
  assert.strictEqual(panels.D7.calls.missing[0], catalog.stepCoverage["6-ship.json#deployed"].missing[0]);
  assert.equal(panels.D7.tieLevel, "none");
  assert.equal(panels.D7.opens, true);
  const changed = structuredClone(overview);
  delete changed.strips.find(strip => strip.id === "D").boxes.find(card => card.id === "D7").link;
  const unlinked = buildChartStepPanels({ ...options, overview: changed }).D7;
  assert.equal(unlinked.journey, undefined);
  assert.deepEqual(unlinked.calls.missing, panels.D7.calls.missing);
  assert.equal(unlinked.tieLevel, "none");
  assert.equal(unlinked.opens, true, "missing evidence remains available without implying a real tool");
});

test("genuine group-only evidence opens a group/count tie but never expands group inventory into calls", () => {
  const group = catalog.capabilityGroups.find(group => group.id === "discovery-and-threads");
  const evidence = { step: "2-sign-up.json#connect-tesseras-github-repository" };
  const changed = { ...catalog, chartWires: [
    ...catalog.chartWires.filter(wire => wire.card !== "B9"),
    { card: "B9", group: group.id, evidence: [evidence] },
  ] };
  const panel = buildChartStepPanels({ ...options, catalog: changed }).B9;
  assert.equal(panel.tieLevel, "groups");
  assert.equal(panel.opens, true);
  assert.equal(panel.journey, undefined);
  assert.deepEqual(panel.calls, { tools: [], missing: [] });
  assert.deepEqual(panel.groups, [group]);
  assert.ok(panel.groups[0].operations.length > 0, "the genuine group provides its inventory count");
});

test("invalid authored wire evidence throws with its card, group, step and operation context", () => {
  const step = "2-sign-up.json#connect-tesseras-github-repository";
  const cases = [
    [{ card: "C5", group: "invitations", evidence: [{ step: "13-invite.json#invite-marcus-and-priya" }] }, /Uncovered chart wire step: C5:invitations:13-invite.json#invite-marcus-and-priya/],
    [{ card: "B9", group: "unknown-group", evidence: [{ step }] }, /Unknown chart wire group: B9:unknown-group/],
    [{ card: "B9", group: "invitations", evidence: [{ step, operation: "instance:unknown" }] }, /Unknown chart wire operation: B9:invitations:.*:instance:unknown/],
    [{ card: "B9", group: "invitations", evidence: [{ step, operation: "instance:read source" }] }, /Mismatched chart wire group: B9:invitations:/],
    [{ card: "B9", group: "invitations", evidence: [{ step, operation: "account:invite_teammate" }] }, /Unreferenced chart wire operation: B9:invitations:.*:account:invite_teammate/],
    [{ card: "B8", group: "invitations", evidence: [{ step, operation: "account:invite_teammate" }] }, /Unreferenced chart wire operation: B8:invitations:/],
  ];
  for (const [wire, message] of cases) {
    assert.throws(() => buildChartStepPanels({ ...options, catalog: { ...catalog, chartWires: [...catalog.chartWires, wire] } }), message);
  }
  const unknownStep = "missing.json#missing";
  assert.throws(() => buildChartStepPanels({ ...options, catalog: {
    ...catalog,
    chartCoverage: catalog.chartCoverage.map(item => item.card === "B9" ? { ...item, steps: [...item.steps, unknownStep] } : item),
    chartWires: [...catalog.chartWires, { card: "B9", group: "invitations", evidence: [{ step: unknownStep }] }],
  } }), /Unknown chart wire step: B9:invitations:missing.json#missing/);
});

test("invalid chart missing evidence throws even on linked cards", () => {
  const cases = [
    [{ card: "B8", step: "6-ship.json#deployed", name: "Report a deployment" }, /Uncovered chart missing step: B8:6-ship.json#deployed:Report a deployment/],
    [{ card: "D7", step: "6-ship.json#deployed", name: "Invented missing call" }, /Unknown chart missing call: D7:6-ship.json#deployed:Invented missing call/],
  ];
  for (const [item, message] of cases) {
    assert.throws(() => buildChartStepPanels({ ...options, catalog: { ...catalog, chartMissing: [...catalog.chartMissing, item] } }), message);
  }
  const unknownStep = "missing.json#missing";
  assert.throws(() => buildChartStepPanels({ ...options, catalog: {
    ...catalog,
    chartCoverage: catalog.chartCoverage.map(item => item.card === "D7" ? { ...item, steps: [...item.steps, unknownStep] } : item),
    chartMissing: [...catalog.chartMissing, { card: "D7", step: unknownStep, name: "Report a deployment" }],
  } }), /Unknown chart missing step: D7:missing.json#missing:Report a deployment/);
});

test("the final 29-card call table preserves the narrow abstract step scopes", () => {
  const counts = {
    B1: 1, B2: 0, B3: 0, B5: 1, B4: 2, B11: 1, B6: 1, B8: 4, B9: 2, B10: 4, B7: 4,
    D1: 2, D3: 0, D8: 1, D4: 2, D5: 2, D7: 0,
    C1: 1, C4: 0, C5: 0, C6: 1, C7: 2,
    E1: 1, E2: 2, E3: 1, E4: 2, E7: 1, E8: 1, E9: 1,
  };
  assert.deepEqual(Object.fromEntries(Object.entries(panels).map(([id, panel]) => [id, panel.calls.tools.length])), counts);
  const keys = id => panels[id].calls.tools.map(toolKey);
  assert.deepEqual(keys("B5"), ["account:create_instance"]);
  assert.deepEqual(keys("B4"), ["account:add_payment_method", "account:redeem_code"]);
  assert.deepEqual(keys("B11"), ["account:get_instance"]);
  assert.deepEqual(keys("B6"), ["instance:read /"]);
  assert.deepEqual(keys("D8"), ["instance:read changes/<changeId>"]);
  assert.deepEqual(keys("E7"), ["instance:create knowledge/<document path>?key=<key>"]);
  assert.deepEqual(keys("E8"), ["instance:update knowledge/<documentId>/decision?key=<key>&revision=<revision>"]);
  assert.deepEqual(keys("E9"), ["instance:search knowledge?q=<words>[&type=<type>,<type>][&standing=<standing>][&limit=1-50][&revision=<revision>]"]);
});

test("source-only credit evidence validates its operation, server, pin, path and symbol", () => {
  const wire = catalog.chartWires.find(wire => wire.card === "B4" && wire.group === "billing-and-credit");
  const sourceOnly = wire.evidence.find(evidence => evidence.source);
  assert.equal(sourceOnly.step, undefined);
  assert.deepEqual(panels.B4.calls.tools.find(operation => operation.name === "redeem_code").journeySteps, []);
  const replace = evidence => ({ ...catalog, chartWires: catalog.chartWires.map(item => item === wire
    ? { ...item, evidence: [wire.evidence[0], evidence] } : item) });
  for (const source of [
    { ...sourceOnly.source, server: "instance" },
    { ...sourceOnly.source, commit: "0".repeat(40) },
    { ...sourceOnly.source, path: "" },
    { ...sourceOnly.source, path: "../mcp.rs" },
    { ...sourceOnly.source, symbol: "" },
  ]) {
    assert.throws(() => buildChartStepPanels({ ...options, catalog: replace({ ...sourceOnly, source }) }), /Invalid chart wire source: B4:billing-and-credit/);
  }
  assert.throws(() => buildChartStepPanels({ ...options, catalog: replace({ source: sourceOnly.source }) }), /Missing chart wire operation/);
  assert.throws(() => buildChartStepPanels({ ...options, catalog: replace({ operation: sourceOnly.operation }) }), /Missing chart wire evidence/);
});

test("duplicate evidence is rejected per card while independently scoped cards may share references", () => {
  const wire = catalog.chartWires.find(wire => wire.card === "B9");
  assert.throws(() => buildChartStepPanels({ ...options, catalog: {
    ...catalog, chartWires: [...catalog.chartWires, wire],
  } }), /Duplicate chart wire evidence: B9:/);
  assert.ok(panels.B8.calls.tools.some(operation => toolKey(operation) === toolKey(panels.B9.calls.tools[0])));
  const credit = catalog.chartWires.find(wire => wire.card === "B4" && wire.group === "billing-and-credit");
  const sourceOnly = credit.evidence.find(evidence => evidence.source);
  const reordered = { ...sourceOnly, source: Object.fromEntries(Object.entries(sourceOnly.source).reverse()) };
  assert.throws(() => buildChartStepPanels({ ...options, catalog: {
    ...catalog, chartWires: [...catalog.chartWires, { ...credit, evidence: [reordered] }],
  } }), /Duplicate chart wire evidence: B4:/);
});
