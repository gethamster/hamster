import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import test from "node:test";
import { JOURNEY_PARTS, MAP_STATE_NAMES, OPERATION_KINDS } from "./MapLanguage.mjs";
import { buildToolIndex, toolException, toolKey, toolLabel } from "./mcp-surface-index.mjs";
import { parseIndexHash } from "./mcp-apps-index.mjs";
import { buildJourneyFlow, deriveCallPayload, validatePayloadSchemas, FLOW_KINDS } from "./journey-flow.mjs";
import { parseEvalCatalog } from "./eval-catalog.mjs";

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
const evals = ["collaboration", "invite", "learning", "team"].flatMap(name => parseEvalCatalog(
  readFileSync(new URL(`../../docs/${name}-eval-contracts.md`, import.meta.url), "utf8"),
  readFileSync(new URL(`../../evals/${name}/results.md`, import.meta.url), "utf8")));

const cards = overview.strips.flatMap(group => group.boxes);
const groups = overview.strips.map(group => ({ id: group.id, name: group.name ?? group.id, side: Boolean(group.optional), actions: group.boxes.map(box => box.id) }));
const map = atlas.flowMap;
const journeyReferences = value => {
  if (!value || typeof value !== "object") return [];
  if (value.kind === "journey") return [value];
  return Object.values(value).flatMap(journeyReferences);
};

function checkReferences(references, context) {
  assert.ok(Array.isArray(references) && references.length > 0, `${context}: references`);
  for (const reference of references) {
    if (reference.kind === "journey") {
      const flow = flowFiles[reference.file];
      assert.ok(flow?.steps.some(step => step.id === reference.step), `${context}: ${reference.file}#${reference.step}`);
      if (reference.platform) assert.ok(flow.observed?.[reference.platform]?.some(entry => entry.step === reference.step),
        `${context}: explicit recording pointer belongs to this step and platform`);
    } else {
      assert.equal(reference.kind, "source", context);
      assert.ok(atlas.sources.some(source => source.server === reference.server && source.commit === reference.commit),
        `${context}: registered source pin`);
      nonempty(reference.path, `${context}: source path`);
      assert.ok(!reference.path.startsWith("/") && !reference.path.split("/").includes(".."), context);
    }
  }
}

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
  assert.deepEqual([...new Set(atlas.sources.map(source => source.server))].sort(), ["account", "instance"]);
  assert.equal(new Set(atlas.sources.map(source => `${source.server}:${source.commit}`)).size, atlas.sources.length,
    "each server/commit provenance pin is unique");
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
    account: 37,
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
  }
  assert.equal(toolLabel({ surface: "path", verb: "read", path: "projects/<project>/threads/<thread>[?limit=50]" }),
    "read projects/<project>/threads/<thread>");
  assert.equal(toolException({ availability: ["notLiveYet"], kind: "destructive" }), MAP_STATE_NAMES.notLiveYet);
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
    assert.equal(Object.values(map.actions).some(action => [action, ...action.otherPaths].some(route => route.moves.some(move =>
      move.kind === "missing" && journeyReferences(move).some(reference =>
        `${reference.file}#${reference.step}` === item.step)))), false, item.step);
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

test("every action has one flat flow record and one canonical group membership", () => {
  const ids = cards.map(card => card.id);
  assert.equal(new Set(ids).size, ids.length);
  assert.deepEqual(Object.keys(map.actions).sort(), [...ids].sort());
  assert.deepEqual(groups.flatMap(group => group.actions), ids);
  for (const [id, action] of Object.entries(map.actions)) {
    for (const field of ["label", "actor", "surface", "variants"]) {
      assert.equal(Object.hasOwn(action, field), false, `${id}: no duplicate identity or alternate conversation`);
    }
    assert.ok(action.moves.length > 0, id);
    assert.ok(Array.isArray(action.findings), id);
    assert.ok(Array.isArray(action.otherPaths), id);
    assert.ok(Array.isArray(action.evalIds), id);
    assert.equal(new Set(action.evalIds).size, action.evalIds.length, id);
    for (const evalId of action.evalIds) {
      assert.ok(evalLabels.has(evalId) || map.evalReferences?.[evalId], `${id}: registered ${evalId}`);
    }
  }
});

