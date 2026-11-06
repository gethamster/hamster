import { useEffect, useState } from "react";
import { Link2, X } from "lucide-react";
import { ClaudeGlyph, DotsGlyph, GrokGlyph, OpenAIGlyph } from "@/components/brand-glyphs";
import { Button } from "@/components/ui/button";
import { PageContent } from "@/components/PageContent";
import { PageHeader } from "@/components/PageHeader";
import { PageShell } from "@/components/PageShell";
import { PageTabs } from "@/components/PageTabs";
import { SettingsSection } from "@/components/SettingsSection";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { McpAppCard } from "./McpAppCard";
import {
  ANATOMY, AXES, DISCLOSURE, JOURNEY, LINEAR, OPEN_DECISIONS, RULES, SOURCES, SURFACES, TOKENS, VOCABULARY,
  indexHash, parseIndexHash, type Axis, type IndexState, type IndexView, type Surface,
} from "./mcp-apps-index.mjs";
import "./mcp-apps-index.css";
import eventSummaries from "./mcp-apps/event-summaries.json?raw";

/** A fullscreen card's frame height, the same for every state so the row lines up. */
const FULL_HEIGHT = 640;
const ruleById = new Map(RULES.map(rule => [rule.id, rule]));
const HOST_GLYPHS = { chatgpt: OpenAIGlyph, claude: ClaudeGlyph };
/** What each event says, generated from the server's summaries (`observe::tests::journey_event_summaries_match_the_web_copy`). */
const EVENT_SUMMARIES = JSON.parse(eventSummaries) as Record<string, string>;
type SetView = (patch: Partial<IndexView>) => void;

/** A fresh frame per host, display and theme, as a host would open the card; width only resizes it. */
function Card({ surface, state, view }: { surface: Surface; state: IndexState; view: IndexView }) {
  const mode = state.mode ?? view.mode;
  return <McpAppCard key={`${surface.id}:${state.id}:${view.host}:${mode}:${view.theme}`} surface={surface} state={state} host={view.host} mode={mode}
    theme={view.theme} width={Number(view.width)} fullHeight={FULL_HEIGHT} />;
}

const AXIS_NAMES: Record<Axis, string> = { host: "Host", mode: "Display", theme: "Theme", width: "Width" };
function Controls({ view, set, axes }: { view: IndexView; set: SetView; axes: Axis[] }) {
  return <>{axes.map(axis => <PageTabs key={axis} ariaLabel={AXIS_NAMES[axis]} value={view[axis]} onChange={value => set({ [axis]: value } as Partial<IndexView>)}
    items={AXES[axis].map(([value, label]) => ({ value, label }))} />)}</>;
}

/** A channel's marks: the card host's, the Dots mark, or the text agents'. The row's heading names it. */
function Marks({ id, host }: { id: string; host: IndexView["host"] }) {
  const Host = HOST_GLYPHS[host];
  if (id === "card") return <Host size={16} />;
  if (id === "dots") return <DotsGlyph size={16} />;
  return <><GrokGlyph size={16} /><OpenAIGlyph size={16} /></>;
}

/** The user journey: steps left to right, one row per channel. A card cell opens its surface below. */
function Journey({ view, set }: { view: IndexView; set: SetView }) {
  const inline = { ...view, mode: "inline", width: "360" } as const;
  return <div className="mcp-index-scroll mcp-index-journey-scroll">
    <div className="mcp-index-journey" style={{ gridTemplateColumns: `max-content repeat(${JOURNEY.steps.length}, 200px)` }}>
      <span className="mcp-index-corner" />
      {JOURNEY.steps.map(step => <h2 key={step} className="mcp-index-step">{step}</h2>)}
      {JOURNEY.rows.flatMap(row => [
        <h2 key={row.name} className="mcp-index-marks" aria-label={row.name} title={row.note ? `${row.name}: ${row.note}` : row.name}><Marks id={row.id} host={view.host} /></h2>,
        ...row.cells.map((cell, index) => {
          const key = `${row.name}:${index}`;
          if (!cell) return <span key={key} className="mcp-index-line" />;
          if ("event" in cell) return <p key={key} className="mcp-index-bubble" title={cell.event}>{cell.event.split(" ")[0]} · {EVENT_SUMMARIES[cell.event]}</p>;
          if ("text" in cell) return <p key={key} className="mcp-index-bubble" title={cell.observed}>{cell.text}</p>;
          if ("gap" in cell) return <p key={key} className="mcp-index-gap" title={cell.test}>{cell.gap}</p>;
          const [id, stateId] = cell.card.split("/");
          const surface = SURFACES.find(item => item.id === id)!;
          const state = surface.states.find(item => item.id === stateId)!;
          return <button key={key} type="button" className="mcp-index-journey-card" aria-label={`${surface.name}: ${state.label}`} onClick={() => set({ surface: id, state: stateId })}>
            <Card surface={surface} state={state} view={inline} />
          </button>;
        }),
      ])}
    </div>
  </div>;
}

