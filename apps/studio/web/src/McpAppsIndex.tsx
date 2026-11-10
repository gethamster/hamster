import { useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { ArrowLeft, ArrowUp, Ban, Check, ChevronLeft, ChevronRight, CircleCheck, CircleDashed, Clock, Code, Mic, Plus } from "lucide-react";
import { ClaudeGlyph, GrokGlyph, OpenAIGlyph } from "@/components/brand-glyphs";
import { Button } from "@/components/ui/button";
import { MessageBubble } from "@/components/MessageBubble";
import { PillPicker } from "@/components/PillPicker";
import { SearchInput } from "@/components/SearchInput";
import { StatusPill } from "@/components/StatusPill";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { McpAppCard } from "./McpAppCard";
import { WEB_SCREENS, WebCanvas } from "./McpAppsIndexWeb";
import {
  SURFACES, VOCABULARY,
  indexHash, parseIndexHash, type Bot, type Bots, type ChatTurn, type Flow, type FlowStep, type IndexState, type IndexView, type Platform, type Run, type StepScreen, type Surface,
} from "./mcp-apps-index.mjs";
import { JourneyArtboard, JourneyStep, JourneyFrame } from "./JourneyArtboard";
import { ArtboardCanvas } from "./ArtboardCanvas";
import { EVALS, EvalArtboard, EvalStatus } from "./EvalArtboard";
import { JourneyBrand } from "./JourneyBrand";
import { JourneyNotification } from "./JourneyNotification";
import "./components/nav-row.css";
import "./mcp-apps-index.css";
import "./journey-brand.css";
import "./component-theme.css";

/** Every flow file in src/flows, in file-name order; adding a file adds a flow. */
const FLOWS = Object.entries(import.meta.glob<Flow>(["./flows/*.json", "!./flows/bots.json"], { eager: true, import: "default" }))
  .sort(([a], [b]) => a.localeCompare(b, undefined, { numeric: true })).map(([, flow]) => flow);
const BOTS = import.meta.glob<Bots>("./flows/bots.json", { eager: true, import: "default" })["./flows/bots.json"];
/** A fullscreen card's frame height, the same for every state so the row lines up. */
const FULL_HEIGHT = 640;
/** A card's width: the inline default the hosts give it. */
const CARD_WIDTH = 360;
// Claude Duet shows no mark of its own (only its "Claude Duet" wordmark), so it carries Claude's.
const BOT_GLYPHS = { "Grok Bot": GrokGlyph, Claude: ClaudeGlyph, "Claude Duet": ClaudeGlyph, ChatGPT: OpenAIGlyph };
/** Where a bot is used, in bots.json's order: the switch offers each after "As cast". */
const PLATFORMS = BOTS.platforms;
type SetView = (patch: Partial<IndexView>) => void;

/** The page's own appearance (Studio's `.dark` on <html>), handed to the cards as a host hands them its theme. */
function onPageTheme(change: () => void) {
  const observer = new MutationObserver(change);
  observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] });
  return () => observer.disconnect();
}
const pageTheme = () => document.documentElement.classList.contains("dark") ? "dark" : "light";

/** A fresh frame per theme, as a host would open the card; `set` puts a step's own copy over its fixture. */
function Card({ surface, state, set, branded = false }: { surface: Surface; state: IndexState; set?: Record<string, unknown>; branded?: boolean }) {
  const mode = state.mode ?? "inline";
  const theme = useSyncExternalStore(onPageTheme, pageTheme);
  return <McpAppCard key={`${surface.id}:${state.id}:${mode}:${theme}`} surface={surface} state={state} mode={mode} theme={theme}
    width={branded ? "100%" : mode === "fullscreen" ? 960 : CARD_WIDTH} fullHeight={FULL_HEIGHT} set={set} branded={branded} />;
}

