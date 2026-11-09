import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { ChevronLeft, ChevronRight, Link2 } from "lucide-react";
import { ClaudeGlyph, GrokGlyph, OpenAIGlyph } from "@/components/brand-glyphs";
import { Button } from "@/components/ui/button";
import { MessageBubble } from "@/components/MessageBubble";
import { PageContent } from "@/components/PageContent";
import { PageHeader } from "@/components/PageHeader";
import { PageShell } from "@/components/PageShell";
import { PageTabs } from "@/components/PageTabs";
import { SettingsSection } from "@/components/SettingsSection";
import { StatusPill } from "@/components/StatusPill";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { McpAppCard } from "./McpAppCard";
import { WEB_SCREENS, WebCanvas } from "./McpAppsIndexWeb";
import {
  ANATOMY, SURFACES, VOCABULARY,
  indexHash, parseIndexHash, type Bots, type Flow, type FlowStep, type IndexState, type IndexView, type StepScreen, type Surface,
} from "./mcp-apps-index.mjs";
import "./mcp-apps-index.css";

/** Every flow file in src/flows, in file-name order; adding a file adds a flow. */
const FLOWS = Object.entries(import.meta.glob<Flow>(["./flows/*.json", "!./flows/bots.json"], { eager: true, import: "default" }))
  .sort(([a], [b]) => a.localeCompare(b, undefined, { numeric: true })).map(([, flow]) => flow);
const BOTS = import.meta.glob<Bots>("./flows/bots.json", { eager: true, import: "default" })["./flows/bots.json"];
/** A fullscreen card's frame height, the same for every state so the row lines up. */
const FULL_HEIGHT = 640;
/** A card's width: the inline default the hosts give it. */
const CARD_WIDTH = 360;
const BOT_GLYPHS = { "Grok Bot": GrokGlyph, Claude: ClaudeGlyph, ChatGPT: OpenAIGlyph };
type SetView = (patch: Partial<IndexView>) => void;

/** The page's own appearance (Studio's `.dark` on <html>), handed to the cards as a host hands them its theme. */
function onPageTheme(change: () => void) {
  const observer = new MutationObserver(change);
  observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] });
  return () => observer.disconnect();
}
const pageTheme = () => document.documentElement.classList.contains("dark") ? "dark" : "light";

/** A fresh frame per theme, as a host would open the card; `set` puts a step's own copy over its fixture. */
function Card({ surface, state, set }: { surface: Surface; state: IndexState; set?: Record<string, unknown> }) {
  const mode = state.mode ?? "inline";
  const theme = useSyncExternalStore(onPageTheme, pageTheme);
  return <McpAppCard key={`${surface.id}:${state.id}:${mode}:${theme}`} surface={surface} state={state} mode={mode} theme={theme}
    width={CARD_WIDTH} fullHeight={FULL_HEIGHT} set={set} />;
}

/** The bot's mark, named for screen readers. */
function BotMark({ bot }: { bot: FlowStep["bot"] }) {
  if (!bot) return null;
  const Glyph = BOT_GLYPHS[bot];
  return <span className="mcp-index-bot-mark" role="img" aria-label={bot} title={bot}><Glyph size={16} /></span>;
}

/** One screen as the person sees it: the real MCP card, a real Studio web screen, a text-only bot's chat (the bot's
 * mark opening its first reply), a grey wireframe of a page with its fields and buttons, or a missing screen saying
 * what must be true there. */
function ScreenBody({ step, screen }: { step: FlowStep; screen: StepScreen }) {
  if ("web" in screen) return <div className="mcp-index-web-screen">{WEB_SCREENS[screen.web](screen.data)}</div>;
  if ("chat" in screen) {
    const firstReply = screen.chat.findIndex(turn => turn.from === "bot");
    return <div className="mcp-index-chat">{screen.chat.map((turn, index) =>
      <MessageBubble key={index} author={turn.from === "person" ? step.who : step.bot ?? "Bot"} outgoing={turn.from === "person"} assistant={turn.from === "bot"} showAuthor={false}>
        {index === firstReply && <BotMark bot={step.bot} />}{turn.text}
      </MessageBubble>)}</div>;
  }
  if ("missing" in screen) return <p className="mcp-index-missing">{screen.missing}</p>;
  if ("wireframe" in screen) {
    const { title, pill, elements, actions } = screen.wireframe;
    return <div className="mcp-index-page"><div className="mcp-index-wireframe">
      <div className="mcp-index-wireframe-heading"><strong>{title}</strong>{pill && <StatusPill>{pill}</StatusPill>}</div>
      {elements.map((element, index) => <p key={index}>{element}</p>)}
      <div className="mcp-index-wireframe-actions">{actions.map((action, index) => <span key={index} className="mcp-index-wireframe-button">{action}</span>)}</div>
    </div></div>;
  }
  const [id, stateId] = screen.card.split("/");
  const surface = SURFACES.find(item => item.id === id)!;
  return <Card surface={surface} state={surface.states.find(item => item.id === stateId)!} set={screen.data} />;
}

