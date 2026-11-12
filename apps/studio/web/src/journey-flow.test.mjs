import assert from "node:assert/strict";
import test from "node:test";
import { buildJourneyFlow, deriveMoveKind, MATRIX_CALL_MARKS, measureFlow } from "./journey-flow.mjs";
import { buildToolIndex, toolKey } from "./mcp-surface-index.mjs";

function fixture() {
  const source = { kind: "source", server: "instance", commit: "pinned", path: "src/tools.rs" };
  const journey = { kind: "journey", file: "sample.json", step: "first" };
  const references = [journey, source];
  const verification = { status: "holds", reason: "The fixture establishes this fact on the same actor and connection.", references };
  function tool(name, server = "instance") {
    return { server, name, journeySteps: [], availability: [], kind: "read", surface: "tool" };
  }
  function call(operation = "instance:show_thread", id = "read") {
    return { id, kind: "call", actor: "bot", surface: "bot", references, call: { operation, references, selection: { result: "success" } } };
  }
  function person(id, place, owner, extra = {}) {
    return { id, kind: "person", actor: "you", surface: "bot", text: id, references, verification: { ...verification }, place, owner, mustBeBrowser: false, mcpPath: null, ...extra };
  }
  function action() {
    return { moves: [call()], findings: [], otherPaths: [], evalIds: [] };
  }
  const operations = [tool("show_thread"), tool("read_thread"), tool("inventory"), tool("status", "account")];
  const payloadSchemas = { tools: {}, operations: {}, witnesses: {
    fixture: { server: "instance", commit: "pinned", path: "src/tools.rs", lines: "1", excerpt: '"thread_id" "title"' },
  } };
  for (const operation of operations) {
    const key = toolKey(operation);
    payloadSchemas.tools[key] = { server: operation.server, registeredToolName: operation.name, inputs: [
      { name: "thread_id", required: true, witnessRefs: [`tools:${key}`] },
    ], sourceRefs: ["fixture"] };
    payloadSchemas.operations[key] = { toolSchema: key, method: operation.name, path: null, resultVariants: {
      success: { fields: [{ name: "title", witnessRefs: [`operations:${key}`] }], witnessRefs: [`operations:${key}`] },
    }, refusals: {}, sourceRefs: ["fixture"] };
  }
  return {
    map: {
      actions: { A: action(), B: action(), C: action() },
      places: [
        { id: "github", label: "GitHub" }, { id: "studio", label: "Studio · Changes" },
        { id: "client", label: "Your bot’s settings" }, { id: "client-settings", label: "Their bot’s settings" },
      ],
      evalReferences: { runtime: "tests/runtime.rs#scenario" },
    },
    actions: ["A", "B", "C"].map(id => ({ id, label: id, actor: "you", built: true, link: { file: "sample.json", step: "first" } })),
    groups: [{ id: "first", name: "First", actions: ["A", "B"] }, { id: "side", name: "Side", side: true, actions: ["C"] }],
    actors: ["you", "bot", "system", "teammate"].map(id => ({ id, label: id })),
    surfaces: ["bot", "github", "studio", "client"].map(id => ({ id, label: id })),
    catalog: { sources: [{ server: "instance", commit: "pinned" }], operations, payloadSchemas, capabilityGroups: [{ id: "threads", name: "Threads", operations: ["instance:show_thread"] }], stepCoverage: {} },
    flowFiles: { "/flows/sample.json": { id: "sample", steps: [{ id: "first", screens: [{ chat: [{ from: "person", text: "Show the thread" }] }, { card: "thread", data: { title: "Actual thread" } }] }] } },
    evals: [{ id: "passed", status: "PASS" }, { id: "pending", status: "NOT RUN" }],
    source, journey, references, verification, call, person,
  };
}

test("matrix call key labels distinguish invocations from available person-move equivalents", () => {
  assert.deepEqual(MATRIX_CALL_MARKS, [
    { id: "actual", label: "The bot makes this call here" },
    { id: "potential", label: "The bot has this call; a person opens our page instead" },
  ]);
});

test("flat actions resolve catalog objects and exact authored screens once", () => {
  const input = fixture(), model = buildJourneyFlow(input), action = model.byId.A;
  assert.equal(action.calls.tools[0], input.catalog.operations[0]);
  assert.equal(action.moves[0].call.tool, input.catalog.operations[0]);
  assert.equal(action.opens, true);
  assert.equal(action.surface, "bot");
  assert.deepEqual(action.conversation[0].screens, input.flowFiles["/flows/sample.json"].steps[0].screens);
  assert.match(action.journey.href, /sample/);
  assert.equal(model.groups[0].items[0], action);
  assert.equal(model.stages[0], model.groups[0]);
  assert.equal(model.sideFlows[0], model.groups[1]);
  assert.deepEqual(model.byStep["sample#first"].tools, [input.catalog.operations[0]]);
  input.map.actions.A.moves.unshift(input.person("outside", "github", "outside"));
  assert.equal(buildJourneyFlow(input).byId.A.surface, "github");
  input.map.actions.A.moves.unshift(input.person("settings", "client-settings", "client"));
  assert.equal(buildJourneyFlow(input).byId.A.surface, "bot");
});