/** The bot's mark, named for screen readers. */
function BotMark({ bot }: { bot: FlowStep["bot"] }) {
  if (!bot) return null;
  const Glyph = BOT_GLYPHS[bot];
  return <span className="mcp-index-bot-mark" role="img" aria-label={bot} title={bot}><Glyph size={16} /></span>;
}

/** `**…**` as bold, `` `…` `` as code and `[…](…)` as a link's words, as the bot wrote them. */
const inline = (text: string) => text.split(/(\*\*.+?\*\*|`[^`]+`|\[[^\]]+\]\([^)]*\))/).map((part, index) =>
  part.startsWith("**") && part.endsWith("**") && part.length > 4 ? <strong key={index}>{part.slice(2, -2)}</strong>
  : /^`[^`]+`$/.test(part) ? <code key={index}>{part.slice(1, -1)}</code>
  : /^\[[^\]]+\]\([^)]*\)$/.test(part) ? <u key={index}>{part.slice(1, part.indexOf("]"))}</u>
  : part);

/** A chat turn's text as written: its line breaks kept, lines starting "1. ", "2. "… as a numbered list and "- " as a
 * bulleted one, bold, code and links inline, and the host's own choice buttons under it, labelled as the host labels them. */
function ChatText({ turn }: { turn: ChatTurn }) {
  const blocks: { list: "" | "ol" | "ul"; lines: string[] }[] = [];
  for (const line of turn.text.split("\n")) {
    const numbered = /^\d+\.\s+(.*)$/.exec(line), bulleted = /^-\s+(.*)$/.exec(line);
    const list = numbered ? "ol" : bulleted ? "ul" : "", text = (numbered ?? bulleted)?.[1] ?? line;
    const last = blocks.at(-1);
    if (last && last.list === list) last.lines.push(text);
    else blocks.push({ list, lines: [text] });
  }
  return <>
    {blocks.map((block, index) => block.list === "ol"
      ? <ol key={index} className="mcp-index-chat-list">{block.lines.map((line, at) => <li key={at}>{inline(line)}</li>)}</ol>
      : block.list === "ul"
      ? <ul key={index} className="mcp-index-chat-list" data-bullets>{block.lines.map((line, at) => <li key={at}>{inline(line)}</li>)}</ul>
      : <span key={index}>{inline(block.lines.join("\n"))}</span>)}
    {turn.options && <span className="mcp-index-chat-options">{turn.options.map(option => <span key={option} className="mcp-index-wireframe-button">{option}</span>)}</span>}
  </>;
}

/** One screen as the person sees it: the real MCP card, a real Studio web screen, a text-only bot's chat, a grey
 * wireframe of a page with its fields and buttons, or a missing screen saying what must be true there. */
function ScreenBody({ step, screen, bot = step.bot }: { step: FlowStep; screen: StepScreen; bot?: Bot }) {
  if ("notification" in screen) return <JourneyNotification notification={screen.notification} />;
  if ("conversation" in screen) return <JourneyScreens screens={screen.conversation.screens} step={{ ...step, who: screen.conversation.who }} bot={screen.conversation.bot} />;
  if ("web" in screen) return <div className="mcp-index-web-screen" data-web={screen.web}>{WEB_SCREENS[screen.web](screen.data)}</div>;
  if ("chat" in screen) return <div className="mcp-index-chat">{screen.chat.map((turn, index) =>
    <MessageBubble key={index} author={turn.from === "person" ? step.who : bot ?? "Bot"} outgoing={turn.from === "person"} assistant={turn.from === "bot"}
      showAuthor={false}><ChatText turn={turn} /></MessageBubble>)}</div>;
  if ("missing" in screen) return <p className="mcp-index-missing" title="Not seen in a live run: what must be true here">{screen.missing}</p>;
  if ("wireframe" in screen) {
    const { title, pill, elements, actions } = screen.wireframe;
    return <div className="mcp-index-page"><div className="mcp-index-wireframe">
      {title && <div className="mcp-index-wireframe-heading"><strong>{title}</strong>{pill && <StatusPill>{pill}</StatusPill>}</div>}
      {elements.map((element, index) => <p key={index}>{element}</p>)}
      <div className="mcp-index-wireframe-actions">{actions.map((action, index) => <span key={index} className="mcp-index-wireframe-button">{action}</span>)}</div>
    </div></div>;
  }
  const [id, stateId] = screen.card.split("/");
  const surface = SURFACES.find(item => item.id === id)!;
  return <Card surface={surface} state={surface.states.find(item => item.id === stateId)!} set={screen.data} />;
}