/** A step's screens grouped by where the person sees them: everything in the bot (chat, cards, what's missing) is one
 * conversation in one frame; a page in the browser is a frame of its own. */
function frames(step: FlowStep) {
  const inBot = (screen: StepScreen) => !("web" in screen) && !("wireframe" in screen);
  return step.screens.reduce<StepScreen[][]>((all, screen) => {
    const last = all.at(-1);
    if (last && inBot(screen) && inBot(last[0])) last.push(screen);
    else all.push([screen]);
    return all;
  }, []);
}

/** Where a frame is: Studio, or the page a wireframe names. A bot's frame needs no label; its mark is in it. */
function PageLabel({ screen }: { screen: StepScreen }) {
  if ("web" in screen) return <figcaption>Studio</figcaption>;
  if ("wireframe" in screen) return <figcaption>{screen.wireframe.page}</figcaption>;
  return null;
}

/** A bot's frame: its mark at the top left, unless a chat reply in it already opens with the mark. */
function inChatMark(screens: StepScreen[]) {
  return screens.some(screen => "chat" in screen && screen.chat.some(turn => turn.from === "bot"));
}

/** A scenario as labelled lines: Given, When, Then, what would prove it false, and any friction. */
function Scenario({ scenario, friction, compact = false }: { scenario: Flow["done"]; friction?: string; compact?: boolean }) {
  return <dl className="mcp-index-scenario" data-compact={compact || undefined}>
    <dt>Given</dt><dd>{scenario.given}</dd>
    <dt>When</dt><dd>{scenario.when}</dd>
    <dt>Then</dt><dd>{scenario.then}</dd>
    <dt>Falsifier</dt><dd className="mcp-index-falsifier">{scenario.falsifier}</dd>
    {friction && <><dt>Friction</dt><dd>{friction}</dd></>}
  </dl>;
}

/** A flow's statement, the truth the whole journey must make true: its title, who, story, and its own scenario. On a
 * step, only the outcome stays, as context for the step's own scenario. */
function Statement({ flow, headingId, brief = false }: { flow: Flow; headingId: string; brief?: boolean }) {
  return <div className="mcp-index-statement">
    <div className="mcp-index-flow-heading"><h2 id={headingId}>{flow.title}</h2><span>{flow.who}</span></div>
    <p className="mcp-index-story">{flow.story}</p>
    {brief ? <p className="mcp-index-done">Done when: {flow.done.then}</p> : <Scenario scenario={flow.done} compact />}
  </div>;
}

/** Every flow on one canvas: its statement, then a lane of its steps' screens, small, left to right, scrolling inside
 * the lane. A step opens the step-through. */
function FlowsCanvas({ set }: { set: SetView }) {
  return <div className="mcp-index-canvas">{FLOWS.map(flow => <section key={flow.id} aria-labelledby={`flow-${flow.id}`}>
    <Statement flow={flow} headingId={`flow-${flow.id}`} />
    <ol className="mcp-index-lane" aria-label={`${flow.title} steps`}>{flow.steps.map((step, index) => <li key={step.title}>
      <div className="mcp-index-tile"><div className="mcp-index-thumb" inert>{step.screens.map((screen, at) => <ScreenBody key={at} step={step} screen={screen} />)}</div></div>
      <button type="button" className="mcp-index-thumb-open" aria-label={`${flow.title}, step ${index + 1}: ${step.title}`} onClick={() => set({ flow: flow.id, step: index + 1 })} />
      <p className="mcp-index-caption"><span className="mcp-index-step-number">{index + 1}</span>{step.title}</p>
      {index < flow.steps.length - 1 && <ChevronRight className="mcp-index-arrow" size={14} aria-hidden />}
    </li>)}</ol>
  </section>)}</div>;
}

