import { useEffect, useState, useSyncExternalStore } from "react";
import { Ban, ChevronLeft, ChevronRight, Code, Copy, Eye } from "lucide-react";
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
  DONE_SCENARIO, SURFACES, VOCABULARY, gherkin,
  indexHash, parseIndexHash, type Bot, type Bots, type ChatTurn, type Flow, type FlowStep, type IndexState, type IndexView, type Platform, type Run, type StepScreen, type Surface,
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
  if ("web" in screen) return <div className="mcp-index-web-screen" data-web={screen.web}>{WEB_SCREENS[screen.web](screen.data)}</div>;
  if ("chat" in screen) return <div className="mcp-index-chat">{screen.chat.map((turn, index) =>
    <MessageBubble key={index} author={turn.from === "person" ? step.who : bot ?? "Bot"} outgoing={turn.from === "person"} assistant={turn.from === "bot"}
      showAuthor={screen.chat[index - 1]?.from !== turn.from}><ChatText turn={turn} /></MessageBubble>)}</div>;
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
    if (last && inBot(screen) && inBot(last[0])) last.push(screen);
    else all.push([screen]);
    return all;
  }, []);
}

/** What a step shows on a platform: as cast, its own screens; on a platform, a step where a bot acts shows that
 * platform's run, or says it hasn't been run there, and a step in a browser or Studio stays as it is. */
function shown(step: FlowStep, platform?: Platform): { screens: StepScreen[]; bot?: Bot } {
  if (!platform || !step.bot || step.run?.on === platform.id) return { screens: step.screens, bot: platform && step.bot ? platform.bot : step.bot };
  const capture = step.captures?.[platform.id];
  return { screens: capture?.screens ?? [{ missing: `This step hasn't been run on ${platform.label}.` }], bot: platform.bot };
}

/** Where a step's screen comes from, as shown: a live run (on which platform, with which model, by whom), a live run
 * that stopped short and what stopped it, or the code, not run yet. */
function origin(step: FlowStep, platform?: Platform): { kind: "live" | "blocked" | "code"; text: string } {
  const run: Run | undefined = platform && step.bot && step.run?.on !== platform.id ? step.captures?.[platform.id] : step.run;
  if (!run) return { kind: "code", text: platform && step.bot ? `Not run on ${platform.label}` : "From the code, not run yet" };
  const on = PLATFORMS.find(item => item.id === (platform && step.bot ? platform.id : run.on));
  const where = [on && `on ${on.label}`, run.model].filter(Boolean).join(" · ");
  return run.blocked
    ? { kind: "blocked", text: `Run live ${where ? `${where} ` : ""}· ${run.ranBy} · blocked: ${run.blocked}` }
    : { kind: "live", text: `Seen live ${where ? `${where} ` : ""}· ${run.ranBy}` };
}
const ORIGIN_MARKS = { live: Eye, blocked: Ban, code: Code };

/** A step's origin as a small mark, named by its line. */
function OriginMark({ step, platform }: { step: FlowStep; platform?: Platform }) {
  const { kind, text } = origin(step, platform);
  const Mark = ORIGIN_MARKS[kind];
  return <span className="mcp-index-origin-mark" data-kind={kind} role="img" aria-label={text} title={text}><Mark size={12} /></span>;
}

/** A flow at a glance: its step count, how many were seen live, and the first step a live run stopped at and why. */
function flowStatus(flow: Flow) {
  const live = flow.steps.filter(step => step.run && !step.run.blocked).length;
  const blocked = flow.steps.findIndex(step => step.run?.blocked);
  return [`${flow.steps.length} steps`, `${live} seen live`, blocked >= 0 && `blocked at step ${blocked + 1}: ${flow.steps[blocked].run!.blocked}`].filter(Boolean).join(" · ");
}

/** Who is in a flow and where each acts, in order of appearance. */
function cast(flow: Flow) {
  const places = new Map<string, Set<string>>();
  for (const step of flow.steps) places.set(step.who, (places.get(step.who) ?? new Set()).add(step.bot ?? "a browser"));
  return [...places].map(([who, where]) => `${who} in ${[...where].join(" and ")}`).join(" · ");
}

/** A quiet label on a flow whose people use different bots, naming them in step order. */
function Shared({ flow }: { flow: Flow }) {
  const bots = [...new Set(flow.steps.flatMap(step => step.bot ? [step.bot] : []))];
  if (bots.length < 2) return null;
  return <span className="mcp-index-shared">Shared across {bots.slice(0, -1).join(", ")} and {bots.at(-1)}</span>;
}

