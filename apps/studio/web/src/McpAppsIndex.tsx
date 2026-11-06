import { useEffect, useState, type CSSProperties } from "react";
import { ChevronLeft, ChevronRight, Link2 } from "lucide-react";
import { BackButton } from "@/components/BackButton";
import { Button } from "@/components/ui/button";
import { PageContent } from "@/components/PageContent";
import { PageHeader } from "@/components/PageHeader";
import { PageShell } from "@/components/PageShell";
import { PageTabs } from "@/components/PageTabs";
import { PillPicker } from "@/components/PillPicker";
import { SettingsSection } from "@/components/SettingsSection";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { McpAppCard } from "./McpAppCard";
import {
  ANATOMY, AXES, DISCLOSURE, JOURNEY, LINEAR, OPEN_DECISIONS, RULES, SOURCES, SURFACES, TOKENS, VOCABULARY,
  flowStep, indexHash, parseIndexHash, type Axis, type IndexState, type IndexView, type JourneyCell as JourneyCellData, type Surface,
} from "./mcp-apps-index.mjs";
import "./mcp-apps-index.css";

/** A fullscreen card's frame height, the same in every cell so the grid's rows line up. */
const FULL_HEIGHT = 640;
const AXIS_LABELS: Record<Axis, string> = { host: "Host", mode: "Display", theme: "Theme", width: "Width" };
const ruleById = new Map(RULES.map(rule => [rule.id, rule]));

/** A fresh frame per host, display and theme, as a host would open the card; width only resizes it. */
function Card({ surface, state, view, onExpand }: { surface: Surface; state: IndexState; view: IndexView; onExpand?: () => void }) {
  const mode = state.mode ?? view.mode;
  return <McpAppCard key={`${surface.id}:${state.id}:${view.host}:${mode}:${view.theme}`} surface={surface} state={state} host={view.host} mode={mode}
    theme={view.theme} width={Number(view.width)} fullHeight={FULL_HEIGHT} onExpand={onExpand} />;
}

/** Every surface × state on one grid: the same width and scale per cell, one row of cells per surface. */
function Grid({ view }: { view: IndexView }) {
  return <div className="mcp-index-grid-scroll">
    <div className="mcp-index-grid" style={{ "--mcp-index-cell": `${view.width}px` } as CSSProperties}>
      {SURFACES.map(surface => [
        <h2 key={surface.id} className="mcp-index-row-head"><a href={indexHash({ ...view, page: "surface", surface: surface.id, state: surface.states[0].id })}>{surface.name}</a></h2>,
        ...surface.states.map(state => <figure key={`${surface.id}:${state.id}`} className="mcp-index-cell">
          <figcaption><a href={indexHash({ ...view, page: "surface", surface: surface.id, state: state.id })}>{state.label}</a></figcaption>
          <Card surface={surface} state={state} view={view} />
        </figure>),
      ])}
    </div>
  </div>;
}

/** A surface's state picker, and its flow as a stepper over the same card when the state is a step of one. */
function StateControls({ surface, state, onState }: { surface: Surface; state: string; onState: (state: string) => void }) {
  const step = flowStep(surface, state);
  return <>
    <PillPicker ariaLabel="State" value={state} onChange={onState} options={surface.states.map(item => ({ value: item.id, label: item.label }))} />
    {step && <div className="mcp-index-stepper" role="group" aria-label={step.flow.name}>
      <Button variant="ghost" size="icon-sm" aria-label="Previous step" disabled={step.index === 0} onClick={() => onState(step.flow.states[step.index - 1])}><ChevronLeft /></Button>
      <span>{step.flow.name} · {step.index + 1} of {step.flow.states.length}</span>
      <Button variant="ghost" size="icon-sm" aria-label="Next step" disabled={step.index === step.flow.states.length - 1} onClick={() => onState(step.flow.states[step.index + 1])}><ChevronRight /></Button>
    </div>}
  </>;
}

/** A step of the journey for one host: its real card, scaled, linking to the card's page, or the text the host
 * receives, or a gap. */
function JourneyCell({ cell, host, view }: { cell: JourneyCellData; host?: IndexView["host"]; view: IndexView }) {
  if ("text" in cell) return <p className="mcp-index-bubble" title={cell.source}>{cell.text}</p>;
  if ("gap" in cell) return <p className="mcp-index-gap" title={cell.source}>{cell.gap}</p>;
  const [id, stateId] = cell.card.split("/");
  const surface = SURFACES.find(item => item.id === id)!;
  const state = surface.states.find(item => item.id === stateId)!;
  const page = { ...view, page: "surface", surface: id, state: stateId, host: host!, mode: "inline", width: "360" } as const;
  return <a className="mcp-index-journey-card" href={indexHash(page)} aria-label={`${surface.name}: ${state.label}`}>
    <Card surface={surface} state={state} view={page} />
  </a>;
}

