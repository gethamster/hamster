import { MAP_STATE_NAMES, OPERATION_KINDS } from "./MapLanguage.mjs";
import { indexHash } from "./mcp-apps-index.mjs";

export function toolKey(operation) {
  return `${operation.server}:${operation.name}`;
}

export function toolLabel(operation) {
  return operation.surface === "path"
    ? `${operation.verb} ${operation.path.split(/[?\[]/, 1)[0]}`
    : operation.name;
}

export function toolException(operation) {
  if (operation.availability[0]) return MAP_STATE_NAMES[operation.availability[0]];
  return operation.kind === "destructive" || operation.kind === "handoff" ? OPERATION_KINDS[operation.kind] : null;
}

export function toolHash(operation) {
  return indexHash({ tab: "tools", sub: "web", flow: "", step: 1, platform: "", splices: false, ...(operation ? { tool: toolKey(operation) } : {}) });
}

export function groupHash(group, groupScope) {
  return indexHash({ tab: "tools", sub: "web", flow: "", step: 1, platform: "", splices: false, group, groupScope });
}

function authoredCalls(screens = []) {
  return screens.flatMap(screen => [
    ...(screen.chat ?? []).flatMap(turn => turn.mcp ?? []),
    ...authoredCalls(screen.conversation?.screens),
  ]);
}

function resolveAuthoredCall(raw, operations) {
  const exact = operations.filter(operation => operation.name === raw || toolKey(operation) === raw);
  if (exact.length === 1) return exact[0];
  if (exact.length > 1) return;
  const call = /^(\w+) (.+)$/.exec(raw);
  if (!call) return;
  const [, verb, source] = call;
  const path = source.split("?", 1)[0];
  const matches = operations.filter(operation => {
    if (operation.surface !== "path" || operation.verb !== verb) return false;
    const template = operation.path.split(/[?\[]/, 1)[0];
    const pattern = template.split(/(<[^>]+>)/).map(part => {
      if (part === "<document path>") return "[^?]+";
      if (/^<[^>]+>$/.test(part)) return "[^/?]+";
      return part.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    }).join("");
    return new RegExp(`^${pattern}$`).test(path);
  });
  // Multiple matching families are not evidence for choosing one of them.
  if (matches.length === 1) return matches[0];
  if (matches.length > 1 && /<[^>]*Id>/.test(path)) {
    const idFamilies = matches.filter(operation => !operation.path.includes("<document path>"));
    if (idFamilies.length === 1) return idFamilies[0];
  }
}

/** Authored calls take precedence; recordings never create tool associations. */
export function buildToolIndex(catalog, flowFiles, mappedByStep = {}) {
  const files = Object.fromEntries(Object.entries(flowFiles).map(([file, flow]) => [file.split("/").at(-1), flow]));
  const flows = Object.values(files);
  const byStep = Object.fromEntries(flows.flatMap(flow => flow.steps.map(step => [`${flow.id}#${step.id}`, { tools: [], missing: [] }])));
  for (const operation of catalog.operations) {
    for (const reference of operation.journeySteps) {
      const key = `${reference.flow}#${reference.step}`;
      if (!byStep[key]) throw new Error(`Unknown tool journey step: ${key}`);
      if (!byStep[key].tools.includes(operation)) byStep[key].tools.push(operation);
    }
  }
  for (const [reference, coverage] of Object.entries(catalog.stepCoverage ?? {})) {
    const [file, step] = reference.split("#");
    const flow = files[file.split("/").at(-1)];
    const calls = flow && byStep[`${flow.id}#${step}`];
    if (!calls) throw new Error(`Unknown tool coverage step: ${reference}`);
    calls.missing.push(...(coverage.missing ?? []));
  }
  for (const [key, mapped] of Object.entries(mappedByStep)) {
    if (!byStep[key]) throw new Error(`Unknown mapped journey step: ${key}`);
    byStep[key] = { tools: [...mapped.tools], missing: [...mapped.missing], ...(mapped.unresolved?.length ? { unresolved: [...mapped.unresolved] } : {}) };
  }
  for (const flow of flows) {
    for (const step of flow.steps) {
      const rawCalls = authoredCalls(step.screens);
      if (!rawCalls.length) continue;
      const calls = byStep[`${flow.id}#${step.id}`];
      calls.tools = [];
      delete calls.unresolved;
      const unresolved = new Set();
      const seen = new Set();
      for (const raw of rawCalls) {
        const operation = resolveAuthoredCall(raw, catalog.operations);
        if (!operation) {
          unresolved.add(raw);
        } else if (!seen.has(toolKey(operation))) {
          seen.add(toolKey(operation));
          calls.tools.push(operation);
        }
      }
      if (unresolved.size) calls.unresolved = [...unresolved];
    }
  }
  const byFlow = Object.fromEntries(flows.map(flow => {
    const tools = new Map();
    const missing = new Map();
    const unresolved = new Set();
    for (const step of flow.steps) {
      const calls = byStep[`${flow.id}#${step.id}`];
      for (const operation of calls.tools) if (!tools.has(toolKey(operation))) tools.set(toolKey(operation), operation);
      for (const item of calls.missing) if (!missing.has(item.name)) missing.set(item.name, item);
      for (const raw of calls.unresolved ?? []) unresolved.add(raw);
    }
    return [flow.id, { tools: [...tools.values()], missing: [...missing.values()], ...(unresolved.size ? { unresolved: [...unresolved] } : {}) }];
  }));
  return { byStep, byFlow };
}