test("main and other-path moves retain referenced facts, never copied classifications or conversations", () => {
  const operations = new Map(atlas.operations.map(operation => [toolKey(operation), operation]));
  const places = new Map(map.places.map(place => [place.id, place.label]));
  assert.equal(places.size, map.places.length, "unique place IDs");
  for (const place of map.places) nonempty(place.label, place.id);
  const checkVerification = (verification, context) => {
    assert.ok(["holds", "unproven", "wrong"].includes(verification.status), context);
    nonempty(verification.reason, context);
    checkReferences(verification.references, context);
  };
  for (const [id, action] of Object.entries(map.actions)) {
    const hasJourney = Boolean(cards.find(card => card.id === id).link);
    assert.equal(Object.hasOwn(action, "conversation"), false, `${id}: source stays at its existing journey`);
    const allMoves = [action, ...action.otherPaths].flatMap(route => route.moves);
    assert.equal(new Set(allMoves.map(move => move.id)).size, allMoves.length, `${id}: unique main/other move ties`);
    for (const route of [action, ...action.otherPaths]) {
      const calls = route.moves.filter(move => move.kind === "call").map(move => move.call);
      for (const move of route.moves) {
        nonempty(move.id, id);
        checkReferences(move.references, `${id}/${move.id}`);
        for (const field of ["reach", "class", "flowKind"]) assert.equal(Object.hasOwn(move, field), false, `${id}: raw facts, not derived class`);
        if (move.verification) checkVerification(move.verification, `${id}/${move.id}`);
        if (move.kind !== "call") assert.equal(Object.hasOwn(move, "call"), false, `${id}: person/system never invokes tools`);
        if (move.kind === "person") {
          assert.ok(move.place === null || places.has(move.place), `${id}: registered place`);
          assert.ok([null, "ours", "outside", "client"].includes(move.owner), id);
          assert.equal(typeof move.mustBeBrowser, "boolean", id);
          if (move.place && !move.entry) assert.ok(move.verification, `${id}/${move.id}: external fact has a verification verdict`);
          if (move.mustBeBrowser) checkReferences(Array.isArray(move.rule) ? move.rule : [move.rule], `${id}: browser rule`);
          if (move.mcpPath) {
            assert.ok([true, false, null, undefined].includes(move.mcpPath.available), id);
            checkReferences(move.mcpPath.references, `${id}: equivalent tool path`);
            for (const operation of move.mcpPath.operations) assert.ok(operations.has(operation), `${id}: ${operation}`);
          }
          for (const subact of move.subacts ?? []) checkReferences(subact.references, `${id}/${subact.id}`);
        } else if (move.kind === "call") {
          const call = move.call;
          assert.ok(operations.has(call.operation), `${id}: ${call.operation}`);
          checkReferences(call.references, id);
          assert.ok(call.references.some(reference => reference.kind === "source"), id);
          if (hasJourney) assert.ok(call.references.some(reference => reference.kind === "journey"),
            `${id}: only unlinked source-guided actions may lack an authored call tie`);
          if (call.runs) {
            assert.ok(operations.has(call.runs), id);
            assert.equal(calls.some(other => other.operation === call.runs), false, `${id}: wrapper is not a second backend invocation`);
          }
        }
      }
      for (const finding of route.findings ?? []) {
        checkReferences(finding.references, `${id}/${finding.id}`);
        if (finding.verification) checkVerification(finding.verification, `${id}/${finding.id}`);
        if (finding.move) assert.ok(route.moves.some(move => move.id === finding.move || move.subacts?.some(subact => subact.id === finding.move)), id);
        if (finding.call) assert.ok(operations.has(finding.call), id);
        for (const other of finding.with ?? []) assert.ok(map.actions[other], id);
      }
    }
    for (const path of action.otherPaths) {
      nonempty(path.id, id);
      nonempty(path.name, id);
      if (path.references) checkReferences(path.references, `${id}/${path.id}`);
      assert.ok(Array.isArray(path.moves), id);
      for (const field of ["kind", "reach", "class", "couldBe"]) assert.equal(Object.hasOwn(path, field), false, `${id}/${path.id}: derive from its moves`);
    }
  }
});

test("the flat model opens every action and preserves exact existing journey destinations", () => {
  const model = buildJourneyFlow({
    map, groups, actions: cards, actors: overview.actors, surfaces: overview.surfaces, catalog: atlas, flowFiles, evals,
  });
  assert.equal(model.actions.length, cards.length);
  for (const card of cards) {
    const action = model.byId[card.id];
    assert.equal(action.opens, true, card.id);
    assert.equal(action.conversationHole === "no-journey" && Boolean(action.journey), false,
      `${card.id}: No journey and Open the journey never coexist`);
    if (action.conversationHole === "no-chat") assert.ok(action.journey, `${card.id}: missing chat belongs to a real journey`);
    assert.equal(action.mainKinds.includes("no-journey"), action.conversationHole === "no-journey", card.id);
    assert.equal(action.mainKinds.includes("no-chat"), action.conversationHole === "no-chat", card.id);
    assert.equal(action.label, card.label, card.id);
    assert.equal(action.actorId, card.actor, card.id);
    assert.deepEqual(action.calls.tools.map(toolKey),
      [...new Set(map.actions[card.id].moves.filter(move => move.kind === "call").map(move => move.call.operation))], card.id);
    assert.deepEqual(action.evals.map(entry => entry.id), map.actions[card.id].evalIds, card.id);
    if (!card.link) assert.deepEqual(action.conversation, [], `${card.id}: unlinked actions borrow no recording`);
    for (const conversation of action.conversation) {
      assert.equal(conversation.file, card.link.file, card.id);
      assert.equal(conversation.step, card.link.step, card.id);
      const step = flowFiles[card.link.file].steps.find(step => step.id === card.link.step);
      const source = conversation.source;
      if (source.kind === "recorded") {
        const entry = flowFiles[card.link.file].observed[source.platform][source.index];
        assert.equal(entry.step, card.link.step, card.id);
        assert.equal(Boolean(entry.blocked), false, card.id);
        const pointer = journeyReferences(map.actions[card.id]).find(reference =>
          reference.file === card.link.file && reference.step === card.link.step && reference.platform);
        if (pointer) assert.equal(source.platform, pointer.platform, `${card.id}: the audited recording pointer is exact`);
        else {
          assert.equal(Boolean(entry.setup), false, card.id);
          assert.equal(entry.departs, null, card.id);
        }
        assert.equal(conversation.who, entry.who, card.id);
        assert.equal(conversation.cast, source.platform, card.id);
        assert.deepEqual(conversation.screens, entry.screens, `${card.id}: one recording verbatim, never merged`);
      } else {
        assert.equal(source.kind, "authored", card.id);
        assert.deepEqual(conversation.screens, step.screens, `${card.id}: exact authored screens`);
      }
    }
    if (card.link) {
      const destination = parseIndexHash(action.journey.href);
      assert.equal(destination.flow, flowFiles[card.link.file].id, card.id);
      assert.equal(destination.step, flowFiles[card.link.file].steps.findIndex(step => step.id === card.link.step) + 1, card.id);
    }
  }
  for (const id of ["B3", "B11", "D5"]) assert.equal(model.byId[id].conversationHole, null, `${id}: native work is not missing chat`);
  assert.equal(model.byId.D1.conversationHole, "no-chat");
  assert.ok(model.byId.D1.journey, "D1 retains its real journey while honestly marking missing chat");
});

