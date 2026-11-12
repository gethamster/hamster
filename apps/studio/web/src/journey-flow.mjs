import { flowCast, indexHash, SURFACES } from "./mcp-apps-index.mjs";
import { toolKey, toolLabel } from "./mcp-surface-index.mjs";

export const MATRIX_CALL_MARKS = [
  { id: "actual", label: "This call is made here" },
  { id: "potential", label: "The bot has this call; a person opens our page instead" },
];

const FINDING_KINDS = new Set([
  "merge", "repeat-ask", "forced", "not-reachable", "not-built",
  "no-journey", "no-chat", "no-step", "no-eval",
]);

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
  if (move.kind !== "person" || move.entry || !move.place || move.verification?.status !== "holds" || move.verification.departure !== true || !move.owner) return null;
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

function flattenScreens(screens) {
  return screens.flatMap(screen => screen.conversation ? flattenScreens(screen.conversation.screens) : [screen]);
}

function isFairRecording(entry, step) {
  if (entry.step !== step.id || entry.blocked || entry.setup || entry.departs !== null) return false;
  if (entry.who && step.who && entry.who !== step.who) return false;
  if (Object.values(entry).some(value => typeof value === "string" && /\b(?:stands?|standing|stood)[ -]in\b/i.test(value))) return false;
  return hasExchange(entry.screens ?? []);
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
  if (move.kind !== "person" || move.entry || !move.place || move.verification?.status !== "holds" || move.verification.departure !== true) return null;
  if (move.owner === "client") return "client";
  if (move.owner === "outside" || move.mustBeBrowser) return "direct-link";
  if (move.owner === "ours" && move.verification.available !== false && move.verification.available !== null && move.mcpPath?.available === true && move.mcpPath.operations.length > 0) return "by-hand";
  return null;
}

