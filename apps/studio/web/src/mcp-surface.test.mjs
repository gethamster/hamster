import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import test from "node:test";
import { JOURNEY_PARTS, MAP_STATE_NAMES, OPERATION_KINDS } from "./MapLanguage.mjs";
import { buildToolIndex, groupHash, toolException, toolHash, toolKey, toolLabel } from "./mcp-surface-index.mjs";
import { indexHash, parseIndexHash } from "./mcp-apps-index.mjs";

const atlas = JSON.parse(readFileSync(new URL("./flows/mcp-surface.json", import.meta.url), "utf8"));
const overview = JSON.parse(readFileSync(new URL("./flows/overview.json", import.meta.url), "utf8"));
const pathVerbs = ["create", "read", "update", "delete", "search", "message"];
const cardActions = ["decide_proposal", "submit_change", "approve_change", "ask_for_changes"];
const instanceTools = [...pathVerbs, "submit_feedback", "open_decisions", "find_decisions", "show_decision", "capture", "show_thread", "get_guidance", "show_message", ...cardActions];
const servers = new Set(["account", "instance"]);
const kinds = new Set(Object.keys(OPERATION_KINDS));
const flowDirectory = new URL("./flows/", import.meta.url);
const flowFiles = Object.fromEntries(readdirSync(flowDirectory)
  .filter(name => /^\d+-.+\.json$/.test(name))
  .map(name => [name, JSON.parse(readFileSync(new URL(name, flowDirectory), "utf8"))]));
