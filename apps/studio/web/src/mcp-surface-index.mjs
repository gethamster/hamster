import { MAP_STATE_NAMES, OPERATION_KINDS } from "./MapLanguage.mjs";
import { indexHash } from "./mcp-apps-index.mjs";

export const toolKey = operation => `${operation.server}:${operation.name}`;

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

/** Reverse the catalog's written associations; recordings never create tool associations. */
export function buildToolIndex(catalog, flowFiles) {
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
  const byFlow = Object.fromEntries(flows.map(flow => {
    const tools = new Map();
    const missing = new Map();
    for (const step of flow.steps) {
      const calls = byStep[`${flow.id}#${step.id}`];
      for (const operation of calls.tools) if (!tools.has(toolKey(operation))) tools.set(toolKey(operation), operation);
      for (const item of calls.missing) if (!missing.has(item.name)) missing.set(item.name, item);
    }
    return [flow.id, { tools: [...tools.values()], missing: [...missing.values()] }];
  }));
  return { byStep, byFlow };
}