/** One flow, one step at a time, with the flow's statement pinned above: each step's screens at their real size beside
 * its title and scenario. The arrows beside the title or the arrow keys move between steps. */
function StepThrough({ view, set }: { view: IndexView; set: SetView }) {
  const flow = FLOWS.find(item => item.id === view.flow)!;
  const step = flow.steps[view.step - 1];
  const go = (to: number) => { if (to >= 1 && to <= flow.steps.length) set({ step: to }); };
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.altKey || event.ctrlKey || event.metaKey || (event.target as HTMLElement).closest("input, textarea, [contenteditable]")) return;
      if (event.key === "ArrowLeft") go(view.step - 1);
      if (event.key === "ArrowRight") go(view.step + 1);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });
  return <section className="mcp-index-flow" aria-labelledby="mcp-index-flow-title">
    <Button variant="ghost" size="sm" onClick={() => set({ flow: "", step: 1 })}><ChevronLeft />All flows</Button>
    <div className="mcp-index-pinned"><Statement flow={flow} headingId="mcp-index-flow-title" brief /></div>
    <article className="mcp-index-step" aria-label={step.title}>
      <div className="mcp-index-screens">{frames(step).map((screens, index) => {
        const mark = !("web" in screens[0]) && !("wireframe" in screens[0]) && !inChatMark(screens);
        return <figure key={index} className="mcp-index-surface" data-mark={mark || undefined}>
          <PageLabel screen={screens[0]} />
          {mark && <BotMark bot={step.bot} />}
          {screens.map((screen, at) => <ScreenBody key={at} step={step} screen={screen} />)}
        </figure>;
      })}</div>
      <div className="mcp-index-step-text">
        <div className="mcp-index-step-heading">
          <h3>{step.title}</h3>
          <div className="mcp-index-stepper">
            <Button variant="ghost" size="icon-sm" aria-label="Previous step" disabled={view.step === 1} onClick={() => go(view.step - 1)}><ChevronLeft /></Button>
            <span>{view.step} of {flow.steps.length}</span>
            <Button variant="ghost" size="icon-sm" aria-label="Next step" disabled={view.step === flow.steps.length} onClick={() => go(view.step + 1)}><ChevronRight /></Button>
          </div>
        </div>
        <Scenario scenario={step} friction={step.friction} />
      </div>
    </article>
  </section>;
}

/** What each bot can do with Studio; a cell's evidence is its tooltip. */
function BotsTable() {
  return <Table surface="plain" className="mcp-index-bots"><TableHeader><TableRow><TableHead>Bot</TableHead>{BOTS.capabilities.map(item => <TableHead key={item.id}>{item.label}</TableHead>)}</TableRow></TableHeader>
    <TableBody>{BOTS.bots.map(bot => <TableRow key={bot.name}><TableCell>{bot.name}</TableCell>
      {BOTS.capabilities.map(item => <TableCell key={item.id} title={bot.has[item.id].note}>{bot.has[item.id].value}</TableCell>)}</TableRow>)}</TableBody>
  </Table>;
}

/** A marker's place in the gutter left of the card: level with its part's first line, and a slot further along when
 * an earlier part shares that line. */
const MARKER_STEP = 24;

/** A real proposal card with its parts numbered in a gutter beside it, and a legend naming them. The numbers follow
 * the parts as the card lays out, read from the card's own markup, and never cover it. */
