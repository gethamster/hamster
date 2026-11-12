import { Fragment, useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { ArrowLeft, ArrowUp, Ban, Check, ChevronLeft, ChevronRight, CircleCheck, CircleDashed, Clock, Code, Mic, Plus, X } from "lucide-react";
import { Dialog } from "@base-ui/react/dialog";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { useMountEffect } from "./hooks/useMountEffect";
import { buildJourneyFlow, type FlowMap, type NormalizedAction } from "./journey-flow.mjs";
import "./components/reorderable-panels.css";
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
  BROWSER, SURFACES, VOCABULARY, fillBot, flowCast, illustrated, indexHash, lane, parseIndexHash, seen, splice,
  type Bot, type Bots, type ChatTurn, type Flow, type FlowStep, type IndexState, type IndexView, type LaneItem, type Platform, type Scenario, type Splice, type StepScreen, type Surface,
} from "./mcp-apps-index.mjs";
import { JourneyArtboard, JourneyStep, JourneyFrame, JourneyScenario } from "./JourneyArtboard";
import { ArtboardCanvas } from "./ArtboardCanvas";
import { EVALS, EvalArtboard, EvalStatus } from "./EvalArtboard";
import { ToolCallsBlock } from "./McpToolCalls";
import { TalkToolCall } from "./McpToolCallItem";
import { buildToolIndex, type ToolCatalog } from "./mcp-surface-index.mjs";
import surface from "./flows/mcp-surface.json";
import { JourneyBrand } from "./JourneyBrand";
import { JourneyNotification } from "./JourneyNotification";
import { JourneyOverview, overview } from "./JourneyOverview";
import { getJourneyPart } from "./MapLanguage.mjs";
import "./components/nav-row.css";
import "./mcp-apps-index.css";
import "./journey-brand.css";
import "./component-theme.css";

/** Numbered journey files, in file-name order; catalogs and overview are separate entries. */
const FLOW_FILES = import.meta.glob<Flow>(["./flows/*.json", "!./flows/bots.json", "!./flows/overview.json", "!./flows/mcp-surface.json"], { eager: true, import: "default" });
const FLOWS = Object.entries(FLOW_FILES)
  .sort(([a], [b]) => a.localeCompare(b, undefined, { numeric: true })).map(([, flow]) => flow);
const FLOW = buildJourneyFlow({
  map: surface.flowMap as FlowMap,
  actions: overview.strips.flatMap(strip => strip.boxes),
  groups: overview.strips.map(strip => ({ id: strip.id, name: getJourneyPart(strip.part).name, actions: strip.boxes.map(box => box.id), side: strip.optional })),
  actors: overview.actors,
  surfaces: overview.surfaces,
  catalog: surface as ToolCatalog,
  flowFiles: FLOW_FILES,
  evals: EVALS,
});
const TOOL_CALLS = buildToolIndex(surface as ToolCatalog, FLOW_FILES, FLOW.byStep);
const OVERVIEW_LINKS = Object.fromEntries((["path", "matrix"] as const).map(mapView => [mapView, Object.fromEntries(FLOW.actions.map(action => [action.id,
  indexHash({ tab: "flows", sub: "web", artboard: "overview", flow: "", step: 1, platform: "", splices: false, mapView, overviewStep: action.id }),
]))]));
const ACTION_PANELS = FLOW.byId;
const BOTS = import.meta.glob<Bots>("./flows/bots.json", { eager: true, import: "default" })["./flows/bots.json"];
/** A fullscreen card's frame height, the same for every state so the row lines up. */
const FULL_HEIGHT = 640;
/** A card's width: the inline default the hosts give it. */
const CARD_WIDTH = 360;
// Claude Duet shows no mark of its own (only its "Claude Duet" wordmark), so it carries Claude's.
const BOT_GLYPHS = { "Grok Bot": GrokGlyph, Claude: ClaudeGlyph, "Claude Duet": ClaudeGlyph, ChatGPT: OpenAIGlyph };
/** Where a bot is used, in bots.json's order: the switch offers each after "Our journey". */
const PLATFORMS = BOTS.platforms;
/** The bot a platform id names. */
const botOf = (id?: string) => PLATFORMS.find(item => item.id === id)?.bot;
type SetView = (patch: Partial<IndexView>) => void;

/** The page's own appearance (Studio's `.dark` on <html>), handed to the cards as a host hands them its theme. */
function onPageTheme(change: () => void) {
  const observer = new MutationObserver(change);
  observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] });
  return () => observer.disconnect();
}
const pageTheme = () => document.documentElement.classList.contains("dark") ? "dark" : "light";