test("totals, chip counts and matrix cells recount actual flat moves", () => {
  const model = buildJourneyFlow({
    map, groups, actions: cards, actors: overview.actors, surfaces: overview.surfaces, catalog: atlas, flowFiles, evals,
  });
  const moves = model.actions.flatMap(action => action.moves);
  assert.equal(model.totals.actions, cards.length);
  assert.equal(model.totals.calls, moves.filter(move => move.kind === "call").length);
  assert.equal(model.totals.trips, moves.filter(move => ["direct-link", "by-hand"].includes(move.flowKind)).length);
  assert.equal(model.totals.byHand, moves.filter(move => move.flowKind === "by-hand").length);
  assert.equal(model.totals.client, moves.filter(move => move.flowKind === "client").length);
  for (const [kind, count] of Object.entries(model.chipCounts)) {
    assert.equal(count, model.actions.filter(action =>
      new Set([...action.mainKinds, ...action.alternativeKinds]).has(kind)).length, kind);
  }
  assert.deepEqual(model.matrix.rows.map(row => row.id), model.actions.map(action => action.id));
  const definitions = new Map(map.places.map(place => [place.id, place]));
  function leaves(id) {
    const place = definitions.get(id);
    return [...new Set(place.placeIds ? place.placeIds.flatMap(leaves) : [id])];
  }
  for (const row of model.matrix.rows) {
    const expected = new Map(), potentials = new Map();
    const raw = map.actions[row.id];
    const add = (target, column, ref) => target.set(column, [...(target.get(column) ?? []), ref]);
    for (const route of [{ moves: raw.moves }, ...(raw.otherPaths ?? [])]) for (const move of route.moves) {
      const ref = { id: move.id, main: route.id === undefined, ...(route.id === undefined ? {} : { path: route.id }) };
      if (move.kind === "call") add(expected, move.call.operation, ref);
      if (move.kind !== "person" || move.entry || !move.place || !move.owner || move.verification?.status !== "holds") continue;
      for (const leaf of leaves(move.place)) add(expected, `place:${leaf}`, ref);
      if (move.owner === "ours" &&
        !move.mustBeBrowser && move.verification.available !== false && move.verification.available !== null &&
        move.mcpPath?.available === true && move.mcpPath.operations.length > 0) {
        for (const operation of new Set(move.mcpPath.operations)) add(potentials, operation, ref);
      }
    }
    assert.deepEqual(Object.keys(row.cells).sort(), [...new Set([...expected.keys(), ...potentials.keys()])].sort(), row.id);
    for (const [column, cell] of Object.entries(row.cells)) {
      assert.deepEqual(cell.moveRefs, expected.get(column) ?? [], `${row.id}/${column}: raw actual move ties`);
      assert.deepEqual(cell.potentialRefs, potentials.get(column) ?? [], `${row.id}/${column}: raw available equivalent ties`);
      assert.deepEqual(cell.moves, cell.moveRefs.map(move => move.id));
      assert.equal(cell.count, cell.moveRefs.length, "potential crossings never count as invocations");
      assert.equal(cell.main, cell.moveRefs.filter(move => move.main).length);
      assert.equal(cell.other, cell.moveRefs.filter(move => !move.main).length);
      assert.deepEqual(cell.findings, row.action.findings.filter(finding =>
        finding.verification?.status === "holds" && finding.call === column &&
        cell.moveRefs.some(move => move.path === finding.path && (!finding.move || move.id === finding.move))),
      `${row.id}/${column}: findings retain only actual move ties`);
      const missing = row.action.missingMcpPaths.some(item => cell.moves.includes(item.move));
      assert.equal(cell.state, cell.count === 0 ? "potential"
        : column.startsWith("place:") ? missing ? "missing" : "person" : "call");
      if (column.startsWith("place:")) {
        const placeId = column.slice("place:".length);
        assert.equal(definitions.get(placeId).placeIds, undefined, "only canonical leaves have columns");
        assert.ok(row.action.exitPlaces.some(place => place.place === placeId));
      }
    }
  }
  for (const column of model.matrix.columns) {
    const count = model.matrix.rows.filter(row => (row.cells[column.id]?.count ?? 0) > 0).length;
    assert.equal(column.count, count, `${column.id}: distinct actions, not occurrences or equivalents`);
    assert.equal(model.matrix.totals[column.id], count, column.id);
    assert.equal(column.main, model.matrix.rows.reduce((sum, row) => sum + (row.cells[column.id]?.main ?? 0), 0));
    assert.equal(column.other, model.matrix.rows.reduce((sum, row) => sum + (row.cells[column.id]?.other ?? 0), 0));
    if (column.kind === "place") {
      assert.equal(column.label, definitions.get(column.id.slice("place:".length)).label);
      for (const row of model.matrix.rows.filter(row => row.cells[column.id])) {
        assert.equal(column.exitGroup, row.action.exitPlaces.find(place => `place:${place.place}` === column.id).group);
      }
    }
  }
});

