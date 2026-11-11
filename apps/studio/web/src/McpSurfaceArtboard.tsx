import { useState } from "react";
import { Dialog } from "@base-ui/react/dialog";
import { Button } from "@/components/ui/button";
import { StatusPill } from "@/components/StatusPill";
import { JourneyArtboard } from "./JourneyArtboard";
import { JOURNEY_PARTS, JourneyTag, MapLegend, MAP_STATE_NAMES, OPERATION_KINDS, type JourneyPartId } from "./MapLanguage.mjs";
import { indexHash, type Flow, type IndexView } from "./mcp-apps-index.mjs";
import surface from "./flows/mcp-surface.json";
import "./map-language.css";
import "./mcp-surface-artboard.css";
import "./settings-panel.css";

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

export function McpSurfaceArtboard({ flows, evalIds }: { flows: Flow[]; evalIds: string[] }) {
  const [filter, setFilter] = useState("all");
  const [selected, setSelected] = useState<string | null>(null);
  const visible = operations.filter(operation => filter === "all" || (filter === "unmapped" ? unreferenced(operation) : operation.journeyParts.some(part => part === filter)));
  const ancillary = ancillarySurfaces.filter(item => filter === "all" || (filter === "unmapped" ? unreferenced(item) : item.journeyParts.some(part => part === filter)));
  const operation = visible.find(item => operationKey(item) === selected) ?? ancillary.find(item => `ancillary:${operationKey(item)}` === selected);
  const filters = [{ id: "all", name: "All operations" }, ...JOURNEY_PARTS, { id: "unmapped", name: "Not referenced" }];
  const notReferencedCount = surface.operations.filter(unreferenced).length;

  return <JourneyArtboard id="mcp-surface" title="MCP capability atlas" story={`${surface.sources.map(source => `${source.server} ${source.commit.slice(0, 12)}`).join(" · ")} · hosted account build ${surface.hostedAccountBuild.commit.slice(0, 8)} · ${sourceDate}`}>
    <div className="mcp-surface-atlas">
      <nav className="mcp-surface-filters" aria-label="Filter operations by journey">
        {filters.map(item => <span className="mcp-surface-filter" key={item.id}><Button variant={filter === item.id ? "secondary" : "ghost"} aria-pressed={filter === item.id} onClick={() => setFilter(item.id)}>
          {item.name}
        </Button>{item.id === "unmapped" && <span className="mcp-surface-muted" aria-label="Not referenced count">{notReferencedCount}</span>}</span>)}
      </nav>
      <section className="mcp-surface-not-buttons journey-overall"><h3>Unavailable operations</h3>
        <dl className="mcp-index-vocabulary">{surface.notBotButtons.map(item => <div key={item.name}><dt title={item.description}>{item.name}</dt></div>)}</dl>
      </section>
      <MapLegend present={{ parts: [...visible, ...ancillary].flatMap(item => item.journeyParts.slice(0, 1)) }} />
      <p className="mcp-surface-muted" role="status">{filter === "all" ? visible.length : `${visible.length} of ${surface.operations.length}`} operations</p>
      <div className="mcp-surface-servers">
        {surface.sources.map(source => {
          const operations = visible.filter(item => item.server === source.server);
          const groups = source.server === "instance"
            ? [{ id: "tools", label: "Named tools", operations: operations.filter(item => item.surface === "tool") }, { id: "paths", label: "Paths", operations: operations.filter(item => item.surface === "path") }]
            : [{ id: "tools", label: "", operations }];
          return <section key={source.server} className="mcp-surface-server journey-overall" data-server={source.server} aria-labelledby={`mcp-server-${source.server}`}>
            <h3 id={`mcp-server-${source.server}`}>{source.server === "account" ? "Account" : "Instance"} server · {surface.tools.filter(tool => tool.server === source.server).length} {source.server === "account" ? "named tools" : `tools · ${surface.paths.length + (surface.projectPrefix ? 1 : 0)} paths`}</h3>
            {source.server === "instance" && <p className="mcp-surface-registration-note mcp-surface-muted">{surface.registrationCounts.instanceBaseline} tools on every host</p>}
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
                {object && <h4>{sharedPart && <JourneyTag part={sharedPart} />}{object}</h4>}
                <ul>{rows.map(item => {
                  const key = operationKey(item);
                  return <li key={key}>
                    <button type="button" className="mcp-surface-operation" data-operation={item.name} data-unmapped={unreferenced(item) || undefined} aria-label={item.name} title={item.name} aria-pressed={operation !== undefined && key === operationKey(operation)} onClick={() => setSelected(key)}>
                      <span className="mcp-surface-operation-name">{"path" in item && item.path ? <><span>{item.verb}</span>{" "}<code>{item.path.split("?")[0].split("[")[0].split("/").filter(Boolean).at(-1) || "/"}</code></> : <span>{item.name}</span>}</span>
                      {!sharedPart && item.journeyParts[0] && <JourneyTag part={item.journeyParts[0]} />}
                      <span className="mcp-surface-kind">{OPERATION_KINDS[item.kind]}{item.availability.map(state => ` · ${MAP_STATE_NAMES[state]}`).join("")}</span>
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
          <h4>{sharedPart && <JourneyTag part={sharedPart} />}{type.replaceAll("_", " ")}</h4>
          <ul>{rows.map(item => <li key={operationKey(item)} data-server={item.server}>
            <button type="button" className="mcp-surface-operation" data-ancillary={item.name} title={`${item.server}: ${item.description}`} aria-pressed={selected === `ancillary:${operationKey(item)}`} onClick={() => setSelected(`ancillary:${operationKey(item)}`)}>
              <code>{item.name}</code>{!sharedPart && item.journeyParts[0] && <JourneyTag part={item.journeyParts[0]} />}{item.availability.length > 0 && <span className="mcp-surface-kind">{item.availability.map(state => MAP_STATE_NAMES[state]).join(" · ")}</span>}
            </button>
          </li>)}</ul>
        </section>; })}
      </div>
      <Dialog.Root open={!!operation} onOpenChange={open => { if (!open) setSelected(null); }}>
        <Dialog.Portal>
          <Dialog.Backdrop className="settings-backdrop" />
          <Dialog.Popup className="mcp-surface-atlas mcp-surface-dialog" aria-describedby={undefined}>
            <Dialog.Close render={<Button variant="ghost" className="mcp-surface-dialog-close" />}>Close</Dialog.Close>
            {operation && <section className="mcp-surface-inspector journey-overall" aria-label="Selected operation">
          <Dialog.Title render={<h3 />}><code>{operation.name}</code></Dialog.Title>
          <p>{operation.description}</p>{"caller" in operation && <p className="mcp-surface-muted">Caller: {operation.caller}</p>}
          {operation.availability.map(state => <p key={state}>{MAP_STATE_NAMES[state]}</p>)}
          {"cardOnly" in operation && operation.cardOnly && <p>Card only</p>}
          {operation.journeyParts.length > 0 && <p>Journey parts: {operation.journeyParts.map(id => JOURNEY_PARTS.find(part => part.id === id)?.name).join(" · ")}</p>}
          <ul className="mcp-surface-links" aria-label="Linked journeys and evals">
            {operation.journeySteps.map(step => {
              const flow = flows.find(item => item.id === step.flow);
              const index = flow?.steps.findIndex(item => item.id === step.step) ?? -1;
              return <li key={`${step.flow}:${step.step}`}>{index >= 0
                ? <a href={indexHash({ ...linkView, flow: step.flow, step: index + 1 })}>{step.label}</a>
                : <span>{step.label}</span>}</li>;
            })}
            {operation.evalRules.map(rule => <li key={rule.id}>{evalIds.includes(rule.id)
              ? <a href={indexHash({ ...linkView, tab: "evals", eval: rule.id })}>{rule.id}: {rule.label}</a>
              : <span>{rule.id}: {rule.label}</span>}</li>)}
          </ul>
          {unreferenced(operation) && <p className="mcp-surface-muted">No journey step or rule refers to this</p>}
            </section>}
          </Dialog.Popup>
        </Dialog.Portal>
      </Dialog.Root>
    </div>
  </JourneyArtboard>;
}

