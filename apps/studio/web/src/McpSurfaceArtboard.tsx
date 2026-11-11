import { useRef, type CSSProperties } from "react";
import { Button } from "@/components/ui/button";
import { JourneyArtboard } from "./JourneyArtboard";
import { overview } from "./JourneyOverview";
import { JourneyTag, JOURNEY_PARTS, MAP_STATE_NAMES, OPERATION_KINDS } from "./MapLanguage.mjs";
import { fillBot, flowCast, indexHash, type Bots, type Flow, type IndexView } from "./mcp-apps-index.mjs";
import { groupHash, toolKey, type CapabilityGroup, type ToolCatalog, type ToolRecord } from "./mcp-surface-index.mjs";
import { MissingToolCallItem, ToolCallItem } from "./McpToolCallItem";
import surface from "./flows/mcp-surface.json";
import bots from "./flows/bots.json";
import "./map-language.css";
import "./journey-overview.css";
import "./mcp-surface-artboard.css";

export const MCP_SURFACE_TITLE = "What your bot can call";
const capabilities = surface as ToolCatalog;
const operations = capabilities.operations;
type Ancillary = Omit<typeof surface.ancillary[number], "journeyParts" | "availability"> & Pick<ToolRecord, "journeyParts" | "availability">;
const ancillary = surface.ancillary as Ancillary[];
const linkView: IndexView = { tab: "flows", sub: "web", flow: "", step: 1, platform: "", splices: false };
const accountAndHostedMatch = surface.sources.some(source => source.server === "account" && source.commit === surface.hostedAccountBuild.commit);
const sourceLabels = surface.sources.map(source => `${source.server === "account" && accountAndHostedMatch ? "account and hosted build" : source.server} ${source.commit.slice(0, 8)}`).join(" · ");
const unreferenced = (item: Pick<ToolRecord, "journeySteps">) => !item.journeySteps.length;
const operationByKey = new Map(operations.map(item => [toolKey(item), item]));
const capabilityGroups = capabilities.capabilityGroups.map(group => ({
  ...group,
  items: group.operations.map(key => operationByKey.get(key)!),
}));
const chartPartByCard = new Map([
  ...(overview.steps ?? []).map(box => [box.id, box.part] as const),
  ...overview.strips.flatMap(strip => strip.boxes.map(box => [box.id, strip.part] as const)),
]);
const partWires = capabilities.partWires.filter(wire => !capabilities.chartWires.some(chartWire =>
  chartWire.group === wire.group && chartPartByCard.get(chartWire.card) === wire.part,
));
const groupExceptions = (items: ToolRecord[]) => {
  let notLiveYet = 0;
  let handoffs = 0;
  for (const item of items) {
    if (item.availability.includes("notLiveYet")) notLiveYet++;
    if (item.kind === "handoff") handoffs++;
  }
  if (notLiveYet) return `${notLiveYet} ${MAP_STATE_NAMES.notLiveYet}`;
  return handoffs ? `${handoffs} hand-off${handoffs === 1 ? "" : "s"}` : "";
};