test("verified role-changing person moves retain their available equivalents", () => {
  const model = buildJourneyFlow({
    map, groups, actions: cards, actors: overview.actors, surfaces: overview.surfaces, catalog: atlas, flowFiles, evals,
  });
  for (const [id, pathId] of [["C1", "team-m07"], ["C5", "team-m18"]]) {
    const action = model.byId[id], row = model.matrix.rows.find(row => row.id === id);
    const path = action.otherPaths.find(path => path.id === pathId);
    const move = path.moves.find(move => move.id === pathId);
    assert.equal(move.flowKind, "by-hand");
    assert.equal(move.mcpPath.available, true);
    for (const tool of move.mcpPath.operations) {
      const operation = toolKey(tool), cell = row.cells[operation];
      assert.ok(cell.potentialRefs.some(ref => ref.id === move.id && ref.path === pathId && !ref.main),
        `${id}/${operation}: per-move authority establishes the potential`);
      assert.equal(cell.moveRefs.some(ref => ref.id === move.id), false, "a person move is never an invocation");
      assert.equal(action.calls.tools.some(tool => toolKey(tool) === operation), false, "no pane call is invented");
      assert.ok(Object.values(row.cells).filter(cell => cell.column.startsWith("place:"))
        .some(cell => cell.title.includes(`Could be: ${move.mcpPath.operations.map(toolLabel).join(", ")}`)));
    }
  }
});

test("verified main and other moves alone supply card marks and independently recounted out-of-bot counts", () => {
  const model = buildJourneyFlow({
    map, groups, actions: cards, actors: overview.actors, surfaces: overview.surfaces, catalog: atlas, flowFiles, evals,
  });
  const kinds = FLOW_KINDS.filter(kind => kind.family === "out").map(kind => kind.id);
  const total = Object.fromEntries(kinds.map(kind => [kind, { main: 0, other: 0, cards: 0, mainCards: 0, otherOnlyCards: 0 }]));
  for (const action of model.actions) {
    const expectedMarks = new Map();
    const counts = Object.fromEntries(kinds.map(kind => [kind, { main: 0, other: 0, cards: 0, mainCards: 0, otherOnlyCards: 0 }]));
    for (const route of [{ moves: action.moves }, ...action.otherPaths]) for (const move of route.moves) {
      if (move.verification?.status !== "holds") assert.equal(move.flowKind, null, `${action.id}/${move.id}: unproven/wrong is not lit`);
      if (!move.flowKind) continue;
      assert.equal(move.kind, "person");
      assert.equal(move.verification.status, "holds");
      assert.ok(move.place && move.placeLabel, `${action.id}: named place`);
      if (move.flowKind === "by-hand") {
        assert.equal(move.owner, "ours");
        assert.equal(move.mustBeBrowser, false);
        assert.equal(move.mcpPath.available, true);
        assert.ok(move.mcpPath.operations.length > 0, "By hand requires an available catalog path");
      }
      const main = route.id === undefined;
      counts[move.flowKind][main ? "main" : "other"]++;
      const key = `${move.flowKind}:${move.place}`;
      const mark = expectedMarks.get(key) ?? { kind: move.flowKind, place: move.place, placeLabel: move.placeLabel, main: false, operations: [] };
      mark.main ||= main;
      for (const operation of move.mcpPath?.operations ?? []) {
        if (!mark.operations.some(other => toolKey(other) === toolKey(operation))) mark.operations.push(operation);
      }
      expectedMarks.set(key, mark);
    }
    assert.deepEqual(action.outOfBotMarks, [...expectedMarks.values()], `${action.id}: marks require verified move facts`);
    for (const kind of kinds) {
      const count = counts[kind];
      count.cards = Number(count.main + count.other > 0);
      count.mainCards = Number(count.main > 0);
      count.otherOnlyCards = Number(count.main === 0 && count.other > 0);
      assert.deepEqual(action.outOfBotCounts[kind], count, `${action.id}/${kind}: main/other/card counts`);
      for (const key of Object.keys(count)) total[kind][key] += count[key];
    }
    for (const missing of action.missingMcpPaths) {
      const route = missing.main ? action : action.otherPaths.find(path => path.id === missing.path);
      const move = route.moves.find(move => move.id === missing.move);
      assert.equal(move.verification.status, "holds");
      assert.equal(move.flowKind, null, "a missing equivalent is not a By hand claim");
      assert.ok(move.mcpPath?.available === false || move.verification.available === false,
        `${action.id}/${move.id}: unknown availability stays neutral, not Not reachable`);
    }
  }
  assert.deepEqual(model.outOfBotCounts, total, "global counts are derived, not hand-maintained totals");
});