test("native authored screens stay whole and partial recordings never replace them", () => {
  const input = fixture(), flow = input.flowFiles["/flows/sample.json"];
  flow.observed = { browser: [{ step: "first", screens: [{ chat: [{ from: "bot", text: "A recorded reply without a person turn" }] }] }] };
  flow.steps[0].screens = [{ web: "settings" }, { wireframe: { page: "Consent", by: "Studio", title: "Connect", elements: [], actions: ["Connect"] } }];
  delete input.actions[1].link;
  delete input.actions[2].link;
  input.actions[2].actor = "system";
  input.map.actions.B.moves = [input.person("manual", "studio", "ours")];
  input.map.actions.C.moves = [{ id: "event", kind: "system", actor: "system", references: input.references }];
  const model = buildJourneyFlow(input);
  assert.equal(model.byId.A.conversation[0].screens, flow.steps[0].screens);
  assert.equal(model.byId.A.conversation[0].source.kind, "authored");
  for (const id of ["B", "C"]) assert.deepEqual(model.byId[id].conversation, []);
  for (const id of ["A", "B", "C"]) {
    assert.equal(model.byId[id].conversationHole, null);
    assert.equal(model.byId[id].mainKinds.includes("no-journey"), false);
  }
  assert.ok(model.byId.A.journey);
  assert.equal(model.byId.B.journey, undefined);
});

test("person kinds require facts and a named MCP path for by-hand work", () => {
  const { person, references } = fixture();
  const mcpPath = { operations: ["instance:show_thread"], available: true, references };
  for (const [move, expected] of [
    [person("chat", null, null), null],
    [person("entry", "studio", "ours", { entry: true, mcpPath }), null],
    [person("client", "client", "client"), "client"],
    [person("outside", "github", "outside"), "direct-link"],
    [person("manual", "studio", "ours", { mcpPath }), "by-hand"],
    [person("missing-call", "studio", "ours"), null],
    [person("empty-call", "studio", "ours", { mcpPath: { operations: [], available: true, references } }), null],
    [person("required", "studio", "ours", { mustBeBrowser: true, mcpPath }), "direct-link"],
    [person("unknown", null, null, { classificationNote: "No place established" }), null],
  ]) assert.equal(deriveMoveKind(move), expected);
});

test("totals and numeric chips agree with independent counts across all cards", () => {
  const input = fixture();
  input.map.actions.A.moves.unshift(input.person("manual", "studio", "ours", { mcpPath: { operations: ["instance:show_thread"], available: true, references: input.references } }), input.person("paste", null, null));
  input.map.actions.B.moves.unshift(input.person("external", "github", "outside"));
  input.map.actions.C.moves.unshift(input.person("setup", "client", "client"));
  input.map.actions.A.otherPaths = [
    { id: "outside", name: "Direct route", references: input.references, moves: [input.person("outside", "github", "outside")] },
    { id: "another", name: "Another direct route", references: input.references, moves: [input.person("another-outside", "github", "outside")] },
    { id: "neutral", name: "Already connected", references: input.references, moves: [] },
  ];
  const model = buildJourneyFlow(input), moves = model.actions.flatMap(action => action.moves);
  assert.deepEqual(model.totals, {
    actions: model.actions.length,
    trips: moves.filter(move => move.kind === "person" && move.place && ["ours", "outside"].includes(move.owner) && !move.entry).length,
    byHand: moves.filter(move => move.kind === "person" && move.place && move.owner === "ours" && !move.mustBeBrowser && !move.entry && move.mcpPath?.available === true && move.mcpPath.operations.length > 0).length,
    client: moves.filter(move => move.kind === "person" && move.place && move.owner === "client" && !move.entry).length,
    calls: moves.filter(move => move.kind === "call").length,
  });
  assert.deepEqual(measureFlow(model.actions), model.totals);
  assert.deepEqual(model.byId.A.otherPaths.find(path => path.id === "neutral").moves, []);
  assert.equal(model.byId.A.kindTypes.includes(null), false);
  for (const kind of model.kinds) assert.equal(model.chipCounts[kind.id], model.actions.filter(action => action.mainKinds.includes(kind.id) || action.alternativeKinds.includes(kind.id)).length);
  const allMoves = model.actions.flatMap(action => [
    ...action.moves.map(move => ({ move, main: true, action })),
    ...action.otherPaths.flatMap(path => path.moves.map(move => ({ move, main: false, action }))),
  ]);
  for (const kind of ["direct-link", "by-hand", "client"]) {
    const main = allMoves.filter(row => row.main && row.move.flowKind === kind);
    const other = allMoves.filter(row => !row.main && row.move.flowKind === kind);
    const mainCards = new Set(main.map(row => row.action.id));
    const cards = new Set([...main, ...other].map(row => row.action.id));
    assert.deepEqual(model.outOfBotCounts[kind], {
      main: main.length, other: other.length, cards: cards.size, mainCards: mainCards.size,
      otherOnlyCards: [...cards].filter(id => !mainCards.has(id)).length,
    });
    assert.equal(model.chipCounts[kind], cards.size);
  }
  for (const { move, main, action } of allMoves) {
    if (!move.flowKind) continue;
    const marks = action.outOfBotMarks.filter(mark => mark.kind === move.flowKind && mark.place === move.place);
    assert.equal(marks.length, 1);
    if (main) assert.equal(marks[0].main, true);
    if (move.flowKind === "by-hand") {
      assert.equal(move.owner, "ours");
      assert.equal(move.mustBeBrowser, false);
      assert.ok(move.mcpPath.operations.length > 0);
      assert.equal(move.mcpPath.available, true);
      for (const operation of move.mcpPath.operations) assert.ok(input.catalog.operations.includes(operation));
    }
  }
  assert.equal(model.outOfBotCounts["direct-link"].other, 2);
  assert.equal(model.byId.A.outOfBotMarks.filter(mark => mark.kind === "direct-link").length, 1);
  assert.deepEqual(model.exitChips, [
    { id: "off-platform", label: "Off platform", actionIds: ["A", "B", "C"], count: 3 },
    { id: "on-platform-off-bot", label: "On platform, off bot", actionIds: ["A"], count: 1 },
  ]);
});