export function McpSurfaceArtboard({ flows, evalIds, overviewLinks, tool = "", group = "", groupScope, onGroupChange }: {
  flows: Flow[];
  evalIds: string[];
  overviewLinks: Record<string, string>;
  tool?: string;
  group?: string;
  groupScope?: "unreferenced";
  onGroupChange: (group: string, scope?: "unreferenced") => void;
}) {
  const restoreFocus = useRef<string | null>(null);
  const restoreGroupFocus = useRef<string | null>(null);
  const operationGroup = capabilityGroups.find(group => group.operations.includes(tool));
  const operation = operations.find(item => toolKey(item) === tool) ?? ancillary.find(item => `ancillary:${toolKey(item)}` === tool);
  if (operation) restoreFocus.current = tool;
  const itemRef = (key: string, groupKey?: string) => (node: HTMLAnchorElement | null) => {
    if (node && (restoreFocus.current === key || restoreGroupFocus.current === key || (groupKey !== undefined && restoreGroupFocus.current === groupKey))) {
      const disclosure = node.closest("details");
      if (disclosure) disclosure.open = true;
      node.focus();
      if (restoreFocus.current === key) restoreFocus.current = null;
      if (restoreGroupFocus.current === key || restoreGroupFocus.current === groupKey) restoreGroupFocus.current = null;
    }
  };
  const selectedGroup = capabilityGroups.find(item => item.id === group);
  const metadata = group === "metadata";
  if (!operation && (selectedGroup || metadata) && !restoreGroupFocus.current?.startsWith(`group:${group}:${groupScope ?? ""}`)) {
    restoreGroupFocus.current = `group:${group}:${groupScope ?? ""}`;
  }
  const countedGroups = new Set<string>();
  const groupLink = (item: CapabilityGroup & { items: ToolRecord[] }, { card, scope, part }: { card?: string; scope?: "unreferenced"; part?: string }) => {
    const focusKey = `group:${item.id}:${scope ?? ""}`;
    const originKey = `${focusKey}:${card ? `card:${card}` : part ? `part:${part}` : "neutral"}`;
    const items = scope ? item.items.filter(unreferenced) : item.items;
    const showCount = !!scope || !countedGroups.has(item.id);
    if (!scope) countedGroups.add(item.id);
    const exceptions = showCount ? groupExceptions(items) : "";
    return <a key={item.id} className="overview-box mcp-capability-group"
      data-capability-group={item.id} data-chart-card={card} data-group-scope={scope}
      ref={itemRef(originKey, focusKey)} href={groupHash(item.id, scope)}
      onClick={event => {
        if (event.button || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
        event.preventDefault();
        restoreGroupFocus.current = originKey;
        onGroupChange(item.id, scope);
      }}>
      <span className="overview-box-label">{item.name}</span>
      {showCount && <span className="mcp-capability-meta"><span data-capability-count>{items.length} {items.length === 1 ? "tool" : "tools"}</span>
        {exceptions && <> · <span data-capability-exception>{exceptions}</span></>}
      </span>}
    </a>;
  };
  const operatingPart = JOURNEY_PARTS.find(part => part.id === "operating-the-instance")!;
  const neutralGroups = capabilityGroups.filter(item => item.items.some(unreferenced));
  const neutralOperationCount = operations.filter(unreferenced).length;
  const operatingWires = partWires.filter(wire => wire.part === operatingPart.id);
  const selectedItems = selectedGroup?.items.filter(item => groupScope !== "unreferenced" || unreferenced(item)) ?? [];
  const usedItems = selectedItems.filter(item => !unreferenced(item));
  const unusedItems = selectedItems.filter(unreferenced);
  const missingItems = selectedGroup ? [...new Map([
    ...capabilities.notBotButtons,
    ...Object.values(capabilities.stepCoverage ?? {}).flatMap(coverage => coverage.missing ?? []),
  ].filter(item => item.group === selectedGroup.id).map(item => [item.name, item])).values()] : [];
  const stepCard = (box: typeof overview.strips[number]["boxes"][number], partId: string) => {
    const part = JOURNEY_PARTS.find(part => part.id === partId)!;
    return <section className="mcp-capability-step" data-capability-step={box.id} key={box.id} style={{ "--map-part": `var(${part.token})` } as CSSProperties} aria-labelledby={`mcp-chart-step-${box.id}`}>
      <h4 id={`mcp-chart-step-${box.id}`}>{overviewLinks[box.id] ? <a href={overviewLinks[box.id]}>{box.label}</a> : box.label}</h4>
      <div className="mcp-capability-step-groups">
        {capabilities.chartWires.filter(wire => wire.card === box.id).map(wire => groupLink(capabilityGroups.find(group => group.id === wire.group)!, { card: box.id }))}
        {capabilities.chartMissing.filter(item => item.card === box.id).map(item => <div className="overview-box mcp-capability-missing" data-built="false" data-capability-missing={item.name} key={`${item.step}:${item.name}`}>
          <span className="overview-box-label">{item.name}</span><span className="mcp-capability-meta">{MAP_STATE_NAMES.notBuilt}</span>
        </div>)}
      </div>
    </section>;
  };

  return <JourneyArtboard id="mcp-surface" title={MCP_SURFACE_TITLE} story={`${surface.registrationCounts.account} account tools, ${surface.registrationCounts.instanceMaximum} instance tools, ${surface.registrationCounts.instancePathForms} paths.`}>
    <div className="journeys-overview mcp-surface-atlas">
      <div className="mcp-surface-provenance">Source · {sourceLabels}{!accountAndHostedMatch && <> · hosted account {surface.hostedAccountBuild.commit.slice(0, 8)}</>}</div>
      {!operation && !selectedGroup && !metadata ? <div data-capability-map>
        <section className="mcp-capability-summary" aria-label="Journey overview">
          <div className="mcp-capability-steps" style={{ "--capability-columns": overview.steps?.length } as CSSProperties}>
            {overview.steps?.map(box => stepCard(box, box.part))}
          </div>
        </section>
        <div className="overview-strips mcp-capability-strips">
          {overview.strips.map(strip => {
            const part = JOURNEY_PARTS.find(part => part.id === strip.part)!;
            const remainingWires = partWires.filter(wire => wire.part === strip.part);
            return <section key={strip.id} className="overview-strip" data-capability-part={strip.part} style={{ "--map-part": `var(${part.token})` } as CSSProperties} aria-labelledby={`mcp-part-${strip.part}`}>
              <header className="overview-strip-heading"><h3 id={`mcp-part-${strip.part}`}><JourneyTag part={strip.part} /></h3></header>
              <div className="mcp-capability-steps" style={{ "--capability-columns": strip.boxes.length } as CSSProperties}>
                {strip.boxes.map(box => stepCard(box, strip.part))}
              </div>
              {remainingWires.length > 0 && <div className="mcp-capability-group-grid mcp-capability-remainder" data-capability-part-wires={strip.part}>
                {remainingWires.map(wire => groupLink(capabilityGroups.find(group => group.id === wire.group)!, { part: wire.part }))}
              </div>}
            </section>;
          })}
        </div>
        {operatingWires.length > 0 && <section className="overview-strip mcp-capability-operating" data-capability-part={operatingPart.id} style={{ "--map-part": `var(${operatingPart.token})` } as CSSProperties} aria-labelledby="mcp-operating-title">
          <header className="overview-strip-heading"><h3 id="mcp-operating-title"><JourneyTag part={operatingPart.id} /></h3></header>
          <div className="mcp-capability-group-grid" data-capability-part-wires={operatingPart.id}>{operatingWires.map(wire => groupLink(capabilityGroups.find(group => group.id === wire.group)!, { part: wire.part }))}</div>
        </section>}
        <details className="overview-strip mcp-surface-neutral" aria-labelledby="mcp-unreferenced-title">
          <summary id="mcp-unreferenced-title">{neutralOperationCount} operations in {neutralGroups.length} groups that no journey uses</summary>
          {operatingWires.length === 0 && <p data-capability-part={operatingPart.id}><JourneyTag part={operatingPart.id} /></p>}
          <div className="mcp-capability-group-grid">{neutralGroups.map(item => groupLink(item, { scope: "unreferenced" }))}</div>
        </details>
        <a className="mcp-surface-metadata-link" href={groupHash("metadata")} ref={itemRef("group:metadata:")}
          onClick={event => {
            if (event.button || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
            event.preventDefault();
            onGroupChange("metadata");
          }}>MCP metadata</a>
      </div> : !operation ? <section data-capability-detail={group} data-tool-metadata={metadata || undefined} aria-label={metadata ? "MCP metadata" : selectedGroup?.name}>
        <Button variant="ghost" size="sm" onClick={() => onGroupChange("")}>Back to tool map</Button>
        <h3 tabIndex={-1} ref={node => { if (node && !node.parentElement?.contains(document.activeElement)) node.focus(); }}>{metadata ? "MCP metadata" : selectedGroup?.name}</h3>
        {selectedGroup && <>
          {groupScope === "unreferenced" && <p className="mcp-surface-muted">{MAP_STATE_NAMES.notReferenced}</p>}
          <ul className="mcp-capability-operation-list">{usedItems.map(item => {
            const reference = item.journeySteps[0]!;
            const flow = flows.find(flow => flow.id === reference.flow)!;
            const stepIndex = flow.steps.findIndex(step => step.id === reference.step);
            const step = flow.steps[stepIndex]!;
            const label = fillBot(step.title, (bots as Bots).platforms, { cast: step.cast ?? flowCast(flow) });
            return <li className="mcp-surface-used-call" key={toolKey(item)}>
              <ToolCallItem operation={item} context="index" elementRef={itemRef(toolKey(item))} />
              <a className="mcp-surface-call-step" href={indexHash({ ...linkView, flow: flow.id, step: stepIndex + 1 })}>{label}</a>
            </li>;
          })}</ul>
          {unusedItems.length > 0 && <details className="mcp-surface-unused-calls" key={`${group}:${groupScope ?? ""}`}>
            <summary>{unusedItems.length} more that no journey uses</summary>
            <ul>{unusedItems.map(item => <li key={toolKey(item)}><ToolCallItem operation={item} context="index" elementRef={itemRef(toolKey(item))} /></li>)}</ul>
          </details>}
          {missingItems.length > 0 && <section className="mcp-surface-missing-actions" aria-label="Tool calls not built">
            <h4>{MAP_STATE_NAMES.notBuilt}</h4>
            <ul>{missingItems.map(item => <li key={item.name}><MissingToolCallItem item={item} /></li>)}</ul>
          </section>}
        </>}
        {metadata && <>
          <div className="mcp-surface-objects">{[...new Set(ancillary.map(item => item.type))].map(type => <section className="mcp-surface-object" key={type}>
            <h4>{type.replaceAll("_", " ")}</h4>
            <ul>{ancillary.filter(item => item.type === type).map(item => {
              const key = `ancillary:${toolKey(item)}`;
              return <li key={key}><a className="mcp-tool-call-row" data-ancillary={item.name} data-server={item.server} title={item.description} ref={itemRef(key)} href={indexHash({ ...linkView, tab: "tools", tool: key })}>
                <code>{item.name}</code>{item.availability[0] && <span className="mcp-tool-call-exception">{MAP_STATE_NAMES[item.availability[0]]}</span>}
              </a></li>;
            })}</ul>
          </section>)}</div>
          <p className="mcp-surface-prefix mcp-surface-muted">Cross-project prefix: <code>{surface.projectPrefix.path}</code> · {surface.projectPrefix.verbs.join(", ")}</p>
        </>}
      </section> : <section aria-label="Tool call">
        <Button variant="ghost" size="sm" onClick={() => onGroupChange(tool.startsWith("ancillary:") ? "metadata" : operationGroup!.id)}>Back to {tool.startsWith("ancillary:") ? "MCP metadata" : operationGroup!.name}</Button>
        <article className="mcp-index-step" aria-labelledby="mcp-operation-title">
          <div className="mcp-index-step-text">
            <h3 id="mcp-operation-title" tabIndex={-1} ref={node => { node?.focus(); }}><code>{operation.name}</code></h3>
            <p>{operation.description}</p>
            {"caller" in operation && <p>Caller: {operation.caller}</p>}
            <details className="journey-step-details" open>
              <summary>Tool call details</summary>
              <dl>
                {"kind" in operation && <><dt>Kind</dt><dd>{OPERATION_KINDS[operation.kind]}</dd></>}
                {"type" in operation && <><dt>Type</dt><dd>{operation.type.replaceAll("_", " ")}</dd></>}
                <dt>Server</dt><dd>{operation.server === "account" ? "Account" : "Instance"}</dd>
                <dt>Availability</dt><dd>{operation.availability.length ? operation.availability.map(state => MAP_STATE_NAMES[state]).join(" · ") : "Available"}</dd>
                {"cardOnly" in operation && operation.cardOnly && <><dt>Interaction</dt><dd>Card only</dd></>}
                <dt>Journey parts</dt><dd>{operation.journeyParts.length ? operation.journeyParts.map(id => JOURNEY_PARTS.find(part => part.id === id)?.name).join(" · ") : MAP_STATE_NAMES.notReferenced}</dd>
              </dl>
            </details>
            {(operation.journeySteps.length > 0 || operation.evalRules.length > 0) && <section aria-label="Used in">
              <h4>Used in</h4>
              <ul className="mcp-surface-links" aria-label="Linked journeys and evals">
                {[...new Set(operation.journeySteps.map(step => step.flow))].map(id => {
                  const flow = flows.find(item => item.id === id);
                  return <li key={id}><h5>{flow ? fillBot(flow.title, (bots as Bots).platforms, { cast: flowCast(flow) }) : id}</h5><ul>{operation.journeySteps.filter(step => step.flow === id).map(step => {
                    const index = flow?.steps.findIndex(item => item.id === step.step) ?? -1;
                    const journeyStep = index >= 0 ? flow?.steps[index] : undefined;
                    const label = fillBot(journeyStep?.title ?? step.label, (bots as Bots).platforms, { cast: journeyStep?.cast ?? (flow ? flowCast(flow) : undefined) });
                    return <li key={step.step}>{index >= 0 ? <a href={indexHash({ ...linkView, flow: id, step: index + 1 })}>{label}</a> : <span>{label}</span>}</li>;
                  })}</ul></li>;
                })}
                {operation.evalRules.map(rule => <li key={rule.id}>{evalIds.includes(rule.id) ? <a href={indexHash({ ...linkView, tab: "evals", eval: rule.id })}>{rule.id}: {rule.label}</a> : <span>{rule.id}: {rule.label}</span>}</li>)}
              </ul>
            </section>}
          </div>
        </article>
      </section>}
    </div>
  </JourneyArtboard>;
}