function summarizeMissingMcpPaths(action) {
  const missingMcpPaths = [];
  const routes = [{ moves: action.moves }, ...action.otherPaths];
  for (const route of routes) {
    const main = route.id === undefined;
    for (const move of route.moves) {
      if (!move.flowKind && hasMissingMcpPath(move)) {
        missingMcpPaths.push({
          action: action.id, move: move.id, ...(main ? {} : { path: route.id }),
          place: move.place, placeLabel: move.placeLabel, main, kind: "not-reachable", references: move.references,
        });
      }
    }
  }
  return missingMcpPaths;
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
  const summary = outputFields.join(", ") + (remaining ? ` and ${remaining} more` : "");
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


const SURFACE_IDS = new Set(["bot", "account", "studio", "github", "stripe", "claude", "cursor", "email"]);

export function buildJourneyFlow({ map, actions: definitions, groups, actors, catalog, flowFiles }) {
  const files = Object.fromEntries(Object.entries(flowFiles).map(([file, flow]) => [file.split("/").at(-1), flow]));
  const operations = new Map(catalog.operations.map(operation => [toolKey(operation), operation]));
  validatePayloadSchemas(catalog.payloadSchemas, catalog.sources);
  const actorIds = new Set(actors.map(actor => actor.id));
  const placesById = new Map();
  for (const place of map.places ?? []) {
    if (!place.id || !place.label || placesById.has(place.id)) fail(`invalid place ${place.id}`);
    placesById.set(place.id, place);
  }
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
  function validateAfter(after, call, link, context) {
    if (after === undefined) return;
    if (!after || Object.keys(after).some(key => !["kind", "source", "platform", "index", "screen", "turn"].includes(key))
      || !["personmessage", "card", "cardaction"].includes(after.kind)
      || !["authored", "recorded"].includes(after.source)
      || !Number.isInteger(after.screen) || after.screen < 0) fail(`invalid call event ${context}`);
    if (!link || !call.references.some(ref => ref.kind === "journey" && ref.file === link.file && ref.step === link.step)) fail(`call event needs matching journey reference ${context}`);
    const { flow, step } = resolveStep(link);
    let screens = step.screens ?? [];
    if (after.source === "recorded") {
      if (typeof after.platform !== "string" || !after.platform || !Number.isInteger(after.index) || after.index < 0) fail(`invalid recorded call event ${context}`);
      const entry = flow.observed?.[after.platform]?.[after.index];
      if (!entry || entry.step !== step.id) fail(`unknown recorded call event ${context}`);
      screens = entry.screens ?? [];
    } else if (after.platform !== undefined || after.index !== undefined) fail(`authored call event has recording coordinates ${context}`);
    const screen = flattenScreens(screens)[after.screen];
    if (after.kind === "personmessage") {
      if (!Number.isInteger(after.turn) || after.turn < 0 || screen?.chat?.[after.turn]?.from !== "person") fail(`call event is not a person message ${context}`);
    } else {
      if (after.turn !== undefined || typeof screen?.card !== "string" || !screen.card) fail(`call event is not a card ${context}`);
      if (after.kind === "cardaction") {
        const [surfaceId, stateId] = screen.card.split("/");
        const state = SURFACES.find(surface => surface.id === surfaceId)?.states.find(state => state.id === stateId);
        if (!state?.act?.click) fail(`call event has no card action ${context}`);
        const method = catalog.payloadSchemas.operations[call.operation]?.method;
        if (!method || !Object.hasOwn(state.calls ?? {}, method)) fail(`card action does not make call ${context}`);
      }
    }
  }
  function verification(value, context) {
    if (value === undefined) return;
    if (!value || !["holds", "wrong", "unproven"].includes(value.status) || !value.reason) fail(`invalid verification on ${context}`);
    if (![true, false, null, undefined].includes(value.available)) fail(`invalid verification availability on ${context}`);
    if (value.departure !== undefined && typeof value.departure !== "boolean") fail(`invalid verification departure ${context}`);
    references(value.references, `verification ${context}`);
  }
  for (const definition of definitions) {
    const { id } = definition, mapped = map.actions[id];
    if (!mapped || byId[id]) fail(`missing/duplicate action ${id}`);
    if (!actorIds.has(definition.actor)) fail(`unknown actor on ${id}`);
    const paths = mapped.otherPaths ?? [];
    const findings = [...(mapped.findings ?? []), ...paths.flatMap(path => (path.findings ?? []).map(finding => ({ ...finding, path: path.id })))];
    const findingIds = new Set(), moveIds = new Set(), pathIds = new Set();
    for (const path of paths) {
      if (!path.id || !path.name || pathIds.has(path.id) || !Array.isArray(path.moves) || "kind" in path || "couldBe" in path) fail(`invalid other path ${id}/${path.id}`);
      pathIds.add(path.id);
      references(path.references, `other path ${id}/${path.id}`);
    }
    for (const finding of findings) {
      if (!finding.id || findingIds.has(finding.id) || !FINDING_KINDS.has(finding.kind)) fail(`invalid finding ${id}/${finding.id}`);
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
        if ((!actorIds.has(move.actor) && !(move.kind === "call" && move.actor === "card")) || move.surface && !SURFACE_IDS.has(move.surface)) fail(`unknown move actor/surface ${id}/${move.id}`);
        if (move.kind !== "call" && move.call) fail(`non-call move contains call ${id}/${move.id}`);
        if (move.kind === "person") {
          if (![null, "ours", "outside", "client"].includes(move.owner)) fail(`unknown person owner ${id}/${move.id}`);
          if (move.place !== null && !placesById.has(move.place)) fail(`unknown place ${id}/${move.place}`);
          if (!move.entry && move.place && ["account", "studio"].includes(move.surface) && move.owner !== "ours") fail(`owned surface has outside owner ${id}/${move.id}`);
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
          const { caller } = move.call;
          if (!["bot", "card"].includes(caller)) fail(`invalid call caller ${id}/${move.id}`);
          if (move.surface !== "bot" || (caller === "card" ? move.actor !== "card" : !["bot", "teammate-bot"].includes(move.actor))) fail(`call caller does not match actor/surface ${id}/${move.id}`);
          references(move.call.references, `call ${id}/${move.id}`);
          if (caller === "card" && !move.call.references.some(ref => ref.kind === "source" && ref.path.includes("/mcp-apps/cards/"))) fail(`card caller needs handler source ${id}/${move.id}`);
          const noJourney = !definition.link || findings.some(finding => finding.kind === "no-journey" && finding.path === path && (!finding.move || finding.move === move.id) && (!finding.call || finding.call === move.call.operation));
          if (!move.call.references.some(ref => ref.kind === "source") || !noJourney && !move.call.references.some(ref => ref.kind === "journey")) fail(`call needs source and journey references ${id}/${move.id}`);
          const { runs, selection, ...call } = move.call;
          const tool = operation(call.operation);
          if (tool.cardOnly && caller !== "card") fail(`card-only operation has bot caller ${id}/${move.id}`);
          validateAfter(call.after, call, definition.link, `${id}/${move.id}`);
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
          const index = entries.findIndex(entry => isFairRecording(entry, step));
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
    for (const move of [...moves, ...otherPaths.flatMap(path => path.moves)]) {
      if (move.kind !== "call") continue;
      const { after, ...call } = move.call;
      const selected = conversation[0];
      const source = selected?.source;
      const sameJourney = selected && call.references.some(ref => ref.kind === "journey" && ref.file === selected.file && ref.step === selected.step);
      const matches = after && sameJourney && source.kind === after.source
        && source.platform === after.platform && source.index === after.index;
      move.call = matches ? { ...call, anchor: after } : call;
    }
    const missingMcpPaths = summarizeMissingMcpPaths({ id, moves, otherPaths });
    const calls = { tools: unique(callMoves.map(move => move.call.tool)), missing: moves.filter(move => move.kind === "missing").map(move => ({ name: move.text, group: id })) };
    byId[id] = { ...definition, opens: true, moves, calls, findings, conversation, otherPaths, missingMcpPaths, exitPlaces: summarizeExitPlaces({ moves, otherPaths }, placesById), ...(journey ? { journey } : {}) };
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
  }
  const exitChips = EXIT_GROUPS.map(group => {
    const actionIds = actions.filter(action => action.exitPlaces.some(place => place.group === group.id)).map(action => action.id);
    return { ...group, actionIds, count: actionIds.length };
  });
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
  return { actions, byId, groups: groupModels, byStep, exitChips, missingMcpPaths, matrix };
}
