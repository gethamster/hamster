import { useState } from "react";
import { Dialog } from "@base-ui/react/dialog";
import { Button } from "@/components/ui/button";
import { StatusPill } from "@/components/StatusPill";
import { JourneyArtboard } from "./JourneyArtboard";
import { indexHash, type Flow, type IndexView } from "./mcp-apps-index.mjs";
import surface from "./flows/mcp-surface.json";
import "./mcp-surface-artboard.css";
import "./settings-panel.css";

type Operation = typeof surface.operations[number];
const KINDS = [
  { id: "read", label: "Read" },
  { id: "write", label: "Write" },
  { id: "destructive", label: "Destructive" },
  { id: "hand-off", label: "Hand-off to a person" },
];
const JOURNEYS = ["getting-in", "team", "request-merge", "ask-decide", "operate"].flatMap(id => surface.journeyParts.filter(part => part.id === id));
const operationKey = (operation: Pick<Operation, "server" | "name">) => `${operation.server}:${operation.name}`;
const linkView: IndexView = { tab: "flows", sub: "web", flow: "", step: 1, platform: "", splices: false };
const sourceDate = new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric", year: "numeric", timeZone: "UTC" }).format(new Date(`${surface.date}T00:00:00Z`));
const unreferenced = (operation: Pick<Operation, "journeySteps" | "evalRules">) => !operation.journeySteps.length && !operation.evalRules.length;

function JourneyMarks({ parts }: { parts: string[] }) {
  const journeys = JOURNEYS.filter(journey => parts.some(id => id === journey.id));
  return <span className="mcp-surface-journey-marks">{journeys.map(journey => <span key={journey.id} className="mcp-surface-journey-mark" data-journey={journey.id} title={journey.label} role="img" aria-label={journey.label} />)}</span>;
}