test("ownership exits retain unavailable hosted invitation and Source branches without changing classifications", () => {
  const model = buildJourneyFlow({
    map, groups, actions: cards, actors: overview.actors, surfaces: overview.surfaces, catalog: atlas, flowFiles, evals,
  });
  for (const [actionId, pathId] of [["C1", "hosted-instance-only"], ["B9", "non-admin"], ["B9", "our-git"]]) {
    const action = model.byId[actionId];
    const path = action.otherPaths.find(path => path.id === pathId);
    assert.ok(path, `${actionId}/${pathId}: authoritative alternative exists`);
    assert.equal(path.moves.filter(move => move.flowKind === "direct-link").length, 0);
    assert.equal(path.moves.filter(move => move.flowKind === "by-hand").length, 0);
    assert.ok(action.exitPlaces.some(place => place.group === "on-platform-off-bot" && place.pathNames.includes(path.name)));
    assert.ok(model.exitChips.find(chip => chip.id === "on-platform-off-bot").actionIds.includes(actionId));
    const row = model.matrix.rows.find(row => row.id === actionId);
    for (const move of path.moves.filter(move => move.kind === "person" && move.place && !move.entry && move.verification?.status === "holds" && move.owner)) {
      const place = map.places.find(place => place.id === move.place);
      for (const id of place.placeIds ?? [place.id]) {
        assert.ok(row.cells[`place:${id}`].moveRefs.some(ref => ref.id === move.id && ref.path === pathId && !ref.main));
      }
      for (const cell of Object.values(row.cells)) {
        assert.equal(cell.potentialRefs.some(ref => ref.path === pathId && ref.id === move.id), false, `${actionId}/${pathId}: unavailable is not potential`);
        if (!cell.column.startsWith("place:")) assert.equal(cell.moveRefs.some(ref => ref.path === pathId && ref.id === move.id), false);
      }
    }
  }
  const invitation = model.byId.C1;
  const privatePath = invitation.otherPaths.find(path => path.id === "self-hosted-private-invitation");
  assert.equal(privatePath.moves.filter(move => move.flowKind === "direct-link").length, 1);
  const peoplePlace = invitation.exitPlaces.find(place => place.place === "studio-people");
  assert.equal(peoplePlace.group, "on-platform-off-bot");
  assert.deepEqual(peoplePlace.pathNames, [privatePath.name]);
  assert.equal(invitation.exitPlaces.filter(place => place.place === "studio-people").length, 1);
  for (const chip of model.exitChips) {
    const expected = model.actions.filter(action => action.exitPlaces.some(place => place.group === chip.id)).map(action => action.id);
    assert.deepEqual(chip.actionIds, expected);
    assert.equal(chip.count, expected.length);
  }
});

test("recipient and requester reads retain their distinct visibility projections", () => {
  const read = id => map.actions[id].moves.find(move => move.kind === "call" && move.call.operation.startsWith("instance:read ")).call;
  const recipient = read("E2"), requester = read("E4");
  const recipientFields = deriveCallPayload(atlas.payloadSchemas, recipient.operation, recipient.selection).outputFields;
  const requesterFields = deriveCallPayload(atlas.payloadSchemas, requester.operation, requester.selection).outputFields;
  assert.ok(recipientFields.includes("teammateAsk"));
  assert.ok(recipientFields.includes("inputRequests"));
  assert.equal(recipientFields.includes("result"), false);
  assert.ok(requesterFields.includes("result"));
  assert.equal(requesterFields.includes("teammateAsk"), false);
  assert.equal(requester.selection.refusal, undefined);
});

test("every primary call resolves source-backed fields from one shared schema", () => {
  validatePayloadSchemas(atlas.payloadSchemas, atlas.sources);
  for (const action of Object.values(map.actions)) {
    for (const move of action.moves.filter(move => move.kind === "call")) {
      const { operation, selection } = move.call;
      assert.equal(Object.hasOwn(move.call, "payload"), false);
      const payload = deriveCallPayload(atlas.payloadSchemas, operation, selection);
      const schema = atlas.payloadSchemas.operations[operation];
      const tool = atlas.payloadSchemas.tools[schema.toolSchema];
      assert.equal(payload.name, [schema.method, schema.path].filter(value => value !== null).join(" "));
      assert.deepEqual(payload.inputFields, tool.inputs.filter(field => field.required
        || schema.routeInputs?.some(input => input.name === field.name && input.required)
        || selection.optionalInputs?.includes(field.name))
        .filter(field => schema.path === null || field.name !== "path").map(field => field.name));
      const variant = selection.refusal ? schema.refusals[selection.refusal] : schema.resultVariants[selection.result];
      assert.ok(payload.outputFields.length <= 6);
      for (const name of payload.outputFields) assert.ok(variant.fields.some(field => field.name === name && !field.conditional));
      if (selection.refusal) {
        assert.equal(payload.getsBack, undefined);
        assert.ok(payload.refused.startsWith(variant.code));
      } else {
        assert.equal(payload.refused, undefined);
        const remainder = variant.fields.length - payload.outputFields.length;
        if (remainder && !variant.fields.some(field => field.conditional)) assert.ok(payload.getsBack.endsWith(` +${remainder}`));
      }
    }
  }
});

