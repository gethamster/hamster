export type IndexState = {
  id: string;
  label: string;
  result?: string;
  input?: Record<string, unknown>;
  mode?: "inline" | "fullscreen";
  act?: { click: string };
  /** A fixture name, `decide:<key>` for a decide_proposal result, or `hold` to leave the call running. */
  calls?: Record<string, string>;
  cancel?: boolean;
};
export type Surface = {
  id: string;
  name: string;
  tool: string;
  input?: Record<string, unknown>;
  states: IndexState[];
};

export const VOCABULARY: { pills?: string[]; buttons?: string[]; outline?: boolean; busy?: boolean; meaning: string }[];
export const SURFACES: Surface[];

/** The shape of src/flows/*.json (one flow per file) and src/flows/bots.json; see src/flows/README.md. */
/** Claude Duet is Claude's messaging-style app (claude.ai/duet): its own thread, bubbles and widgets, so its own frame. */
export type Bot = "Grok Bot" | "Claude" | "Claude Duet" | "ChatGPT";
/** A place a bot is used: ChatGPT has three (a normal chat, Work, dots), the others one each. */
export type Platform = { id: string; label: string; bot: Bot };
/** One row per platform, named as the platform switch names it; `note` is the evidence. */
export type Bots = { capabilities: { id: string; label: string }[]; platforms: Platform[]; bots: { name: string; has: Record<string, { value: string; note: string }> }[] };
/** A page another app or vendor draws: where it lives, whose page it is (`by`) and, when we build it in another repo,
 * the file it is drawn from (`source`), its title ("" when it shows none), its fields and lines, and its buttons. A
 * Studio page is a `web` screen, never a wireframe. */
export type Wireframe = { page: string; by: string; source?: string; title: string; pill?: string; elements: string[]; actions: string[] };
/** A chat turn as the bot or person wrote it: line breaks kept, `**bold**`, `` `code` `` and `[link](…)` where the bot
 * uses them, and the labels of any choice buttons the host draws under it (Grok's A / B options). */
export type ChatTurn = { from: "person" | "bot"; text: string; options?: string[] };
/** What a step shows: the real MCP card (surface/state, `data` put over its fixture by dotted path), a real Studio web
 * screen (a `WEB_SCREENS` key, `data` its props), a chat, a wireframe, or what's missing. */
export type JourneyNotification = { event: "discovery.updated" | "thread.updated" | "decision.requested"; summary: string; from: string; to: string; outcome: string; references: { label: string; value: string }[] };
export type ConversationContent = { chat: ChatTurn[] } | { notification: JourneyNotification };
export type StepScreen = { card: string; data?: Record<string, unknown> } | { web: string; data?: unknown } | ConversationContent | { conversation: { who: string; bot: Bot; screens: ConversationContent[] } } | { wireframe: Wireframe } | { missing: string };
/** A Gherkin scenario: the starting state, the one action, the observable outcome, and what would prove it false. */
export type Scenario = { given: string; when: string; then: string; falsifier: string };
/** The live run the step's own screens are: the platform it was on (none in a browser), the model label the platform
 * showed, who ran it, what stopped it when it stopped short, and, in one clause, what else sets the run apart (the ask
 * adapted because no notice came). */
export type Run = { on?: string; model?: string; ranBy: string; blocked?: string; note?: string };
/** The step as run live on another platform: its screens as captured, the model label shown, who ran it, what stopped
 * it or set it apart, and, when the run answered something other than this step (another workspace), why, with no
 * screens. */
export type Capture = { screens: StepScreen[]; model?: string; ranBy: string; blocked?: string; note?: string; notComparable?: string };
export type FlowStep = Scenario & {
  title: string;
  who: string;
  /** The bot the person is in; absent when they're in a browser. */
  bot?: Bot;
  /** In order, one or two frames: a conversation in the bot (its chat turns and the cards it returned as they came), or a page in a browser. */
  screens: StepScreen[];
  /** A real gap, in one sentence: the problem and the fix. */
  friction?: string;
  /** The live run the step's own screens are; absent when they come from the code. */
  run?: Run;
  /** The step as run live on each other platform, by platform id. */
  captures?: Record<string, Capture>;
  /** Illustrated interaction linked to live system evals, not a captured host run. */
  evals?: string[];
};
/** A flow as a Gherkin Feature: the story in one line, the scenario the whole flow must make true (`done`), then a
 * scenario per step. */
export type Flow = { id: string; title: string; story: string; done: Scenario; steps: FlowStep[] };

/** `flow` is "" for the canvas of every flow; `step` counts from 1. */
export type IndexView = {
  tab: "flows" | "components" | "evals" | "brand";
  /** The Components canvas. */
  sub: "web" | "mcp";
  flow: string;
  step: number;
  /** A platform id, or "" for the flows as cast. */
  platform: string;
  /** The artboard focused on the canvas. */
  artboard?: string;
  /** The selected BDD collaboration scenario. */
  eval?: string;
};
export function parseIndexHash(hash: string): IndexView | null;
export function indexHash(view: IndexView): string;
export const DONE_SCENARIO: string;
export function gherkin(flow: Flow): string;