export function McpSurfaceArtboard({ flows, evalIds }: { flows: Flow[]; evalIds: string[] }) {
  const [filter, setFilter] = useState("all");
  const [selected, setSelected] = useState<string | null>(null);
  const visible = surface.operations.filter(operation => filter === "all" || (filter === "unmapped" ? unreferenced(operation) : operation.journeyParts.some(part => part === filter)));
  const ancillary = surface.ancillary.filter(item => filter === "all" || (filter === "unmapped" ? unreferenced(item) : item.journeyParts.some(part => part === filter)));
  const operation = visible.find(item => operationKey(item) === selected) ?? ancillary.find(item => `ancillary:${operationKey(item)}` === selected);
  const filters = [{ id: "all", label: "All operations" }, ...surface.journeyParts, { id: "unmapped", label: "Not referenced" }];
  const notReferencedCount = surface.operations.filter(unreferenced).length;

  return <JourneyArtboard id="mcp-surface" title="MCP capability atlas" story={`From source at ${surface.sources.map(source => `${source.server} ${source.commit.slice(0, 12)}`).join(" and ")}, ${sourceDate}`}>
    <div className="mcp-surface-atlas">
      <nav className="mcp-surface-filters" aria-label="Filter operations by journey">
        {filters.map(item => <span className="mcp-surface-filter" key={item.id}><Button variant={filter === item.id ? "secondary" : "ghost"} aria-pressed={filter === item.id} onClick={() => setFilter(item.id)}>
          {item.label}
        </Button>{item.id === "unmapped" && <span className="mcp-surface-muted" aria-label="Not referenced count">{notReferencedCount}</span>}</span>)}
      </nav>
      <section className="mcp-surface-not-buttons journey-overall"><h3>Not a bot button · {surface.notBotButtons.length}</h3>
        <dl className="mcp-index-vocabulary">{surface.notBotButtons.map(item => <div key={item.name}><dt title={item.description}>{item.name}</dt></div>)}</dl>
      </section>
      <div className="mcp-surface-legend" aria-label="Journey legend">
        {JOURNEYS.map(journey => <span key={journey.id}><JourneyMarks parts={[journey.id]} />{journey.label}</span>)}
      </div>
      <p className="mcp-surface-muted" role="status">{filter === "all" ? visible.length : `${visible.length} of ${surface.operations.length}`} operations</p>
      <div className="mcp-surface-servers">
        {surface.sources.map(source => {
          const operations = visible.filter(item => item.server === source.server);
          const groups = source.server === "instance"
            ? [{ id: "tools", label: "Other named tools", operations: operations.filter(item => item.surface === "tool") }, { id: "paths", label: "Paths", operations: operations.filter(item => item.surface === "path") }]
            : [{ id: "tools", label: "", operations }];
          return <section key={source.server} className="mcp-surface-server journey-overall" data-server={source.server} aria-labelledby={`mcp-server-${source.server}`}>
            <h3 id={`mcp-server-${source.server}`}>{source.server === "account" ? "Account" : "Instance"} server · {surface.tools.filter(tool => tool.server === source.server).length} {source.server === "account" ? "named tools" : `tools · ${surface.paths.length + (surface.projectPrefix ? 1 : 0)} paths`}</h3>
            {source.server === "instance" && <p className="mcp-surface-registration-note mcp-surface-muted">{surface.registrationCounts.instanceBaseline} baseline tools</p>}
            {source.server === "instance" && <section className="mcp-surface-verbs" aria-label="Path verbs"><h4>Path verbs</h4>
              <ul>{surface.tools.filter(tool => tool.server === source.server && tool.mode === "path-verb").map(tool => <li key={tool.name} title={tool.description}><StatusPill>{tool.name}</StatusPill></li>)}</ul>
            </section>}
            {groups.map(group => <section className="mcp-surface-operation-group" key={group.id} aria-label={group.label || "Account named tools"}>
              {group.label && <h4>{group.label}</h4>}
              <div className="mcp-surface-objects">
              {(source.server === "instance" && group.id === "tools" ? [""] : [...new Set(group.operations.map(item => item.object))]).map(object => {
                const rows = group.operations.filter(item => !object || item.object === object);
                const firstParts = rows[0]?.journeyParts ?? [];
                const sharedParts = object && rows.every(item => item.journeyParts.length === firstParts.length && firstParts.every(part => item.journeyParts.some(id => id === part))) ? firstParts : [];
                return <section className={object ? "mcp-surface-object" : "mcp-surface-flat-tools"} key={object} aria-label={object ? `${source.server}: ${object}` : undefined}>
                {object && <h4><JourneyMarks parts={sharedParts} />{object}</h4>}
                <ul>{rows.map(item => {
                  const kind = KINDS.find(kind => kind.id === item.kind);
                  const key = operationKey(item);
                  return <li key={key}>
                    <button type="button" className="mcp-surface-operation" data-operation={item.name} data-unmapped={unreferenced(item) || undefined} aria-label={item.name} title={item.name} aria-pressed={operation !== undefined && key === operationKey(operation)} onClick={() => setSelected(key)}>
                      <span className="mcp-surface-operation-name">{"path" in item && item.path ? <><span>{item.verb}</span>{" "}<code>{item.path.split("?")[0].split("[")[0].split("/").filter(Boolean).at(-1) || "/"}</code></> : <span>{item.name}</span>}</span>
                      <JourneyMarks parts={item.journeyParts.filter(id => !sharedParts.some(shared => shared === id))} />
                      <span className="mcp-surface-kind">{kind?.label}{item.availability.length ? ` · ${item.availability.join(" · ")}` : ""}</span>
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
        {[...new Set(ancillary.map(item => item.type))].map(type => <section key={type} aria-label={type.replaceAll("_", " ")}>
          <h4>{type.replaceAll("_", " ")}</h4>
          <ul>{ancillary.filter(item => item.type === type).map(item => <li key={operationKey(item)} data-server={item.server}>
            <button type="button" className="mcp-surface-operation" data-ancillary={item.name} title={`${item.server}: ${item.description}`} aria-pressed={selected === `ancillary:${operationKey(item)}`} onClick={() => setSelected(`ancillary:${operationKey(item)}`)}>
              <code>{item.name}</code><JourneyMarks parts={item.journeyParts} />{item.availability.length > 0 && <span className="mcp-surface-kind">{item.availability.join(" · ")}</span>}
            </button>
          </li>)}</ul>
        </section>)}
      </div>
      <Dialog.Root open={!!operation} onOpenChange={open => { if (!open) setSelected(null); }}>
        <Dialog.Portal>
          <Dialog.Backdrop className="settings-backdrop" />
          <Dialog.Popup className="mcp-surface-atlas mcp-surface-dialog" aria-describedby={undefined}>
            <Dialog.Close render={<Button variant="ghost" className="mcp-surface-dialog-close" />}>Close</Dialog.Close>
            {operation && <section className="mcp-surface-inspector journey-overall" aria-label="Selected operation">
          <Dialog.Title render={<h3 />}><code>{operation.name}</code></Dialog.Title>
          <p>{operation.description}</p>{"caller" in operation && <p className="mcp-surface-muted">Caller: {operation.caller}</p>}
          {operation.availability.map(label => <p key={label}>{label}</p>)}
          {"cardOnly" in operation && operation.cardOnly && <p>Card only</p>}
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