test("root, repository and subscription projections omit fields belonging to other source branches", () => {
  const root = deriveCallPayload(atlas.payloadSchemas, "instance:read /", { result: "success" });
  assert.deepEqual(root.outputFields, ["uri", "ontology", "knowledgeTypes", "untrusted"]);
  assert.equal(root.getsBack, "uri, ontology, knowledgeTypes, untrusted");
  for (const name of ["source", "suggestion", "pendingMessages"]) {
    assert.equal(atlas.payloadSchemas.operations["instance:read /"].resultVariants.success.fields.find(field => field.name === name).conditional, true);
  }
  for (const operation of ["instance:read source/repositories", "instance:update source/repositories"]) {
    const schema = atlas.payloadSchemas.operations[operation].resultVariants.success;
    assert.equal(schema.fields.some(field => ["mustConnectGitHub", "connectStep"].includes(field.name)), false);
    assert.equal(schema.fields.find(field => field.name === "waiting").conditional, true);
    const result = deriveCallPayload(atlas.payloadSchemas, operation, { result: "success" });
    assert.equal(result.outputFields.includes("waiting"), false);
    assert.doesNotMatch(result.getsBack, /\+\d/, "unobserved waiting state has no fixed remainder");
  }
  const attempt = map.actions.B10.moves.find(move => move.id === "read-attempt").call;
  assert.equal(attempt.selection.result, "connected");
  const connected = deriveCallPayload(atlas.payloadSchemas, attempt.operation, attempt.selection);
  assert.deepEqual(connected.outputFields, ["status"]);
  assert.equal(connected.getsBack, "status");
});

test("payload projections retain only mapped outcomes and the concrete Capture working shape", () => {
  const selected = new Map();
  for (const action of Object.values(map.actions)) {
    for (const route of [action, ...action.otherPaths]) {
      for (const move of route.moves.filter(move => move.kind === "call")) {
        const { operation, selection } = move.call;
        const outcomes = selected.get(operation) ?? { results: new Set(), refusals: new Set() };
        if (selection.result) outcomes.results.add(selection.result);
        if (selection.refusal) outcomes.refusals.add(selection.refusal);
        selected.set(operation, outcomes);
      }
    }
  }
  selected.get("instance:capture").results.add("working");
  assert.deepEqual(Object.keys(atlas.payloadSchemas.operations).sort(), [...selected.keys()].sort());
  for (const [operation, outcomes] of selected) {
    const schema = atlas.payloadSchemas.operations[operation];
    assert.deepEqual(Object.keys(schema.resultVariants).sort(), [...outcomes.results].sort());
    assert.deepEqual(Object.keys(schema.refusals).sort(), [...outcomes.refusals].sort());
  }
});

test("creation outcomes render authorization, payment and pending shapes without card-specific labels", () => {
  const project = (card, id) => {
    const call = map.actions[card].moves.find(move => move.id === id).call;
    return deriveCallPayload(atlas.payloadSchemas, call.operation, call.selection);
  };
  const authorization = project("B1", "authorization-attempt");
  const payment = project("B5", "first-create");
  const pending = project("B11", "funded-create");
  assert.match(authorization.refused, /^invalid_token\b/);
  assert.match(payment.refused, /^payment_required\b/);
  assert.ok(payment.outputFields.includes("next_action.url"));
  assert.equal(payment.outputFields.includes("setupUrl"), false);
  assert.equal(payment.inputFields.includes("requestId"), false);
  assert.equal(payment.getsBack, undefined);
  assert.equal(pending.refused, undefined);
  assert.ok(pending.outputFields.includes("instanceId"));
  assert.ok(pending.outputFields.includes("state"));
  assert.equal(pending.inputFields.includes("requestId"), false, "retry instructions do not establish a client-sent requestId");
  assert.deepEqual(pending.inputFields, payment.inputFields, "the funded retry retains only the proven initial arguments");
});

