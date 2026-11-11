import { toolKey } from "./mcp-surface-index.mjs";

/** Keep chart navigation authored; coverage evidence supplies calls, never destinations. */
export function buildChartStepPanels({ overview, catalog, flowFiles, toolIndex, links }) {
  const files = new Map(Object.entries(flowFiles).map(([file, flow]) => [file.split("/").at(-1), flow]));
  const operations = new Map(catalog.operations.map(operation => [toolKey(operation), operation]));
  const capabilityGroups = new Map(catalog.capabilityGroups.map(group => [group.id, group]));
  const coverage = new Map(catalog.chartCoverage.map(item => [item.card, item]));
  const actors = new Map(overview.actors.map(actor => [actor.id, actor.label]));
  const resolve = reference => {
    const [file, step] = reference.split("#");
    const flow = files.get(file.split("/").at(-1));
    const index = flow?.steps.findIndex(item => item.id === step) ?? -1;
    return index < 0 ? undefined : { flow: flow.id, step, index: index + 1 };
  };

  return Object.fromEntries(overview.strips.flatMap(strip => strip.boxes).map(card => {
    let journey;
    let calls = { tools: [], missing: [] };
    const groupIds = new Set();
    const covered = new Set(coverage.get(card.id)?.steps ?? []);
    const wires = catalog.chartWires.filter(wire => wire.card === card.id);
    const seen = new Set();
    const tools = new Map();
    for (const wire of wires) {
      const group = capabilityGroups.get(wire.group);
      if (!group) throw new Error(`Unknown chart wire group: ${card.id}:${wire.group}:${wire.evidence.map(item => `${item.step}:${item.operation ?? "(group-only)"}`).join(",")}`);
      for (const evidence of wire.evidence) {
        const context = `${card.id}:${wire.group}:${evidence.step}:${evidence.operation ?? "(group-only)"}`;
        if (evidence.source && evidence.operation == null) throw new Error(`Missing chart wire operation: ${context}`);
        const identity = JSON.stringify([wire.group, evidence.step ??
          [evidence.source?.server, evidence.source?.commit, evidence.source?.path, evidence.source?.symbol], evidence.operation]);
        if (seen.has(identity)) throw new Error(`Duplicate chart wire evidence: ${context}`);
        seen.add(identity);
        let target;
        if (evidence.step != null) {
          if (!covered.has(evidence.step)) throw new Error(`Uncovered chart wire step: ${context}`);
          target = resolve(evidence.step);
          if (!target) throw new Error(`Unknown chart wire step: ${context}`);
        } else if (!evidence.source || evidence.operation == null) {
          throw new Error(`Missing chart wire evidence: ${context}`);
        }
        if (evidence.operation == null) {
          groupIds.add(group.id);
          continue;
        }
        const operation = operations.get(evidence.operation);
        if (!operation) throw new Error(`Unknown chart wire operation: ${context}`);
        if (!group.operations.includes(evidence.operation)) throw new Error(`Mismatched chart wire group: ${context}`);
        if (evidence.source) {
          const source = evidence.source;
          if (source.server !== operation.server ||
              !catalog.sources.some(pin => pin.server === source.server && pin.commit === source.commit) ||
              !/^[a-f0-9]{40}$/.test(source.commit) ||
              typeof source.path !== "string" || !source.path.trim() || source.path.startsWith("/") || source.path.split("/").includes("..") ||
              typeof source.symbol !== "string" || !source.symbol.trim()) {
            throw new Error(`Invalid chart wire source: ${context}`);
          }
        }
        if (target && !operation.journeySteps.some(reference => reference.flow === target.flow && reference.step === target.step)) {
          throw new Error(`Unreferenced chart wire operation: ${context}`);
        }
        if (!tools.has(evidence.operation)) tools.set(evidence.operation, operation);
      }
    }
    calls.tools = [...tools.values()];
    const missing = new Map();
    for (const item of catalog.chartMissing.filter(item => item.card === card.id)) {
      const context = `${card.id}:${item.step}:${item.name}`;
      if (!covered.has(item.step)) throw new Error(`Uncovered chart missing step: ${context}`);
      const target = resolve(item.step);
      if (!target) throw new Error(`Unknown chart missing step: ${context}`);
      const canonical = toolIndex.byStep[`${target.flow}#${target.step}`]?.missing.find(call => call.name === item.name);
      if (!canonical) throw new Error(`Unknown chart missing call: ${context}`);
      if (!missing.has(canonical.name)) missing.set(canonical.name, canonical);
    }
    calls.missing = [...missing.values()];
    if (card.link) {
      const target = resolve(`${card.link.file}#${card.link.step}`);
      if (!target || !links[card.id]) throw new Error(`Unknown chart journey destination: ${card.id}`);
      journey = { ...target, href: links[card.id] };
      const linkedCalls = toolIndex.byStep[`${target.flow}#${target.step}`];
      if (!linkedCalls) throw new Error(`Unknown chart tool step: ${card.id}`);
      calls = wires.length ? { ...linkedCalls, tools: calls.tools } : linkedCalls;
    }
    const keys = new Set(calls.tools.map(toolKey));
    const groups = catalog.capabilityGroups.filter(group => groupIds.has(group.id) || group.operations.some(key => keys.has(key)));
    const hasCalls = Boolean(calls.tools.length || calls.unresolved?.length);
    return [card.id, {
      cardId: card.id,
      label: card.label,
      actor: actors.get(card.actor),
      ...(journey ? { journey } : {}),
      calls,
      groups,
      opens: Boolean(journey || hasCalls || calls.missing.length || groups.length),
      tieLevel: hasCalls ? "calls" : groups.length ? "groups" : "none",
    }];
  }));
}
