import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import test from "node:test";
import { JOURNEY_PARTS, MAP_STATE_NAMES, OPERATION_KINDS } from "./MapLanguage.mjs";

const atlas = JSON.parse(readFileSync(new URL("./flows/mcp-surface.json", import.meta.url), "utf8"));
const pathVerbs = ["create", "read", "update", "delete", "search", "message"];
const cardActions = ["decide_proposal", "submit_change", "approve_change", "ask_for_changes"];
const instanceTools = [...pathVerbs, "submit_feedback", "open_decisions", "find_decisions", "show_decision", "capture", "show_thread", "get_guidance", "show_message", ...cardActions];
const servers = new Set(["account", "instance"]);
const kinds = new Set(Object.keys(OPERATION_KINDS));
const flowDirectory = new URL("./flows/", import.meta.url);
const flows = readdirSync(flowDirectory)
  .filter(name => /^\d+-.+\.json$/.test(name))
  .map(name => JSON.parse(readFileSync(new URL(name, flowDirectory), "utf8")));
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

test("atlas carries dated source metadata and explicit coverage boundaries", () => {
  assert.equal(atlas.date, "2026-11-11");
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
  const unavailableAccountTools = ["get_default_release_track", "get_usage", "list_organization_activity", "set_default_release_track"];
  assert.equal(atlas.hostedAccountBuild.commit.slice(0, 8), "70c48f53");
  assert.deepEqual(atlas.hostedAccountBuild.unavailableTools, unavailableAccountTools);
  assert.deepEqual(atlas.operations.filter(operation => operation.server === "account" && operation.availability.includes("notLiveYet")).map(operation => operation.name).sort(), unavailableAccountTools);
  for (const name of ["list_members", "set_member_role", "remove_member", "list_instance_access", "revoke_instance_access"]) {
    assert.ok(atlas.hostedAccountBuild.registeredTools.includes(name), name);
    assert.equal(atlas.tools.find(tool => tool.server === "account" && tool.name === name)?.hosted, true, name);
    const operation = atlas.operations.find(operation => operation.server === "account" && operation.name === name);
    assert.ok(operation, name);
    assert.equal(operation.hosted, true, name);
    assert.deepEqual(operation.availability, [], name);
  }
});

test("named registrations stay separate from instance verb and path operations", () => {
  uniqueNames(atlas.tools);
  assert.equal(atlas.tools.filter(tool => tool.server === "account").length, 36);
  assert.deepEqual(atlas.tools.filter(tool => tool.server === "instance").map(tool => tool.name).sort(), [...instanceTools].sort());
  assert.equal(atlas.tools.filter(tool => tool.server === "account" && tool.hosted === false).length, 4);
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
    account: 36,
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
  assert.equal(atlas.ancillary.length + atlas.tools.length + atlas.registrationCounts.instancePathForms, 158);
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