test("marks dedupe kind and page, retain main precedence, and resolve catalog operations", () => {
  const input = fixture(), references = input.references;
  input.map.actions.A.moves.unshift(input.person("manual", "studio", "ours", {
    mcpPath: { operations: ["instance:show_thread"], available: true, references },
  }));
  input.map.actions.A.otherPaths = [{
    id: "other", name: "Another route", references, moves: [
      input.person("manual-other", "studio", "ours", { mcpPath: { operations: ["instance:read_thread", "instance:show_thread"], available: true, references } }),
      input.person("client-other", "client", "client"),
      input.person("required-other", "studio", "ours", { mustBeBrowser: true, rule: input.source }),
    ],
  }];
  const model = buildJourneyFlow(input), action = model.byId.A;
  assert.deepEqual(action.outOfBotMarks, [
    { kind: "by-hand", place: "studio", placeLabel: "Studio · Changes", main: true, operations: [input.catalog.operations[0], input.catalog.operations[1]] },
    { kind: "client", place: "client", placeLabel: "Your bot’s settings", main: false, operations: [] },
    { kind: "direct-link", place: "studio", placeLabel: "Studio · Changes", main: false, operations: [] },
  ]);
  assert.equal(action.moves[0].mcpPath.operations[0], input.catalog.operations[0]);
  assert.equal(action.otherPaths[0].moves[0].mcpPath.operations[0], input.catalog.operations[1]);
  assert.deepEqual(action.outOfBotCounts["by-hand"], { main: 1, other: 1, cards: 1, mainCards: 1, otherOnlyCards: 0 });
  assert.deepEqual(action.outOfBotCounts.client, { main: 0, other: 1, cards: 1, mainCards: 0, otherOnlyCards: 1 });
  assert.equal(action.alternativeKinds.includes("by-hand"), false);
  assert.equal(action.alternativeKinds.includes("client"), true);
  assert.deepEqual(model.exitChips.find(chip => chip.id === "on-platform-off-bot").actionIds, ["A"]);
  assert.deepEqual(model.exitChips.find(chip => chip.id === "off-platform").actionIds, ["A"]);
  assert.equal(action.exitPlaces.filter(place => place.place === "studio").length, 1, "main and other-path exits to one place dedupe");
  assert.deepEqual(action.calls.tools, [input.catalog.operations[0]]);
});

test("exit ownership includes unavailable calls, dedupes all paths and counts cards rather than places", () => {
  const input = fixture(), references = input.references;
  input.map.actions.A.moves = [input.person("unavailable", "studio", "ours", {
    mcpPath: { operations: ["instance:show_thread"], available: false, references },
  })];
  input.map.actions.A.otherPaths = [{
    id: "other", name: "Other route", references, moves: [
      input.person("security", "studio", "ours", { mustBeBrowser: true, rule: input.source }),
      input.person("outside", "github", "outside"),
      input.person("client", "client", "client"),
      input.person("other-client", "client-settings", "client"),
    ],
  }];
  input.map.actions.B.otherPaths = [{
    id: "no-call", name: "No equivalent call", references, moves: [
      input.person("no-call", "studio", "ours"),
      input.person("unproven", "github", "outside", { verification: { status: "unproven", reason: "Not established.", references } }),
    ],
  }];
  input.map.actions.C.moves = [input.person("start", "client", "client", { entry: true })];
  const model = buildJourneyFlow(input);
  assert.deepEqual(model.byId.A.exitPlaces.map(({ place, group }) => ({ place, group })), [
    { place: "studio", group: "on-platform-off-bot" },
    { place: "github", group: "off-platform" },
    { place: "client", group: "off-platform" },
    { place: "client-settings", group: "off-platform" },
  ]);
  assert.deepEqual(model.byId.A.exitPlaces[0].pathNames, ["Other route"]);
  assert.deepEqual(model.byId.A.exitPlaces[0].operations, [input.catalog.operations[0]]);
  assert.deepEqual(model.byId.B.exitPlaces.map(place => place.place), ["studio"]);
  assert.deepEqual(model.byId.C.exitPlaces, []);
  assert.deepEqual(model.exitChips, [
    { id: "off-platform", label: "Off platform", actionIds: ["A"], count: 1 },
    { id: "on-platform-off-bot", label: "On platform, off bot", actionIds: ["A", "B"], count: 2 },
  ]);
  for (const chip of model.exitChips) assert.equal(chip.count, chip.actionIds.length);
  assert.equal(model.matrix.rows[1].cells["place:studio"].count, 1, "neutral owned exits remain visible");
  assert.equal(model.matrix.rows[1].cells["place:github"], undefined, "unproven exits stay excluded");
  assert.equal(model.matrix.rows[2].cells["place:client"], undefined, "entry is not an exit");
  assert.equal(model.matrix.columns.find(column => column.id === "place:studio").count, 2, "count distinct actions");
  assert.equal(model.matrix.columns.find(column => column.id === "place:studio").other, 2, "occurrences retain route counts");
});

test("compound place metadata expands canonical pages without multiplying move or card counts", () => {
  const input = fixture();
  input.map.places.push(
    { id: "access", label: "Dashboard · Access" },
    { id: "studio-alias", label: "Changes alias", placeIds: ["studio"] },
    { id: "dashboard-settings", label: "Dashboard", placeIds: ["studio-alias", "access", "studio"] },
  );
  input.map.actions.A.moves = [
    input.person("settings", "dashboard-settings", "ours"),
    input.person("same-page", "studio", "ours"),
  ];
  const model = buildJourneyFlow(input), action = model.byId.A;
  assert.deepEqual(action.exitPlaces.map(({ place, label }) => ({ place, label })), [
    { place: "studio", label: "Studio · Changes" },
    { place: "access", label: "Dashboard · Access" },
  ]);
  assert.equal(action.moves.length, 2);
  assert.equal(action.moves[0].place, "dashboard-settings");
  assert.equal(model.exitChips.find(chip => chip.id === "on-platform-off-bot").count, 1);
  const row = model.matrix.rows[0];
  assert.deepEqual(row.cells["place:studio"].moveRefs, [
    { id: "settings", main: true }, { id: "same-page", main: true },
  ]);
  assert.deepEqual(row.cells["place:access"].moveRefs, [{ id: "settings", main: true }]);
  assert.equal(row.cells["place:dashboard-settings"], undefined);
  assert.equal(row.cells["place:studio-alias"], undefined);
  assert.equal(model.matrix.columns.find(column => column.id === "place:studio").count, 1);
  assert.equal(model.matrix.columns.find(column => column.id === "place:studio").main, 2);
  assert.equal(model.matrix.columns.find(column => column.id === "place:studio").exitGroup, "on-platform-off-bot");
});

