import { flowCast, indexHash } from "./mcp-apps-index.mjs";
import { toolKey, toolLabel } from "./mcp-surface-index.mjs";

export const FLOW_KINDS = [
  { id: "direct-link", label: "Direct link", family: "out" },
  { id: "by-hand", label: "By hand", family: "out" },
  { id: "client", label: "Bot setup", family: "out" },
  { id: "merge", label: "One round", family: "redundant" },
  { id: "repeat-ask", label: "Asked again", family: "redundant" },
  { id: "forced", label: "One answer", family: "redundant" },
  { id: "not-reachable", label: "Not reachable", family: "missing" },
  { id: "not-built", label: "Not built", family: "missing" },
  { id: "no-journey", label: "No journey", family: "missing" },
  { id: "no-chat", label: "No chat in the journey", family: "missing" },
  { id: "no-step", label: "No step", family: "missing" },
  { id: "no-eval", label: "No eval", family: "missing" },
  { id: "proof-unproven", label: "Not proven yet", family: "proof" },
  { id: "proof-local", label: "Proven locally", family: "proof" },
  { id: "proof-hosted", label: "Proven on hosted", family: "proof" },
];

function unique(values) { return [...new Set(values)]; }
function fail(message) { throw new Error(`Journey flow: ${message}`); }

function hasExchange(screens) {
  const turns = screens.flatMap(screen => screen.chat ?? []);
  return turns.some(turn => turn.from === "person") && turns.some(turn => turn.from === "bot")
    || screens.some(screen => screen.conversation && hasExchange(screen.conversation.screens));
}

export function deriveMoveKind(move) {
  if (move.kind !== "person" || move.entry || !move.place) return null;
  if (move.owner === "client") return "client";
  if (move.owner === "outside" || move.mustBeBrowser) return "direct-link";
  if (move.owner === "ours") return "by-hand";
  return null;
}

export function isOutMove(move) {
  const kind = deriveMoveKind(move);
  return kind === "direct-link" || kind === "by-hand";
}

export function measureFlow(actions) {
  const totals = { actions: actions.length, trips: 0, byHand: 0, client: 0, calls: 0 };
  for (const action of actions) for (const move of action.moves) {
    if (move.kind === "call") totals.calls++;
    const kind = deriveMoveKind(move);
    if (kind === "direct-link" || kind === "by-hand") totals.trips++;
    if (kind === "by-hand") totals.byHand++;
    if (kind === "client") totals.client++;
  }
  return totals;
}

