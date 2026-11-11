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
 * uses them, and the labels of any choice buttons the host draws under it (Grok's A / B options).
 * Authored MCP calls feed the step's shared Tool calls section. */
export type ChatTurn = { from: "person" | "bot"; text: string; options?: string[]; mcp?: string[] };
/** What a step shows: the real MCP card (surface/state, `data` put over its fixture by dotted path), a real Studio web
 * screen (a `WEB_SCREENS` key, `data` its props), a chat, a wireframe, or what's missing. */
export type JourneyNotification = { event: "discovery.updated" | "thread.updated" | "decision.requested"; summary: string; from: string; to: string; outcome: string; references: { label: string; value: string }[] };
export type ConversationContent = { chat: ChatTurn[] } | { notification: JourneyNotification };
export type StepScreen = { card: string; data?: Record<string, unknown> } | { web: string; data?: unknown } | ConversationContent | { conversation: { who: string; bot: Bot; screens: ConversationContent[] } } | { wireframe: Wireframe } | { missing: string };
/** A Given/When/Then scenario: the starting state, the one action, the observable outcome, and what would prove it false. */
export type Scenario = { given: string; when: string; then: string; falsifier: string };
/** One step of our journey: what we want to be true, never what a run did. Its words may name the person's bot as
 * `{bot}`, which the page reads as the selected platform's bot, or the step's cast bot when none is selected. */
export type FlowStep = Scenario & {
  /** The step's name in its flow, which recordings point at. */
  id: string;
  title: string;
  /** The step's short name, three words at most, for where its title is too long to read. */
  label?: string;
  who: string;
  /** The platform id (bots.json) our journey casts the step on; absent when the person is in a browser or Studio. */
  cast?: string;
  /** What the step must show, from the code: a real card or Studio screen, our own page drawn from its source, or what
   * must be true. An illustrated step's conversation. */
  screens: StepScreen[];
  /** A real gap between our journey and what was recorded, true whatever bot is used, in one sentence: the problem and
   * the fix. One platform's gap is that recording's `fix`. */
  friction?: string;
  /** Illustrated interaction linked to live system evals, not a recorded host run. */
  evals?: string[];
};
/** When and against what a run was recorded: the date, the hosted product or a self-run test instance, and the commit
 * or version the instance ran when the recording states it. */
export type Recorded = { at: string; on: "hosted" | "test instance"; build?: string };
/** A person on the team's verdict on a recorded difference: the product must change, our step must change, or it came
 * from how the run was set up; and the date it was judged. Absent means not judged. */
export type Verdict = { is: "product" | "ours" | "setup"; at: string };
/** One step as recorded on one platform (or in a browser or Studio), in its own words: the step of ours it attempts,
 * or null when it isn't one of ours; its scenario as it happened; its screens as captured; the model label shown; who
 * ran it; what stopped it short; what else sets it apart; how it came out other than ours, what in its starting state
 * did not match our Given (`setup`), the fix this platform's difference asks for, and a person's verdict on it; and
 * when it was recorded. */
export type Observed = { step: string | null; title: string; who: string; given: string; when: string; then: string; screens: StepScreen[];
  model?: string; ranBy: string; blocked?: string; note?: string; departs?: string | null; setup?: string; fix?: string; verdict?: Verdict; recorded: Recorded };
/** A flow: its title, the story in one line, the scenario the whole flow must make true (`done`), then a scenario per
 * step; and what each platform recorded, by platform id, with `browser` for the runs in a browser or Studio. */
export type Flow = { id: string; title: string; story: string; done: Scenario; steps: FlowStep[]; observed?: Record<string, Observed[]> };

/** `flow` is "" for the canvas of every flow; `step` counts from 1. */
export type IndexView = {
  tab: "flows" | "components" | "evals" | "tools" | "brand";
  /** The Components canvas. */
  sub: "web" | "mcp";
  flow: string;
  step: number;
  /** A platform id, or "" for our journey. */
  platform: string;
  /** Our journey laid over a platform's recordings. */
  splices: boolean;
  /** The artboard focused on the canvas. */
  artboard?: string;
  /** The chart card open in the nonmodal overview inspector. */
  overviewStep?: string;
  /** The selected BDD collaboration scenario. */
  eval?: string;
  /** The selected operation in the Tools atlas, keyed server:name. */
  tool?: string;
  /** The selected capability group; metadata opens the MCP metadata catalog. */
  group?: string;
  /** Restrict the group to operations without journey references. */
  groupScope?: "unreferenced";
};
export function parseIndexHash(hash: string): IndexView | null;
export function indexHash(view: IndexView): string;
export const BROWSER: "browser";
export function fillBot(text: string, platforms: Platform[], options?: { cast?: string; selected?: Platform }): string;
export function flowCast(flow: Flow): string | undefined;
export function illustrated(flow: Flow): boolean;
/** One place in a flow as seen on one platform: our step, one recorded there (`step` set when it is ours), or ours
 * never recorded there. `on` is the platform id, or `browser`. */
export type LaneItem = { kind: "intent"; step: FlowStep; on?: undefined } | { kind: "observed"; entry: Observed; step?: FlowStep; on: string } | { kind: "gap"; step: FlowStep; on: string };
export function lane(flow: Flow, platform?: string): LaneItem[];
export type Splice = "Expected, not observed" | "Not in our journey" | "Not a fair run" | "Differs from ours";
export function splice(item: LaneItem): Splice | undefined;
export function state(item: LaneItem): "ours" | "differs" | "rerun" | "blocked" | "gap" | "extra" | undefined;
export function seen(flow: Flow, platform: string): { seen: number; of: number };