/** Flips every flow between its cast and each platform's live runs. */
function PlatformSwitch({ value, set }: { value: string; set: SetView }) {
  return <PageTabs ariaLabel="Platform" value={value} onChange={platform => set({ platform })}
    items={[{ value: "", label: "As cast" }, ...PLATFORMS.map(platform => {
      const Glyph = BOT_GLYPHS[platform.bot];
      return { value: platform.id, label: <><Glyph size={14} aria-hidden />{platform.label}</> };
    })]} />;
}

/** Where a frame is: Studio, or the page a wireframe names and whose drawing it is. A bot's frame has its mark in the
 * gutter instead. */
function PageLabel({ screen }: { screen: StepScreen }) {
  if ("web" in screen) return <figcaption>Studio</figcaption>;
  if ("wireframe" in screen) {
    const { page, by, source } = screen.wireframe;
    return <figcaption>{page} · {source ? `${by}, drawn from ${source}` : `${by}'s page, drawn`}</figcaption>;
  }
  return null;
}

/** A Gherkin scenario: its name, Given / When / Then in the keyword column and the falsifier as a `# Falsifier:`
 * comment, nothing else. A flow's own scenario opens with its Feature, the flow's heading, and the story; a step's
 * name is its heading. */
function Scenario({ name, scenario, feature, heading = false, compact = false }: {
  name: string; scenario: Flow["done"]; feature?: { flow: Flow; headingId: string }; heading?: boolean; compact?: boolean;
}) {
  return <dl className="mcp-index-scenario" data-compact={compact || undefined}>
    {feature && <><dt>Feature:</dt>
      <dd className="mcp-index-flow-heading"><h2 id={feature.headingId}>{feature.flow.title}</h2><CopyGherkin flow={feature.flow} /><Shared flow={feature.flow} /></dd>
      <dd className="mcp-index-description">{feature.flow.story}</dd>
      <dd className="mcp-index-description mcp-index-meta">{flowStatus(feature.flow)}</dd>
      <dd className="mcp-index-description mcp-index-meta">{cast(feature.flow)}</dd></>}
    <dt>Scenario:</dt><dd>{heading ? <h3>{name}</h3> : name}</dd>
    <dt>Given</dt><dd>{scenario.given}</dd>
    <dt>When</dt><dd>{scenario.when}</dd>
    <dt>Then</dt><dd>{scenario.then}</dd>
    <dd className="mcp-index-comment" title="What would prove this false"># Falsifier: {scenario.falsifier}</dd>
  </dl>;
}

/** Copies a flow as a Gherkin `.feature`, the text an agent is handed to make pass. */
function CopyGherkin({ flow }: { flow: Flow }) {
  const [copied, setCopied] = useState<"" | "Copied" | "Couldn’t copy">("");
  const copy = () => void navigator.clipboard.writeText(gherkin(flow)).then(() => setCopied("Copied"), () => setCopied("Couldn’t copy"));
  return <Button variant="ghost" size="sm" onClick={copy} onBlur={() => setCopied("")}><Copy />{copied || "Copy as Gherkin"}</Button>;
}

/** A flow's statement, the truth the whole journey must make true: its Feature, headed by the flow's title, with its
 * own scenario. On a step, only the title, story and outcome stay, as context for the step's own scenario. */
function Statement({ flow, headingId, brief = false }: { flow: Flow; headingId: string; brief?: boolean }) {
  if (!brief) return <Scenario name={DONE_SCENARIO} scenario={flow.done} feature={{ flow, headingId }} compact />;
  return <div className="mcp-index-statement">
    <div className="mcp-index-flow-heading"><h2 id={headingId}>{flow.title}</h2><CopyGherkin flow={flow} /><Shared flow={flow} /></div>
    <p className="mcp-index-story">{flow.story}</p>
    <p className="mcp-index-done">{flowStatus(flow)} · {cast(flow)}</p>
    <p className="mcp-index-done">The whole journey ends when: {flow.done.then}</p>
  </div>;
}

/** Every flow on one canvas, as cast or as run on one platform: its statement, then a lane of its steps' screens,
 * small, left to right, scrolling inside the lane, each captioned with the bot it happens in. A step opens the
 * step-through. */
