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
export type Bot = "Grok Bot" | "Claude" | "ChatGPT";
/** `name` may cover more than one bot on the same layer ("ChatGPT / Codex"); `note` is the evidence. */
export type Bots = { capabilities: { id: string; label: string }[]; bots: { name: string; has: Record<string, { value: string; note: string }> }[] };
/** A page outside Studio, or not built yet: where it lives, its title ("" when it shows none), its fields and lines,
 * and its buttons. */
export type Wireframe = { page: string; title: string; pill?: string; elements: string[]; actions: string[] };
/** A chat turn as the bot or person wrote it: line breaks kept, `**bold**`, `` `code` `` and `[link](…)` where the bot
 * uses them, and the labels of any choice buttons the host draws under it (Grok's A / B options). */
export type ChatTurn = { from: "person" | "bot"; text: string; options?: string[] };
/** What a step shows: the real MCP card (surface/state, `data` put over its fixture by dotted path), a real Studio web
 * screen (a `WEB_SCREENS` key, `data` its props), a chat, a wireframe, or what's missing. */
export type StepScreen = { card: string; data?: Record<string, unknown> } | { web: string; data?: unknown } | { chat: ChatTurn[] } | { wireframe: Wireframe } | { missing: string };
/** A Gherkin scenario: the starting state, the one action, the observable outcome, and what would prove it false. */
export type Scenario = { given: string; when: string; then: string; falsifier: string };
export type FlowStep = Scenario & {
  title: string;
  who: string;
  /** The bot the person is in; absent when they're in a browser. */
  bot?: Bot;
  /** One screen, or two stacked where the step shows both (a chat turn, then the card it returns). */
  screens: StepScreen[];
  /** A real gap, in one sentence: the problem and the fix. */
  friction?: string;
};
/** A flow as a Gherkin Feature: the story in one line, the scenario the whole flow must make true (`done`), then a
 * scenario per step. */
export type Flow = { id: string; title: string; story: string; done: Scenario; steps: FlowStep[] };

/** `flow` is "" for the canvas of every flow; `step` counts from 1. */
export type IndexView = {
  tab: "flows" | "components";
  /** The Components canvas. */
  sub: "web" | "mcp";
  flow: string;
  step: number;
};
export function parseIndexHash(hash: string): IndexView | null;
export function indexHash(view: IndexView): string;
export const DONE_SCENARIO: string;
export function gherkin(flow: Flow): string;