/** A fresh frame per theme, as a host would open the card; `set` puts a step's own copy over its fixture. */
function Card({ surface, state, set, branded = false, fit = false }: { surface: Surface; state: IndexState; set?: Record<string, unknown>; branded?: boolean; fit?: boolean }) {
  const mode = state.mode ?? "inline";
  const theme = useSyncExternalStore(onPageTheme, pageTheme);
  return <McpAppCard key={`${surface.id}:${state.id}:${mode}:${theme}`} surface={surface} state={state} mode={mode} theme={theme}
    width={branded || fit ? "100%" : mode === "fullscreen" ? 960 : CARD_WIDTH} fullHeight={FULL_HEIGHT} set={set} branded={branded} />;
}

/** The bot's mark, named for screen readers. */
function BotMark({ bot }: { bot?: Bot }) {
  if (!bot) return null;
  const Glyph = BOT_GLYPHS[bot];
  return <span className="mcp-index-bot-mark" role="img" aria-label={bot} title={bot}><Glyph size={16} /></span>;
}

/** `**…**` as bold, `` `…` `` as code and `[…](…)` as a link's words, as the bot wrote them; a link's words may hold one
 * level of brackets, as a record title's tag does ("[[Claude] Cutover steps …](…)"). */
const inline = (text: string) => text.split(/(\*\*.+?\*\*|`[^`]+`|\[(?:[^[\]]|\[[^\]]*\])+\]\([^)]*\))/).map((part, index) =>
  part.startsWith("**") && part.endsWith("**") && part.length > 4 ? <strong key={index}>{part.slice(2, -2)}</strong>
  : /^`[^`]+`$/.test(part) ? <code key={index}>{part.slice(1, -1)}</code>
  : /^\[(?:[^[\]]|\[[^\]]*\])+\]\([^)]*\)$/.test(part) ? <u key={index}>{part.slice(1, part.lastIndexOf("]("))}</u>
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
function ScreenBody({ who, screen, bot, gap = false, beforeTurn, beforeTurnIndex, fitCard = false }: { who: string; screen: StepScreen; bot?: Bot; gap?: boolean; beforeTurn?: ReactNode; beforeTurnIndex?: number; fitCard?: boolean }) {
  if ("notification" in screen) return <JourneyNotification notification={screen.notification} />;
  if ("conversation" in screen) return <JourneyScreens screens={screen.conversation.screens} who={screen.conversation.who} bot={screen.conversation.bot} fitCards={fitCard} />;
  if ("web" in screen) return <div className="mcp-index-web-screen" data-web={screen.web}>{WEB_SCREENS[screen.web](screen.data)}</div>;
  if ("chat" in screen) return <div className="mcp-index-chat">{screen.chat.map((turn, index) =>
    <Fragment key={index}>{index === beforeTurnIndex && beforeTurn}<MessageBubble author={turn.from === "person" ? who : bot ?? "Bot"} outgoing={turn.from === "person"} assistant={turn.from === "bot"}
      showAuthor={false}><ChatText turn={turn} /></MessageBubble></Fragment>)}</div>;
  if ("missing" in screen) return <p className="mcp-index-missing" title={gap ? undefined : "What must be true here"}>{screen.missing}</p>;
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
  return <Card surface={surface} state={surface.states.find(item => item.id === stateId)!} set={screen.data} fit={fitCard} />;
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

/** One place in a flow as the page draws it: its title and scenario, its screens in the bot's frame, where it comes
 * from (`origin`), which layer it is (`layer`: our journey or a recording, said in words), and, with our journey laid
 * over a platform, the splice it is, why it departs and our step beside it. */
type Shown = { title: string; who: string; scenario?: Omit<Scenario, "falsifier"> & { falsifier?: string }; screens: StepScreen[]; bot?: Bot; gap?: boolean;
  origin: { kind: "live" | "blocked" | "code"; text: string }; layer?: string; splice?: Splice; departs?: string; ours?: { title: string; scenario: Scenario } };

const ILLUSTRATED = "Illustrated conversation · linked live system evidence, not a host capture";

/** When and against what a recording was made, in one short line. */
const recordedLine = ({ at, on, build }: { at: string; on: string; build?: string }) => `${at} on ${on === "hosted" ? "hosted Studio" : "a test instance"}${build ? ` at ${build}` : ""}`;

function present(item: LaneItem, flow: Flow, platform?: Platform, splices = false): Shown {
  const cast = flowCast(flow);
  const fillFor = (step: FlowStep) => (text: string) => fillBot(text, PLATFORMS, { cast: step.cast ?? cast, selected: platform });
  const ours = (step: FlowStep) => {
    const fill = fillFor(step);
    return { title: fill(step.title), scenario: { given: fill(step.given), when: fill(step.when), then: fill(step.then), falsifier: fill(step.falsifier) } };
  };
  if (item.kind === "intent") {
    const { step } = item;
    const illustration = step.evals?.some(id => EVALS.find(scenario => scenario.id === id)?.status === "NOT RUN")
      ? "Illustrated conversation · written, not yet run, not a host capture" : ILLUSTRATED;
    // Only our journey's own places show our screens.
    return { ...ours(step), screens: JSON.parse(fillFor(step)(JSON.stringify(step.screens))) as StepScreen[], who: step.who, bot: botOf(step.cast),
      origin: { kind: "code", text: step.evals?.length ? illustration : "Our journey: what we want to be true, from the code, not a recording" },
      layer: step.evals?.length ? undefined : "Our journey" };
  }
  const where = item.on === BROWSER ? "in a browser or Studio" : `on ${platform!.label}`;
  if (item.kind === "gap") {
    const shown = { who: item.step.who, screens: [{ missing: `This step hasn't been recorded ${where}.` }], bot: item.on === BROWSER ? undefined : platform!.bot, gap: true,
      origin: { kind: "code" as const, text: `Not recorded ${where}` } };
    return splices ? { ...ours(item.step), ...shown, layer: "Our journey", splice: splice(item) } : { ...shown, title: `Not recorded ${where}` };
  }
  const { entry } = item;
  const facts = [item.on === BROWSER ? `recorded in a browser or Studio, not on ${platform!.label}` : `on ${platform!.label}`, entry.model, entry.ranBy, `recorded ${recordedLine(entry.recorded)}`];
  const text = `${entry.blocked ? "Run live" : "Seen live"} ${facts.filter(Boolean).join(" · ")}${entry.blocked ? ` · blocked: ${entry.blocked}` : ""}${entry.note ? ` · ${entry.note}` : ""}`;
  const mark = splices ? splice(item) : undefined;
  return { title: entry.title, who: entry.who, scenario: { given: entry.given, when: entry.when, then: entry.then }, screens: entry.screens, bot: item.on === BROWSER ? undefined : platform!.bot,
    origin: { kind: entry.blocked ? "blocked" : "live", text },
    layer: `Recorded ${where}, ${recordedLine(entry.recorded)}`,
    splice: mark, departs: mark === "Differs from ours" ? entry.departs ?? (entry.blocked ? `Stopped short: ${entry.blocked}` : undefined) : mark === "Not a fair run" ? entry.setup : undefined,
    ours: (mark === "Differs from ours" || mark === "Not a fair run") && item.step ? ours(item.step) : undefined };
}
const ORIGIN_MARKS = { live: Check, blocked: Ban, code: Code };

/** Where a place comes from, as a small mark named by its line, then which layer it is and any splice, in words. */
function Marks({ shown }: { shown: Shown }) {
  const Mark = ORIGIN_MARKS[shown.origin.kind];
  return <>
    <span className="mcp-index-origin-mark" data-kind={shown.origin.kind} role="img" aria-label={shown.origin.text} title={shown.origin.text}><Mark size={12} /></span>
    {(shown.layer || shown.splice) && <span className="journey-step-layers">
      {shown.layer && <StatusPill>{shown.layer}</StatusPill>}
      {shown.splice && <StatusPill>{shown.splice}</StatusPill>}
    </span>}
  </>;
}

/** With our journey laid over a recording that departs from it: how it departs, then our step as we intend it. */
function Departure({ shown }: { shown: Shown }) {
  // A recording that says nothing about how it compares is a difference too; it still shows ours beside it.
  if (!shown.departs && !shown.ours) return null;
  return <section className="journey-scenario-note" aria-label="Ours">
    {shown.departs && <p>{shown.departs}</p>}
    {shown.ours && <><h5>Ours: {shown.ours.title}</h5><JourneyScenario scenario={shown.ours.scenario} /></>}
  </section>;
}

/** How much of a flow a place has: as our journey, the steps recorded on their own cast platform (or in a browser);
 * on a platform, our bot steps recorded there. */
function JourneyStatus({ flow, platform }: { flow: Flow; platform?: Platform }) {
  const states = platform && !illustrated(flow)
    ? lane(flow, platform.id).filter(item => item.step?.cast).map(item => item.kind === "observed" ? item.entry.blocked ? "blocked" : "live" : "code")
    : flow.steps.map(step => {
      const entry = flow.observed?.[step.cast ?? BROWSER]?.find(item => item.step === step.id);
      return !entry ? "code" : entry.blocked ? "blocked" : "live";
    });
  const observed = states.filter(state => state === "live").length;
  const blocked = states.includes("blocked");
  const Icon = blocked ? Ban : states.length && observed === states.length ? CircleCheck : observed ? CircleDashed : Clock;
  const label = `${observed} of ${states.length} steps recorded live${blocked ? ". A step is blocked" : ""}`;
  return <span className="artboard-status" role="img" aria-label={label} title={label}><Icon size={14} aria-hidden /></span>;
}

/** Flips every flow between our journey and each platform's recordings. */
function PlatformSwitch({ value, set }: { value: string; set: (platform: string) => void }) {
  return <PillPicker ariaLabel="Client" value={value} onChange={set}
    options={[{ value: "", label: "Our journey" }, ...PLATFORMS.map(platform => {
      const Glyph = BOT_GLYPHS[platform.bot];
      return { value: platform.id, label: platform.label, icon: <Glyph size={14} aria-hidden /> };
    })]} />;
}

/** Lays our journey over a platform's recordings, or takes it off; only where something was recorded. */
function LayerSwitch({ flow, platform, splices, set }: { flow: Flow; platform?: Platform; splices: boolean; set: SetView }) {
  if (!platform || illustrated(flow)) return null;
  return <PillPicker ariaLabel="Layers" value={splices ? "1" : ""} onChange={value => set({ splices: value === "1" })}
    options={[{ value: "", label: "Ground truth" }, { value: "1", label: "With our journey" }]} />;
}

/** One place in the journey, with its conversation inside its agent frame. */
function JourneyScreens({ screens, who, bot, clientOverride, gap = false, insertion, fitCards = false, singleFrame = false, emptyContent }: { screens: StepScreen[]; who: string; bot?: Bot; clientOverride?: Bot; gap?: boolean; insertion?: ReactNode; fitCards?: boolean; singleFrame?: boolean; emptyContent?: ReactNode }): ReactNode {
  const groups = singleFrame ? [screens.flatMap<StepScreen>(screen => "conversation" in screen ? screen.conversation.screens : [screen])] : frames(screens);
  let target: StepScreen | undefined;
  let targetTurn: number | undefined;
  if (insertion) {
    const allScreens = groups.flatMap(group => group[0] && "conversation" in group[0] ? group[0].conversation.screens : group);
    const personScreen = allScreens.findIndex(screen => "chat" in screen && screen.chat.some(turn => turn.from === "person"));
    if (personScreen >= 0) {
      for (let at = personScreen; at < allScreens.length; at++) {
        const screen = allScreens[at];
        if ("chat" in screen) {
          const personTurn = at === personScreen ? screen.chat.findIndex(turn => turn.from === "person") : -1;
          const botTurn = screen.chat.findIndex((turn, index) => turn.from === "bot" && index > personTurn);
          if (botTurn < 0) continue;
          target = screen;
          targetTurn = botTurn;
          break;
        }
        if ("card" in screen || "notification" in screen) { target = screen; break; }
      }
    } else {
      for (let at = allScreens.length - 1; at >= 0; at--) {
        const screen = allScreens[at];
        if (!("chat" in screen)) continue;
        let botTurn = screen.chat.length - 1;
        while (botTurn >= 0 && screen.chat[botTurn].from !== "bot") botTurn--;
        if (botTurn < 0) continue;
        target = screen;
        targetTurn = botTurn;
        break;
      }
    }
  }
  return <div className="mcp-index-screens" data-perspectives={screens.filter(screen => "conversation" in screen).length > 1 || undefined}>{groups.map((group, index) => {
    const conversation = group[0] && "conversation" in group[0] ? group[0].conversation : undefined;
    const contents = conversation?.screens ?? group;
    const client = clientOverride ?? conversation?.bot ?? bot;
    const person = conversation?.who ?? who;
    const agent = singleFrame || Boolean(client) && inBot(group[0]);
    const label = agent ? client ?? "Bot" : "web" in group[0] ? "Studio" : "wireframe" in group[0] ? group[0].wireframe.page : "Browser";
    return <JourneyFrame key={`${person}:${index}`} agent={agent ? client ?? "Bot" : undefined}
      heading={<>{agent && <BotMark bot={client} />}{label}</>}
      trailing={person && <strong className="journey-frame-person">{person}</strong>}
      footer={agent && <div className="journey-frame-composer" aria-hidden><Plus size={18} /><span>Message {client}</span><Mic size={16} /><span className="journey-send"><ArrowUp size={16} /></span></div>}>
      {emptyContent}
      {contents.map((screen, at) => <Fragment key={at}>
        {screen === target && !("chat" in screen) && insertion}
        <ScreenBody who={person} screen={screen} bot={client} gap={gap} fitCard={fitCards}
          beforeTurn={screen === target ? insertion : undefined}
          beforeTurnIndex={screen === target ? targetTurn : undefined} />
      </Fragment>)}
      {insertion && !target && index === groups.length - 1 && insertion}
    </JourneyFrame>;
  })}</div>;
}

/** A flow's title and story as the page shows them: ours, with its bot named; on a platform with our journey off, the
 * story gives way to how many of our bot steps were recorded there. */
function heading(flow: Flow, platform?: Platform, splices = false) {
  const fill = (text: string) => fillBot(text, PLATFORMS, { cast: flowCast(flow), selected: platform });
  const ground = Boolean(platform) && !illustrated(flow) && !splices;
  const count = platform ? seen(flow, platform.id) : undefined;
  const done = { given: fill(flow.done.given), when: fill(flow.done.when), then: fill(flow.done.then), falsifier: fill(flow.done.falsifier) };
  return { title: fill(flow.title), story: ground && count ? `Seen on ${platform!.label}: ${count.seen} of ${count.of} bot steps` : fill(flow.story), done, ground };
}

function Statement({ flow, platform, splices, headingId }: { flow: Flow; platform?: Platform; splices: boolean; headingId: string }) {
  const { title, story } = heading(flow, platform, splices);
  return <header className="journey-artboard-heading"><h2 id={headingId}>{title}</h2><p>{story}</p></header>;
}

/** Evidence stays in the owning ledger; journey JSON only names its contracts. */
function StepEvidence({ step }: { step?: FlowStep }) {
  if (!step?.evals?.length) return null;
  return <section className="journey-scenario-note" aria-label="Linked evaluations">
    <p>{step.evals.some(id => EVALS.find(scenario => scenario.id === id)?.status === "NOT RUN") ? "Written conversation, not yet run." : "Illustrated conversation. Evidence covers the live system behavior, not this host rendering."}</p>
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
function FlowsCanvas({ platform, splices, artboard, set }: { platform?: Platform; splices: boolean; artboard?: string; set: SetView }) {
  const flow = FLOWS.find(item => item.id === artboard) ?? FLOWS[0];
  const { title, story, done, ground } = heading(flow, platform, splices);
  return <ArtboardCanvas artboardId={flow.id} toolbar={<><PlatformSwitch value={platform?.id ?? ""} set={next => set({ platform: next })} /><LayerSwitch flow={flow} platform={platform} splices={splices} set={set} /></>}>
    <JourneyArtboard key={flow.id} id={flow.id} title={title} story={story} overall={ground ? undefined : done} overallAfter={<ToolCallsBlock calls={TOOL_CALLS.byFlow[flow.id]} />} status={<JourneyStatus flow={flow} platform={platform} />}>
      <ol className="mcp-index-lane" aria-label={`${title} steps`}>
      {lane(flow, platform?.id).map((item, index) => {
        const shown = present(item, flow, platform, splices);
        return <JourneyStep key={index} index={index} title={shown.title} scenario={shown.scenario} mark={<Marks shown={shown} />} after={<><ToolCallsBlock calls={item.step ? TOOL_CALLS.byStep[`${flow.id}#${item.step.id}`] : undefined} /><Departure shown={shown} /></>}
          onOpen={{ label: `${title}, step ${index + 1}: ${shown.title}`, run: () => set({ flow: flow.id, step: index + 1 }) }}>
          <div className="journey-step-preview" inert={item.step?.evals?.length ? undefined : true}><JourneyScreens screens={shown.screens} who={shown.who} bot={shown.bot} clientOverride={item.step?.evals?.length ? platform?.bot : undefined} /></div>
          <StepEvidence step={item.step} />
        </JourneyStep>;
      })}
      </ol>
    </JourneyArtboard>
  </ArtboardCanvas>;
}
function StepOutcome({ scenario }: { scenario?: Pick<Scenario, "then"> }) {
  return scenario ? <p className="journey-step-outcome">{scenario.then}</p> : null;
}

type OverviewStepPanelProps = {
  panel: NormalizedAction;
  onClose: () => void;
  returnFocus: () => HTMLElement | null;
};

function OverviewStepPanel({ panel, onClose, returnFocus }: OverviewStepPanelProps): ReactNode {
  const [host, setHost] = useState<HTMLDivElement | null>(null);
  const title = useRef<HTMLHeadingElement>(null);
  const hasCalls = panel.moves.some(move => move.kind === "call");
  const empty = panel.conversation.length === 0 && !hasCalls;
  const source = panel.conversation[0];
  const flow = source?.flow ?? panel.journey?.flow;
  const step = source?.flow.steps.find(step => step.id === source.step) ?? panel.journey?.step;
  const cast = source?.cast ?? step?.cast ?? (flow ? flowCast(flow) : undefined);
  const screens = source ? JSON.parse(fillBot(JSON.stringify(source.screens), PLATFORMS, { cast })) as StepScreen[] : [];
  const calls = hasCalls && <div className="mcp-talk-calls" data-action-calls>
    {panel.moves.map(move => move.kind === "call" && <TalkToolCall key={move.id} call={move.call} />)}
  </div>;
  return <div className="overview-step-panel-host" ref={setHost}><Dialog.Root open modal={false} onOpenChange={(open, details) => {
    if (open) return;
    if (details.reason !== "escape-key") { details.cancel(); return; }
    onClose();
  }}>
    {host && <Dialog.Portal container={host}>
    <Dialog.Popup id={`overview-step-panel-${panel.id}`} className="overview-step-panel" data-overview-step-panel={panel.id} aria-label={panel.label} aria-describedby={undefined} initialFocus={title} finalFocus={returnFocus}>
      <div className="pane-content">
        <PanelContentHeader title={<Dialog.Title ref={title} tabIndex={-1} className="panel-title-typography">{panel.label}</Dialog.Title>} actions={<Button variant="ghost" size="icon-sm" aria-label="Close step panel" onClick={onClose}><X aria-hidden="true" /></Button>} />
        {empty ? <p className="text-sm text-muted-foreground" data-action-empty>The journey has nothing for this step yet.</p> : <div data-action-conversation>
          <JourneyScreens screens={screens} who={source?.who ?? step?.who ?? ""} bot={botOf(cast)} fitCards singleFrame insertion={calls} />
        </div>}
        {!empty && panel.journey && <a className="overview-step-journey" href={panel.journey.href}>Open the journey<ChevronRight size={16} aria-hidden="true" /></a>}
      </div>
    </Dialog.Popup>
    </Dialog.Portal>}
  </Dialog.Root></div>;
}

/** One flow, one place at a time, with the flow's statement and the step arrows pinned above: each place's screens at
 * their real size beside its title and scenario. The arrows or the arrow keys move between places. */
function StepThrough({ view, platform, set }: { view: IndexView; platform?: Platform; set: SetView }) {
  const flow = FLOWS.find(item => item.id === view.flow)!;
  const items = lane(flow, platform?.id);
  const item = items[view.step - 1];
  const shown = present(item, flow, platform, view.splices);
  const go = (to: number) => { if (to >= 1 && to <= items.length) set({ step: to }); };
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
      <Statement flow={flow} platform={platform} splices={view.splices} headingId="mcp-index-flow-title" />
      <div className="mcp-index-stepper">
        <Button variant="ghost" size="icon-sm" aria-label="Previous step" disabled={view.step === 1} onClick={() => go(view.step - 1)}><ChevronLeft /></Button>
        <span>{view.step} of {items.length}</span>
        <Button variant="ghost" size="icon-sm" aria-label="Next step" disabled={view.step >= items.length} onClick={() => go(view.step + 1)}><ChevronRight /></Button>
      </div>
    </div>
    <article className="mcp-index-step" aria-label={shown.title}>
      <div className="mcp-index-step-text">
        <h3><span>{shown.title}</span><Marks shown={shown} /></h3>
        <StepOutcome scenario={shown.scenario} />
        <ToolCallsBlock calls={item.step ? TOOL_CALLS.byStep[`${flow.id}#${item.step.id}`] : undefined} />
        {shown.scenario && <details className="journey-step-details"><summary>Scenario details</summary><dl>
            <dt>Given</dt><dd>{shown.scenario.given}</dd><dt>When</dt><dd>{shown.scenario.when}</dd><dt>Then</dt><dd>{shown.scenario.then}</dd>
            {shown.scenario.falsifier && <><dt>Falsifier</dt><dd>{shown.scenario.falsifier}</dd></>}
          </dl><p>{shown.origin.text}</p></details>}
        <Departure shown={shown} />
        <StepEvidence step={item.step} />
        {item.step?.friction && (item.kind === "intent" || view.splices) && <p className="mcp-index-friction"><span title="A real gap between our journey and what was recorded, and its fix">Friction</span> {item.step.friction}</p>}
      </div>
      <JourneyScreens screens={shown.screens} who={shown.who} bot={shown.bot} gap={shown.gap} clientOverride={item.step?.evals?.length ? platform?.bot : undefined} />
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
  const latestCard = useRef<HTMLElement | null>(null);
  const panelEntry = useRef(false);
  const panelPresentation = useRef<"path" | "matrix" | null>(null);
  useMountEffect(() => {
    const normalize = () => {
      const current = parseIndexHash(window.location.hash);
      if (new URLSearchParams(window.location.hash.split("?")[1]).get("view") === "tools" && current) {
        history.replaceState({ ...history.state, overviewStepEntry: false }, "", indexHash({ ...current, tab: "flows", sub: "web", flow: "", artboard: "overview", overviewStep: undefined }));
        return;
      }
      if (!current?.overviewStep || !ACTION_PANELS[current.overviewStep]?.opens) return;
      if (!history.state?.overviewStepEntry) {
        const base = indexHash({ ...current, overviewStep: undefined });
        history.replaceState(history.state, "", base);
        history.pushState({ ...history.state, overviewStepEntry: true }, "", indexHash({ ...current, sub: "web" }));
      }
      panelEntry.current = true;
      panelPresentation.current = history.state?.overviewPresentation ?? null;
    };
    normalize();
    const route = () => {
      let current = parseIndexHash(window.location.hash);
      if (new URLSearchParams(window.location.hash.split("?")[1]).get("view") === "tools" || current?.overviewStep) { normalize(); current = parseIndexHash(window.location.hash); }
      if (!parseIndexHash(window.location.hash)?.overviewStep && panelEntry.current) {
        panelEntry.current = false;
        if (current && panelPresentation.current) {
          current = { ...current, mapView: panelPresentation.current };
          history.replaceState({ ...history.state, overviewPresentation: undefined }, "", indexHash(current));
          panelPresentation.current = null;
        }
        latestCard.current?.focus({ preventScroll: true });
      }
      setView(current);
    };
    window.addEventListener("hashchange", route);
    window.addEventListener("popstate", route);
    return () => { window.removeEventListener("hashchange", route); window.removeEventListener("popstate", route); };
  });
  useLayoutEffect(() => {
    if (!view?.overviewStep) return;
    const card = document.querySelector<HTMLElement>(`[data-overview-box="${CSS.escape(view.overviewStep)}"]`);
    if (card) { latestCard.current = card; card.scrollIntoView({ block: "nearest", inline: "nearest" }); }
  }, [view?.overviewStep, view?.mapView]);
  useLayoutEffect(() => { content.current?.scrollTo(0, 0); }, [view?.tab, view?.sub, view?.flow, view?.step, view?.eval]);
  if (!view) return null;
  const flow = FLOWS.find(item => item.id === view.flow);
  const platform = PLATFORMS.find(item => item.id === view.platform);
  const activeArtboard = flow?.id ?? view.artboard ?? "overview";
  const scenario = EVALS.find(item => item.id === view.eval) ?? EVALS[0];
  const matchingEvals = EVALS.filter(item => `${item.id} ${item.title}`.toLocaleLowerCase().includes(evalSearch.trim().toLocaleLowerCase()));
  const titled = FLOWS.map(item => ({ flow: item, title: heading(item, platform, view.splices).title }));
  const matchingFlows = titled.filter(item => item.title.toLocaleLowerCase().includes(search.trim().toLocaleLowerCase()));
  const set: SetView = patch => {
    const next = { ...view, overviewStep: undefined, ...patch };
    panelPresentation.current = null;
    panelEntry.current = false;
    setView(next);
    history.replaceState({ ...history.state, overviewStepEntry: false }, "", indexHash(next));
  };
  const setPresentation = (mapView: "path" | "matrix") => {
    const next = { ...view, mapView };
    if (panelEntry.current) panelPresentation.current = mapView;
    history.replaceState({ ...history.state, overviewPresentation: panelEntry.current ? mapView : undefined }, "", indexHash(next));
    setView(next);
  };
  const panel = view.tab === "flows" && !flow && activeArtboard === "overview" && view.overviewStep ? ACTION_PANELS[view.overviewStep] : undefined;
  const openOverviewStep = (id: string, card: HTMLElement) => {
    latestCard.current = card;
    const next = { ...view, tab: "flows" as const, sub: "web" as const, flow: "", artboard: "overview", overviewStep: id };
    if (panelEntry.current) history.replaceState(history.state, "", indexHash(next));
    else {
      history.pushState({ ...history.state, overviewStepEntry: true }, "", indexHash(next));
      panelEntry.current = true;
    }
    setView(next);
  };
  const closeOverviewStep = () => {
    if (panelEntry.current) history.back();
    else { set({ overviewStep: undefined }); latestCard.current?.focus({ preventScroll: true }); }
  };
  // The step counts places in the view's lane; past the last it falls back to the first.
  const stepView = flow && view.step > lane(flow, platform?.id).length ? { ...view, step: 1 } : view;
  // Changing platform in the step-through keeps the same step of ours, or the nearest one before a platform's own step.
  const setPlatform = (next: string) => {
    if (!flow) return set({ platform: next });
    const id = lane(flow, platform?.id).slice(0, stepView.step).reverse().find(item => item.step)?.step?.id;
    const at = lane(flow, PLATFORMS.some(item => item.id === next) ? next : undefined).findIndex(item => item.step?.id === id);
    set({ platform: next, step: at >= 0 ? at + 1 : 1 });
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
        <ArtboardIndex label="Artboards" items={[
          ...(overview.entryName.toLocaleLowerCase().includes(search.trim().toLocaleLowerCase()) ? [{ id: "overview", title: overview.entryName, status: undefined }] : []),
          ...matchingFlows.map(item => ({ id: item.flow.id, title: item.title, status: <JourneyStatus flow={item.flow} platform={platform} /> })),
        ]} selected={activeArtboard} onSelect={id => set({ artboard: id, flow: "", step: 1 })} empty="No matching artboards" />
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
        <div className="journey-detail-controls"><PlatformSwitch value={platform?.id ?? ""} set={setPlatform} /><LayerSwitch flow={flow} platform={platform} splices={view.splices} set={set} /></div>
        <StepThrough view={stepView} platform={platform} set={set} />
      </> : activeArtboard === "overview" ? <div className="overview-with-panel" data-panel-open={panel?.opens || undefined}>
        <JourneyOverview links={OVERVIEW_LINKS[view.mapView ?? "path"]} model={FLOW} selected={panel?.id} onOpen={openOverviewStep} presentation={view.mapView ?? "path"} onPresentation={setPresentation} />
        {panel?.opens && <OverviewStepPanel panel={panel} onClose={closeOverviewStep} returnFocus={() => latestCard.current} />}
      </div> : <FlowsCanvas platform={platform} splices={view.splices} artboard={view.artboard} set={set} />
        : view.tab === "evals" ? <ArtboardCanvas artboardId={scenario.id} label="Eval canvas" toolbar={<PlatformSwitch value={platform?.id ?? ""} set={next => set({ platform: next })} />}><EvalArtboard key={scenario.id} scenario={scenario} demonstrations={FLOWS.flatMap(flow => flow.steps.flatMap((step, index) => step.evals?.includes(scenario.id)
          ? [{ title: `${flow.title}: ${step.title}`, href: indexHash({ ...view, tab: "flows", flow: flow.id, step: index + 1 }) }] : []))}>
          <ol className="mcp-index-lane" aria-label={`${scenario.id} interactions`}>
            {FLOWS.flatMap(flow => flow.steps.filter(step => step.evals?.includes(scenario.id)).map((step, index) => {
              const shown = present({ kind: "intent", step }, flow, platform);
              return <JourneyStep key={`${flow.id}:${step.id}`} index={index} title={shown.title} scenario={shown.scenario} mark={<Marks shown={shown} />}
                after={<ToolCallsBlock calls={TOOL_CALLS.byStep[`${flow.id}#${step.id}`]} />}
                onOpen={{ label: `${scenario.id}: ${shown.title}`, run: () => set({ tab: "flows", flow: flow.id, step: flow.steps.indexOf(step) + 1 }) }}>
                <div className="journey-step-preview"><JourneyScreens screens={shown.screens} who={shown.who} bot={shown.bot} clientOverride={platform?.bot} /></div>
              </JourneyStep>;
            }))}
          </ol>
        </EvalArtboard></ArtboardCanvas>
        : view.tab === "brand" ? <JourneyBrand /> : <div className="mcp-index-components">{view.sub === "web" ? <WebCanvas /> : <McpCanvas />}</div>}
    </main>
  </div>;
}