test("one fact updates marks, move counts, card chips and matrix without inventing calls", () => {
  const input = fixture(), references = input.references;
  const person = input.person("manual", "studio", "ours", { mcpPath: { operations: ["instance:read_thread"], available: true, references } });
  input.map.actions.A.moves.unshift(person);
  let model = buildJourneyFlow(input);
  assert.equal(model.byId.A.outOfBotMarks[0].kind, "by-hand");
  assert.equal(model.outOfBotCounts["by-hand"].main, 1);
  assert.equal(model.chipCounts["by-hand"], 1);
  assert.deepEqual(model.matrix.rows[0].cells["place:studio"].kinds, ["by-hand"]);
  assert.equal(model.matrix.rows[0].cells["instance:read_thread"].state, "potential");
  assert.equal(model.matrix.rows[0].cells["instance:read_thread"].count, 0);
  assert.equal(model.matrix.columns.find(column => column.id === "instance:read_thread").count, 0);
  assert.deepEqual(model.matrix.rows[0].cells["instance:read_thread"].potentialRefs, [{ id: "manual", main: true }]);
  person.mustBeBrowser = true;
  person.rule = input.source;
  model = buildJourneyFlow(input);
  assert.equal(model.byId.A.outOfBotMarks[0].kind, "direct-link");
  assert.equal(model.outOfBotCounts["by-hand"].main, 0);
  assert.equal(model.outOfBotCounts["direct-link"].main, 1);
  assert.equal(model.chipCounts["by-hand"], 0);
  assert.equal(model.chipCounts["direct-link"], 1);
  assert.deepEqual(model.matrix.rows[0].cells["place:studio"].kinds, ["direct-link"]);
  assert.deepEqual(model.byId.A.calls.tools, [input.catalog.operations[0]]);
  assert.equal(model.matrix.columns.some(column => column.id === "instance:read_thread"), false);
  input.map.places.find(place => place.id === "studio").label = "Studio · Team settings";
  model = buildJourneyFlow(input);
  assert.equal(model.byId.A.outOfBotMarks[0].placeLabel, "Studio · Team settings");
  assert.equal(model.matrix.columns.find(column => column.id === "place:studio").label, "Studio · Team settings");
});

test("our page with verified call unavailability reports a missing path, never a by-hand mark", () => {
  const input = fixture(), references = input.references;
  input.map.actions.A.moves = [
    input.person("entry", "studio", "ours", { entry: true }),
    input.person("missing", "studio", "ours", { verification: { ...input.verification, available: false } }),
  ];
  input.map.actions.A.otherPaths = [{
    id: "other", name: "Other page work", references,
    moves: [input.person("empty", "studio", "ours", { mcpPath: { operations: [], available: false, references } })],
  }];
  const model = buildJourneyFlow(input), action = model.byId.A;
  assert.deepEqual(action.outOfBotMarks, []);
  assert.equal(model.outOfBotCounts["by-hand"].main, 0);
  assert.equal(model.outOfBotCounts["by-hand"].other, 0);
  assert.equal(model.chipCounts["by-hand"], 0);
  assert.equal(action.mainKinds.includes("not-reachable"), true);
  assert.deepEqual(model.missingMcpPaths.map(({ move, main, path }) => ({ move, main, path })), [
    { move: "missing", main: true, path: undefined },
    { move: "empty", main: false, path: "other" },
  ]);
  assert.equal(model.matrix.rows[0].cells["place:studio"].state, "missing");
  assert.deepEqual(model.matrix.rows[0].cells["place:studio"].kinds, ["not-reachable"]);
  assert.deepEqual(action.calls.tools, []);
  assert.equal(model.matrix.columns.some(column => column.kind === "call" && column.count > 0 && model.matrix.rows[0].cells[column.id]), false);
});

test("alternative moves and findings resolve without entering the approved pane call index", () => {
  const input = fixture(), references = input.references;
  input.map.actions.A.evalIds = ["passed"];
  input.map.actions.A.otherPaths = [{
    id: "other", name: "Other call", references,
    moves: [input.call("instance:read_thread", "other-read")],
    findings: [{ id: "other-finding", kind: "repeat-ask", move: "other-read", call: "instance:read_thread", references, verification: input.verification }],
  }];
  const model = buildJourneyFlow(input), action = model.byId.A, cell = model.matrix.rows[0].cells["instance:read_thread"];
  assert.deepEqual(action.calls.tools, [input.catalog.operations[0]]);
  assert.deepEqual(model.byStep["sample#first"].tools, [input.catalog.operations[0]]);
  assert.deepEqual(action.evals.map(entry => entry.id), ["passed"]);
  assert.equal(action.conversation[0].source.kind, "authored");
  assert.equal(action.findings[0].path, "other");
  assert.equal(action.mainKinds.includes("repeat-ask"), false);
  assert.equal(action.alternativeKinds.includes("repeat-ask"), true);
  assert.equal(cell.main, 0);
  assert.equal(cell.other, 1);
  assert.deepEqual(cell.moveRefs, [{ id: "other-read", main: false, path: "other" }]);
  assert.deepEqual(cell.findings, action.otherPaths[0].findings);
  input.map.actions.A.otherPaths[0].findings[0].move = "read";
  assert.throws(() => buildJourneyFlow(input), /unknown finding move/);
  input.map.actions.A.otherPaths[0].findings = [];
  input.map.actions.A.otherPaths[0].moves[0].id = "read";
  assert.throws(() => buildJourneyFlow(input), /duplicate\/missing move/);
});

