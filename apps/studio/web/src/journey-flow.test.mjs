import assert from "node:assert/strict";
import test from "node:test";
import { buildJourneyFlow, deriveMoveKind, measureFlow } from "./journey-flow.mjs";
import { buildToolIndex, toolKey } from "./mcp-surface-index.mjs";

function fixture() {
  const source = { kind: "source", server: "instance", commit: "pinned", path: "src/tools.rs" };
  const journey = { kind: "journey", file: "sample.json", step: "first" };
  const references = [journey, source];
  function tool(name, server = "instance") {
    return { server, name, journeySteps: [], availability: [], kind: "read", surface: "tool" };
  }
  function call(operation = "instance:show_thread", id = "read") {
    return { id, kind: "call", actor: "bot", surface: "bot", references, call: { operation, references, payload: { sends: "Thread ID", getsBack: "The question" } } };
  }
  function person(id, place, owner, extra = {}) {
    return { id, kind: "person", actor: "you", surface: "bot", text: id, references, place, owner, mustBeBrowser: false, mcpPath: null, ...extra };
  }
  function action() {
    return { moves: [call()], findings: [], otherPaths: [], evalIds: [] };
  }
  return {
    map: { actions: { A: action(), B: action(), C: action() }, evalReferences: { runtime: "tests/runtime.rs#scenario" } },
    actions: ["A", "B", "C"].map(id => ({ id, label: id, actor: "you", built: true, link: { file: "sample.json", step: "first" } })),
    groups: [{ id: "first", name: "First", actions: ["A", "B"] }, { id: "side", name: "Side", side: true, actions: ["C"] }],
    actors: ["you", "bot", "system", "teammate"].map(id => ({ id, label: id })),
    surfaces: ["bot", "github", "studio", "client"].map(id => ({ id, label: id })),
    catalog: { sources: [{ server: "instance", commit: "pinned" }], operations: [tool("show_thread"), tool("read_thread"), tool("inventory"), tool("status", "account")], capabilityGroups: [{ id: "threads", name: "Threads", operations: ["instance:show_thread"] }], stepCoverage: {} },
    flowFiles: { "/flows/sample.json": { id: "sample", steps: [{ id: "first", screens: [{ chat: [{ from: "person", text: "Show the thread" }] }, { card: "thread", data: { title: "Actual thread" } }] }] } },
    evals: [{ id: "passed", status: "PASS" }, { id: "pending", status: "NOT RUN" }],
    source, journey, references, call, person,
  };
}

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

test("person kinds come only from place, owner, entry, and browser requirement", () => {
  const { person } = fixture();
  for (const [move, expected] of [
    [person("chat", null, null), null],
    [person("entry", "studio", "ours", { entry: true }), null],
    [person("client", "client", "client"), "client"],
    [person("outside", "github", "outside"), "direct-link"],
    [person("manual", "studio", "ours"), "by-hand"],
    [person("required", "studio", "ours", { mustBeBrowser: true }), "direct-link"],
    [person("unknown", null, null, { classificationNote: "No place established" }), null],
  ]) assert.equal(deriveMoveKind(move), expected);
});

test("totals and numeric chips agree with independent counts across all cards", () => {
  const input = fixture();
  input.map.actions.A.moves.unshift(input.person("manual", "studio", "ours"), input.person("paste", null, null));
  input.map.actions.B.moves.unshift(input.person("external", "github", "outside"));
  input.map.actions.C.moves.unshift(input.person("setup", "client", "client"));
  input.map.actions.A.otherPaths = [
    { id: "outside", name: "Direct route", kind: "direct-link", references: input.references },
    { id: "another", name: "Another direct route", kind: "direct-link", references: input.references },
    { id: "neutral", name: "Already connected", kind: null, references: input.references },
  ];
  const model = buildJourneyFlow(input), moves = model.actions.flatMap(action => action.moves);
  assert.deepEqual(model.totals, {
    actions: model.actions.length,
    trips: moves.filter(move => move.kind === "person" && move.place && ["ours", "outside"].includes(move.owner) && !move.entry).length,
    byHand: moves.filter(move => move.kind === "person" && move.place && move.owner === "ours" && !move.mustBeBrowser && !move.entry).length,
    client: moves.filter(move => move.kind === "person" && move.place && move.owner === "client" && !move.entry).length,
    calls: moves.filter(move => move.kind === "call").length,
  });
  assert.deepEqual(measureFlow(model.actions), model.totals);
  assert.equal(model.byId.A.otherPaths.find(path => path.id === "neutral").kind, null);
  assert.equal(model.byId.A.kindTypes.includes(null), false);
  for (const kind of model.kinds) assert.equal(model.chipCounts[kind.id], model.actions.filter(action => action.mainKinds.includes(kind.id) || action.alternativeKinds.includes(kind.id)).length);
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
    [input => { input.map.actions.A.findings = [{ id: "claim", kind: "merge", with: ["absent"], references: input.references }]; }, /unknown finding partner/],
    [input => { input.map.actions.A.moves.push(input.person("browser", "studio", "ours", { mustBeBrowser: true })); }, /browser rule/],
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

test("the generic metadata call retains its display and one underlying read", () => {
  const input = fixture(), call = input.map.actions.A.moves[0].call;
  call.runs = "instance:read_thread";
  call.displayName = "read knowledge/<document>";
  call.addressing = "id-or-path";
  const action = buildJourneyFlow(input).byId.A;
  assert.equal(action.moves[0].call.run, input.catalog.operations[1]);
  assert.equal(action.moves[0].call.displayName, call.displayName);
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

test("matrix ties are bidirectional and column counts are sums of actual moves", () => {
  const input = fixture();
  input.map.actions.A.moves.push(input.person("outside", "github", "outside"), input.call("account:status", "status"));
  const model = buildJourneyFlow(input);
  for (const row of model.matrix.rows) {
    for (const move of row.action.moves) {
      if (move.kind !== "call" && !(move.kind === "person" && move.place && !move.entry)) continue;
      const column = move.kind === "call" ? move.call.operation : `place:${move.place}`;
      assert.ok(row.cells[column].moves.includes(move.id));
    }
    for (const cell of Object.values(row.cells)) {
      assert.equal(cell.count, cell.moves.length);
      for (const id of cell.moves) {
        const move = row.action.moves.find(move => move.id === id);
        assert.equal(cell.column, move.kind === "call" ? move.call.operation : `place:${move.place}`);
      }
    }
  }
  for (const column of model.matrix.columns) {
    const recount = model.matrix.rows.reduce((sum, row) => sum + (row.cells[column.id]?.count ?? 0), 0);
    assert.equal(column.count, recount);
    assert.equal(model.matrix.totals[column.id], recount);
    if (column.tool) assert.equal(toolKey(column.tool), column.id);
  }
  assert.equal(model.matrix.columns[0].tool.server, "account");
  assert.equal(model.matrix.columns.find(column => column.id === "instance:show_thread").group, input.catalog.capabilityGroups[0]);
});

test("only named call findings tint cells; finding-only claims never invent a call", () => {
  const input = fixture();
  input.map.actions.A.moves.push(input.call("instance:read_thread", "other-read"));
  input.map.actions.A.findings = [
    { id: "card", kind: "merge", with: ["B"], references: input.references },
    { id: "call", kind: "repeat-ask", call: "instance:show_thread", references: input.references },
    { id: "source-only", kind: "forced", call: "instance:inventory", findingOnly: true, references: [input.source] },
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
