export type Axis = "host" | "mode" | "theme" | "width";
export const AXES: Record<Axis, [id: string, label: string][]>;

export type Rule = { id: string; rule: string; why: string; source: string; linear?: string };
export type LinearPrinciple = { id: string; rule: string; quote: string; url: string };
export type Slot = { slot: string; holds: string; never: string };
export type Deviation = { state?: string; rule: string; note: string };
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
  job: string;
  input?: Record<string, unknown>;
  actions: [state: string, actions: string][];
  states: IndexState[];
  deviates?: Deviation[];
};

export const SOURCES: Record<string, string>;
export const LINEAR: LinearPrinciple[];
export const RULES: Rule[];
export const ANATOMY: Slot[];
export const DISCLOSURE: { inline: string[]; fullscreen: string[]; source: string };
export const VOCABULARY: { kind: string; word: string; meaning: string; where: string }[];
export const TOKENS: { use: string; token: string }[];
export const OPEN_DECISIONS: { id: string; question: string; today: string }[];
export const SURFACES: Surface[];

export type JourneyCell = { card: string } | { event: string } | { text: string; observed: string } | { gap: string; test: string } | null;
export const JOURNEY: { steps: string[]; rows: { id: "card" | "dots" | "text"; name: string; note?: string; test?: string; cells: JourneyCell[] }[] };

/** `surface` is "" when no surface is open. */
export type IndexView = {
  surface: string;
  state: string;
  rules: boolean;
  host: "chatgpt" | "claude";
  mode: "inline" | "fullscreen";
  theme: "light" | "dark";
  width: string;
};
export function parseIndexHash(hash: string): IndexView | null;
export function indexHash(view: IndexView): string;