/** Whether a screen is in the person's bot (chat, cards, what's missing) rather than a page in the browser. */
const inBot = (screen: StepScreen) => !("web" in screen) && !("wireframe" in screen);

/** A step's screens grouped by where the person sees them: everything in the bot is one conversation in one frame; a
 * page in the browser is a frame of its own. */
function frames(screens: StepScreen[]) {
  return screens.reduce<StepScreen[][]>((all, screen) => {
    const last = all.at(-1);
    if (last && !("conversation" in screen) && !("conversation" in last[0]) && inBot(screen) && inBot(last[0])) last.push(screen);
    else all.push([screen]);
    return all;
  }, []);
}

/** What a step shows on a platform: as cast, its own screens; on a platform, a step where a bot acts shows that
 * platform's run, or says it hasn't been run there or that its run answered something else, and a step in a browser
 * or Studio stays as it is. Illustrated eval steps reuse their conversation in the selected client frame. */
function shown(step: FlowStep, platform?: Platform): { screens: StepScreen[]; bot?: Bot } {
  if (!platform || !step.bot || step.evals?.length || step.run?.on === platform.id) return { screens: step.screens, bot: platform && step.bot ? platform.bot : step.bot };
  const capture = step.captures?.[platform.id];
  const screens = !capture ? [{ missing: `This step hasn't been run on ${platform.label}.` }]
    : capture.notComparable ? [{ missing: `Run on ${platform.label}, but not comparable: ${capture.notComparable}.` }]
    : capture.screens;
  return { screens, bot: platform.bot };
}

/** Where a step's screen comes from, as shown: a live run (on which platform, with which model, by whom, and what
 * set it apart), a live run that stopped short and what stopped it, or the code, not run yet. */
function origin(step: FlowStep, platform?: Platform): { kind: "live" | "blocked" | "code"; text: string } {
  const run: (Run & { notComparable?: string }) | undefined = platform && step.bot && step.run?.on !== platform.id ? step.captures?.[platform.id] : step.run;
  if (!run && step.evals?.length) return { kind: "code", text: "Illustrated conversation · linked live system evidence, not a host capture" };
  if (!run) return { kind: "code", text: platform && step.bot ? `Not run on ${platform.label}` : "From the code, not run yet" };
  const on = PLATFORMS.find(item => item.id === (platform && step.bot ? platform.id : run.on));
  const where = [on && `on ${on.label}`, run.model].filter(Boolean).join(" · ");
  const note = run.note ? ` · ${run.note}` : "";
  if (run.notComparable) return { kind: "blocked", text: `Run live ${where ? `${where} ` : ""}· ${run.ranBy} · not comparable: ${run.notComparable}` };
  return run.blocked
    ? { kind: "blocked", text: `Run live ${where ? `${where} ` : ""}· ${run.ranBy} · blocked: ${run.blocked}${note}` }
    : { kind: "live", text: `Seen live ${where ? `${where} ` : ""}· ${run.ranBy}${note}` };
}
const ORIGIN_MARKS = { live: Check, blocked: Ban, code: Code };

/** A step's origin as a small mark, named by its line. */
function OriginMark({ step, platform }: { step: FlowStep; platform?: Platform }) {
  const { kind, text } = origin(step, platform);
  const Mark = ORIGIN_MARKS[kind];
  return <span className="mcp-index-origin-mark" data-kind={kind} role="img" aria-label={text} title={text}><Mark size={12} /></span>;
}