/** The user journey across hosts: steps left to right, one row per host. */
function Journey({ view }: { view: IndexView }) {
  return <div className="mcp-index-grid-scroll">
    <div className="mcp-index-journey" style={{ "--mcp-index-steps": JOURNEY.steps.length } as CSSProperties}>
      <span />
      {JOURNEY.steps.map(step => <h2 key={step} className="mcp-index-step">{step}</h2>)}
      {JOURNEY.hosts.flatMap(row => [
        <h2 key={row.name} className="mcp-index-host">{row.name}</h2>,
        ...row.cells.map((cell, index) => <JourneyCell key={`${row.name}:${index}`} cell={cell} host={row.host} view={view} />),
      ])}
    </div>
  </div>;
}

function SurfacePage({ surface, view, onExpand }: { surface: Surface; view: IndexView; onExpand: () => void }) {
  return <div className="mcp-index-stage">
    <Card surface={surface} state={surface.states.find(item => item.id === view.state)!} view={view} onExpand={onExpand} />
  </div>;
}

/** The house rules: the card's anatomy, what inline holds, one vocabulary, each rule with its reason and source,
 * Linear's principles they draw on, and what's still undecided. */
function Rules({ view }: { view: IndexView }) {
  const linear = new Map(LINEAR.map(item => [item.id, item]));
  const open = SURFACES.flatMap(surface => (surface.deviates ?? []).map(item => ({ surface, ...item })));
  return <div className="mcp-index-sections">
    <SettingsSection label="Surfaces">
      <Table><TableHeader><TableRow><TableHead>Surface</TableHead><TableHead>Job</TableHead><TableHead>Actions by state</TableHead></TableRow></TableHeader>
        <TableBody>{SURFACES.map(surface => <TableRow key={surface.id}><TableCell>{surface.name}</TableCell><TableCell>{surface.job}</TableCell>
          <TableCell>{surface.actions.map(([when, actions]) => `${when}: ${actions}`).join(" · ")}</TableCell></TableRow>)}</TableBody>
      </Table>
    </SettingsSection>
    <SettingsSection label="Card anatomy" description="Every inline card fills these slots in this order and leaves out what it doesn’t need.">
      <Table><TableHeader><TableRow><TableHead>Slot</TableHead><TableHead>Holds</TableHead><TableHead>Never</TableHead></TableRow></TableHeader>
        <TableBody>{ANATOMY.map(slot => <TableRow key={slot.slot}><TableCell>{slot.slot}</TableCell><TableCell>{slot.holds}</TableCell><TableCell>{slot.never}</TableCell></TableRow>)}</TableBody>
      </Table>
    </SettingsSection>
    <SettingsSection label="Inline and fullscreen" description={`From ${SOURCES.principles}: ${DISCLOSURE.source}.`}>
      <Table><TableHeader><TableRow><TableHead>Inline</TableHead><TableHead>Fullscreen</TableHead></TableRow></TableHeader>
        <TableBody>{DISCLOSURE.fullscreen.map((item, index) => <TableRow key={item}><TableCell>{DISCLOSURE.inline[index] ?? ""}</TableCell><TableCell>{item}</TableCell></TableRow>)}</TableBody>
      </Table>
    </SettingsSection>
    <SettingsSection label="Vocabulary" description={`One word for one thing, from ${SOURCES.words}.`}>
      <Table><TableHeader><TableRow><TableHead>Kind</TableHead><TableHead>Word</TableHead><TableHead>Means</TableHead><TableHead>Cards</TableHead></TableRow></TableHeader>
        <TableBody>{VOCABULARY.map(item => <TableRow key={item.word}><TableCell>{item.kind}</TableCell><TableCell>{item.word}</TableCell><TableCell>{item.meaning}</TableCell><TableCell>{item.where}</TableCell></TableRow>)}</TableBody>
      </Table>
    </SettingsSection>
    <SettingsSection label="Rules">
      <Table><TableHeader><TableRow><TableHead>Rule</TableHead><TableHead>Why</TableHead><TableHead>Source</TableHead></TableRow></TableHeader>
        <TableBody>{RULES.map(rule => <TableRow key={rule.id}>
          <TableCell>{rule.rule}</TableCell>
          <TableCell>{rule.why}</TableCell>
          <TableCell>{rule.source}{rule.linear && <> · <a href={linear.get(rule.linear)?.url}>Linear</a></>}</TableCell>
        </TableRow>)}</TableBody>
      </Table>
    </SettingsSection>
    <SettingsSection label="Spacing and type" description={`Every card shares these, from ${SOURCES.css}.`}>
      <Table><TableBody>{TOKENS.map(item => <TableRow key={item.use}><TableCell>{item.use}</TableCell><TableCell><code>{item.token}</code></TableCell></TableRow>)}</TableBody></Table>
    </SettingsSection>
    <SettingsSection label="From Linear" description="Linear’s public writing on information architecture, kept to what applies to a chat card.">
      <Table><TableBody>{LINEAR.map(item => <TableRow key={item.id}><TableCell>{item.rule}</TableCell><TableCell><a href={item.url}>“{item.quote}”</a></TableCell></TableRow>)}</TableBody></Table>
    </SettingsSection>
    <SettingsSection label="Open decisions" description="The house hasn’t decided these; the cards do what’s described today.">
      <Table><TableBody>{OPEN_DECISIONS.map(item => <TableRow key={item.id}><TableCell>{item.question}</TableCell><TableCell>{item.today}</TableCell></TableRow>)}</TableBody></Table>
    </SettingsSection>
    <SettingsSection label="Deviations" description="Where today’s cards break a rule. Candidates to fix, not fixed here.">
      <Table><TableBody>{open.map(item => <TableRow key={`${item.surface.id}:${item.state ?? ""}:${item.rule}`}>
        <TableCell><a href={indexHash({ ...view, page: "surface", surface: item.surface.id, state: item.state ?? item.surface.states[0].id })}>{item.surface.name}{item.state && ` · ${item.surface.states.find(state => state.id === item.state)?.label}`}</a></TableCell>
        <TableCell>{ruleById.get(item.rule)?.rule} {item.note}</TableCell>
      </TableRow>)}</TableBody></Table>
    </SettingsSection>
  </div>;
}