/** The open surface: every state as one row of real cards, the linked one marked, with its own display and width. */
function SurfacePanel({ surface, view, set }: { surface: Surface; view: IndexView; set: SetView }) {
  useEffect(() => { document.querySelector(".mcp-index-panel [data-selected]")?.scrollIntoView({ block: "nearest", inline: "center" }); }, [surface.id, view.state]);
  return <section className="mcp-index-panel" aria-label={surface.name}>
    <div className="mcp-index-toolbar">
      <h2>{surface.name}</h2>
      <Controls view={view} set={set} axes={["mode", "width"]} />
      <Button variant="ghost" size="icon-sm" aria-label="Close" onClick={() => set({ surface: "", state: "" })}><X /></Button>
    </div>
    <div className="mcp-index-scroll mcp-index-states">
      {surface.states.map(state => <figure key={state.id} data-selected={state.id === view.state || undefined}>
        <figcaption><button type="button" aria-current={state.id === view.state || undefined} onClick={() => set({ state: state.id })}>{state.label}</button></figcaption>
        <Card surface={surface} state={state} view={view} />
      </figure>)}
    </div>
  </section>;
}

/** The house rules: each surface's job and actions, the card's anatomy, what inline holds, one vocabulary, each rule
 * with its reason and source, Linear's principles they draw on, and what's still undecided. */
function Rules({ set }: { set: SetView }) {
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
        <TableCell><button type="button" className="mcp-index-link" onClick={() => set({ rules: false, surface: item.surface.id, state: item.state ?? item.surface.states[0].id })}>
          {item.surface.name}{item.state && ` · ${item.surface.states.find(state => state.id === item.state)?.label}`}</button></TableCell>
        <TableCell>{ruleById.get(item.rule)?.rule} {item.note}</TableCell>
      </TableRow>)}</TableBody></Table>
    </SettingsSection>
  </div>;
}

/** Studio's index of its MCP Apps cards at `#dev/components`: the user journey across channels, any surface's states
 * opened in place, and the house rules. Every view is a link to share. */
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
  const set: SetView = patch => {
    const next = { ...view, ...patch };
    setView(next);
    history.replaceState(history.state, "", indexHash(next));
  };
  const copy = () => void navigator.clipboard.writeText(window.location.href).then(() => setCopied("Link copied"), () => setCopied("Couldn’t copy"));
  return <div className="app-shell"><PageShell screenKey="mcp-apps-index"><PageContent width="full" spacing="responsive">
    <PageHeader title="MCP app cards" actions={<>
      {!view.rules && <>
        <Controls view={view} set={set} axes={["theme"]} />
        {AXES.host.map(([value, label]) => {
          const Glyph = HOST_GLYPHS[value as IndexView["host"]];
          return <Button key={value} variant={view.host === value ? "secondary" : "ghost"} size="icon-sm" aria-label={label} title={label}
            aria-pressed={view.host === value} onClick={() => set({ host: value as IndexView["host"] })}><Glyph size={16} /></Button>;
        })}
      </>}
      <Button variant="ghost" aria-pressed={view.rules} onClick={() => set({ rules: !view.rules })}>Rules</Button>
      <Button variant="ghost" onClick={copy} onBlur={() => setCopied("")}><Link2 />{copied || "Copy link"}</Button>
      <Button variant="ghost" onClick={() => { window.location.hash = ""; }}>Back to workspace</Button>
    </>} />
    {view.rules ? <Rules set={set} /> : <>
      <Journey view={view} set={set} />
      {surface && <SurfacePanel surface={surface} view={view} set={set} />}
    </>}
  </PageContent></PageShell></div>;
}