test("matrix separates capability provenance from real invocations and counts distinct actions", () => {
  const input = fixture(), references = input.references;
  const equivalent = (id, operation = "instance:read_thread", extra = {}) => input.person(id, "studio", "ours", {
    mcpPath: { operations: [operation], available: true, references }, ...extra,
  });
  input.map.actions.A.moves = [
    equivalent("manual-before", "instance:show_thread"),
    input.call("instance:show_thread", "first"),
    input.call("instance:show_thread", "again"),
    equivalent("manual-after", "instance:show_thread"),
  ];
  input.map.actions.A.otherPaths = [{
    id: "route", name: "Other", references, moves: [
      equivalent("possible"),
      input.call("instance:show_thread", "other-call"),
      equivalent("different-person", "instance:inventory", { actor: "teammate" }),
    ],
  }];
  input.map.actions.B.moves = [equivalent("potential-only")];
  input.map.actions.A.findings = [{
    id: "availability-finding", kind: "not-reachable", call: "instance:show_thread", move: "first",
    references, verification: input.verification,
  }];
  input.map.actions.C.moves = [];
  const model = buildJourneyFlow(input), row = model.matrix.rows[0];
  const actual = row.cells["instance:show_thread"];
  assert.equal(actual.state, "call");
  assert.equal(actual.count, 3);
  assert.equal(actual.main, 2);
  assert.equal(actual.other, 1);
  assert.deepEqual(actual.moveRefs, [
    { id: "first", main: true }, { id: "again", main: true },
    { id: "other-call", main: false, path: "route" },
  ]);
  assert.deepEqual(actual.potentialRefs, [{ id: "manual-before", main: true }, { id: "manual-after", main: true }]);
  assert.equal(actual.title, "show_thread\nMain: 2 calls\nOther · Other: 1 call\nPotential · Main: 2 crossings");
  assert.doesNotMatch(actual.title, /manual-before|manual-after|other-call|route/);
  const potential = row.cells["instance:read_thread"];
  assert.equal(potential.state, "potential");
  assert.deepEqual(potential.moveRefs, []);
  assert.deepEqual(potential.potentialRefs, [{ id: "possible", main: false, path: "route" }]);
  assert.deepEqual([potential.count, potential.main, potential.other], [0, 0, 0]);
  assert.equal(potential.title, "read_thread\nPotential · Other · Other: 1 crossing");
  assert.equal(row.cells["place:studio"].title, "Studio · Changes\nMain: 2 exits\nOther · Other: 2 exits\nCould be: show_thread, read_thread, inventory");
  assert.deepEqual(row.cells["instance:inventory"].potentialRefs, [{ id: "different-person", main: false, path: "route" }],
    "the verified move's authority, not the summary actor, establishes its equivalent");
  assert.equal(row.cells["instance:inventory"].state, "potential");
  assert.equal(row.cells["instance:inventory"].count, 0);
  const column = model.matrix.columns.find(column => column.id === "instance:show_thread");
  assert.deepEqual([column.count, column.main, column.other], [1, 2, 1]);
  assert.equal(model.matrix.totals[column.id], 1);
  assert.equal(model.matrix.columns.find(column => column.id === "instance:read_thread").count, 0);
  assert.deepEqual(model.byId.A.calls.tools, [input.catalog.operations[0]]);
  assert.deepEqual(model.byId.B.calls.tools, []);
  assert.deepEqual(model.byStep["sample#first"].tools, [input.catalog.operations[0]]);
  assert.equal(model.totals.calls, 2, "legacy totals remain main-path invocations");
});

test("unavailable, unknown, unverified and browser-only equivalents never create potential calls", () => {
  const input = fixture(), references = input.references;
  input.map.actions.A.moves = [];
  input.map.actions.B.moves = [];
  input.map.actions.C.moves = [];
  for (const available of [false, null, undefined]) input.map.actions.A.moves.push(
    input.person(`availability-${available}`, "studio", "ours", {
      mcpPath: { operations: ["instance:inventory"], available, references },
    }),
  );
  for (const available of [false, null]) input.map.actions.A.moves.push(
    input.person(`verification-${available}`, "studio", "ours", {
      verification: { ...input.verification, available },
      mcpPath: { operations: ["instance:inventory"], available: true, references },
    }),
  );
  for (const status of ["wrong", "unproven"]) input.map.actions.A.moves.push(
    input.person(status, "github", "outside", {
      verification: { ...input.verification, status },
      mcpPath: { operations: ["instance:inventory"], available: true, references },
    }),
  );
  input.map.actions.A.moves.push(input.person("browser", "studio", "ours", {
    mustBeBrowser: true, rule: input.source,
    mcpPath: { operations: ["instance:inventory"], available: true, references },
  }), input.person("empty", "studio", "ours", { mcpPath: { operations: [], available: true, references } }));
  const model = buildJourneyFlow(input), row = model.matrix.rows[0];
  assert.equal(model.matrix.columns.some(column => column.kind === "call"), false);
  assert.equal(row.cells["place:studio"].count, 7);
  assert.equal(row.cells["place:github"], undefined);
  assert.deepEqual(model.byId.A.calls.tools, []);
  assert.equal(model.totals.calls, 0);
  assert.equal(row.cells["place:studio"].title, "Studio · Changes\nMain: 7 exits\nEquivalent not established");
});