/** Studio's index of its MCP Apps cards at `#dev/components`: the user journey across hosts, a grid of every card in
 * every state, a page per card with its controls and flows, and the house rules. Every view is a link to share. */
export function McpAppsIndex() {
  const [view, setView] = useState(() => parseIndexHash(window.location.hash));
  useEffect(() => {
    const route = () => setView(parseIndexHash(window.location.hash));
    window.addEventListener("hashchange", route);
    return () => window.removeEventListener("hashchange", route);
  }, []);
  const [copied, setCopied] = useState<"" | "Link copied" | "Couldn’t copy">("");
  if (!view) return null;
  const surface = SURFACES.find(item => item.id === view.surface);
  const pinned = surface?.states.find(item => item.id === view.state)?.mode;
  /** A page change is a history entry; a control change replaces the current one, so Back leaves the page. */
  const set = (patch: Partial<IndexView>, replace = true) => {
    const next = { ...view, ...patch };
    setView(next);
    if (replace) history.replaceState(history.state, "", indexHash(next));
    else window.location.hash = indexHash(next);
  };
  const copy = () => void navigator.clipboard.writeText(window.location.href).then(() => setCopied("Link copied"), () => setCopied("Couldn’t copy"));
  return <div className="app-shell"><PageShell screenKey={`mcp-apps-index:${view.page}:${view.surface}`}><PageContent width="full" spacing="responsive">
    <PageHeader
      leading={surface && <BackButton label="All cards" onClick={() => set({ page: "grid", surface: "", state: "" }, false)} />}
      title={surface ? surface.name : "MCP app cards"}
      actions={<>
        <Button variant="ghost" onClick={copy} onBlur={() => setCopied("")}><Link2 />{copied || "Copy link"}</Button>
        <Button variant="ghost" onClick={() => { window.location.hash = ""; }}>Back to workspace</Button>
      </>}
    />
    <div className="mcp-index-toolbar">
      {surface ? <StateControls surface={surface} state={view.state} onState={state => set({ state })} />
        : <PageTabs ariaLabel="View" value={view.page} onChange={page => set({ page }, false)} items={[{ value: "journey", label: "Journey" }, { value: "grid", label: "Grid" }, { value: "rules", label: "Rules" }]} />}
      {view.page !== "rules" && (Object.keys(AXES) as Axis[]).filter(axis => view.page !== "journey" || axis === "theme").map(axis => <PageTabs key={axis} ariaLabel={AXIS_LABELS[axis]} value={axis === "mode" && pinned ? pinned : view[axis]}
        onChange={value => set({ [axis]: value } as Partial<IndexView>)} items={AXES[axis].map(([value, label]) => ({ value, label, disabled: axis === "mode" && !!pinned }))} />)}
    </div>
    {view.page === "journey" && <Journey view={view} />}
    {view.page === "grid" && <Grid view={view} />}
    {view.page === "rules" && <Rules view={view} />}
    {surface && <SurfacePage surface={surface} view={view} onExpand={() => set({ mode: "fullscreen" })} />}
  </PageContent></PageShell></div>;
}