function JourneyStatus({ flow, platform }: { flow: Flow; platform?: Platform }) {
  const states = flow.steps.map(step => origin(step, platform).kind);
  const observed = states.filter(state => state === "live").length;
  const blocked = states.includes("blocked");
  const Icon = blocked ? Ban : observed === states.length ? CircleCheck : observed ? CircleDashed : Clock;
  const label = `${observed} of ${states.length} steps observed live${blocked ? ". A step is blocked" : ""}`;
  return <span className="artboard-status" role="img" aria-label={label} title={label}><Icon size={14} aria-hidden /></span>;
}

/** Flips every flow between its cast and each platform's live runs. */
function PlatformSwitch({ value, set }: { value: string; set: SetView }) {
  return <PillPicker ariaLabel="Client" value={value} onChange={platform => set({ platform })}
    options={[{ value: "", label: "As cast" }, ...PLATFORMS.map(platform => {
      const Glyph = BOT_GLYPHS[platform.bot];
      return { value: platform.id, label: platform.label, icon: <Glyph size={14} aria-hidden /> };
    })]} />;
}

/** One place in the journey, with the captured conversation inside its agent frame. */
function JourneyScreens({ screens, step, bot, clientOverride }: { screens: StepScreen[]; step: FlowStep; bot?: Bot; clientOverride?: Bot }) {
  return <div className="mcp-index-screens" data-perspectives={screens.filter(screen => "conversation" in screen).length > 1 || undefined}>{frames(screens).map((group, index) => {
    const conversation = "conversation" in group[0] ? group[0].conversation : undefined;
    const contents = conversation?.screens ?? group;
    const client = clientOverride ?? conversation?.bot ?? bot;
    const who = conversation?.who ?? step.who;
    const agent = Boolean(client) && inBot(group[0]);
    const label = agent ? client ?? "Assistant" : "web" in group[0] ? "Studio" : "wireframe" in group[0] ? group[0].wireframe.page : "Browser";
    return <JourneyFrame key={`${step.title}:${who}:${index}`} agent={agent ? client : undefined}
      heading={<>{agent && <BotMark bot={client} />}{label}</>}
      trailing={agent ? <strong className="journey-frame-person">{who}</strong> : <span className="journey-browser-dots" aria-hidden><i /><i /><i /></span>}
      footer={agent && <div className="journey-frame-composer" aria-hidden><Plus size={18} /><span>Message {client}</span><Mic size={16} /><span className="journey-send"><ArrowUp size={16} /></span></div>}>
      {contents.map((screen, at) => <ScreenBody key={at} step={{ ...step, who }} screen={screen} bot={client} />)}
    </JourneyFrame>;
  })}</div>;
}

function Statement({ flow, headingId }: { flow: Flow; headingId: string }) {
  return <header className="journey-artboard-heading"><h2 id={headingId}>{flow.title}</h2><p>{flow.story}</p></header>;
}

/** Evidence stays in the owning ledger; journey JSON only names its contracts. */
function StepEvidence({ step }: { step: FlowStep }) {
  if (!step.evals?.length) return null;
  return <section className="journey-scenario-note" aria-label="Linked evaluations">
    <p>Illustrated conversation. Evidence covers the live system behavior, not this host rendering.</p>
    {step.evals.map(id => {
      const scenario = EVALS.find(item => item.id === id)!;
      return <details key={id}><summary><EvalStatus status={scenario.status} /> {id}: {scenario.title}</summary>
        <p>{scenario.note}</p>
        <a href={`#dev/components?view=evals&eval=${id}`}>Open contract and evidence</a>
      </details>;
    })}
  </section>;
}