test("place titles distinguish sourced unavailability from unknown equivalents", () => {
  const input = fixture(), references = input.references;
  input.map.actions.A.moves = [input.person("unavailable-internal-id", "studio", "ours", {
    mcpPath: { operations: ["instance:inventory"], available: false, references },
  })];
  input.map.actions.B.moves = [input.person("unknown-internal-id", "studio", "ours")];
  input.map.actions.C.moves = [];
  const model = buildJourneyFlow(input);
  assert.equal(model.matrix.rows[0].cells["place:studio"].title, "Studio · Changes\nMain: 1 exit\nEquivalent unavailable");
  assert.equal(model.matrix.rows[1].cells["place:studio"].title, "Studio · Changes\nMain: 1 exit\nEquivalent not established");
});

test("matrix columns group first-use calls by server then canonical places by ownership", () => {
  const input = fixture(), references = input.references;
  input.map.actions.A.moves = [
    input.person("ours-first", "studio", "ours"),
    input.call("instance:read_thread", "instance-first"),
    input.person("possible", "studio", "ours", {
      mcpPath: { operations: ["account:status"], available: true, references },
    }),
    input.call("instance:show_thread", "instance-second"),
    input.person("outside", "github", "outside"),
    input.person("settings", "client", "client"),
  ];
  input.map.actions.B.moves = [];
  input.map.actions.C.moves = [];
  const model = buildJourneyFlow(input);
  assert.deepEqual(model.matrix.columns.map(column => column.id), [
    "account:status", "instance:read_thread", "instance:show_thread",
    "place:github", "place:client", "place:studio",
  ]);
  assert.deepEqual(model.matrix.columns.filter(column => column.kind === "place").map(column => column.exitGroup), [
    "off-platform", "off-platform", "on-platform-off-bot",
  ]);
});

test("canonical exit resolution rejects unknown leaves and alias cycles", () => {
  const input = fixture();
  input.map.actions.A.moves = [input.person("alias", "studio", "ours")];
  const place = input.map.places.find(place => place.id === "studio");
  place.placeIds = ["absent"];
  assert.throws(() => buildJourneyFlow(input), /unknown exit place absent/);
  place.placeIds = ["studio"];
  assert.throws(() => buildJourneyFlow(input), /cyclic exit place studio/);
});

test("eval IDs resolve registry state and runtime-only IDs never imply a result", () => {
  const input = fixture();
  input.map.actions.A.evalIds = ["passed", "pending", "runtime"];
  const action = buildJourneyFlow(input).byId.A;
  assert.deepEqual(action.evals.map(({ id, status, state }) => ({ id, status, state })), [
    { id: "passed", status: "PASS", state: "passed" },
    { id: "pending", status: "NOT RUN", state: "not run" },
    { id: "runtime", status: null, state: "no record" },
  ]);
  assert.equal(action.mainKinds.includes("no-eval"), false);
  input.map.actions.A.evalIds = [];
  assert.equal(buildJourneyFlow(input).byId.A.mainKinds.includes("no-eval"), true);
});

test("reference IDs and finding targets must resolve without scanning quotes or payload labels", () => {
  for (const [change, expected] of [
    [input => { input.journey.step = "absent"; }, /unknown journey/],
    [input => { input.source.commit = "absent"; }, /unknown source/],
    [input => { input.actions[0].link.step = "absent"; }, /unknown journey/],
    [input => { input.map.actions.A.evalIds = ["absent"]; }, /unknown eval/],
    [input => { input.map.actions.A.moves[0].call.operation = "instance:absent"; }, /unknown operation/],
    [input => { input.map.actions.A.findings = [{ id: "claim", kind: "forced", move: "absent", references: input.references }]; }, /unknown finding move/],
    [input => { input.map.actions.A.findings = [{ id: "claim", kind: "merge", with: ["absent"], references: input.references, verification: input.verification }]; }, /unknown finding partner/],
    [input => { input.map.actions.A.moves.push(input.person("browser", "studio", "ours", { mustBeBrowser: true })); }, /browser rule/],
    [input => { input.map.actions.A.moves.push(input.person("unknown", "absent", "ours")); }, /unknown place/],
    [input => { input.map.actions.A.moves.push(input.person("unknown-call", "studio", "ours", { mcpPath: { operations: ["instance:absent"], references: input.references } })); }, /unknown operation/],
    [input => { input.map.actions.A.otherPaths = [{ id: "old", name: "Old metadata", kind: "by-hand", references: input.references, moves: [] }]; }, /invalid other path/],
  ]) {
    const input = fixture();
    change(input);
    assert.throws(() => buildJourneyFlow(input), expected);
  }
});

test("person and system moves never carry calls or create invocations", () => {
  for (const kind of ["person", "system"]) {
    const input = fixture();
    input.map.actions.A.moves = [kind === "person" ? input.person("person", null, null) : { id: "system", kind, actor: "system", references: input.references }];
    assert.deepEqual(buildJourneyFlow(input).byId.A.calls.tools, []);
    input.map.actions.A.moves[0].call = input.call().call;
    assert.throws(() => buildJourneyFlow(input), /non-call move contains call/);
  }
  const input = fixture();
  input.map.actions.A.moves[0].actor = "you";
  assert.throws(() => buildJourneyFlow(input), /call must be bot-facing/);
});

test("regular calls need journey references; an absent chart link permits source-only calls", () => {
  const input = fixture();
  input.map.actions.A.moves[0].call.references = [input.source];
  assert.throws(() => buildJourneyFlow(input), /source and journey/);
  delete input.actions[0].link;
  input.map.actions.A.moves[0].call.operation = "instance:read_thread";
  const model = buildJourneyFlow(input);
  assert.equal(model.byId.A.journey, undefined);
  assert.equal(model.byStep["sample#first"].tools.some(tool => tool.name === "read_thread"), false);
});

