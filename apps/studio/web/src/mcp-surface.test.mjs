import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import test from "node:test";
import { MAP_STATE_NAMES, OPERATION_KINDS } from "./MapLanguage.mjs";
import { buildToolIndex, toolException, toolKey, toolLabel } from "./mcp-surface-index.mjs";
import { parseIndexHash, SURFACES } from "./mcp-apps-index.mjs";
import { buildJourneyFlow, deriveCallPayload, validatePayloadSchemas } from "./journey-flow.mjs";

const atlas = JSON.parse(readFileSync(new URL("./flows/mcp-surface.json", import.meta.url), "utf8"));
const overview = JSON.parse(readFileSync(new URL("./flows/overview.json", import.meta.url), "utf8"));
const servers = new Set(["account", "instance"]);
const kinds = new Set(Object.keys(OPERATION_KINDS));
const flowDirectory = new URL("./flows/", import.meta.url);
const flowFiles = Object.fromEntries(readdirSync(flowDirectory)
  .filter(name => /^\d+-.+\.json$/.test(name))
  .map(name => [name, JSON.parse(readFileSync(new URL(name, flowDirectory), "utf8"))]));
const flows = Object.values(flowFiles);

const cards = overview.strips.flatMap(group => group.boxes);
const groups = overview.strips.map(group => ({ id: group.id, name: group.name ?? group.id, side: Boolean(group.optional), actions: group.boxes.map(box => box.id) }));
const map = atlas.flowMap;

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
  for (const record of atlas.operations.filter(item => item.server === "account")) {
    for (const field of ["description", "caller"]) {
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

test("tool map retains unique pinned server sources", () => {
  assert.deepEqual([...new Set(atlas.sources.map(source => source.server))].sort(), ["account", "instance"]);
  assert.equal(new Set(atlas.sources.map(source => `${source.server}:${source.commit}`)).size, atlas.sources.length,
    "each server/commit provenance pin is unique");
  for (const source of atlas.sources) assert.match(source.commit, /^[a-f0-9]{40}$/);
});

test("availability marks distinguish rollout state from local-only contracts", () => {
  const states = new Set(Object.keys(MAP_STATE_NAMES));
  for (const record of atlas.operations) {
    assert.ok(Array.isArray(record.availability), record.name);
    assert.equal(new Set(record.availability).size, record.availability.length);
    for (const state of record.availability) assert.ok(states.has(state), `${record.name}: ${state}`);
    if (record.availability.includes("localOrSelfHostedOnly")) {
      assert.equal(record.server, "instance");
      assert.equal(record.surface, "path");
      assert.match(record.path, /^invitations[?/]/);
    }
  }
});


test("operation records have complete fields and resolve their written journey links", () => {
  uniqueNames(atlas.operations);
  for (const operation of atlas.operations) {
    assert.ok(servers.has(operation.server));
    for (const field of ["name", "description", "caller"]) nonempty(operation[field], `${operation.name}: ${field}`);
    assert.ok(kinds.has(operation.kind), operation.name);
    assert.ok(Array.isArray(operation.journeySteps), `${operation.name}: journeySteps`);
    for (const link of operation.journeySteps) {
      const step = flows.find(flow => flow.id === link.flow)?.steps.find(step => step.id === link.step);
      assert.ok(step, `${operation.name}: ${link.flow}#${link.step}`);
    }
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
    const missing = coverage.missing ?? [];
    assert.ok(Array.isArray(missing), key);
    assert.equal(new Set(missing.map(item => item.name)).size, missing.length, key);
    for (const item of missing) {
      nonempty(item.name, key);
      if (item.description !== undefined) nonempty(item.description, key);
    }
  }
});

test("stale invitation wording does not invent account read evidence", () => {
  const invitations = atlas.capabilityGroups.find(group => group.id === "invitations");
  assert.ok(invitations);
  const accountReads = atlas.operations.filter(operation => operation.server === "account" && operation.kind === "read" &&
    invitations.operations.includes(toolKey(operation)));
  assert.deepEqual(accountReads[0].journeySteps, [], "stale wording does not evidence a call to the new waiting-invitation read");
});

test("tool index retains inventory fallback and aggregates distinct first use", () => {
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
    stepCoverage: {
      "1-sample.json#early": { missing: [gap] },
      "1-sample.json#later": { missing: [laterGap] },
      "1-sample.json#person": {},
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
  uniqueNames(atlas.operations);
  const groups = new Map(atlas.capabilityGroups.map(group => [group.id, group]));
  assert.equal(groups.size, atlas.capabilityGroups.length);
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
  for (const item of Object.values(atlas.stepCoverage).flatMap(coverage => coverage.missing ?? [])) {
    assert.ok(groups.has(item.group), `${item.name}: missing tool call retains its group`);
  }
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
          assert.ok(overview.actors.some(actor => actor.id === move.actor), `${id}/${move.id}: person actor belongs to the original chart registry`);
          assert.equal(typeof move.mustBeBrowser, "boolean", id);
          if (move.place && !move.entry) assert.ok(move.verification, `${id}/${move.id}: external fact has a verification verdict`);
          if (move.place) {
            assert.equal(move.owner === "ours", ["account", "studio"].includes(move.surface), `${id}/${move.id}: destination ownership`);
            if (move.verification?.status === "holds") assert.equal(typeof move.verification.departure, "boolean",
              `${id}/${move.id}: a verified destination distinguishes departure from absence`);
          }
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
          assert.ok(["bot", "card"].includes(call.caller), `${id}/${move.id}: explicit actual caller`);
          if (operations.get(call.operation).cardOnly) assert.equal(call.caller, "card", `${id}: app-only operation`);
          if (call.caller === "card") {
            assert.equal(move.actor, "card", `${id}: card protocol actor`);
            assert.ok(call.references.some(reference => reference.kind === "source" && /\/mcp-apps\/cards\/.+\.tsx$/.test(reference.path)),
              `${id}: caller proven by the trusted card handler`);
          } else assert.ok(["bot", "teammate-bot"].includes(move.actor), `${id}: model caller actor`);
          assert.equal(Object.hasOwn(call, "callerSources"), false, `${id}: use existing source references once`);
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
    map, groups, actions: cards, actors: overview.actors, catalog: atlas, flowFiles,
  });
  assert.equal(model.actions.length, cards.length);
  for (const card of cards) {
    const action = model.byId[card.id];
    assert.equal(action.opens, true, card.id);
    assert.equal(action.label, card.label, card.id);
    assert.equal(action.actor, card.actor, card.id);
    assert.deepEqual(action.calls.tools.map(toolKey),
      [...new Set(map.actions[card.id].moves.filter(move => move.kind === "call").map(move => move.call.operation))], card.id);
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
        assert.equal(Boolean(entry.setup), false, card.id);
        assert.equal(entry.departs, null, card.id);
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
  assert.ok(model.byId.D1.journey, "D1 retains its real journey");
});

test("matrix cells recount actual flat moves", () => {
  const model = buildJourneyFlow({
    map, groups, actions: cards, actors: overview.actors, catalog: atlas, flowFiles,
  });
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
      if (move.kind !== "person" || move.entry || !move.place || !move.owner || move.verification?.status !== "holds" || !move.verification.departure) continue;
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
    map, groups, actions: cards, actors: overview.actors, catalog: atlas, flowFiles,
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

test("verified moves retain classifications and missing equivalent evidence", () => {
  const model = buildJourneyFlow({
    map, groups, actions: cards, actors: overview.actors, catalog: atlas, flowFiles,
  });
  for (const action of model.actions) {
    for (const route of [{ moves: action.moves }, ...action.otherPaths]) for (const move of route.moves) {
      if (move.verification?.status !== "holds" || !move.verification.departure) assert.equal(move.flowKind, null, `${action.id}/${move.id}: only a supported verified departure is lit`);
      if (!move.flowKind) continue;
      assert.equal(move.kind, "person");
      assert.equal(move.verification.status, "holds");
      assert.equal(move.verification.departure, true);
      assert.ok(move.place && move.placeLabel, `${action.id}: named place`);
      if (move.flowKind === "by-hand") {
        assert.equal(move.owner, "ours");
        assert.equal(move.mustBeBrowser, false);
        assert.equal(move.mcpPath.available, true);
        assert.ok(move.mcpPath.operations.length > 0, "By hand requires an available catalog path");
      }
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
});

test("ownership exits retain unavailable hosted invitation and Source branches without changing classifications", () => {
  const model = buildJourneyFlow({
    map, groups, actions: cards, actors: overview.actors, catalog: atlas, flowFiles,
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
    for (const move of path.moves.filter(move => move.kind === "person" && move.place && !move.entry && move.verification?.status === "holds" && move.verification.departure && move.owner)) {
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

test("every primary call resolves fields validated against stored source excerpts", () => {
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
        if (remainder && !variant.fields.some(field => field.conditional)) assert.ok(payload.getsBack.endsWith(`and ${remainder} more`));
      }
    }
  }
});

test("root, repository and subscription projections omit fields belonging to other source branches", () => {
  const root = deriveCallPayload(atlas.payloadSchemas, "instance:read /", { result: "success" });
  const fields = atlas.payloadSchemas.operations["instance:read /"].resultVariants.success.fields;
  for (const name of ["source", "suggestion", "messageDeliveryNextStep"]) {
    assert.equal(fields.find(field => field.name === name).conditional, true);
    assert.equal(root.outputFields.includes(name), false);
  }
  for (const name of ["pendingMessages", "messageDelivery"]) {
    assert.equal(fields.find(field => field.name === name).conditional, undefined);
    assert.ok(root.outputFields.includes(name));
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
  assert.deepEqual(connected.outputFields, atlas.payloadSchemas.operations[attempt.operation].resultVariants.connected.fields
    .filter(field => !field.conditional).slice(0, 6).map(field => field.name));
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
  assert.deepEqual(projection("E3", "send-answer").inputFields, ["body"]);
  assert.equal(projection("E3", "send-answer").sends, "body");
  const save = map.actions.B9.moves.find(move => move.call?.operation === "instance:update source/repositories").call;
  const saved = deriveCallPayload(atlas.payloadSchemas, save.operation, save.selection);
  assert.deepEqual(saved.inputFields, atlas.payloadSchemas.tools["instance:update"].inputs
    .filter(field => field.name !== "path" && (field.required || save.selection.optionalInputs?.includes(field.name))).map(field => field.name));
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
    step: "request", who: "Lena", screens: recorded, departs: null,
    recorded: { at: "2026-11-11", on: "hosted" },
  };
  const build = ({ screens = [], observed = {}, actor = "bot", cast = "claude", platform, linked = true } = {}) => {
    const link = { file: "1-example.json", step: "request" };
    return buildJourneyFlow({
      actions: [{ id: "X", label: "Example", actor, built: true, proof: "unproven", ...(linked ? { link } : {}) }],
      groups: [{ id: "example", name: "Example", actions: ["X"] }],
      actors: ["bot", "system", "you"].map(id => ({ id, label: id })),
      catalog: { operations: [], sources: [], capabilityGroups: [], payloadSchemas: { tools: {}, operations: {}, witnesses: {} } },
      map: { places: [], actions: { X: {
        moves: [
          ...(actor === "bot" ? [{ id: "request", kind: "person", actor: "you", surface: "bot", text: "Ask the bot.",
            place: null, owner: null, mustBeBrowser: false, mcpPath: null, references: [{ kind: "journey", ...link }] }] : []),
          { id: "move", kind: actor === "system" ? "system" : "handoff", actor,
            surface: actor === "system" ? "studio" : "bot", text: "Actual move.",
            references: [{ kind: "journey", ...link, ...(platform ? { platform } : {}) }] },
        ],
        findings: [], otherPaths: [],
      } } },
      flowFiles: { "1-example.json": { id: "example", title: "Example", steps: [
        { id: "request", title: "Request", who: "Lena", ...(cast ? { cast } : {}), screens },
      ], observed } },
    }).byId.X;
  };
  const authoredAction = build({ screens: authored, observed: { claude: [good] } });
  assert.equal(authoredAction.conversation[0].source.kind, "authored");
  assert.deepEqual(authoredAction.conversation[0].screens, authored);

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
  assert.equal(fallback.conversation[0].who, "Lena");

  for (const rejected of [
    { ...good, who: "Marcus" },
    { ...good, screens: [{ chat: [{ from: "person", text: "Only a request." }] }] },
    { ...good, blocked: "Connection failed." },
    { ...good, setup: "The repository was already connected." },
    { ...good, departs: "The answer did not arrive." },
    { ...good, departs: undefined },
    { ...good, step: "a-different-path" },
  ]) {
    const action = build({ observed: { claude: [rejected] } });
    assert.deepEqual(action.conversation, [], "incomplete or mismatched runs cannot supply a conversation");
  }
  const audited = { ...good, setup: "Audited persona receipt limitation.", departs: "The result differs but this is the same complete exchange." };
  const pinned = build({ platform: "claude", observed: { claude: [audited] } });
  assert.deepEqual(pinned.conversation, [], "an explicit pointer cannot make an exceptional recording fair");
  const pinnedBlocked = build({ platform: "claude", observed: { claude: [{ ...audited, blocked: "Connection failed." }] } });
  assert.deepEqual(pinnedBlocked.conversation, [], "an explicit pointer cannot make a blocked exchange complete");
  const pinnedPartial = build({ platform: "claude", observed: { claude: [{ ...audited,
    screens: [{ chat: [{ from: "person", text: "Only a request." }] }] }] } });
  assert.deepEqual(pinnedPartial.conversation, [], "an explicit pointer cannot invent the missing side");
  assert.throws(() => build({ platform: "missing", observed: { claude: [good] } }), /record|platform|journey/i);
  assert.throws(() => build({ platform: "claude", observed: { claude: [{ ...good, step: "different" }] } }), /record|platform|journey/i);
  const native = build({ actor: "system", cast: null, screens: [{ web: "example" }] });
  assert.deepEqual(native.conversation[0].screens, [{ web: "example" }], "native screens are retained as the existing journey piece");
  const linkedAsk = build();
  assert.ok(linkedAsk.journey);
  const unlinkedAsk = build({ linked: false });
  assert.equal(unlinkedAsk.journey, undefined, "an unlinked action never offers Open the journey");
});

test("call positions resolve only to events in the selected complete source", () => {
  const model = buildJourneyFlow({
    map, groups, actions: cards, actors: overview.actors, catalog: atlas, flowFiles,
  });
  const guidance = model.byId.C7;
  assert.equal(guidance.conversation[0].source.kind, "authored", "standing-in recordings cannot replace the original guidance card");
  assert.deepEqual(guidance.conversation[0].screens, guidance.journey.step.screens);
  for (const move of map.actions.C7.moves.filter(move => move.kind === "call")) assert.equal(Object.hasOwn(move.call, "after"), false);
  for (const move of guidance.moves.filter(move => move.kind === "call")) assert.equal(move.call.anchor, undefined);
  const flatten = screens => screens.flatMap(screen => screen.conversation ? flatten(screen.conversation.screens) : [screen]);
  for (const action of model.actions) for (const move of action.moves.filter(move => move.kind === "call")) {
    const raw = map.actions[action.id].moves.find(item => item.id === move.id).call;
    const after = raw.after, source = action.conversation[0];
    const selected = after && source && source.source.kind === after.source &&
      source.source.platform === after.platform && source.source.index === after.index;
    assert.equal(Object.hasOwn(move.call, "after"), false, `${action.id}: raw position metadata is not a resolved insertion`);
    assert.deepEqual(move.call.anchor, selected ? after : undefined,
      `${action.id}/${move.id}: an ineligible source never contributes an insertion position`);
    if (!move.call.anchor) continue;
    assert.ok(Object.keys(after).every(key => ["kind", "source", "platform", "index", "screen", "turn"].includes(key)),
      `${action.id}: event coordinates never copy source words or card labels`);
    const screen = flatten(source.screens)[after.screen];
    assert.ok(screen, `${action.id}: real source screen`);
    if (after.kind === "personmessage") {
      assert.equal(screen.chat?.[after.turn]?.from, "person", `${action.id}: real person turn`);
      assert.equal(move.call.caller, "bot");
    } else {
      assert.ok(screen.card, `${action.id}: real card event`);
      assert.equal(after.turn, undefined);
      if (after.kind === "cardaction") {
        const [surfaceId, stateId] = screen.card.split("/");
        const state = SURFACES.find(surface => surface.id === surfaceId)?.states.find(item => item.id === stateId);
        assert.ok(state?.act?.click, `${action.id}: card state has a real click transition`);
        assert.ok(Object.hasOwn(state.calls, atlas.payloadSchemas.operations[move.call.operation].method),
          `${action.id}: this state actually makes the named handler call`);
        assert.equal(move.call.caller, "card");
      } else assert.equal(after.kind, "card");
    }
  }
});

test("verified absences retain evidence without contributing exits or equivalents", () => {
  const model = buildJourneyFlow({
    map, groups, actions: cards, actors: overview.actors, catalog: atlas, flowFiles,
  });
  for (const [id, pathId, moveId] of [
    ["B8", "app-missing", "app-missing--operator-setup"],
    ["D1", "recorded-blocked-claude", "recorded-blocked-claude--move-6"],
    ["E3", "studio-private-question", "studio-private-question--studio-answer"],
  ]) {
    const action = model.byId[id], path = action.otherPaths.find(item => item.id === pathId);
    const move = path.moves.find(item => item.id === moveId);
    assert.equal(move.verification.status, "holds", `${id}: absence remains verified`);
    assert.equal(move.verification.departure, false, `${id}: absence is not a supported destination`);
    checkReferences(move.verification.references, `${id}: absence evidence`);
    assert.equal(move.flowKind, null);
    assert.equal(action.exitPlaces.some(place => place.pathNames.includes(path.name)), false);
    for (const cell of Object.values(model.matrix.rows.find(row => row.id === id).cells)) {
      assert.equal([...cell.moveRefs, ...cell.potentialRefs].some(ref => ref.id === moveId && ref.path === pathId), false);
    }
  }
  const github = map.actions.B8.otherPaths.find(path => path.id === "already-installed").moves.find(move => move.kind === "person");
  const sibling = map.actions.B8.moves.find(move => move.id === "connect-github");
  assert.equal(github.owner, sibling.owner);
  assert.equal(github.place, sibling.place);
  assert.equal(github.surface, sibling.surface);
  const invitation = map.actions.C4.moves.find(move => move.id === "open-invitation-and-sign-up");
  assert.equal(invitation.surface, invitation.place, "compound signup uses its destination, not email arrival context");
  for (const chip of model.exitChips) {
    const expected = new Set();
    for (const [id, action] of Object.entries(map.actions)) for (const route of [action, ...action.otherPaths]) {
      if (route.moves.some(move => move.kind === "person" && !move.entry && move.place && move.owner &&
        move.verification?.status === "holds" && move.verification.departure &&
        (move.owner === "ours" ? "on-platform-off-bot" : "off-platform") === chip.id)) expected.add(id);
    }
    assert.deepEqual([...chip.actionIds].sort(), [...expected].sort());
    assert.equal(chip.count, expected.size, "ownership counts derive distinct actions, never stored totals");
  }
});

test("the catalog stores canonical facts rather than copied counts labels or payload strings", () => {
  for (const key of ["registrationCounts", "hostedAccountBuild", "tools", "paths", "partWires", "ancillary", "notBotButtons"]) {
    assert.equal(Object.hasOwn(atlas, key), false, key);
  }
  for (const operation of atlas.operations) {
    for (const key of ["journeyParts", "evalRules", "object", "hosted", "count", "total"]) assert.equal(Object.hasOwn(operation, key), false);
    for (const reference of operation.journeySteps) assert.equal(Object.hasOwn(reference, "label"), false);
  }
  for (const group of atlas.capabilityGroups) {
    for (const key of ["count", "total"]) assert.equal(Object.hasOwn(group, key), false);
  }
  for (const action of Object.values(map.actions)) for (const route of [action, ...action.otherPaths]) {
    for (const move of route.moves.filter(move => move.kind === "call")) {
      for (const key of ["payload", "sends", "getsBack", "refused"]) assert.equal(Object.hasOwn(move.call, key), false);
    }
  }
});