test("path calls name their path once while retaining body and named-tool inputs", () => {
  for (const name of ["read", "create", "update"]) {
    const inputs = atlas.payloadSchemas.tools[`instance:${name}`].inputs;
    assert.deepEqual(inputs.map(field => field.name), name === "read" ? ["path"] : ["path", "body"]);
    assert.equal(inputs[0].required, true);
    if (name !== "read") {
      assert.equal(inputs[1].type, "string");
      assert.equal(inputs[1].required, false);
    }
  }
  const projection = (card, move) => {
    const call = map.actions[card].moves.find(item => item.id === move).call;
    return deriveCallPayload(atlas.payloadSchemas, call.operation, call.selection);
  };
  assert.deepEqual(projection("D1", "move-3").inputFields, []);
  assert.equal(map.actions.D1.moves.find(move => move.id === "move-3").call.runs, "instance:read threads");
  assert.deepEqual(projection("D8", "move-3").inputFields, ["thread_id"]);
  const capture = projection("E7", "capture");
  for (const name of ["rationale", "context", "project"]) assert.equal(capture.inputFields.includes(name), false);
  assert.equal(capture.outputFields.includes("result"), false, "unobserved return status does not imply completion");
  assert.doesNotMatch(capture.getsBack, /\+\d/);
  assert.equal(capture.outputFields.includes("untrusted"), false, "working responses do not carry an untrusted designation");
  const workingCapture = deriveCallPayload(atlas.payloadSchemas, "instance:capture", { result: "working" });
  assert.equal(workingCapture.outputFields.includes("untrusted"), false);
  assert.equal(atlas.payloadSchemas.operations["instance:capture"].resultVariants.working.fields.some(field => field.name === "untrusted"), false);
  assert.ok(workingCapture.outputFields.includes("progress"));
  assert.ok(workingCapture.outputFields.includes("pollAfterMs"));
  assert.ok(workingCapture.outputFields.includes("studioUrl"));
  assert.doesNotMatch(workingCapture.getsBack, /\+\d/);
  const invite = projection("C1", "move-2");
  assert.ok(invite.inputFields.includes("teammates[].email"));
  assert.equal(invite.inputFields.includes("teammates[].role"), false);
  assert.equal(invite.inputFields.includes("sendAgain"), false);
  assert.deepEqual(projection("E3", "send-answer").inputFields, []);
  assert.equal(projection("E3", "send-answer").sends, undefined);
  const save = map.actions.B9.moves.find(move => move.call?.operation === "instance:update source/repositories").call;
  const saved = deriveCallPayload(atlas.payloadSchemas, save.operation, save.selection);
  assert.deepEqual(saved.inputFields, ["body"]);
  assert.equal(saved.sends, "body");
  assert.equal(map.actions.B12.moves.some(move => move.kind === "call"), false);
});

test("payload mutations reject invented wire names, refusal codes, sources and optional selections", () => {
  for (const mutate of [
    schemas => { schemas.tools["account:create_instance"].inputs[0].name = "madeUpInput"; },
    schemas => { schemas.operations["account:create_instance"].resultVariants.pending.fields[0].name = "madeUpOutput"; },
    schemas => { schemas.operations["account:create_instance"].refusals.payment_required.code = "made_up_refusal"; },
    schemas => { schemas.tools["account:create_instance"].inputs[0].witnessRefs = ["missing:schema"]; },
    schemas => { schemas.operations["account:create_instance"].sourceRefs = ["missing-witness"]; },
    schemas => { schemas.tools["account:create_instance"].sourceRefs = ["missing-witness"]; },
    schemas => { schemas.tools["account:create_instance"].inputs[0].witnessRefs = ["operations:account:create_instance"]; },
    schemas => { schemas.operations["instance:read /"].resultVariants.success.conditionalFields = ["source"]; },
    schemas => { Object.values(schemas.witnesses)[0].commit = "unpinned"; },
  ]) {
    const schemas = structuredClone(atlas.payloadSchemas);
    mutate(schemas);
    assert.throws(() => validatePayloadSchemas(schemas, atlas.sources), /payload/);
  }
  assert.throws(() => deriveCallPayload(atlas.payloadSchemas, "account:create_instance", {
    result: "pending", optionalInputs: ["setupUrl"],
  }), /invalid optional input/);
  assert.throws(() => deriveCallPayload(atlas.payloadSchemas, "account:create_instance", {
    result: "pending", optionalInputs: ["slug"],
  }), /invalid optional input/);
  assert.throws(() => deriveCallPayload(atlas.payloadSchemas, "account:create_instance", { result: "missing" }), /unknown payload outcome/);
  assert.throws(() => deriveCallPayload(atlas.payloadSchemas, "account:create_instance", { result: "pending", refusal: "invalid_token" }), /select one/);
});

test("source setup and manual merge never inherit unrelated inventory calls", () => {
  const calls = id => map.actions[id].moves.filter(move => move.kind === "call").map(move => move.call.operation);
  assert.deepEqual(calls("D5"), []);
  assert.ok(calls("B8").includes("instance:update github/installations"));
  assert.equal(calls("B8").some(key => /(?:read|update) source\/repositories/.test(key)), false);
  assert.ok(calls("B9").includes("instance:update source/repositories"));
  assert.ok(calls("B10").includes("instance:update providers/subscription"));
  assert.equal(atlas.operations.find(operation => toolKey(operation) === "instance:update source/repositories").kind, "write");
});