test("the generic metadata call derives its exact name and retains one underlying read", () => {
  const input = fixture(), call = input.map.actions.A.moves[0].call;
  call.runs = "instance:read_thread";
  const action = buildJourneyFlow(input).byId.A;
  assert.equal(action.moves[0].call.run, input.catalog.operations[1]);
  assert.equal(action.moves[0].call.payload.name, "show_thread");
  assert.deepEqual(action.calls.tools, [input.catalog.operations[0]]);
  input.map.actions.A.moves.push(input.call("instance:read_thread", "underlying"));
  assert.throws(() => buildJourneyFlow(input), /wrapper and underlying/);
});

test("chart memberships resolve every action exactly once in chart order", () => {
  const input = fixture();
  input.groups[0].actions = ["B", "A"];
  assert.deepEqual(buildJourneyFlow(input).actions.map(action => action.id), input.groups.flatMap(group => group.actions));
  input.groups[1].actions.push("A");
  assert.throws(() => buildJourneyFlow(input), /duplicate membership/);
  input.groups[1].actions = [];
  assert.throws(() => buildJourneyFlow(input), /exactly one flow/);
});

test("matrix ties are bidirectional and column counts are distinct actions", () => {
  const input = fixture();
  input.map.actions.A.moves.push(input.person("outside", "github", "outside"), input.call("account:status", "status"));
  input.map.actions.A.otherPaths = [{
    id: "alternative", name: "Another route", references: input.references,
    moves: [input.person("alternative-page", "studio", "ours", { verification: { ...input.verification, available: false } }), input.call("instance:read_thread", "alternative-call")],
  }];
  const model = buildJourneyFlow(input);
  for (const row of model.matrix.rows) {
    const moves = [...row.action.moves, ...row.action.otherPaths.flatMap(path => path.moves)];
    for (const move of moves) {
      if (move.kind !== "call" && !(move.kind === "person" && move.place && !move.entry)) continue;
      const column = move.kind === "call" ? move.call.operation : `place:${move.place}`;
      assert.ok(row.cells[column].moves.includes(move.id));
    }
    for (const cell of Object.values(row.cells)) {
      assert.equal(cell.count, cell.moves.length);
      for (const id of cell.moves) {
        const move = moves.find(move => move.id === id);
        assert.equal(cell.column, move.kind === "call" ? move.call.operation : `place:${move.place}`);
      }
      assert.equal(cell.main + cell.other, cell.count);
      assert.equal(cell.moveRefs.length, cell.count);
    }
  }
  for (const column of model.matrix.columns) {
    const recount = model.matrix.rows.filter(row => (row.cells[column.id]?.count ?? 0) > 0).length;
    assert.equal(column.count, recount);
    assert.equal(model.matrix.totals[column.id], recount);
    assert.equal(column.main + column.other, model.matrix.rows.reduce((sum, row) => sum + (row.cells[column.id]?.count ?? 0), 0));
    if (column.tool) assert.equal(toolKey(column.tool), column.id);
  }
  assert.equal(model.matrix.columns[0].tool.server, "account");
  assert.equal(model.matrix.columns.find(column => column.id === "instance:show_thread").group, input.catalog.capabilityGroups[0]);
});

test("only named call findings tint cells; finding-only claims never invent a call", () => {
  const input = fixture();
  input.map.actions.A.moves.push(input.call("instance:read_thread", "other-read"));
  input.map.actions.A.findings = [
    { id: "card", kind: "merge", with: ["B"], references: input.references, verification: input.verification },
    { id: "call", kind: "repeat-ask", call: "instance:show_thread", references: input.references, verification: input.verification },
    { id: "source-only", kind: "forced", call: "instance:inventory", findingOnly: true, references: [input.source], verification: input.verification },
  ];
  const model = buildJourneyFlow(input), cells = model.matrix.rows.find(row => row.id === "A").cells;
  assert.deepEqual(cells["instance:show_thread"].findings.map(finding => finding.id), ["call"]);
  assert.deepEqual(cells["instance:read_thread"].findings, []);
  assert.equal(cells["instance:inventory"], undefined);
  assert.equal(model.byId.A.calls.tools.some(tool => tool.name === "inventory"), false);
  assert.equal(model.byId.B.mainKinds.includes("merge"), true);
});

test("authored calls precede mapped calls and mapped empty steps suppress inventory", () => {
  const input = fixture(), flow = input.flowFiles["/flows/sample.json"];
  input.catalog.operations[2].journeySteps = [{ flow: "sample", step: "first" }];
  let index = buildToolIndex(input.catalog, input.flowFiles, { "sample#first": { tools: [], missing: [] } });
  assert.deepEqual(index.byStep["sample#first"].tools, []);
  flow.steps[0].screens[0].chat[0].mcp = ["show_thread"];
  index = buildToolIndex(input.catalog, input.flowFiles, { "sample#first": { tools: [input.catalog.operations[1]], missing: [] } });
  assert.deepEqual(index.byStep["sample#first"].tools, [input.catalog.operations[0]]);
});

test("only holds facts produce out marks, counts, missing states and place matrix entries", () => {
  for (const status of [undefined, "unproven", "wrong"]) {
    const input = fixture(), references = input.references;
    const verification = status === undefined ? undefined : { status, reason: "This branch has not established the claim.", references };
    input.map.actions.A.moves = [
      input.person("outside", "github", "outside", { verification }),
      input.person("client", "client", "client", { verification }),
      input.person("manual", "studio", "ours", { verification, mcpPath: { operations: ["instance:read_thread"], available: true, references } }),
      input.person("unavailable", "studio", "ours", { verification, mcpPath: { operations: ["instance:read_thread"], available: false, references } }),
      input.person("no-call", "studio", "ours", { verification }),
    ];
    const model = buildJourneyFlow(input), action = model.byId.A;
    assert.deepEqual(action.outOfBotMarks, []);
    assert.deepEqual(action.exitPlaces, []);
    assert.ok(model.exitChips.every(chip => chip.count === 0));
    assert.deepEqual(action.missingMcpPaths, []);
    assert.deepEqual(model.missingMcpPaths, []);
    assert.deepEqual(model.matrix.rows[0].cells, {});
    assert.equal(model.totals.trips, 0);
    assert.equal(model.totals.byHand, 0);
    assert.equal(model.totals.client, 0);
    for (const kind of ["direct-link", "by-hand", "client"]) {
      assert.deepEqual(model.outOfBotCounts[kind], { main: 0, other: 0, cards: 0, mainCards: 0, otherOnlyCards: 0 });
      assert.equal(model.chipCounts[kind], 0);
    }
    if (status !== undefined) assert.equal(action.moves[0].verification.reason, verification.reason);
  }
});

