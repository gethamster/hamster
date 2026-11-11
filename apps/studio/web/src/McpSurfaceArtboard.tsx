import { useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { StatusPill } from "@/components/StatusPill";
import { JourneyArtboard } from "./JourneyArtboard";
import { JOURNEY_PARTS, JourneyTag, MAP_STATE_NAMES, OPERATION_KINDS, type JourneyPartId } from "./MapLanguage.mjs";
import { fillBot, flowCast, indexHash, type Bots, type Flow, type IndexView } from "./mcp-apps-index.mjs";
import surface from "./flows/mcp-surface.json";
import bots from "./flows/bots.json";
import "./map-language.css";
import "./mcp-surface-artboard.css";

type Operation = Omit<typeof surface.operations[number], "journeyParts" | "availability" | "kind"> & {
  journeyParts: JourneyPartId[];
  availability: (keyof typeof MAP_STATE_NAMES)[];
  kind: keyof typeof OPERATION_KINDS;
};
type Ancillary = Omit<typeof surface.ancillary[number], "journeyParts" | "availability"> & Pick<Operation, "journeyParts" | "availability">;
const operations = surface.operations as Operation[];
const ancillarySurfaces = surface.ancillary as Ancillary[];
const operationKey = (operation: Pick<Operation, "server" | "name">) => `${operation.server}:${operation.name}`;
const linkView: IndexView = { tab: "flows", sub: "web", flow: "", step: 1, platform: "", splices: false };
const sourceDate = new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric", year: "numeric", timeZone: "UTC" }).format(new Date(`${surface.date}T00:00:00Z`));
const unreferenced = (operation: Pick<Operation, "journeySteps" | "evalRules">) => !operation.journeySteps.length && !operation.evalRules.length;
function rowSignal(item: Pick<Operation, "availability"> & { kind?: Operation["kind"] }): string | null {
  const availability = item.availability[0];
  if (availability) {
    return MAP_STATE_NAMES[availability];
  }
  if (item.kind === "destructive" || item.kind === "handoff") {
    return OPERATION_KINDS[item.kind];
  }
  return null;
}

export function McpSurfaceArtboard({ flows, evalIds }: { flows: Flow[]; evalIds: string[] }) {
  const [filter, setFilter] = useState("all");
  const [selected, setSelected] = useState<string | null>(null);
  const restoreFocus = useRef<string | null>(null);
  const visible = operations.filter(operation => filter === "all" || (filter === "unmapped" ? unreferenced(operation) : operation.journeyParts.some(part => part === filter)));
  const ancillary = ancillarySurfaces.filter(item => filter === "all" || (filter === "unmapped" ? unreferenced(item) : item.journeyParts.some(part => part === filter)));
  const operation = visible.find(item => operationKey(item) === selected) ?? ancillary.find(item => `ancillary:${operationKey(item)}` === selected);
  const filters: ({ id: "all" | "unmapped"; name: string } | (typeof JOURNEY_PARTS)[number])[] = [{ id: "all", name: "All operations" }, ...JOURNEY_PARTS, { id: "unmapped", name: MAP_STATE_NAMES.notReferenced }];

  return <JourneyArtboard id="mcp-surface" title="MCP capability atlas" story={`${surface.sources.map(source => `${source.server} ${source.commit.slice(0, 12)}`).join(" · ")} · hosted account build ${surface.hostedAccountBuild.commit.slice(0, 8)} · ${sourceDate}`}>
    <div className="mcp-surface-atlas">
      <nav className="mcp-surface-filters" aria-label="Filter operations by journey">
        {filters.map(item => <Button key={item.id} className="mcp-surface-filter" variant={filter === item.id ? "secondary" : "ghost"} aria-pressed={filter === item.id} onClick={event => {
          event.currentTarget.focus();
          setFilter(item.id);
          setSelected(null);
        }}>
          {"token" in item ? <JourneyTag part={item.id} /> : item.name}{item.id === "all" && <span role="status">{filter === "all" ? visible.length : `${visible.length}/${operations.length}`}</span>}
        </Button>)}
      </nav>
      {!operation && <>
      <div className="mcp-surface-servers">
        {surface.sources.map(source => {
          const operations = visible.filter(item => item.server === source.server);
          const groups = source.server === "instance"
            ? [{ id: "tools", label: "Named tools", operations: operations.filter(item => item.surface === "tool") }, { id: "paths", label: "Paths", operations: operations.filter(item => item.surface === "path") }]
            : [{ id: "tools", label: "", operations }];
          return <section key={source.server} className="mcp-surface-server journey-overall" data-server={source.server} aria-labelledby={`mcp-server-${source.server}`}>
            <h3 id={`mcp-server-${source.server}`}>{source.server === "account"
              ? `Account server · ${surface.registrationCounts.account} named tools`
              : `Instance server · ${surface.registrationCounts.instanceMaximum} tools (${surface.registrationCounts.instanceBaseline} on every host, ${surface.registrationCounts.instanceMaximum - surface.registrationCounts.instanceBaseline} host-dependent) · ${surface.registrationCounts.instancePathForms} paths`}</h3>
            {source.server === "instance" && <section className="mcp-surface-verbs" aria-label="Path verbs"><h4>Path verbs</h4>
              <ul>{surface.tools.filter(tool => tool.server === source.server && tool.mode === "path-verb").map(tool => <li key={tool.name} title={tool.description}><StatusPill>{tool.name}</StatusPill></li>)}</ul>
            </section>}
            {groups.map(group => <section className="mcp-surface-operation-group" key={group.id} aria-label={group.label || "Account named tools"}>
              {group.label && <h4>{group.label}</h4>}
              <div className="mcp-surface-objects">
              {(source.server === "instance" && group.id === "tools" ? [""] : [...new Set(group.operations.map(item => item.object))]).map(object => {
                const rows = group.operations.filter(item => !object || item.object === object);
                const primaryPart = rows[0]?.journeyParts[0];
                const sharedPart = object && primaryPart && rows.every(item => item.journeyParts[0] === primaryPart) ? primaryPart : undefined;
                return <section className={object ? "mcp-surface-object" : "mcp-surface-flat-tools"} key={object} aria-label={object ? `${source.server}: ${object}` : undefined}>
                {object && <h4>{sharedPart && <JourneyTag part={sharedPart} showLabel={false} />}{object}</h4>}
                <ul>{rows.map(item => {
                  const key = operationKey(item);
                  const signal = rowSignal(item);
                  return <li key={key}>
                    <button type="button" className="mcp-surface-operation" data-operation={item.name} data-unmapped={unreferenced(item) || undefined} aria-label={item.name} title={item.name} aria-pressed={operation !== undefined && key === operationKey(operation)} ref={node => {
                      if (node && restoreFocus.current === key) {
                        node.focus();
                        restoreFocus.current = null;
                      }
                    }} onClick={() => setSelected(key)}>
                      <span className="mcp-surface-operation-name">{"path" in item && item.path ? <><span>{item.verb}</span>{" "}<code>{item.path.split("?")[0].split("[")[0].split("/").filter(Boolean).at(-1) || "/"}</code></> : <span>{item.name}</span>}</span>
                      {!sharedPart && item.journeyParts[0] && <JourneyTag part={item.journeyParts[0]} showLabel={false} />}
                      {signal && <span className="mcp-surface-kind">{signal}</span>}
                    </button>
                  </li>;
                })}</ul>
              </section>; })}
              </div>
            </section>)}
            {!operations.length && <p className="mcp-surface-muted">No operations match this filter.</p>}
          </section>;
        })}
      </div>
      <section className="mcp-surface-prefix mcp-surface-muted" aria-label="Cross-project path prefix">
        <span>Cross-project prefix: <code>{surface.projectPrefix.path}</code> · {surface.projectPrefix.verbs.join(", ")}</span>
      </section>
      <div className="mcp-surface-ancillary" aria-label="Additional MCP surfaces">
        {[...new Set(ancillary.map(item => item.type))].map(type => {
          const rows = ancillary.filter(item => item.type === type);
          const primaryPart = rows[0]?.journeyParts[0];
          const sharedPart = primaryPart && rows.every(item => item.journeyParts[0] === primaryPart) ? primaryPart : undefined;
          return <section key={type} aria-label={type.replaceAll("_", " ")}>
          <h4>{sharedPart && <JourneyTag part={sharedPart} showLabel={false} />}{type.replaceAll("_", " ")}</h4>
          <ul>{rows.map(item => {
            const signal = rowSignal(item);
            return <li key={operationKey(item)} data-server={item.server}>
            <button type="button" className="mcp-surface-operation" data-ancillary={item.name} title={`${item.server}: ${item.description}`} aria-pressed={selected === `ancillary:${operationKey(item)}`} ref={node => {
              if (node && restoreFocus.current === `ancillary:${operationKey(item)}`) {
                node.focus();
                restoreFocus.current = null;
              }
            }} onClick={() => setSelected(`ancillary:${operationKey(item)}`)}>
              <span className="mcp-surface-operation-name">{item.name}</span>{!sharedPart && item.journeyParts[0] && <JourneyTag part={item.journeyParts[0]} showLabel={false} />}{signal && <span className="mcp-surface-kind">{signal}</span>}
            </button>
          </li>; })}</ul>
        </section>; })}
      </div>
      <section className="mcp-surface-not-buttons journey-overall" aria-label="Product actions unavailable through MCP"><h3>Product actions unavailable through MCP</h3>
        <dl className="mcp-index-vocabulary">{surface.notBotButtons.map(item => <div key={item.name}><dt>{item.name}</dt><dd>{item.description}</dd></div>)}</dl>
      </section>
      </>}
      {operation && <section aria-label="Selected operation">
        <Button variant="ghost" size="sm" onClick={() => {
          restoreFocus.current = selected;
          setSelected(null);
        }}>Back to atlas</Button>
        <article className="mcp-index-step" aria-labelledby="mcp-operation-title">
          <div className="mcp-index-step-text">
            <h3 id="mcp-operation-title" tabIndex={-1} ref={node => { node?.focus(); }}><code>{operation.name}</code></h3>
            <p>{operation.description}</p>
            {"caller" in operation && <p>Caller: {operation.caller}</p>}
            <details className="journey-step-details" open>
              <summary>Operation details</summary>
              <dl>
                {"kind" in operation && <><dt>Kind</dt><dd>{OPERATION_KINDS[operation.kind]}</dd></>}
                <dt>Server</dt><dd>{operation.server === "account" ? "Account" : "Instance"}</dd>
                <dt>Availability</dt><dd>{operation.availability.length ? operation.availability.map(state => MAP_STATE_NAMES[state]).join(" · ") : "Available"}</dd>
                {"cardOnly" in operation && operation.cardOnly && <><dt>Interaction</dt><dd>Card only</dd></>}
                <dt>Journey parts</dt><dd>{operation.journeyParts.length ? operation.journeyParts.map(id => JOURNEY_PARTS.find(part => part.id === id)?.name).join(" · ") : MAP_STATE_NAMES.notReferenced}</dd>
              </dl>
            </details>
            <section aria-label="Used in">
              <h4>Used in</h4>
              <ul className="mcp-surface-links" aria-label="Linked journeys and evals">
                {operation.journeySteps.map(step => {
                  const flow = flows.find(item => item.id === step.flow);
                  const index = flow?.steps.findIndex(item => item.id === step.step) ?? -1;
                  const flowTitle = flow ? fillBot(flow.title, (bots as Bots).platforms, { cast: flowCast(flow) }) : step.flow;
                  const journeyStep = index >= 0 ? flow?.steps[index] : undefined;
                  const stepTitle = fillBot(journeyStep?.title ?? step.label, (bots as Bots).platforms, { cast: journeyStep?.cast ?? (flow ? flowCast(flow) : undefined) });
                  const label = `${flowTitle} · ${stepTitle}`;
                  return <li key={`${step.flow}:${step.step}`}>{index >= 0
                    ? <a href={indexHash({ ...linkView, flow: step.flow, step: index + 1 })}>{label}</a>
                    : <span>{label}</span>}</li>;
                })}
                {operation.evalRules.map(rule => <li key={rule.id}>{evalIds.includes(rule.id)
                  ? <a href={indexHash({ ...linkView, tab: "evals", eval: rule.id })}>{rule.id}: {rule.label}</a>
                  : <span>{rule.id}: {rule.label}</span>}</li>)}
              </ul>
              {unreferenced(operation) && <p className="mcp-surface-muted">No journey step or rule refers to this.</p>}
            </section>
          </div>
        </article>
      </section>}
    </div>
  </JourneyArtboard>;
}