const flows = Object.values(flowFiles);
const evalLabels = new Map(
  ["collaboration", "invite", "learning", "team"].flatMap(name => {
    const contracts = readFileSync(new URL(`../../docs/${name}-eval-contracts.md`, import.meta.url), "utf8");
    return [...contracts.matchAll(/^### ([A-Z]+-\d{2}) — (.+)$/gm)].map(([, id, label]) => [id, label]);
  }),
);

function nonempty(value, context) {
  assert.equal(typeof value, "string", context);
  assert.ok(value.trim().length > 0, context);
}

function uniqueNames(records) {
  const names = records.map(record => `${record.server}:${record.name}`);
  assert.equal(new Set(names).size, names.length, "Names must be unique within each server");
}

test("account installation copy uses the product noun instance", () => {
  for (const record of [...atlas.tools, ...atlas.operations].filter(item => item.server === "account")) {
    for (const field of ["object", "description", "caller"]) {
      assert.doesNotMatch(record[field] ?? "", /\bworkspace\b/i, `${record.name}: ${field}`);
    }
  }
});

test("operation details separate behavior from caller requirements", () => {
  const create = atlas.operations.find(item => item.server === "account" && item.name === "create_instance");
  assert.match(create.description, /funding/i);
  assert.doesNotMatch(create.caller, /provisioning|asynchronous|funding/i);
  for (const operation of atlas.operations) assert.doesNotMatch(operation.caller, /Caller:/i, operation.name);
});

test("tool map carries dated source metadata and explicit coverage boundaries", () => {
  assert.match(atlas.date, /^\d{4}-\d{2}-\d{2}$/);
  assert.equal(new Date(`${atlas.date}T00:00:00Z`).toISOString().slice(0, 10), atlas.date);
  assert.deepEqual(atlas.sources.map(source => source.server).sort(), ["account", "instance"]);
  for (const source of atlas.sources) assert.match(source.commit, /^[a-f0-9]{40}$/);
  nonempty(atlas.dataStatus, "dataStatus");
  nonempty(atlas.coverageNote, "coverageNote");
  assert.match(atlas.coverageNote, /not proven orphaned/);
  assert.match(atlas.coverageNote, /not execution|not prove live/);
});

test("availability marks distinguish rollout state from local-only contracts", () => {
  const states = new Set(Object.keys(MAP_STATE_NAMES));
  for (const record of [...atlas.operations, ...atlas.ancillary]) {
    assert.ok(Array.isArray(record.availability), record.name);
    assert.equal(new Set(record.availability).size, record.availability.length);
    for (const state of record.availability) assert.ok(states.has(state), `${record.name}: ${state}`);
    if (record.availability.length > 0) assert.equal(record.hosted, false, record.name);
    if (record.availability.includes("localOrSelfHostedOnly")) {
      assert.equal(record.server, "instance");
      assert.equal(record.surface, "path");
      assert.match(record.path, /^invitations[?/]/);
    }
  }
  assert.equal(atlas.hostedAccountBuild.commit, "0c2e92404b6e5ca00320706abfe8d20d9cd51c6a");
  assert.deepEqual(atlas.hostedAccountBuild.unavailableTools, []);
  const accountTools = atlas.tools.filter(tool => tool.server === "account");
  assert.deepEqual([...atlas.hostedAccountBuild.registeredTools].sort(), accountTools.map(tool => tool.name).sort());
  for (const tool of accountTools) {
    assert.equal(tool.hosted, true, tool.name);
    const operation = atlas.operations.find(operation => operation.server === "account" && operation.name === tool.name);
    assert.ok(operation, tool.name);
    assert.equal(operation.hosted, true, tool.name);
    assert.deepEqual(operation.availability, [], tool.name);
  }
});

test("named registrations stay separate from instance verb and path operations", () => {
  uniqueNames(atlas.tools);
  assert.equal(atlas.tools.filter(tool => tool.server === "account").length, atlas.registrationCounts.account);
  assert.deepEqual(atlas.tools.filter(tool => tool.server === "instance").map(tool => tool.name).sort(), [...instanceTools].sort());
  assert.equal(atlas.tools.filter(tool => tool.server === "account" && tool.hosted === false).length, 0);
  for (const tool of atlas.tools) {
    assert.ok(servers.has(tool.server));
    nonempty(tool.name, "tool name");
    nonempty(tool.description, tool.name);
    assert.equal(tool.mode, tool.server === "instance" && pathVerbs.includes(tool.name) ? "path-verb" : "named");
    assert.equal(tool.cardOnly, cardActions.includes(tool.name));
    assert.equal(tool.surface, tool.cardOnly ? "card" : tool.mode === "path-verb" ? "path" : "tool");
    assert.ok(tool.hosted === null || typeof tool.hosted === "boolean");
  }
  assert.equal(atlas.paths.length, 82);
  const pathOperations = atlas.paths.flatMap(path => path.verbs.map(verb => `${verb} ${path.path}`));
  assert.equal(new Set(pathOperations).size, pathOperations.length, "Each verb/path form appears once");
  for (const path of atlas.paths) {
    nonempty(path.path, "path");
    assert.ok(path.verbs.length > 0);
    assert.equal(new Set(path.verbs).size, path.verbs.length);
    for (const verb of path.verbs) {
      assert.ok(pathVerbs.includes(verb));
      assert.ok(atlas.operations.some(operation => operation.surface === "path" && operation.verb === verb && operation.path === path.path));
    }
  }
  assert.equal(atlas.projectPrefix.path, "projects/<project>/<path>");
  assert.deepEqual(atlas.projectPrefix.verbs, pathVerbs);
  for (const operation of atlas.operations) {
    if (operation.surface === "path") {
      assert.equal(operation.server, "instance");
      assert.ok(pathOperations.includes(operation.name), operation.name);
      assert.equal(operation.name, `${operation.verb} ${operation.path}`);
      assert.equal(operation.cardOnly, false);
    } else {
      assert.equal(operation.surface, "tool");
      const tool = atlas.tools.find(tool => tool.server === operation.server && tool.name === operation.name);
      assert.ok(tool, operation.name);
      assert.equal(tool.mode, "named");
      assert.equal(operation.cardOnly, tool.cardOnly);
      assert.equal(operation.path, undefined);
      assert.equal(operation.verb, undefined);
    }
  }
  for (const tool of atlas.tools.filter(tool => tool.mode === "named")) {
    assert.ok(atlas.operations.some(operation => operation.surface === "tool" && operation.server === tool.server && operation.name === tool.name));
  }
  assert.equal(atlas.operations.length, pathOperations.length + atlas.tools.filter(tool => tool.mode === "named").length);
});

test("the final inventory preserves baseline, host-dependent and ancillary surfaces", () => {
  assert.deepEqual(atlas.registrationCounts, {
    account: atlas.hostedAccountBuild.registeredTools.length,
    instanceBaseline: 7,
    instanceMaximum: 18,
    instancePathForms: 83,
    instanceConcretePathForms: 82,
  });
  const instance = atlas.tools.filter(tool => tool.server === "instance");
  assert.equal(instance.filter(tool => tool.availability === "baseline").length, atlas.registrationCounts.instanceBaseline);
  assert.equal(instance.length, atlas.registrationCounts.instanceMaximum);
  assert.equal(instance.filter(tool => tool.availability === "host-dependent").length, 11);
  assert.equal(atlas.paths.length + 1, atlas.registrationCounts.instancePathForms);
  const counts = { prompt: 2, resource: 2, app: 1, card: 7, protocol_method: 3, event: 5, discovery_metadata: 1 };
  for (const [type, count] of Object.entries(counts)) {
    assert.equal(atlas.ancillary.filter(record => record.type === type).length, count, type);
  }
  const ids = atlas.ancillary.map(record => `${record.server}:${record.type}:${record.name}`);
  assert.equal(new Set(ids).size, ids.length);
  for (const record of atlas.ancillary) {
    assert.ok(servers.has(record.server));
    nonempty(record.name, record.type);
    nonempty(record.description, record.name);
    for (const id of record.journeyParts) assert.ok(JOURNEY_PARTS.some(part => part.id === id), id);
    for (const link of record.journeySteps) {
      const step = flows.find(flow => flow.id === link.flow)?.steps.find(step => step.id === link.step);
      assert.ok(step, `${record.name}: ${link.flow}#${link.step}`);
      assert.equal(link.label, step.label ?? step.title);
    }
    for (const rule of record.evalRules) assert.equal(rule.label, evalLabels.get(rule.id), rule.id);
  }
  assert.match(atlas.coverageNote, /not referenced by a journey or rule/);
  assert.notEqual(atlas.operations.find(operation => operation.path === "memory[?limit=1-50]")?.object,
    atlas.operations.find(operation => operation.path?.startsWith("knowledge["))?.object);
  assert.notEqual(atlas.operations.find(operation => operation.path === "threads")?.object,
    atlas.operations.find(operation => operation.path === "discovery/<invocationId>")?.object);
});

test("operation records have complete fields and resolve their written journey and eval links", () => {
  uniqueNames(atlas.operations);
  const partIds = new Set(JOURNEY_PARTS.map(part => part.id));
  for (const operation of atlas.operations) {
    assert.ok(servers.has(operation.server));
    for (const field of ["name", "description", "object", "caller"]) nonempty(operation[field], `${operation.name}: ${field}`);
    assert.ok(kinds.has(operation.kind), operation.name);
    assert.ok(operation.hosted === null || typeof operation.hosted === "boolean", operation.name);
    for (const field of ["journeyParts", "journeySteps", "evalRules"]) assert.ok(Array.isArray(operation[field]), `${operation.name}: ${field}`);
    assert.equal(new Set(operation.journeyParts).size, operation.journeyParts.length);
    for (const id of operation.journeyParts) assert.ok(partIds.has(id), id);
    if (operation.journeySteps.length === 0) assert.deepEqual(operation.journeyParts, []);
    for (const link of operation.journeySteps) {
      const step = flows.find(flow => flow.id === link.flow)?.steps.find(step => step.id === link.step);
      assert.ok(step, `${operation.name}: ${link.flow}#${link.step}`);
      assert.equal(link.label, step.label ?? step.title);
    }
    for (const rule of operation.evalRules) assert.equal(rule.label, evalLabels.get(rule.id), rule.id);
  }
  assert.ok(atlas.notBotButtons.length > 0);
  for (const button of atlas.notBotButtons) {
    nonempty(button.name, "notBotButtons name");
    nonempty(button.description, button.name);
  }
});

test("tool labels preserve canonical path context and share one exception signal", () => {
  for (const operation of atlas.operations) {
    assert.equal(toolKey(operation), `${operation.server}:${operation.name}`);
    assert.equal(toolLabel(operation), operation.surface === "path"
      ? `${operation.verb} ${operation.path.split(/[?\[]/, 1)[0]}`
      : operation.name);
    assert.equal(toolException(operation), operation.availability.length
      ? MAP_STATE_NAMES[operation.availability[0]]
      : ["destructive", "handoff"].includes(operation.kind) ? OPERATION_KINDS[operation.kind] : null);
    const view = parseIndexHash(toolHash(operation));
    assert.equal(view.tab, "tools");
    assert.equal(view.tool, toolKey(operation));
    assert.equal(parseIndexHash(indexHash(view)).tool, toolKey(operation));
    assert.equal(new URLSearchParams(indexHash({ ...view, tab: "flows" }).split("?")[1]).has("tool"), false);
  }
  assert.equal(toolLabel({ surface: "path", verb: "read", path: "projects/<project>/threads/<thread>[?limit=50]" }),
    "read projects/<project>/threads/<thread>");
  assert.equal(toolException({ availability: ["notLiveYet"], kind: "destructive" }), MAP_STATE_NAMES.notLiveYet);
  assert.equal(parseIndexHash(toolHash()).tab, "tools");
  assert.equal(parseIndexHash(toolHash()).tool, undefined);
});

test("coverage keys resolve real numbered journey steps and describe only explicit gaps", () => {
  assert.ok(Object.keys(atlas.stepCoverage).length > 0);
  for (const [key, coverage] of Object.entries(atlas.stepCoverage)) {
    const [file, stepId, extra] = key.split("#");
    assert.equal(extra, undefined, key);
    assert.ok(flowFiles[file]?.steps.some(step => step.id === stepId), key);
    assert.ok(["person-only", "partial", "not-built"].includes(coverage.kind), key);
    const missing = coverage.missing ?? [];
    assert.ok(Array.isArray(missing), key);
    assert.equal(new Set(missing.map(item => item.name)).size, missing.length, key);
    for (const item of missing) {
      nonempty(item.name, key);
      if (item.description !== undefined) nonempty(item.description, key);
    }
    if (coverage.kind === "person-only") {
      assert.deepEqual(missing, [], key);
      assert.equal(atlas.operations.some(operation => operation.journeySteps.some(link =>
        link.flow === flowFiles[file].id && link.step === stepId)), false, key);
    }
  }
});

test("stale written steps resolve without inventing missing tool calls", () => {
  assert.ok(Array.isArray(atlas.staleJourneySteps));
  assert.equal(atlas.staleJourneySteps.length, 2);
  assert.equal(new Set(atlas.staleJourneySteps.map(item => item.step)).size, atlas.staleJourneySteps.length);
  for (const item of atlas.staleJourneySteps) {
    const [file, step, extra] = item.step.split("#");
    assert.equal(extra, undefined, item.step);
    assert.ok(flowFiles[file]?.steps.some(item => item.id === step), item.step);
    nonempty(item.reason, item.step);
    assert.deepEqual(atlas.stepCoverage[item.step]?.missing ?? [], [], `${item.step}: stale wording is not a missing tool call`);
    assert.equal(atlas.chartMissing.some(missing => missing.step === item.step), false, item.step);
  }
  const invitations = atlas.capabilityGroups.find(group => group.id === "invitations");
  assert.ok(invitations);
  const accountReads = atlas.operations.filter(operation => operation.server === "account" && operation.kind === "read" &&
    invitations.operations.includes(toolKey(operation)));
  assert.equal(accountReads.length, 1, "the audited Invitations group has one account read");
  assert.deepEqual(accountReads[0].journeySteps, [], "stale wording does not evidence a call to the new waiting-invitation read");
  assert.deepEqual(accountReads[0].evalRules, [], "registration alone does not create eval evidence");
  const withdrawal = atlas.notBotButtons.find(item => item.name === "Withdraw an invitation from the bot");
  assert.ok(withdrawal);
  assert.equal(withdrawal.server, "account", "the absent account tool does not imply absence of an instance tool");
});

test("tool index retains inventory fallback and aggregates distinct first use without ancillary surfaces", () => {
  const inventoryFlows = Object.fromEntries(Object.entries(flowFiles).map(([file, flow]) => [file, {
    ...flow, steps: flow.steps.map(step => ({ ...step, screens: [] })),
  }]));
  const index = buildToolIndex(atlas, inventoryFlows);
  for (const [file, flow] of Object.entries(flowFiles)) {
    const aggregateTools = new Map();
    const aggregateMissing = new Map();
    for (const step of flow.steps) {
      const key = `${flow.id}#${step.id}`;
      const expectedTools = atlas.operations.filter(operation =>
        operation.journeySteps.some(link => link.flow === flow.id && link.step === step.id));
      const expectedMissing = atlas.stepCoverage[`${file}#${step.id}`]?.missing ?? [];
      assert.deepEqual(index.byStep[key], { tools: expectedTools, missing: expectedMissing }, key);
      for (const operation of expectedTools) {
        if (!aggregateTools.has(toolKey(operation))) aggregateTools.set(toolKey(operation), operation);
      }
      for (const item of expectedMissing) {
        if (!aggregateMissing.has(item.name)) aggregateMissing.set(item.name, item);
      }
    }
    assert.deepEqual(index.byFlow[flow.id], { tools: [...aggregateTools.values()], missing: [...aggregateMissing.values()] }, flow.id);
  }
  for (const operation of atlas.operations) {
    for (const link of operation.journeySteps) {
      assert.ok(index.byStep[`${link.flow}#${link.step}`]?.tools.includes(operation), `${toolKey(operation)}: ${link.flow}#${link.step}`);
    }
  }
  const normalized = Object.fromEntries(Object.entries(inventoryFlows).map(([file, flow]) => [`./flows/${file}`, flow]));
  assert.deepEqual(buildToolIndex(atlas, normalized), index, "Vite filename keys resolve the same coverage");
});

test("tool index preserves catalog order within steps and first-use order across steps", () => {
  const first = { server: "instance", name: "first", journeySteps: [{ flow: "sample", step: "later" }] };
  const second = { server: "account", name: "second", journeySteps: [{ flow: "sample", step: "early" }, { flow: "sample", step: "later" }] };
  const gap = { name: "Publish result", description: "No callable operation exists." };
  const laterGap = { name: gap.name, description: "The later step describes the same missing operation." };
  const index = buildToolIndex({
    operations: [first, second],
    ancillary: [{ server: "instance", name: "metadata", journeySteps: [{ flow: "sample", step: "early" }] }],
    stepCoverage: {
      "1-sample.json#early": { kind: "partial", missing: [gap], notes: [{ name: "Prior manual prerequisite" }] },
      "1-sample.json#later": { kind: "partial", missing: [laterGap] },
      "1-sample.json#person": { kind: "person-only", personActions: [{ name: "Approve in browser" }] },
    },
  }, { "./flows/1-sample.json": { id: "sample", steps: [{ id: "early" }, { id: "person" }, { id: "later" }] } });
  assert.deepEqual(index.byStep["sample#early"], { tools: [second], missing: [gap] });
  assert.deepEqual(index.byStep["sample#later"], { tools: [first, second], missing: [laterGap] });
  assert.deepEqual(index.byStep["sample#person"], { tools: [], missing: [] });
  assert.deepEqual(index.byFlow.sample, { tools: [second, first], missing: [gap] });
});

test("tool index rejects unknown call references and coverage files or steps", () => {
  const files = { "1-sample.json": { id: "sample", steps: [{ id: "real" }] } };
  for (const reference of [{ flow: "absent", step: "real" }, { flow: "sample", step: "absent" }]) {
    assert.throws(() => buildToolIndex({
      operations: [{ server: "instance", name: "read sample", journeySteps: [reference] }],
    }, files), /Unknown tool journey step/);
  }
  for (const key of ["absent.json#real", "1-sample.json#absent"]) {
    assert.throws(() => buildToolIndex({
      operations: [], stepCoverage: { [key]: { kind: "not-built", missing: [{ name: "Missing operation" }] } },
    }, files), /Unknown tool coverage step/);
  }
});

test("tool map groups partition callable tools, not registrations or metadata", () => {
  assert.equal(atlas.capabilityGroups.length, 14);
  uniqueNames(atlas.operations);
  const groups = new Map(atlas.capabilityGroups.map(group => [group.id, group]));
  assert.equal(groups.size, 14);
  assert.equal(groups.has("metadata"), false, "metadata is not a tool call group");
  const assigned = atlas.capabilityGroups.flatMap(group => {
    nonempty(group.id, "group id");
    nonempty(group.name, group.id);
    assert.ok(group.operations.length > 0, group.id);
    return group.operations;
  });
  assert.equal(new Set(assigned).size, atlas.operations.length, "every tool call is assigned once");
  assert.deepEqual([...assigned].sort(), atlas.operations.map(toolKey).sort(), "no missing or invented tool call");
  // The checked-in catalog is the portable inventory: group members must resolve to
  // actual callable records, never the similarly named registration/metadata rows.
  for (const key of assigned) assert.ok(atlas.operations.some(operation => toolKey(operation) === key), key);
  const resourceGroups = new Map();
  for (const operation of atlas.operations.filter(operation => operation.surface === "path")) {
    const resource = operation.path.split(/[?\[]/, 1)[0].split("/").filter(segment => !/^<.*>$/.test(segment)).join("/");
    const group = atlas.capabilityGroups.find(group => group.operations.includes(toolKey(operation))).id;
    const key = `${operation.server}:${resource}`;
    if (resourceGroups.has(key)) assert.equal(group, resourceGroups.get(key), `${key}: verbs and concrete-ID forms of the same resource stay together`);
    else resourceGroups.set(key, group);
  }
  for (const item of [...atlas.notBotButtons, ...Object.values(atlas.stepCoverage).flatMap(coverage => coverage.missing ?? [])]) {
    assert.ok(groups.has(item.group), `${item.name}: missing tool call retains its group`);
  }
});

test("progressive groups expose used tools first and retain every unused tool exactly once", () => {
  const index = buildToolIndex(atlas, flowFiles);
  const operations = new Map(atlas.operations.map(operation => [toolKey(operation), operation]));
  const traversed = [];
  for (const group of atlas.capabilityGroups) {
    const members = group.operations.map(key => operations.get(key));
    const used = members.filter(operation => operation.journeySteps.length);
    const unused = members.filter(operation => !operation.journeySteps.length);
    for (const operation of used) {
      const reference = operation.journeySteps[0];
      assert.ok(index.byStep[`${reference.flow}#${reference.step}`]?.tools.some(item => toolKey(item) === toolKey(operation)),
        `${group.id}: ${toolKey(operation)} has a real step link, not a group-wide invented reference`);
    }
    for (const operation of unused) {
      assert.equal(Object.values(index.byStep).some(step => step.tools.some(item => toolKey(item) === toolKey(operation))), false,
        `${group.id}: unused tools have no invented step links`);
    }
    traversed.push(...used.map(toolKey), ...unused.map(toolKey));
  }
  assert.deepEqual(traversed.sort(), atlas.operations.map(toolKey).sort(), "opening every unused disclosure reveals the complete inventory once");
});

test("every chart wire has covered journey evidence or exact pinned source metadata", () => {
  const cards = overview.strips.flatMap(strip => strip.boxes);
  const cardIds = new Set(cards.map(card => card.id));
  assert.equal(cardIds.size, cards.length, "overview card IDs are unique");
  const coverage = new Map(atlas.chartCoverage.map(item => [item.card, item]));
  assert.deepEqual([...coverage.keys()].sort(), [...cardIds].sort(), "coverage includes every current overview card");
  assert.equal(coverage.size, atlas.chartCoverage.length);
  const groups = new Map(atlas.capabilityGroups.map(group => [group.id, group]));
  const operations = new Map(atlas.operations.map(operation => [toolKey(operation), operation]));
  const resolve = key => {
    const [file, step, extra] = key.split("#");
    assert.equal(extra, undefined, key);
    const flow = flowFiles[file];
    assert.ok(flow?.steps.some(item => item.id === step), key);
    return { flow: flow.id, step };
  };
  for (const item of coverage.values()) {
    nonempty(item.basis, `${item.card}: coverage basis`);
    assert.equal(new Set(item.steps).size, item.steps.length, item.card);
    for (const step of item.steps) resolve(step);
  }
  const wireKeys = atlas.chartWires.map(wire => `${wire.card}:${wire.group}`);
  const chartPairs = atlas.chartWires.flatMap(wire => wire.evidence.map(item => `${wire.card}:${item.step ?? JSON.stringify(item.source)}:${item.operation}`));
  assert.equal(new Set(chartPairs).size, chartPairs.length, "evidence is unique per card, not across independently scoped cards");
  assert.equal(new Set(wireKeys).size, wireKeys.length, "one wire per card/group");
  for (const wire of atlas.chartWires) {
    const covered = coverage.get(wire.card);
    const group = groups.get(wire.group);
    assert.ok(covered, wire.card);
    assert.ok(group, wire.group);
    assert.ok(wire.evidence.length > 0, `${wire.card}:${wire.group}`);
    assert.equal(new Set(wire.evidence.map(item => `${item.step}:${item.operation}`)).size, wire.evidence.length);
    for (const evidence of wire.evidence) {
      if (evidence.step) assert.ok(covered.steps.includes(evidence.step), `${wire.card}: evidence is inside its audited span`);
      assert.ok(group.operations.includes(evidence.operation), `${wire.group}: ${evidence.operation}`);
      const operation = operations.get(evidence.operation);
      if (evidence.step) {
        const target = resolve(evidence.step);
        assert.ok(operation?.journeySteps.some(link => link.flow === target.flow && link.step === target.step),
          `${wire.card}: ${evidence.operation} actually references ${evidence.step}`);
      } else {
        assert.ok(evidence.source, `${wire.card}: source-only evidence names a source`);
        assert.equal(evidence.source.server, operation.server);
        assert.ok(atlas.sources.some(pin => pin.server === evidence.source.server && pin.commit === evidence.source.commit));
        nonempty(evidence.source.path, `${wire.card}: source path`);
        nonempty(evidence.source.symbol, `${wire.card}: source symbol`);
      }
    }
  }
  const expectedMissing = [];
  for (const item of coverage.values()) {
    for (const step of item.steps) {
      for (const missing of atlas.stepCoverage[step]?.missing ?? []) {
        expectedMissing.push({ card: item.card, step, name: missing.name });
      }
    }
    const hasWire = atlas.chartWires.some(wire => wire.card === item.card) || atlas.chartMissing.some(wire => wire.card === item.card);
    if (hasWire) assert.equal(item.empty, undefined, `${item.card}: not an empty card`);
    else assert.ok(["person-only", "no-evidence"].includes(item.empty), `${item.card}: explicit empty reason`);
    if (item.empty === "person-only") {
      assert.ok(item.steps.length > 0, item.card);
      for (const step of item.steps) assert.equal(atlas.stepCoverage[step]?.kind, "person-only", step);
    }
  }
  const canonical = items => items.map(item => JSON.stringify({
    ...item, ...(item.evidence ? { evidence: item.evidence.map(evidence => JSON.stringify(evidence)).sort() } : {}),
  })).sort();
  assert.equal(cards.length, 29, "only the four current strips have coverage");
  assert.ok(expectedMissing.length > 0, "the chart exposes its canonical missing tool calls");
  assert.deepEqual(canonical(atlas.chartMissing), canonical(expectedMissing), "missing wires come only from canonical step coverage");
});

test("source setup splits installation, repository saving and personal coding subscription evidence", () => {
  const repositoryStep = "2-sign-up.json#connect-tesseras-github-repository";
  const codingStep = "2-sign-up.json#connect-lenas-own-claude-subscription";
  for (const [card, step] of [["B8", repositoryStep], ["B9", repositoryStep], ["B10", codingStep]]) {
    assert.deepEqual(atlas.chartCoverage.find(item => item.card === card).steps, [step]);
  }
  const calls = card => atlas.chartWires.filter(wire => wire.card === card).flatMap(wire => wire.evidence.map(item => item.operation));
  assert.deepEqual(calls("B8"), ["instance:read source", "instance:update github/installations",
    "instance:read source/repositories", "instance:update source/repositories"]);
  assert.deepEqual(calls("B9"), ["instance:read source/repositories", "instance:update source/repositories"]);
  assert.deepEqual(new Set(calls("B10")), new Set([
    "instance:read source", "instance:update providers/subscription", "instance:read providers/subscription/<attemptId>",
    "instance:update providers/subscription/code?attempt=<attemptId>",
  ]));
  for (const card of overview.strips.flatMap(strip => strip.boxes).filter(card => card.link)) {
    assert.ok(atlas.chartCoverage.find(item => item.card === card.id).steps.includes(`${card.link.file}#${card.link.step}`),
      `${card.id}: coverage includes its exact authored destination`);
  }
});

test("part wires retain every remaining tool call reference in its primary journey part", () => {
  const chartEvidence = new Set(atlas.chartWires.flatMap(wire => wire.evidence.filter(item => item.step).map(item => `${item.step}:${item.operation}`)));
  const partKeys = atlas.partWires.map(wire => `${wire.part}:${wire.group}`);
  assert.equal(new Set(partKeys).size, partKeys.length, "one unlabelled band entry per part/group");
  const remaining = new Map();
  const actual = [];
  for (const operation of atlas.operations) {
    const group = atlas.capabilityGroups.find(group => group.operations.includes(toolKey(operation)));
    for (const link of operation.journeySteps) {
      const file = Object.keys(flowFiles).find(file => flowFiles[file].id === link.flow);
      const evidence = { step: `${file}#${link.step}`, operation: toolKey(operation) };
      if (chartEvidence.has(`${evidence.step}:${evidence.operation}`)) continue;
      const part = operation.journeyParts[0];
      assert.ok(JOURNEY_PARTS.some(item => item.id === part), toolKey(operation));
      remaining.set(`${evidence.step}:${evidence.operation}`, { part, group: group.id, ...evidence });
    }
  }
  assert.equal(chartEvidence.size + remaining.size, atlas.operations.reduce((count, operation) => count + operation.journeySteps.length, 0),
    "chart and part evidence retain every distinct written journey association");
  for (const wire of atlas.partWires) {
    assert.ok(JOURNEY_PARTS.some(part => part.id === wire.part), wire.part);
    assert.ok(wire.evidence.length > 0, `${wire.part}:${wire.group}`);
    for (const evidence of wire.evidence) {
      const key = `${evidence.step}:${evidence.operation}`;
      assert.equal(chartEvidence.has(key), false, `${key}: already wired to a chart card`);
      const expected = remaining.get(key);
      assert.ok(expected, `${key}: canonical tool call actually references this step`);
      assert.equal(wire.part, expected.part, `${key}: uses primary part rather than an invented Operating placement`);
      assert.equal(wire.group, expected.group, key);
      actual.push(key);
    }
  }
  assert.equal(new Set(actual).size, actual.length, "remaining associations occur exactly once");
  assert.deepEqual(actual.sort(), [...remaining.keys()].sort(), "no referenced tool call is stranded");
});

test("credit source proof adds no journey reference and removed chart references return to part bands", () => {
  const credit = atlas.chartWires.find(wire => wire.card === "B4" && wire.group === "billing-and-credit");
  assert.deepEqual(credit.evidence.find(item => item.operation === "account:redeem_code"), {
    operation: "account:redeem_code",
    source: {
      server: "account",
      commit: "0c2e92404b6e5ca00320706abfe8d20d9cd51c6a",
      path: "cmd/dashboard/src/agent/mcp.rs",
      symbol: "tools",
    },
  });
  assert.deepEqual(atlas.operations.find(operation => toolKey(operation) === "account:redeem_code").journeySteps, []);
  for (const step of [
    "10-collaboration-adapt.json#save-what-is-already-being-acted-on",
    "10-collaboration-adapt.json#recover-the-same-knowledge-from-another-client",
  ]) {
    assert.ok(atlas.partWires.some(wire => wire.evidence.some(evidence => evidence.step === step)), step);
    assert.equal(atlas.chartWires.some(wire => wire.evidence.some(evidence => evidence.step === step)), false, step);
  }
  assert.equal(atlas.chartCoverage.some(item => /^(A|C3$|E5$|E6$)/.test(item.card)), false);
});

test("tool map routes preserve subset scope only in tools and keep global tool detail clean", () => {
  for (const group of [...atlas.capabilityGroups, { id: "metadata" }]) {
    for (const scope of [undefined, "unreferenced"]) {
      const hash = groupHash(group.id, scope);
      const view = parseIndexHash(hash);
      assert.equal(view.tab, "tools");
      assert.equal(view.group, group.id);
      assert.equal(view.groupScope, scope);
      assert.equal(view.tool, undefined);
      assert.equal(indexHash(view), hash);
      const away = parseIndexHash(indexHash({ ...view, tab: "flows" }));
      assert.equal(away.group, undefined);
      assert.equal(away.groupScope, undefined);
    }
  }
  for (const operation of atlas.operations) {
    const view = parseIndexHash(toolHash(operation));
    assert.equal(view.group, undefined);
    assert.equal(view.groupScope, undefined);
  }
  assert.equal(parseIndexHash(groupHash("")).group, undefined);
});