test("same-actor unavailable calls become missing paths; unknown availability remains neutral", () => {
  for (const available of [undefined, null, false, true]) {
    const input = fixture(), references = input.references;
    input.map.actions.A.moves = [input.person("manual", "studio", "ours", {
      mcpPath: { operations: ["instance:read_thread"], available, references },
    })];
    const model = buildJourneyFlow(input), action = model.byId.A;
    assert.equal(action.outOfBotMarks.length, Number(available === true));
    assert.equal(model.outOfBotCounts["by-hand"].main, Number(available === true));
    assert.equal(model.missingMcpPaths.length, Number(available === false));
    assert.equal(action.mainKinds.includes("not-reachable"), available === false);
    assert.equal(Boolean(model.matrix.rows[0].cells["place:studio"]), true, "ownership does not depend on availability");
    assert.deepEqual(action.calls.tools, []);
  }
  const input = fixture();
  const person = input.person("not-exposed", "studio", "ours", {
    verification: { ...input.verification, available: false, reason: "The previous by-hand verdict was wrong: no operation exists." },
  });
  input.map.actions.A.moves = [person];
  let model = buildJourneyFlow(input);
  assert.equal(model.missingMcpPaths.length, 1);
  assert.deepEqual(model.byId.A.outOfBotMarks, []);
  person.verification.available = null;
  model = buildJourneyFlow(input);
  assert.deepEqual(model.missingMcpPaths, []);
  assert.equal(model.matrix.rows[0].cells["place:studio"].state, "person");
  assert.equal(model.matrix.rows[0].cells["place:studio"].count, 1);
});

test("unproven or unverified findings retain reasons without tinting cards, partners or matrix", () => {
  for (const status of [undefined, "unproven", "wrong", "holds"]) {
    const input = fixture(), references = input.references;
    const verification = status === undefined ? undefined : { status, reason: "A verdict on this exact claim.", references };
    input.map.actions.A.findings = [
      { id: "round", kind: "merge", with: ["B"], references, verification },
      { id: "repeat", kind: "repeat-ask", call: "instance:show_thread", references, verification },
    ];
    const model = buildJourneyFlow(input), action = model.byId.A, holds = status === "holds";
    assert.equal(action.mainKinds.includes("merge"), holds);
    assert.equal(model.byId.B.mainKinds.includes("merge"), holds);
    assert.equal(model.chipCounts.merge, holds ? 2 : 0);
    assert.equal(model.chipCounts["repeat-ask"], holds ? 1 : 0);
    assert.equal(model.matrix.rows[0].cells["instance:show_thread"].findings.length, Number(holds));
    assert.equal(action.findings.length, 2);
    if (status !== undefined) assert.equal(action.findings[0].verification.reason, verification.reason);
    assert.deepEqual(action.calls.tools, [input.catalog.operations[0]]);
  }
});

test("compound person subacts preserve references and finding targets without multiplying exits", () => {
  const input = fixture(), references = input.references;
  const person = input.person("ceremony", "studio", "ours", {
    mustBeBrowser: true, rule: input.source,
    subacts: [
      { id: "choose-project", text: "Choose the project", references },
      { id: "consent", text: "Approve access", references },
    ],
  });
  input.map.actions.A.moves = [person];
  input.map.actions.A.findings = [{
    id: "picker", kind: "forced", move: "choose-project", references, verification: input.verification,
  }];
  const model = buildJourneyFlow(input);
  assert.equal(model.outOfBotCounts["direct-link"].main, 1);
  assert.equal(model.byId.A.outOfBotMarks.length, 1);
  assert.equal(model.matrix.rows[0].cells["place:studio"].count, 1);
  assert.deepEqual(model.byId.A.moves[0].subacts, person.subacts);
  person.subacts[0].references = [{ ...input.journey, step: "absent" }];
  assert.throws(() => buildJourneyFlow(input), /unknown journey/);
});

test("holds alone never turns an absent or empty MCP path into a missing state", () => {
  const input = fixture(), references = input.references;
  input.map.actions.A.moves = [
    input.person("no-path", "studio", "ours"),
    input.person("empty-path", "studio", "ours", { mcpPath: { operations: [], available: true, references } }),
    input.person("unknown-path", "studio", "ours", { mcpPath: { operations: [], available: null, references } }),
  ];
  const model = buildJourneyFlow(input), action = model.byId.A;
  assert.deepEqual(action.outOfBotMarks, []);
  assert.deepEqual(action.missingMcpPaths, []);
  assert.equal(model.matrix.rows[0].cells["place:studio"].state, "person");
  assert.equal(model.matrix.rows[0].cells["place:studio"].count, 3);
  assert.equal(model.matrix.columns.some(column => column.kind === "call" && model.matrix.rows[0].cells[column.id]), false);
  assert.equal(action.kindTypes.includes("not-reachable"), false);
  assert.equal(model.chipCounts["not-reachable"], 0);
  assert.equal(model.outOfBotCounts["by-hand"].main, 0);
});