export function buildJourneyFlow({ map, actions: definitions, groups, actors, surfaces, catalog, flowFiles, evals = [] }) {
  const files = Object.fromEntries(Object.entries(flowFiles).map(([file, flow]) => [file.split("/").at(-1), flow]));
  const operations = new Map(catalog.operations.map(operation => [toolKey(operation), operation]));
  const actorLabels = new Map(actors.map(actor => [actor.id, actor.label]));
  const surfaceLabels = new Map(surfaces.map(surface => [surface.id, surface.label]));
  const evalById = new Map(evals.map(entry => [entry.id, entry]));
  const kindIds = new Set(FLOW_KINDS.map(kind => kind.id));
  const byId = {}, byStep = {};
  function resolveStep(reference) {
    const flow = files[reference.file];
    const index = flow?.steps.findIndex(step => step.id === reference.step);
    if (!flow || index < 0) fail(`unknown journey ${reference.file}#${reference.step}`);
    return { flow, step: flow.steps[index], index };
  }
  function references(refs, context) {
    if (!Array.isArray(refs) || !refs.length) fail(`${context} needs references`);
    for (const ref of refs) {
      if (ref.kind === "journey") {
        const { flow } = resolveStep(ref);
        if (ref.platform && !flow.observed?.[ref.platform]?.some(entry => entry.step === ref.step)) fail(`unknown recording ${ref.file}#${ref.step}/${ref.platform}`);
      } else if (ref.kind !== "source" || !ref.path || !catalog.sources.some(source => source.server === ref.server && source.commit === ref.commit)) fail(`unknown source reference on ${context}`);
    }
  }
  function operation(key) {
    const tool = operations.get(key);
    if (!tool) fail(`unknown operation ${key}`);
    return tool;
  }
  for (const definition of definitions) {
    const { id } = definition, mapped = map.actions[id];
    if (!mapped || byId[id]) fail(`missing/duplicate action ${id}`);
    if (!actorLabels.has(definition.actor)) fail(`unknown actor on ${id}`);
    const findings = mapped.findings ?? [], paths = mapped.otherPaths ?? [];
    const findingIds = new Set(), moveIds = new Set(), pathIds = new Set();
    for (const path of paths) {
      if (!path.id || pathIds.has(path.id) || path.kind !== null && !kindIds.has(path.kind)) fail(`invalid other path ${id}/${path.id}`);
      pathIds.add(path.id);
      references(path.references, `other path ${id}/${path.id}`);
    }
    for (const finding of findings) {
      if (!finding.id || findingIds.has(finding.id) || !kindIds.has(finding.kind) || FLOW_KINDS.find(kind => kind.id === finding.kind).family === "out" || finding.kind.startsWith("proof-")) fail(`invalid finding ${id}/${finding.id}`);
      findingIds.add(finding.id);
      references(finding.references, `finding ${id}/${finding.id}`);
      if (finding.call) operation(finding.call);
      if (finding.path && !pathIds.has(finding.path)) fail(`unknown finding path ${id}/${finding.path}`);
    }
    const moves = mapped.moves.map(move => {
      if (!move.id || moveIds.has(move.id)) fail(`duplicate/missing move ${id}/${move.id}`);
      moveIds.add(move.id);
      references(move.references, `move ${id}/${move.id}`);
      if (!actorLabels.has(move.actor) || move.surface && !surfaceLabels.has(move.surface)) fail(`unknown move actor/surface ${id}/${move.id}`);
      if (move.kind !== "call" && move.call) fail(`non-call move contains call ${id}/${move.id}`);
      if (move.kind === "person") {
        if (move.mustBeBrowser) references(Array.isArray(move.rule) ? move.rule : [move.rule].filter(Boolean), `browser rule ${id}/${move.id}`);
        if (move.mcpPath) {
          move.mcpPath.operations.forEach(operation);
          references(move.mcpPath.references, `MCP path ${id}/${move.id}`);
        }
      } else if (move.kind === "call") {
        if (!["bot", "teammate-bot"].includes(move.actor) || move.surface !== "bot") fail(`call must be bot-facing ${id}/${move.id}`);
        references(move.call.references, `call ${id}/${move.id}`);
        const noJourney = !definition.link || findings.some(finding => finding.kind === "no-journey" && !finding.path && (!finding.move || finding.move === move.id) && (!finding.call || finding.call === move.call.operation));
        if (!move.call.references.some(ref => ref.kind === "source") || !noJourney && !move.call.references.some(ref => ref.kind === "journey")) fail(`call needs source and journey references ${id}/${move.id}`);
        const { runs, ...call } = move.call;
        return { ...move, flowKind: null, call: { ...call, tool: operation(call.operation), ...(runs ? { run: operation(runs) } : {}) } };
      } else if (!["handoff", "system", "missing"].includes(move.kind)) fail(`unknown move kind ${move.kind}`);
      return { ...move, flowKind: deriveMoveKind(move) };
    });
    for (const finding of findings) if (finding.move && !moveIds.has(finding.move)) fail(`unknown finding move ${id}/${finding.move}`);
    const callMoves = moves.filter(move => move.kind === "call");
    for (const move of callMoves) if (move.call.run && callMoves.some(other => other.call.operation === toolKey(move.call.run))) fail(`wrapper and underlying call duplicated ${id}`);
    const conversation = [];
    let journey;
    if (definition.link) {
      const resolved = resolveStep(definition.link);
      const { flow, step } = resolved;
      let screens = step.screens ?? [], who = step.who, cast = step.cast ?? flowCast(flow);
      let source = { kind: "authored" };
      if (!hasExchange(screens)) {
        const hints = unique(moves.flatMap(move => [...move.references, ...(move.kind === "call" ? move.call.references : [])]).filter(ref => ref.kind === "journey" && ref.file === definition.link.file && ref.step === step.id && ref.platform).map(ref => ref.platform));
        if (hints.length > 1) fail(`conflicting recording references on ${id}`);
        const platforms = unique([...hints, cast, ...Object.keys(flow.observed ?? {})].filter(Boolean));
        let selected;
        for (const platform of platforms) {
          const entries = flow.observed?.[platform] ?? [];
          const index = entries.findIndex(entry => entry.step === step.id && !entry.blocked && (hints.includes(platform) || !entry.setup && entry.departs === null) && hasExchange(entry.screens ?? []));
          if (index < 0) continue;
          selected = entries[index];
          screens = selected.screens;
          who = selected.who;
          cast = platform;
          source = { kind: "recorded", platform, index };
          break;
        }
        if (!selected && !screens.some(screen => screen.chat?.length || screen.card || screen.web || screen.wireframe || screen.conversation)) screens = [];
      }
      if (screens.length) conversation.push({ ...definition.link, flow, screens, cast, who, source });
      journey = { ...resolved, href: indexHash({ tab: "flows", sub: "web", flow: flow.id, step: resolved.index + 1, platform: "", splices: false }) };
    }
    const personMoves = moves.filter(move => move.kind === "person");
    const native = definition.actor === "system" || personMoves[0]?.owner === "client" || journey && !journey.step.cast
      || personMoves.length > 0 && personMoves.every(move => move.place && move.owner !== "client") && !moves.some(move => move.kind === "handoff");
    const speaksToBot = personMoves.some(move => move.surface === "bot" && move.place === null && move.owner !== "client"
      && !move.references.some(ref => ref.kind === "source" && ref.path.includes("/mcp-apps/cards/")));
    let conversationHole = null;
    if (!native && !journey) conversationHole = "no-journey";
    else if (!native && speaksToBot && !conversation.some(ref => hasExchange(ref.screens))) conversationHole = "no-chat";
    const actionEvals = unique(mapped.evalIds).map(evalId => {
      const entry = evalById.get(evalId);
      if (!entry && !Object.hasOwn(map.evalReferences ?? {}, evalId)) fail(`unknown eval ${evalId}`);
      let state = "no record";
      if (entry?.status === "PASS") state = "passed";
      else if (entry?.status === "NOT RUN") state = "not run";
      return { ...entry, id: evalId, status: entry?.status ?? null, state, reference: entry?.reference ?? map.evalReferences?.[evalId] };
    });
    const mainKinds = findings.filter(finding => !finding.path && finding.kind !== "no-journey" && finding.kind !== "no-chat").map(finding => finding.kind);
    mainKinds.push(...moves.map(move => move.flowKind).filter(Boolean));
    if (!definition.built || moves.some(move => move.kind === "missing")) mainKinds.push("not-built");
    if (!actionEvals.length) mainKinds.push("no-eval");
    if (conversationHole) mainKinds.push(conversationHole);
    if (["unproven", "local", "hosted"].includes(definition.proof)) mainKinds.push(`proof-${definition.proof}`);
    const otherPaths = paths.map(path => ({ ...path, couldBe: (path.couldBe ?? []).map(operation) }));
    const alternativeKinds = unique([...paths.map(path => path.kind).filter(kind => kind !== null), ...findings.filter(finding => finding.path).map(finding => finding.kind)]);
    const calls = { tools: unique(callMoves.map(move => move.call.tool)), missing: moves.filter(move => move.kind === "missing").map(move => ({ name: move.text, group: id })) };
    const person = moves.find(move => move.kind === "person");
    let surface = "bot";
    if (person?.owner !== "client" && surfaceLabels.has(person?.place)) surface = person.place;
    byId[id] = { ...definition, surface, actorId: definition.actor, actor: `${actorLabels.get(definition.actor)} · ${surfaceLabels.get(surface) ?? surface}`, opens: true, moves, calls, findings, conversation, conversationHole, otherPaths, evals: actionEvals, ...(journey ? { journey } : {}), mainKinds: unique(mainKinds), alternativeKinds, kindTypes: [] };
    const refs = [...(definition.link ? [definition.link] : []), ...moves.flatMap(move => [...move.references, ...(move.kind === "call" ? move.call.references : [])].filter(ref => ref.kind === "journey"))];
    for (const ref of refs) {
      const { flow, step } = resolveStep(ref);
      byStep[`${flow.id}#${step.id}`] ??= { tools: [], missing: [] };
    }
    for (const move of moves) {
      if (move.kind !== "call" && move.kind !== "missing") continue;
      const refs = move.kind === "call" ? move.call.references : move.references;
      for (const ref of refs.filter(ref => ref.kind === "journey")) {
        const { flow, step } = resolveStep(ref), stepCalls = byStep[`${flow.id}#${step.id}`];
        if (move.kind === "call" && !stepCalls.tools.includes(move.call.tool)) stepCalls.tools.push(move.call.tool);
        if (move.kind === "missing" && !stepCalls.missing.some(item => item.name === move.text)) stepCalls.missing.push({ name: move.text, group: id });
      }
    }
  }
  for (const id of Object.keys(map.actions)) if (!byId[id]) fail(`mapped action lacks definition ${id}`);
  const membership = new Map();
  const groupModels = groups.map(group => ({ ...group, items: group.actions.map(id => {
    if (!byId[id] || membership.has(id)) fail(`unknown/duplicate membership ${id}`);
    membership.set(id, group.id);
    return byId[id];
  }) }));
  if (membership.size !== definitions.length) fail("every action must belong to exactly one flow");
  const actions = groupModels.flatMap(group => group.items);
  for (const action of actions) for (const finding of action.findings) for (const id of finding.with ?? []) {
    if (!byId[id]) fail(`unknown finding partner ${id}`);
    if (finding.kind === "merge") {
      const kinds = finding.path ? byId[id].alternativeKinds : byId[id].mainKinds;
      if (!kinds.includes("merge")) kinds.push("merge");
    }
  }
  for (const action of actions) {
    action.alternativeKinds = action.alternativeKinds.filter(kind => !action.mainKinds.includes(kind));
    action.kindTypes = unique([...action.mainKinds, ...action.alternativeKinds]);
  }
  const chipCounts = Object.fromEntries(FLOW_KINDS.map(({ id }) => [id, actions.filter(action => action.kindTypes.includes(id)).length]));
  const columnById = new Map(), rows = [];
  const groupByOperation = new Map((catalog.capabilityGroups ?? []).flatMap(group => group.operations.map(key => [key, group])));
  for (const action of actions) {
    const cells = {};
    for (const move of action.moves) {
      if (move.kind !== "call" && !(move.kind === "person" && move.place && !move.entry)) continue;
      const isCall = move.kind === "call", id = isCall ? move.call.operation : `place:${move.place}`;
      if (!columnById.has(id)) columnById.set(id, isCall
        ? { id, kind: "call", label: toolLabel(move.call.tool), tool: move.call.tool, group: groupByOperation.get(id), count: 0 }
        : { id, kind: "place", label: surfaceLabels.get(move.place) ?? move.place, count: 0 });
      const cell = cells[id] ??= { column: id, count: 0, moves: [], findings: [], kinds: [], state: isCall ? "call" : "person" };
      cell.count++;
      cell.moves.push(move.id);
      if (move.flowKind && !cell.kinds.includes(move.flowKind)) cell.kinds.push(move.flowKind);
      columnById.get(id).count++;
    }
    for (const finding of action.findings) {
      if (finding.path || !finding.call || !cells[finding.call]) continue;
      cells[finding.call].findings.push(finding);
      cells[finding.call].kinds = unique([...cells[finding.call].kinds, finding.kind]);
      if (["not-reachable", "not-built", "no-journey"].includes(finding.kind)) cells[finding.call].state = "missing";
    }
    rows.push({ id: action.id, action, group: membership.get(action.id), cells });
  }
  const columns = [...columnById.values()].sort((a, b) => {
    const rank = column => column.kind === "place" ? 2 : Number(column.tool.server !== "account");
    return rank(a) - rank(b);
  });
  const matrix = { columns, rows, totals: Object.fromEntries(columns.map(column => [column.id, column.count])) };
  return { actions, byId, groups: groupModels, stages: groupModels.filter(group => !group.side), sideFlows: groupModels.filter(group => group.side), byStep, totals: measureFlow(actions), chipCounts, matrix, kinds: FLOW_KINDS };
}
