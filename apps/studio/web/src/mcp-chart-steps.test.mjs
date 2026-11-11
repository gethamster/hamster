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
const cards = [...overview.steps, ...overview.strips.flatMap(strip => strip.boxes)];
const links = Object.fromEntries(cards.filter(card => card.link).map(card => {
  const flow = flowFiles[`./flows/${card.link.file}`];
  return [card.id, indexHash({ tab: "flows", sub: "web", artboard: flow.id, flow: flow.id,
    step: flow.steps.findIndex(step => step.id === card.link.step) + 1, platform: "", splices: false })];
}));
const toolIndex = buildToolIndex(catalog, flowFiles);
const options = { overview, catalog, flowFiles, toolIndex, links };
const panels = buildChartStepPanels(options);

// These are chart IDs, deliberately independent of copy and display order.
const noTie = ["A2", "B2", "B3", "C3", "C4", "C5", "D3", "D7"];

test("all 32 chart cards retain authored identity, actor and exact journey destinations", () => {
  assert.equal(cards.length, 32);
  assert.deepEqual(Object.keys(panels), cards.map(card => card.id));
  assert.equal(cards.filter(card => card.link).length, 21);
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
      assert.strictEqual(panel.calls, toolIndex.byStep[`${flow.id}#${card.link.step}`]);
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
  changed.steps.reverse();
  changed.strips.reverse();
  for (const card of [...changed.steps, ...changed.strips.flatMap(strip => strip.boxes)]) card.label = `Renamed ${card.id}`;
  for (const strip of changed.strips) strip.boxes.reverse();
  const actual = buildChartStepPanels({ ...options, overview: changed });
  for (const card of cards) assert.deepEqual(actual[card.id], { ...panels[card.id], label: `Renamed ${card.id}` });
});

test("linked person-only cards open without inventing calls; plain cards remain closed", () => {
  for (const id of ["A2", "B3"]) {
    assert.equal(panels[id].opens, true);
    assert.equal(panels[id].tieLevel, "none");
    assert.deepEqual(panels[id].calls, { tools: [], missing: [] });
  }
  for (const id of ["B2", "C3", "C4", "C5", "D3"]) {
    assert.equal(panels[id].opens, false);
    assert.equal(panels[id].journey, undefined);
  }
});

test("unlinked call-only cards use canonical evidence in first-use wire order", () => {
  const panel = panels.A6;
  assert.equal(panel.opens, true);
  assert.equal(panel.journey, undefined);
  assert.equal(panel.actor, "The system");
  assert.deepEqual(panel.calls.tools.map(toolKey), ["instance:message threads/<threadId>?key=<key>"]);
  assert.strictEqual(panel.calls.tools[0], catalog.operations.find(operation => toolKey(operation) === toolKey(panel.calls.tools[0])));
});

test("linked steps use effective calls rather than chart span or inventory calls", () => {
  const key = `${panels.A3.journey.flow}#${panels.A3.journey.step}`;
  const effective = { tools: [catalog.operations[0]], missing: [], unresolved: ["unknown authored call"] };
  const actual = buildChartStepPanels({ ...options, toolIndex: { ...toolIndex, byStep: { ...toolIndex.byStep, [key]: effective } } });
  assert.strictEqual(actual.A3.calls, effective);
  assert.equal(actual.A3.tieLevel, "calls");
  assert.deepEqual(actual.A3.journey, panels.A3.journey);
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
  const evidence = { step: "10-collaboration-adapt.json#steer-the-delivery-already-in-progress" };
  const changed = { ...catalog, chartWires: [
    ...catalog.chartWires.filter(wire => wire.card !== "A6"),
    { card: "A6", group: group.id, evidence: [evidence, evidence] },
  ] };
  const panel = buildChartStepPanels({ ...options, catalog: changed }).A6;
  assert.equal(panel.tieLevel, "groups");
  assert.equal(panel.opens, true);
  assert.equal(panel.journey, undefined);
  assert.deepEqual(panel.calls, { tools: [], missing: [] });
  assert.deepEqual(panel.groups, [group]);
  assert.ok(panel.groups[0].operations.length > 0, "the genuine group provides its inventory count");
});

test("invalid authored wire evidence throws with its card, group, step and operation context", () => {
  const step = "10-collaboration-adapt.json#steer-the-delivery-already-in-progress";
  const cases = [
    [{ card: "C3", group: "invitations", evidence: [{ step: "13-invite.json#invite-marcus-and-priya" }] }, /Uncovered chart wire step: C3:invitations:13-invite.json#invite-marcus-and-priya/],
    [{ card: "A6", group: "unknown-group", evidence: [{ step }] }, /Unknown chart wire group: A6:unknown-group/],
    [{ card: "A6", group: "invitations", evidence: [{ step, operation: "instance:unknown" }] }, /Unknown chart wire operation: A6:invitations:.*:instance:unknown/],
    [{ card: "A6", group: "invitations", evidence: [{ step, operation: "instance:read source" }] }, /Mismatched chart wire group: A6:invitations:/],
    [{ card: "A6", group: "invitations", evidence: [{ step, operation: "account:invite_teammate" }] }, /Unreferenced chart wire operation: A6:invitations:.*:account:invite_teammate/],
    [{ card: "A3", group: "invitations", evidence: [{ step: "2-sign-up.json#connect-tesseras-github-repository", operation: "account:invite_teammate" }] }, /Unreferenced chart wire operation: A3:invitations:/],
  ];
  for (const [wire, message] of cases) {
    assert.throws(() => buildChartStepPanels({ ...options, catalog: { ...catalog, chartWires: [...catalog.chartWires, wire] } }), message);
  }
  const unknownStep = "missing.json#missing";
  assert.throws(() => buildChartStepPanels({ ...options, catalog: {
    ...catalog,
    chartCoverage: catalog.chartCoverage.map(item => item.card === "A6" ? { ...item, steps: [...item.steps, unknownStep] } : item),
    chartWires: [...catalog.chartWires, { card: "A6", group: "invitations", evidence: [{ step: unknownStep }] }],
  } }), /Unknown chart wire step: A6:invitations:missing.json#missing/);
});

test("invalid chart missing evidence throws even on linked cards", () => {
  const cases = [
    [{ card: "A3", step: "6-ship.json#deployed", name: "Report a deployment" }, /Uncovered chart missing step: A3:6-ship.json#deployed:Report a deployment/],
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