function FlowsCanvas({ platform, set }: { platform?: Platform; set: SetView }) {
  return <div className="mcp-index-canvas">
    <PlatformSwitch value={platform?.id ?? ""} set={set} />
    {FLOWS.map(flow => <section key={flow.id} aria-labelledby={`flow-${flow.id}`}>
      <Statement flow={flow} headingId={`flow-${flow.id}`} />
      <ol className="mcp-index-lane" aria-label={`${flow.title} steps`}>{flow.steps.map((step, index) => {
        const { screens, bot } = shown(step, platform);
        return <li key={step.title}>
          <div className="mcp-index-tile"><div className="mcp-index-thumb" inert>{screens.map((screen, at) => <ScreenBody key={at} step={step} screen={screen} bot={bot} />)}</div></div>
          <button type="button" className="mcp-index-thumb-open" aria-label={`${flow.title}, step ${index + 1}: ${step.title}`} onClick={() => set({ flow: flow.id, step: index + 1 })} />
          <p className="mcp-index-caption"><span className="mcp-index-step-number">{index + 1}</span><OriginMark step={step} platform={platform} /><BotMark bot={bot} />{step.title}</p>
          {index < flow.steps.length - 1 && <ChevronRight className="mcp-index-arrow" size={14} aria-hidden />}
        </li>;
      })}</ol>
    </section>)}
  </div>;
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
    <Button variant="ghost" size="sm" onClick={() => set({ flow: "", step: 1 })}><ChevronLeft />All flows</Button>
    <div className="mcp-index-pinned">
      <Statement flow={flow} headingId="mcp-index-flow-title" brief />
      <div className="mcp-index-stepper">
        <Button variant="ghost" size="icon-sm" aria-label="Previous step" disabled={view.step === 1} onClick={() => go(view.step - 1)}><ChevronLeft /></Button>
        <span>{view.step} of {flow.steps.length}</span>
        <Button variant="ghost" size="icon-sm" aria-label="Next step" disabled={view.step === flow.steps.length} onClick={() => go(view.step + 1)}><ChevronRight /></Button>
      </div>
    </div>
    <PlatformSwitch value={platform?.id ?? ""} set={set} />
    <article className="mcp-index-step" aria-label={step.title}>
      <div className="mcp-index-screens">{frames(screens).map((group, index) => {
        const body = group.map((screen, at) => <ScreenBody key={at} step={step} screen={screen} bot={bot} />);
        return inBot(group[0])
          ? <figure key={index} className="mcp-index-surface" data-mark><BotMark bot={bot} /><div className="mcp-index-surface-body">{body}</div></figure>
          : <figure key={index} className="mcp-index-surface"><PageLabel screen={group[0]} />{body}</figure>;
      })}</div>
      <div className="mcp-index-step-text">
        <Scenario name={step.title} scenario={step} heading />
        <p className="mcp-index-capture">{origin(step, platform).text}</p>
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
    <BotsTable />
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
  if (!view) return null;
  const flow = FLOWS.find(item => item.id === view.flow);
  const platform = PLATFORMS.find(item => item.id === view.platform);
  const set: SetView = patch => {
    const next = { ...view, ...patch };
    setView(next);
    history.replaceState(history.state, "", indexHash(next));
  };
  return <div className="app-shell"><PageShell screenKey="mcp-apps-index"><PageContent width="full" spacing="responsive">
    <PageHeader title="Flows and components" actions={<Button variant="ghost" onClick={() => { window.location.hash = ""; }}>Back to workspace</Button>} />
    <PageTabs variant="tabs" ariaLabel="Index" value={view.tab} onChange={tab => set({ tab })}
      items={[{ value: "flows", label: "Flows" }, { value: "components", label: "Components" }]}>
      {view.tab === "flows" ? flow ? <StepThrough view={{ ...view, step: view.step <= flow.steps.length ? view.step : 1 }} platform={platform} set={set} />
        : <FlowsCanvas platform={platform} set={set} /> : <div className="mcp-index-components">
        <PageTabs ariaLabel="Components" value={view.sub} onChange={sub => set({ sub })} items={[{ value: "web", label: "Web" }, { value: "mcp", label: "MCP" }]} />
        {view.sub === "web" ? <WebCanvas /> : <McpCanvas />}
      </div>}
    </PageTabs>
  </PageContent></PageShell></div>;
}