/** Every journey opens in the shared artboard canvas. */
function FlowsCanvas({ platform, artboard, set }: { platform?: Platform; artboard?: string; set: SetView }) {
  const activeArtboard = FLOWS.find(flow => flow.id === artboard)?.id ?? FLOWS[0].id;
  return <ArtboardCanvas artboardId={activeArtboard} toolbar={<PlatformSwitch value={platform?.id ?? ""} set={set} />}>
    {FLOWS.filter(flow => flow.id === activeArtboard).map(flow => <JourneyArtboard key={flow.id} id={flow.id} title={flow.title} story={flow.story} overall={flow.done} status={<JourneyStatus flow={flow} platform={platform} />}>
      <ol className="mcp-index-lane" aria-label={`${flow.title} steps`}>
      {flow.steps.map((step, index) => {
        const { screens, bot } = shown(step, platform);
        return <JourneyStep key={step.title} index={index} title={step.title} scenario={step} mark={<OriginMark step={step} platform={platform} />}
          onOpen={{ label: `${flow.title}, step ${index + 1}: ${step.title}`, run: () => set({ flow: flow.id, step: index + 1 }) }}>
          <div className="journey-step-preview" inert={step.evals?.length ? undefined : true}><JourneyScreens screens={screens} step={step} bot={bot} clientOverride={platform?.bot} /></div>
          <StepEvidence step={step} />
        </JourneyStep>;
      })}
      </ol>
    </JourneyArtboard>)}
  </ArtboardCanvas>;
}

/** One flow, one step at a time, with the flow's statement and the step arrows pinned above: each step's screens at
 * their real size beside its title and scenario. The arrows or the arrow keys move between steps. */