function Anatomy() {
  const surface = SURFACES.find(item => item.id === "decision")!;
  const state = surface.states.find(item => item.id === "proposal")!;
  const box = useRef<HTMLDivElement>(null);
  const [marks, setMarks] = useState<{ top: number; left: number }[]>([]);
  useEffect(() => {
    let timer = 0;
    const measure = () => {
      const frame = box.current?.querySelector("iframe");
      const parts = ANATOMY.map(part => frame?.contentDocument?.querySelector(part.selector)?.getBoundingClientRect());
      if (frame && parts.every(Boolean)) {
        const offset = frame.getBoundingClientRect().top - box.current!.getBoundingClientRect().top;
        const lines = parts.map(rect => Math.round(offset + rect!.top + Math.min(rect!.height / 2, 12)));
        const next = lines.map((top, index) => ({ top, left: lines.slice(0, index).filter(other => Math.abs(other - top) < 12).length * MARKER_STEP }));
        setMarks(prev => JSON.stringify(prev) === JSON.stringify(next) ? prev : next);
      }
      timer = window.setTimeout(measure, 500);
    };
    measure();
    return () => window.clearTimeout(timer);
  }, []);
  return <div className="mcp-index-anatomy">
    <div ref={box} className="mcp-index-anatomy-card">
      <Card surface={surface} state={state} />
      {marks.map((mark, index) => <span key={index} className="mcp-index-marker" aria-hidden style={{ top: mark.top, left: mark.left }}>{index + 1}</span>)}
    </div>
    <ol className="mcp-index-legend">{ANATOMY.map((part, index) => <li key={part.part}><span className="mcp-index-marker">{index + 1}</span><span>{part.part}</span></li>)}</ol>
  </div>;
}

/** The cards' words as the pills and buttons that say them, each with what it means. */
function Vocabulary() {
  return <dl className="mcp-index-vocabulary">{VOCABULARY.map(item => <div key={item.meaning}>
    <dt>{item.pills?.map(word => <StatusPill key={word}>{word}</StatusPill>)}
      {item.buttons?.map((word, index) => <Button key={word} size="sm" variant={index === 0 && !item.outline ? "default" : "outline"} disabled={item.busy}>{word}</Button>)}</dt>
    <dd>{item.meaning}</dd>
  </div>)}</dl>;
}

/** Components → MCP: what each bot can do, a card's anatomy, the cards' words, then every card surface in each state
 * it can be in, with a name each. */
function McpCanvas() {
  return <div className="mcp-index-sections-wide">
    <BotsTable />
    <SettingsSection label="Anatomy"><Anatomy /></SettingsSection>
    <SettingsSection label="Vocabulary"><Vocabulary /></SettingsSection>
    <div className="mcp-index-states">{SURFACES.flatMap(surface => surface.states.map(state => <figure key={`${surface.id}/${state.id}`}>
      <figcaption>{surface.name} · {state.label}</figcaption>
      <Card surface={surface} state={state} />
    </figure>))}</div>
  </div>;
}

/** Studio's index at `#dev/components`: the user journeys on a canvas, stepped through one screen at a time (Flows),
 * and Studio's ready web components and MCP cards on canvases of their own (Components). Every view is a link. */
export function McpAppsIndex() {
  const [view, setView] = useState(() => parseIndexHash(window.location.hash));
  useEffect(() => {
    const route = () => setView(parseIndexHash(window.location.hash));
    window.addEventListener("hashchange", route);
    return () => window.removeEventListener("hashchange", route);
  }, []);
  const [copied, setCopied] = useState<"" | "Link copied" | "Couldn’t copy">("");
  if (!view) return null;
  const flow = FLOWS.find(item => item.id === view.flow);
  const set: SetView = patch => {
    const next = { ...view, ...patch };
    setView(next);
    history.replaceState(history.state, "", indexHash(next));
  };
  const copy = () => void navigator.clipboard.writeText(window.location.href).then(() => setCopied("Link copied"), () => setCopied("Couldn’t copy"));
  return <div className="app-shell"><PageShell screenKey="mcp-apps-index"><PageContent width="full" spacing="responsive">
    <PageHeader title="Flows and components" actions={<>
      <Button variant="ghost" onClick={copy} onBlur={() => setCopied("")}><Link2 />{copied || "Copy link"}</Button>
      <Button variant="ghost" onClick={() => { window.location.hash = ""; }}>Back to workspace</Button>
    </>} />
    <PageTabs variant="tabs" ariaLabel="Index" value={view.tab} onChange={tab => set({ tab })}
      items={[{ value: "flows", label: "Flows" }, { value: "components", label: "Components" }]}>
      {view.tab === "flows" ? flow ? <StepThrough view={{ ...view, step: view.step <= flow.steps.length ? view.step : 1 }} set={set} />
        : <FlowsCanvas set={set} /> : <>
        <PageTabs ariaLabel="Components" value={view.sub} onChange={sub => set({ sub })} items={[{ value: "web", label: "Web" }, { value: "mcp", label: "MCP" }]} />
        {view.sub === "web" ? <WebCanvas /> : <McpCanvas />}
      </>}
    </PageTabs>
  </PageContent></PageShell></div>;
}