test("conversation selection prefers authored chat and otherwise keeps one complete same-path recording", () => {
  const authored = [{ chat: [{ from: "person", text: "Authored request." }, { from: "bot", text: "Authored answer." }] }];
  const recorded = [{ chat: [{ from: "person", text: "Recorded request, verbatim." }, { from: "bot", text: "Recorded answer, verbatim." }] }];
  const good = {
    step: "request", who: "Marcus", screens: recorded, departs: null,
    recorded: { at: "2026-11-11", on: "hosted" },
  };
  const build = ({ screens = [], observed = {}, actor = "bot", cast = "claude", platform, linked = true } = {}) => {
    const link = { file: "1-example.json", step: "request" };
    return buildJourneyFlow({
      actions: [{ id: "X", label: "Example", actor, built: true, proof: "unproven", ...(linked ? { link } : {}) }],
      groups: [{ id: "example", name: "Example", actions: ["X"] }],
      actors: ["bot", "system", "you"].map(id => ({ id, label: id })),
      surfaces: [{ id: "bot", label: "Bot" }, { id: "studio", label: "Studio" }],
      catalog: { operations: [], sources: [], capabilityGroups: [], payloadSchemas: { tools: {}, operations: {}, witnesses: {} } },
      map: { places: [], actions: { X: {
        moves: [
          ...(actor === "bot" ? [{ id: "request", kind: "person", actor: "you", surface: "bot", text: "Ask the bot.",
            place: null, owner: null, mustBeBrowser: false, mcpPath: null, references: [{ kind: "journey", ...link }] }] : []),
          { id: "move", kind: actor === "system" ? "system" : "handoff", actor,
            surface: actor === "system" ? "studio" : "bot", text: "Actual move.",
            references: [{ kind: "journey", ...link, ...(platform ? { platform } : {}) }] },
        ],
        findings: [], otherPaths: [], evalIds: [],
      } } },
      flowFiles: { "1-example.json": { id: "example", title: "Example", steps: [
        { id: "request", title: "Request", who: "Lena", ...(cast ? { cast } : {}), screens },
      ], observed } },
    }).byId.X;
  };
  const authoredAction = build({ screens: authored, observed: { claude: [good] } });
  assert.equal(authoredAction.conversation[0].source.kind, "authored");
  assert.deepEqual(authoredAction.conversation[0].screens, authored);
  assert.equal(authoredAction.conversationHole, null);

  const partialAuthored = [{ chat: [{ from: "person", text: "Incomplete authored request." }] }];
  const partialFallback = build({ screens: partialAuthored, observed: { claude: [good] } });
  assert.equal(partialFallback.conversation[0].source.kind, "recorded");
  assert.deepEqual(partialFallback.conversation[0].screens, recorded, "partial authored chat is not mixed into the complete recorded exchange");
  const fallback = build({ observed: { claude: [good], chatgpt: [{ ...good, who: "Priya",
    screens: [{ chat: [{ from: "person", text: "Different request." }, { from: "bot", text: "Different answer." }] }] }] } });
  assert.equal(fallback.conversation.length, 1);
  assert.deepEqual(fallback.conversation[0].screens, recorded, "no trimming or cross-platform stitching");
  assert.deepEqual(fallback.conversation[0].source, { kind: "recorded", platform: "claude", index: 0 });
  assert.equal(fallback.conversation[0].cast, "claude");
  assert.equal(fallback.conversation[0].who, "Marcus");
  assert.equal(fallback.conversationHole, null);

  for (const rejected of [
    { ...good, screens: [{ chat: [{ from: "person", text: "Only a request." }] }] },
    { ...good, blocked: "Connection failed." },
    { ...good, setup: "The repository was already connected." },
    { ...good, departs: "The answer did not arrive." },
    { ...good, departs: undefined },
    { ...good, step: "a-different-path" },
  ]) {
    const action = build({ observed: { claude: [rejected] } });
    assert.deepEqual(action.conversation, [], "incomplete or mismatched runs cannot supply a conversation");
    assert.equal(action.conversationHole, "no-chat");
  }
  const audited = { ...good, setup: "Audited persona receipt limitation.", departs: "The result differs but this is the same complete exchange." };
  const pinned = build({ platform: "claude", observed: { claude: [audited] } });
  assert.equal(pinned.conversation[0].source.platform, "claude");
  assert.deepEqual(pinned.conversation[0].screens, audited.screens, "an audited pointer preserves the entire recorded exchange and its caveats");
  assert.equal(pinned.conversationHole, null);
  const pinnedBlocked = build({ platform: "claude", observed: { claude: [{ ...audited, blocked: "Connection failed." }] } });
  assert.deepEqual(pinnedBlocked.conversation, [], "an explicit pointer cannot make a blocked exchange complete");
  assert.equal(pinnedBlocked.conversationHole, "no-chat");
  const pinnedPartial = build({ platform: "claude", observed: { claude: [{ ...audited,
    screens: [{ chat: [{ from: "person", text: "Only a request." }] }] }] } });
  assert.deepEqual(pinnedPartial.conversation, [], "an explicit pointer cannot invent the missing side");
  assert.equal(pinnedPartial.conversationHole, "no-chat");
  assert.throws(() => build({ platform: "missing", observed: { claude: [good] } }), /record|platform|journey/i);
  assert.throws(() => build({ platform: "claude", observed: { claude: [{ ...good, step: "different" }] } }), /record|platform|journey/i);
  const native = build({ actor: "system", cast: null, screens: [{ web: "example" }] });
  assert.deepEqual(native.conversation[0].screens, [{ web: "example" }], "native screens are retained as the existing journey piece");
  assert.equal(native.conversationHole, null);
  const linkedAsk = build();
  assert.equal(linkedAsk.conversationHole, "no-chat", "a linked bot request with no exchange is missing chat, not a journey");
  assert.ok(linkedAsk.journey);
  const unlinkedAsk = build({ linked: false });
  assert.equal(unlinkedAsk.conversationHole, "no-journey");
  assert.equal(unlinkedAsk.journey, undefined, "an unlinked action never offers Open the journey");
});