function StepThrough({ view, platform, set }: { view: IndexView; platform?: Platform; set: SetView }) {
  const flow = FLOWS.find(item => item.id === view.flow)!;
  const step = flow.steps[view.step - 1];
  const { screens, bot } = shown(step, platform);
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
  // A real screen may focus its first field as it opens in Studio; on the page, arriving at a step leaves the arrow keys
  // with the step-through until the person clicks into the screen.
  useEffect(() => {
    const focused = document.activeElement;
    if (focused instanceof HTMLElement && focused.closest(".mcp-index-web-screen")) focused.blur();
  }, [view.flow, view.step, view.platform]);
  return <section className="mcp-index-flow" aria-labelledby="mcp-index-flow-title">
    <Button variant="ghost" size="sm" onClick={() => set({ flow: "", step: 1 })}><ChevronLeft />Back to canvas</Button>
    <div className="mcp-index-pinned">
      <Statement flow={flow} headingId="mcp-index-flow-title" />
      <div className="mcp-index-stepper">
        <Button variant="ghost" size="icon-sm" aria-label="Previous step" disabled={view.step === 1} onClick={() => go(view.step - 1)}><ChevronLeft /></Button>
        <span>{view.step} of {flow.steps.length}</span>
        <Button variant="ghost" size="icon-sm" aria-label="Next step" disabled={view.step === flow.steps.length} onClick={() => go(view.step + 1)}><ChevronRight /></Button>
      </div>
    </div>
    <article className="mcp-index-step" aria-label={step.title}>
      <JourneyScreens screens={screens} step={step} bot={bot} clientOverride={platform?.bot} />
      <div className="mcp-index-step-text">
        <h3><OriginMark step={step} platform={platform} />{step.title}</h3>
        <p>{step.then}</p>
        <details className="journey-step-details"><summary>Scenario details</summary><dl>
          <dt>Given</dt><dd>{step.given}</dd><dt>When</dt><dd>{step.when}</dd><dt>Then</dt><dd>{step.then}</dd>
          <dt>Falsifier</dt><dd>{step.falsifier}</dd>
        </dl><p>{origin(step, platform).text}</p></details>
        <StepEvidence step={step} />
        {step.friction && <p className="mcp-index-friction"><span title="A real gap in the journey today, and its fix">Friction</span> {step.friction}</p>}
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

/** The cards' words as the pills and buttons that say them, each with what it means. */
function Vocabulary() {
  return <dl className="mcp-index-vocabulary">{VOCABULARY.map(item => <div key={item.meaning}>
    <dt>{item.pills?.map(word => <StatusPill key={word}>{word}</StatusPill>)}
      {item.buttons?.map((word, index) => <Button key={word} size="sm" variant={index === 0 && !item.outline ? "default" : "outline"} disabled={item.busy}>{word}</Button>)}</dt>
    <dd>{item.meaning}</dd>
  </div>)}</dl>;
}

/** Components → MCP: what each bot can do, the cards' words, then every card surface in each state it can be in, with
 * a name each. */
function McpCanvas() {
  return <div className="mcp-index-sections-wide">
    <section className="component-section" aria-label="Clients"><h2>Clients</h2><div className="component-table"><BotsTable /></div></section>
    <section className="component-section" aria-label="Vocabulary"><h2>Vocabulary</h2><Vocabulary /></section>
    {SURFACES.map(surface => <section className="component-section" aria-label={surface.name} key={surface.id}>
      <h2>{surface.name}</h2>
      <div className="mcp-index-states">{surface.states.map(state => <figure className="component-specimen" data-wide={state.mode === "fullscreen" || undefined} key={state.id}>
        <figcaption>{surface.name} · {state.label}</figcaption>
        <div className="component-stage"><Card surface={surface} state={state} branded /></div>
      </figure>)}</div>
    </section>)}
  </div>;
}

function ArtboardIndex({ label, items, selected, onSelect, empty }: {
  label: string;
  items: { id: string; title: string; status?: ReactNode }[];
  selected: string;
  onSelect: (id: string) => void;
  empty: string;
}) {
  return <nav className="journey-artboard-index" aria-label={label}>
    {items.map(item => <Button key={item.id} variant="ghost" className="nav-row" aria-current={selected === item.id ? "page" : undefined} title={item.id} onClick={() => onSelect(item.id)}>
      <span className="journey-index-title">{item.title}</span>{item.status}
    </Button>)}
    {!items.length && <p className="journey-index-empty" role="status">{empty}</p>}
  </nav>;
}

/** Studio's linked journeys, evaluations and component gallery at `#dev/components`. */
export function McpAppsIndex() {
  const [view, setView] = useState(() => parseIndexHash(window.location.hash));
  const [search, setSearch] = useState("");
  const [evalSearch, setEvalSearch] = useState("");
  const content = useRef<HTMLElement>(null);
  useEffect(() => {
    const route = () => setView(parseIndexHash(window.location.hash));
    window.addEventListener("hashchange", route);
    return () => window.removeEventListener("hashchange", route);
  }, []);
  useLayoutEffect(() => { content.current?.scrollTo(0, 0); }, [view?.tab, view?.sub, view?.flow, view?.step, view?.eval]);
  if (!view) return null;
  const flow = FLOWS.find(item => item.id === view.flow);
  const platform = PLATFORMS.find(item => item.id === view.platform);
  const activeArtboard = flow?.id ?? view.artboard ?? FLOWS[0].id;
  const scenario = EVALS.find(item => item.id === view.eval) ?? EVALS[0];
  const matchingEvals = EVALS.filter(item => `${item.id} ${item.title}`.toLocaleLowerCase().includes(evalSearch.trim().toLocaleLowerCase()));
  const matchingFlows = FLOWS.filter(item => item.title.toLocaleLowerCase().includes(search.trim().toLocaleLowerCase()));
  const set: SetView = patch => {
    const next = { ...view, ...patch };
    setView(next);
    history.replaceState(history.state, "", indexHash(next));
  };
  return <div className="app-shell mcp-index-workspace">
    <aside className="journey-sidebar">
      <header className="journey-sidebar-header"><h1>User journeys</h1></header>
      <nav className="journey-sections" aria-label="Sections">
        {([{ value: "flows", label: "Journeys" }, { value: "evals", label: "Evals" }, { value: "components", label: "Components" }, { value: "brand", label: "Brand" }] as const).map(item =>
          <Button key={item.value} variant="ghost" className="nav-row" aria-current={view.tab === item.value ? "page" : undefined} onClick={() => set({ tab: item.value })}>{item.label}</Button>)}
      </nav>
      {view.tab === "flows" && <>
        <div className="journey-index-search"><SearchInput value={search} onChange={setSearch} label="Search artboards" placeholder="Search artboards" /></div>
        <ArtboardIndex label="Artboards" items={matchingFlows.map(item => ({ id: item.id, title: item.title, status: <JourneyStatus flow={item} platform={platform} /> }))} selected={activeArtboard} onSelect={id => set({ artboard: id, flow: "", step: 1 })} empty="No matching artboards" />
      </>}
      {view.tab === "evals" && <>
        <div className="journey-index-search"><SearchInput value={evalSearch} onChange={setEvalSearch} label="Search evals" placeholder="Search artboards" /></div>
        <ArtboardIndex label="Evals" items={matchingEvals.map(item => ({ id: item.id, title: item.title, status: <EvalStatus status={item.status} compact /> }))} selected={scenario.id} onSelect={id => set({ eval: id })} empty="No matching evals" />
      </>}
      {view.tab === "components" && <nav className="journey-component-sections" aria-label="Component views">
        <Button variant="ghost" className="nav-row" aria-current={view.sub === "web" ? "page" : undefined} onClick={() => set({ sub: "web" })}>Web</Button>
        <Button variant="ghost" className="nav-row" aria-current={view.sub === "mcp" ? "page" : undefined} onClick={() => set({ sub: "mcp" })}>MCP</Button>
      </nav>}
      <footer className="journey-sidebar-footer"><Button variant="ghost" className="nav-row" onClick={() => { window.location.hash = ""; }}><ArrowLeft />Back to workspace</Button></footer>
    </aside>
    <main ref={content} className="journey-main">
      {view.tab === "flows" ? flow ? <>
        <div className="journey-detail-controls"><PlatformSwitch value={platform?.id ?? ""} set={set} /></div>
        <StepThrough view={{ ...view, step: view.step <= flow.steps.length ? view.step : 1 }} platform={platform} set={set} />
      </> : <FlowsCanvas platform={platform} artboard={view.artboard} set={set} />
        : view.tab === "evals" ? <ArtboardCanvas artboardId={scenario.id} label="Eval canvas" toolbar={<PlatformSwitch value={platform?.id ?? ""} set={set} />}><EvalArtboard key={scenario.id} scenario={scenario} demonstrations={FLOWS.flatMap(flow => flow.steps.flatMap((step, index) => step.evals?.includes(scenario.id)
          ? [{ title: `${flow.title}: ${step.title}`, href: indexHash({ ...view, tab: "flows", flow: flow.id, step: index + 1 }) }] : []))}>
          <ol className="mcp-index-lane" aria-label={`${scenario.id} interactions`}>
            {FLOWS.flatMap(flow => flow.steps.filter(step => step.evals?.includes(scenario.id)).map((step, index) => {
              const { screens, bot } = shown(step, platform);
              return <JourneyStep key={`${flow.id}:${step.title}`} index={index} title={step.title} scenario={step} mark={<OriginMark step={step} platform={platform} />}
                onOpen={{ label: `${scenario.id}: ${step.title}`, run: () => set({ tab: "flows", flow: flow.id, step: flow.steps.indexOf(step) + 1 }) }}>
                <div className="journey-step-preview" inert={step.evals?.length ? undefined : true}><JourneyScreens screens={screens} step={step} bot={bot} clientOverride={platform?.bot} /></div>
              </JourneyStep>;
            }))}
          </ol>
        </EvalArtboard></ArtboardCanvas>
        : view.tab === "brand" ? <JourneyBrand /> : <div className="mcp-index-components">{view.sub === "web" ? <WebCanvas /> : <McpCanvas />}</div>}
    </main>
  </div>;
}
