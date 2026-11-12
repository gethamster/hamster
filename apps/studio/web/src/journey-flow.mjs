import { flowCast, indexHash } from "./mcp-apps-index.mjs";
import { toolKey, toolLabel } from "./mcp-surface-index.mjs";

export const MATRIX_CALL_MARKS = [
  { id: "actual", label: "The bot makes this call here" },
  { id: "potential", label: "The bot has this call; a person opens our page instead" },
];

export const FLOW_KINDS = [
  { id: "direct-link", label: "Direct link", family: "out" },
  { id: "by-hand", label: "By hand", family: "out" },
  { id: "client", label: "Bot set-up", family: "out" },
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

const EXIT_GROUPS = [
  { id: "off-platform", label: "Off platform" },
  { id: "on-platform-off-bot", label: "On platform, off bot" },
];

function canonicalPlaceIds(id, placesById, ancestors = []) {
  const place = placesById.get(id);
  if (!place) fail(`unknown exit place ${id}`);
  if (ancestors.includes(id)) fail(`cyclic exit place ${id}`);
  return place.placeIds
    ? unique(place.placeIds.flatMap(child => canonicalPlaceIds(child, placesById, [...ancestors, id])))
    : [id];
}

function exitGroup(move) {
  if (move.kind !== "person" || move.entry || !move.place || move.verification?.status !== "holds" || !move.owner) return null;
  return move.owner === "ours" ? "on-platform-off-bot" : "off-platform";
}

function summarizeExitPlaces(action, placesById) {
  const places = new Map();
  for (const route of [{ moves: action.moves }, ...action.otherPaths]) for (const move of route.moves) {
    const group = exitGroup(move);
    if (!group) continue;
    for (const id of canonicalPlaceIds(move.place, placesById)) {
      const definition = placesById.get(id);
      const place = places.get(id) ?? { place: id, label: definition.label, group, pathNames: [], operations: [] };
      if (route.name && !place.pathNames.includes(route.name)) place.pathNames.push(route.name);
      place.operations = unique([...place.operations, ...(move.mcpPath?.operations ?? [])]);
      places.set(id, place);
    }
  }
  return [...places.values()];
}

function unique(values) { return [...new Set(values)]; }
function fail(message) { throw new Error(`Journey flow: ${message}`); }

function hasExchange(screens) {
  const turns = screens.flatMap(screen => screen.chat ?? []);
  return turns.some(turn => turn.from === "person") && turns.some(turn => turn.from === "bot")
    || screens.some(screen => screen.conversation && hasExchange(screen.conversation.screens));
}

function moveReferences(move) {
  return [
    ...move.references,
    ...(move.subacts ?? []).flatMap(subact => subact.references),
    ...(move.kind === "call" ? move.call.references : []),
  ];
}

function hasMissingMcpPath(move) {
  if (move.kind !== "person" || move.entry || !move.place || move.owner !== "ours" || move.mustBeBrowser) return false;
  if (move.verification?.status !== "holds") return false;
  return move.verification.available === false || move.mcpPath?.available === false;
}

export function deriveMoveKind(move) {
  if (move.kind !== "person" || move.entry || !move.place || move.verification?.status !== "holds") return null;
  if (move.owner === "client") return "client";
  if (move.owner === "outside" || move.mustBeBrowser) return "direct-link";
  if (move.owner === "ours" && move.verification.available !== false && move.verification.available !== null && move.mcpPath?.available === true && move.mcpPath.operations.length > 0) return "by-hand";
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

function emptyOutOfBotCounts() {
  return Object.fromEntries(FLOW_KINDS.filter(kind => kind.family === "out").map(({ id }) => [
    id, { main: 0, other: 0, cards: 0, mainCards: 0, otherOnlyCards: 0 },
  ]));
}

function summarizeOutOfBot(action) {
  const marks = new Map(), counts = emptyOutOfBotCounts(), missingMcpPaths = [];
  const routes = [{ moves: action.moves }, ...action.otherPaths];
  for (const route of routes) {
    const main = route.id === undefined;
    for (const move of route.moves) {
      if (move.flowKind) {
        const kind = move.flowKind, key = `${kind}:${move.place}`;
        const mark = marks.get(key) ?? { kind, place: move.place, placeLabel: move.placeLabel, main: false, operations: [] };
        mark.main ||= main;
        mark.operations = unique([...mark.operations, ...(move.mcpPath?.operations ?? [])]);
        marks.set(key, mark);
        if (main) counts[kind].main++;
        else counts[kind].other++;
      } else if (hasMissingMcpPath(move)) {
        missingMcpPaths.push({
          action: action.id, move: move.id, ...(main ? {} : { path: route.id }),
          place: move.place, placeLabel: move.placeLabel, main, kind: "not-reachable", references: move.references,
        });
      }
    }
  }
  for (const count of Object.values(counts)) {
    count.cards = Number(count.main + count.other > 0);
    count.mainCards = Number(count.main > 0);
    count.otherOnlyCards = Number(count.main === 0 && count.other > 0);
  }
  return { outOfBotMarks: [...marks.values()], outOfBotCounts: counts, missingMcpPaths };
}

export function validatePayloadSchemas(schemas, sources) {
  if (!schemas) fail("missing payload schemas");
  const texts = new Map();
  for (const [namespace, records] of [["tools", schemas.tools], ["operations", schemas.operations]]) {
    for (const [key, schema] of Object.entries(records)) {
      if (!schema.sourceRefs?.length) fail(`missing payload sources ${namespace}:${key}`);
      texts.set(`${namespace}:${key}`, schema.sourceRefs.map(id => {
        const witness = schemas.witnesses[id];
        if (!witness || !witness.path || !witness.lines || !witness.excerpt
          || !sources.some(source => source.server === witness.server && source.commit === witness.commit)) fail(`unknown payload source ${namespace}:${key}/${id}`);
        return witness.excerpt;
      }).join("\n"));
    }
  }
  function grounded(name, refs, namespace, context) {
    if (!refs?.length || refs.some(ref => !ref.startsWith(`${namespace}:`) || !texts.has(ref))) fail(`unknown payload witness ${context}`);
    const text = refs.map(ref => texts.get(ref)).join("\n");
    const tokens = name.match(/[A-Za-z_][A-Za-z_0-9]*/g) ?? [];
    if (!tokens.length || tokens.some(token => !new RegExp(`\\b${token}\\b`).test(text))) fail(`unsourced payload field ${context}/${name}`);
  }
  for (const [key, schema] of Object.entries(schemas.tools)) {
    if (key !== `${schema.server}:${schema.registeredToolName}`) fail(`invalid registered method ${key}`);
    for (const field of schema.inputs) grounded(field.name, field.witnessRefs, "tools", key);
  }
  for (const [key, schema] of Object.entries(schemas.operations)) {
    const tool = schemas.tools[schema.toolSchema];
    if (!tool || schema.method !== tool.registeredToolName) fail(`unknown payload method ${key}`);
    for (const field of schema.routeInputs ?? []) {
      grounded(field.name, field.witnessRefs, "operations", key);
      if (!tool.inputs.some(input => input.name === field.name)) fail(`unknown route input ${key}/${field.name}`);
    }
    for (const variant of [...Object.values(schema.resultVariants), ...Object.values(schema.refusals)]) {
      if ("conditionalFields" in variant) fail(`noncanonical conditional payload fields ${key}`);
      for (const field of variant.fields) grounded(field.name, field.witnessRefs, "operations", key);
      if (variant.code) grounded(variant.code, variant.witnessRefs, "operations", key);
      if ((variant.preferred ?? []).some(name => !variant.fields.some(field => field.name === name))) fail(`unknown preferred payload field ${key}`);
    }
  }
}

export function deriveCallPayload(schemas, operation, selection) {
  const schema = schemas?.operations[operation];
  const tool = schemas?.tools[schema?.toolSchema];
  if (!schema || !tool || !selection) fail(`missing payload projection ${operation}`);
  const optional = selection.optionalInputs ?? [];
  if (new Set(optional).size !== optional.length
    || optional.some(name => !tool.inputs.some(field => field.name === name && !field.required))) fail(`invalid optional input ${operation}`);
  if (Boolean(selection.result) === Boolean(selection.refusal)) fail(`select one payload outcome ${operation}`);
  const refusal = selection.refusal && schema.refusals[selection.refusal];
  const variant = refusal || schema.resultVariants[selection.result];
  if (!variant) fail(`unknown payload outcome ${operation}`);
  const required = new Set((schema.routeInputs ?? []).filter(field => field.required).map(field => field.name));
  const inputFields = tool.inputs
    .filter(field => field.required || required.has(field.name) || optional.includes(field.name))
    .filter(field => schema.path === null || field.name !== "path")
    .map(field => field.name);
  // A union with unobserved return status cannot promise any conditional field or a fixed remainder.
  const fields = variant.fields.filter(field => !field.conditional).map(field => field.name);
  const outputFields = unique([...(variant.preferred ?? []).filter(name => fields.includes(name)), ...fields]).slice(0, 6);
  const remaining = variant.fields.some(field => field.conditional) ? 0 : fields.length - outputFields.length;
  const summary = outputFields.join(", ") + (remaining ? ` +${remaining}` : "");
  const payload = {
    name: schema.path === null ? schema.method : `${schema.method} ${schema.path}`,
    inputFields, outputFields,
  };
  if (inputFields.length) payload.sends = inputFields.join(", ");
  if (refusal) {
    payload.refused = `${refusal.code}${summary ? ` · ${summary}` : ""}`;
  } else if (summary) {
    payload.getsBack = summary;
  }
  return payload;
}


export function buildJourneyFlow({ map, actions: definitions, groups, actors, surfaces, catalog, flowFiles, evals = [] }) {
  const files = Object.fromEntries(Object.entries(flowFiles).map(([file, flow]) => [file.split("/").at(-1), flow]));
  const operations = new Map(catalog.operations.map(operation => [toolKey(operation), operation]));
  validatePayloadSchemas(catalog.payloadSchemas, catalog.sources);
  const actorLabels = new Map(actors.map(actor => [actor.id, actor.label]));
  const surfaceLabels = new Map(surfaces.map(surface => [surface.id, surface.label]));
  const placesById = new Map();
  for (const place of map.places ?? []) {
    if (!place.id || !place.label || placesById.has(place.id)) fail(`invalid place ${place.id}`);
    placesById.set(place.id, place);
  }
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
  function verification(value, context) {
    if (value === undefined) return;
    if (!value || !["holds", "wrong", "unproven"].includes(value.status) || !value.reason) fail(`invalid verification on ${context}`);
    if (![true, false, null, undefined].includes(value.available)) fail(`invalid verification availability on ${context}`);
    references(value.references, `verification ${context}`);
  }
  for (const definition of definitions) {
    const { id } = definition, mapped = map.actions[id];
    if (!mapped || byId[id]) fail(`missing/duplicate action ${id}`);
    if (!actorLabels.has(definition.actor)) fail(`unknown actor on ${id}`);
    const paths = mapped.otherPaths ?? [];
    const findings = [...(mapped.findings ?? []), ...paths.flatMap(path => (path.findings ?? []).map(finding => ({ ...finding, path: path.id })))];
    const findingIds = new Set(), moveIds = new Set(), pathIds = new Set();
    for (const path of paths) {
      if (!path.id || !path.name || pathIds.has(path.id) || !Array.isArray(path.moves) || "kind" in path || "couldBe" in path) fail(`invalid other path ${id}/${path.id}`);
      pathIds.add(path.id);
      references(path.references, `other path ${id}/${path.id}`);
    }
    for (const finding of findings) {
      if (!finding.id || findingIds.has(finding.id) || !kindIds.has(finding.kind) || FLOW_KINDS.find(kind => kind.id === finding.kind).family === "out" || finding.kind.startsWith("proof-")) fail(`invalid finding ${id}/${finding.id}`);
      findingIds.add(finding.id);
      verification(finding.verification, `finding ${id}/${finding.id}`);
      references(finding.references, `finding ${id}/${finding.id}`);
      if (finding.call) operation(finding.call);
      if (finding.path && !pathIds.has(finding.path)) fail(`unknown finding path ${id}/${finding.path}`);
    }
    function resolveMoves(rawMoves, path) {
      const moves = rawMoves.map(move => {
        if (!move.id || moveIds.has(move.id)) fail(`duplicate/missing move ${id}/${move.id}`);
        moveIds.add(move.id);
        verification(move.verification, `move ${id}/${move.id}`);
        const subactIds = new Set();
        for (const subact of move.subacts ?? []) {
          if (move.kind !== "person" || !subact.id || !subact.text || subactIds.has(subact.id) || subact.id !== move.id && moveIds.has(subact.id)) fail(`invalid subact ${id}/${subact.id}`);
          subactIds.add(subact.id);
          moveIds.add(subact.id);
          references(subact.references, `subact ${id}/${subact.id}`);
        }
        references(move.references, `move ${id}/${move.id}`);
        if (!actorLabels.has(move.actor) || move.surface && !surfaceLabels.has(move.surface)) fail(`unknown move actor/surface ${id}/${move.id}`);
        if (move.kind !== "call" && move.call) fail(`non-call move contains call ${id}/${move.id}`);
        if (move.kind === "person") {
          if (![null, "ours", "outside", "client"].includes(move.owner)) fail(`unknown person owner ${id}/${move.id}`);
          if (move.place !== null && !placesById.has(move.place)) fail(`unknown place ${id}/${move.place}`);
          if (move.mustBeBrowser) references(Array.isArray(move.rule) ? move.rule : [move.rule].filter(Boolean), `browser rule ${id}/${move.id}`);
          let mcpPath = null;
          if (move.mcpPath) {
            if (!Array.isArray(move.mcpPath.operations)) fail(`invalid MCP path ${id}/${move.id}`);
            if (![true, false, null, undefined].includes(move.mcpPath.available)) fail(`invalid MCP path availability ${id}/${move.id}`);
            references(move.mcpPath.references, `MCP path ${id}/${move.id}`);
            mcpPath = { ...move.mcpPath, operations: unique(move.mcpPath.operations.map(operation)) };
          }
          return { ...move, placeLabel: move.place === null ? null : placesById.get(move.place).label, mcpPath, flowKind: deriveMoveKind(move) };
        }
        if (move.kind === "call") {
          if (!["bot", "teammate-bot"].includes(move.actor) || move.surface !== "bot") fail(`call must be bot-facing ${id}/${move.id}`);
          references(move.call.references, `call ${id}/${move.id}`);
          const noJourney = !definition.link || findings.some(finding => finding.kind === "no-journey" && finding.path === path && (!finding.move || finding.move === move.id) && (!finding.call || finding.call === move.call.operation));
          if (!move.call.references.some(ref => ref.kind === "source") || !noJourney && !move.call.references.some(ref => ref.kind === "journey")) fail(`call needs source and journey references ${id}/${move.id}`);
          const { runs, selection, ...call } = move.call;
          const tool = operation(call.operation);
          const payload = deriveCallPayload(catalog.payloadSchemas, call.operation, selection);
          return { ...move, flowKind: null, call: { ...call, payload, tool, ...(runs ? { run: operation(runs) } : {}) } };
        }
        if (!["handoff", "system", "missing"].includes(move.kind)) fail(`unknown move kind ${move.kind}`);
        return { ...move, flowKind: null };
      });
      const calls = moves.filter(move => move.kind === "call");
      for (const move of calls) if (move.call.run && calls.some(other => other.call.operation === toolKey(move.call.run))) fail(`wrapper and underlying call duplicated ${id}`);
      return moves;
    }
    const moves = resolveMoves(mapped.moves);
    const otherPaths = paths.map(path => ({
      ...path, moves: resolveMoves(path.moves, path.id), findings: findings.filter(finding => finding.path === path.id),
    }));
    for (const finding of findings) {
      const routeMoves = finding.path ? otherPaths.find(path => path.id === finding.path).moves : moves;
      if (finding.move && !routeMoves.some(move => move.id === finding.move || move.subacts?.some(subact => subact.id === finding.move))) fail(`unknown finding move ${id}/${finding.move}`);
    }
    const callMoves = moves.filter(move => move.kind === "call");
    const conversation = [];
    let journey;
    if (definition.link) {
      const resolved = resolveStep(definition.link);
      const { flow, step } = resolved;
      let screens = step.screens ?? [], who = step.who, cast = step.cast ?? flowCast(flow);
      let source = { kind: "authored" };
      if (!hasExchange(screens)) {
        const hints = unique(moves.flatMap(moveReferences).filter(ref => ref.kind === "journey" && ref.file === definition.link.file && ref.step === step.id && ref.platform).map(ref => ref.platform));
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
    const mainKinds = findings.filter(finding => finding.verification?.status === "holds" && !finding.path && finding.kind !== "no-journey" && finding.kind !== "no-chat").map(finding => finding.kind);
    mainKinds.push(...moves.map(move => move.flowKind).filter(Boolean));
    if (!definition.built || moves.some(move => move.kind === "missing")) mainKinds.push("not-built");
    if (!actionEvals.length) mainKinds.push("no-eval");
    if (conversationHole) mainKinds.push(conversationHole);
    if (["unproven", "local", "hosted"].includes(definition.proof)) mainKinds.push(`proof-${definition.proof}`);
    const outOfBot = summarizeOutOfBot({ id, moves, otherPaths });
    if (outOfBot.missingMcpPaths.some(move => move.main)) mainKinds.push("not-reachable");
    const alternativeKinds = unique([
      ...otherPaths.flatMap(path => path.moves.map(move => move.flowKind).filter(Boolean)),
      ...findings.filter(finding => finding.verification?.status === "holds" && finding.path).map(finding => finding.kind),
      ...otherPaths.flatMap(path => path.moves.some(move => move.kind === "missing") ? ["not-built"] : []),
      ...outOfBot.missingMcpPaths.filter(move => !move.main).map(move => move.kind),
    ]);
    const calls = { tools: unique(callMoves.map(move => move.call.tool)), missing: moves.filter(move => move.kind === "missing").map(move => ({ name: move.text, group: id })) };
    const person = moves.find(move => move.kind === "person");
    let surface = "bot";
    if (person?.owner !== "client" && surfaceLabels.has(person?.place)) surface = person.place;
    byId[id] = { ...definition, surface, actorId: definition.actor, actor: `${actorLabels.get(definition.actor)} · ${surfaceLabels.get(surface) ?? surface}`, opens: true, moves, calls, findings, conversation, conversationHole, otherPaths, ...outOfBot, exitPlaces: summarizeExitPlaces({ moves, otherPaths }, placesById), evals: actionEvals, ...(journey ? { journey } : {}), mainKinds: unique(mainKinds), alternativeKinds, kindTypes: [] };
    const refs = [...(definition.link ? [definition.link] : []), ...moves.flatMap(moveReferences).filter(ref => ref.kind === "journey")];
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
    if (finding.verification?.status === "holds" && finding.kind === "merge") {
      const kinds = finding.path ? byId[id].alternativeKinds : byId[id].mainKinds;
      if (!kinds.includes("merge")) kinds.push("merge");
    }
  }
  for (const action of actions) {
    action.alternativeKinds = action.alternativeKinds.filter(kind => !action.mainKinds.includes(kind));
    action.kindTypes = unique([...action.mainKinds, ...action.alternativeKinds]);
  }
  const chipCounts = Object.fromEntries(FLOW_KINDS.map(({ id }) => [id, actions.filter(action => action.kindTypes.includes(id)).length]));
  const exitChips = EXIT_GROUPS.map(group => {
    const actionIds = actions.filter(action => action.exitPlaces.some(place => place.group === group.id)).map(action => action.id);
    return { ...group, actionIds, count: actionIds.length };
  });
  const outOfBotCounts = emptyOutOfBotCounts();
  for (const action of actions) for (const [kind, counts] of Object.entries(action.outOfBotCounts)) {
    for (const key of Object.keys(counts)) outOfBotCounts[kind][key] += counts[key];
  }
  const missingMcpPaths = actions.flatMap(action => action.missingMcpPaths);
  const columnById = new Map(), rows = [];
  const groupByOperation = new Map((catalog.capabilityGroups ?? []).flatMap(group => group.operations.map(key => [key, group])));
  for (const action of actions) {
    const cells = {};
    const missingMoves = new Set(action.missingMcpPaths.map(move => move.move));
    const routes = [{ moves: action.moves }, ...action.otherPaths];
    function addCell(id, move, route, { tool, place, potential = false } = {}) {
      if (!columnById.has(id)) columnById.set(id, tool
        ? { id, kind: "call", label: toolLabel(tool), tool, group: groupByOperation.get(id), count: 0, main: 0, other: 0 }
        : { id, kind: "place", label: placesById.get(place).label, exitGroup: exitGroup(move), count: 0, main: 0, other: 0 });
      const cell = cells[id] ??= { column: id, count: 0, main: 0, other: 0, moves: [], moveRefs: [], potentialRefs: [], findings: [], kinds: [], state: potential ? "potential" : tool ? "call" : "person" };
      const main = route.id === undefined;
      const ref = { id: move.id, main, ...(main ? {} : { path: route.id }) };
      if (potential) {
        cell.potentialRefs.push(ref);
        return;
      }
      cell.count++;
      cell.moves.push(move.id);
      cell.moveRefs.push(ref);
      if (tool) cell.state = "call";
      if (move.flowKind && !cell.kinds.includes(move.flowKind)) cell.kinds.push(move.flowKind);
      if (missingMoves.has(move.id)) {
        if (!cell.kinds.includes("not-reachable")) cell.kinds.push("not-reachable");
        cell.state = "missing";
      }
      const column = columnById.get(id);
      if (main) { cell.main++; column.main++; }
      else { cell.other++; column.other++; }
    }
    for (const route of routes) for (const move of route.moves) {
      if (move.kind === "call") addCell(move.call.operation, move, route, { tool: move.call.tool });
      if (!exitGroup(move)) continue;
      for (const place of canonicalPlaceIds(move.place, placesById)) addCell(`place:${place}`, move, route, { place });
      if (move.flowKind === "by-hand" && move.mcpPath?.available === true) {
        for (const tool of move.mcpPath.operations) addCell(toolKey(tool), move, route, { tool, potential: true });
      }
    }
    for (const cell of Object.values(cells)) if (cell.count > 0) columnById.get(cell.column).count++;
    for (const finding of action.findings) {
      if (finding.verification?.status !== "holds" || !finding.call || !cells[finding.call]) continue;
      const cell = cells[finding.call];
      if (!cell.moveRefs.some(move => move.path === finding.path && (!finding.move || move.id === finding.move))) continue;
      cells[finding.call].findings.push(finding);
      cells[finding.call].kinds = unique([...cells[finding.call].kinds, finding.kind]);
    }
    for (const cell of Object.values(cells)) {
      const column = columnById.get(cell.column);
      const lines = [column.label];
      for (const [refs, prefix, noun] of [[cell.moveRefs, "", column.kind === "call" ? "call" : "exit"], [cell.potentialRefs, "Potential · ", "crossing"]]) {
        for (const route of routes) {
          const count = refs.filter(ref => ref.path === route.id).length;
          if (count) lines.push(`${prefix}${route.id === undefined ? "Main" : `Other · ${route.name}`}: ${count} ${noun}${count === 1 ? "" : "s"}`);
        }
      }
      if (column.kind === "place") {
        const moves = cell.moveRefs.map(ref => routes.find(route => route.id === ref.path).moves.find(move => move.id === ref.id));
        const equivalents = unique(moves.filter(move => move.flowKind === "by-hand" && move.mcpPath?.available === true)
          .flatMap(move => move.mcpPath.operations));
        if (equivalents.length) lines.push(`Could be: ${equivalents.map(toolLabel).join(", ")}`);
        else if (moves.every(move => move.verification.available === false || move.mcpPath?.available === false)) lines.push("Equivalent unavailable");
        else lines.push("Equivalent not established");
      }
      cell.title = lines.join("\n");
    }
    rows.push({ id: action.id, action, group: membership.get(action.id), cells });
  }
  const columns = [...columnById.values()].sort((a, b) => {
    const rank = column => column.kind === "place" ? 2 + EXIT_GROUPS.findIndex(group => group.id === column.exitGroup) : Number(column.tool.server !== "account");
    return rank(a) - rank(b);
  });
  const matrix = { columns, rows, totals: Object.fromEntries(columns.map(column => [column.id, column.count])) };
  return { actions, byId, groups: groupModels, stages: groupModels.filter(group => !group.side), sideFlows: groupModels.filter(group => group.side), byStep, totals: measureFlow(actions), exitChips, chipCounts, outOfBotCounts, missingMcpPaths, matrix, kinds: FLOW_KINDS };
}
