import { App, applyDocumentTheme, applyHostFonts, applyHostStyleVariables, type McpUiDisplayMode, type McpUiHostContext, type McpUiStyleVariableKey } from "@modelcontextprotocol/ext-apps";
import { cardMeta, cardProject, expandsInPlace, followUpResult, hostRefused, hostShowsTitle, isChatGPTHost, isEntrypoint, inProject, isStudioUrl, toolCancelled, withStructuredContent, type ToolResultLike } from "../mcp-apps-cards.mjs";

/**
 * The only module that talks to the host, through the MCP Apps bridge. The view
 * holds no credential and makes no network calls of its own: data arrives as
 * tool results, and follow-up reads go through the host's `tools/call`.
 */

export type BridgeState = {
  connected: boolean;
  hostContext: McpUiHostContext;
  toolInput: Record<string, unknown> | null;
  toolResult: ToolResultLike | null;
  toolResultVersion: number;
  /** A host request that failed after the card rendered, shown on the card. */
  failure: string;
  /** The view opened from ChatGPT's rail or a deep link and loaded the decisions itself. */
  entrypoint: boolean;
  /** The bridge never reached the host within CONNECT_WAIT_MS, or the host refused it. */
  disconnected: boolean;
};

/** ChatGPT-only extras, feature-detected beside the MCP Apps bridge. */
declare global {
  interface Window {
    openai?: {
      openExternal?: (args: { href: string; redirectUrl?: boolean }) => unknown;
      setOpenInAppUrl?: (args: { href: string }) => void;
      notifyIntrinsicHeight?: (height: number) => void;
    };
  }
}

const MODES: McpUiDisplayMode[] = ["inline", "fullscreen"];
/** Rail and deep-link opens send no tool result; the entrypoint card then reads its own data. */
const ENTRYPOINT_WAIT_MS = 250;
const CONNECT_WAIT_MS = 10_000;

/** Studio's origin: the view's script is served from it. */
export const studioOrigin = new URL(import.meta.url).origin;

const app = new App({ name: "supabuild-cards", version: "1.0.0" }, { availableDisplayModes: MODES }, { autoResize: false });

let state: BridgeState = { connected: false, hostContext: {}, toolInput: null, toolResult: null, toolResultVersion: 0, failure: "", entrypoint: false, disconnected: false };
const listeners = new Set<() => void>();
const teardowns = new Set<() => void>();
let stopSizeNotifications: (() => void) | null = null;

function setState(patch: Partial<BridgeState>) {
  const toolResultVersion = state.toolResultVersion + Number("toolResult" in patch);
  state = { ...state, ...patch, toolResultVersion };
  for (const listener of listeners) listener();
}

/** Inline cards report their height; fullscreen fills the host's frame. */
function followDisplayMode(mode: McpUiDisplayMode | undefined) {
  if (mode === "fullscreen") {
    stopSizeNotifications?.();
    stopSizeNotifications = null;
  } else if (state.connected && !stopSizeNotifications) {
    stopSizeNotifications = app.setupSizeChangedNotifications();
  }
}

/** Studio tokens the card uses and the host's MCP Apps style variable that replaces each, when the host sends it.
 * A host that sends none keeps Studio's own look; `--font-sans` shares its name, so the host's font applies as is. */
const HOST_TOKENS: [studio: string, host: McpUiStyleVariableKey][] = [
  ["--foreground", "--color-text-primary"],
  ["--secondary-foreground", "--color-text-primary"],
  ["--muted-foreground", "--color-text-secondary"],
  ["--border", "--color-border-primary"],
  ["--input", "--color-border-primary"],
  ["--muted", "--color-background-secondary"],
  ["--secondary", "--color-background-secondary"],
  ["--primary", "--color-background-inverse"],
  ["--primary-foreground", "--color-text-inverse"],
  ["--ring", "--color-ring-primary"],
  ["--radius", "--border-radius-lg"],
  ["--sb-button-radius", "--border-radius-md"],
  ["--sb-title", "--font-heading-md-size"],
  ["--sb-title--line-height", "--font-heading-md-line-height"],
  ["--sb-title-weight", "--font-weight-semibold"],
  ["--background", "--color-background-primary"],
];

function applyHostContext(patch: McpUiHostContext) {
  const hostContext = { ...state.hostContext, ...patch };
  const root = document.documentElement;
  // Studio's tokens restyle under .dark; the host's own variables, set inline, take precedence over both themes.
  if (hostContext.theme) {
    root.classList.toggle("dark", hostContext.theme === "dark");
    applyDocumentTheme(hostContext.theme);
  }
  const variables = patch.styles?.variables;
  if (variables) {
    applyHostStyleVariables(variables, root);
    for (const [studio, host] of HOST_TOKENS) if (variables[host]) root.style.setProperty(studio, `var(${host})`);
  }
  if (patch.styles?.css?.fonts) applyHostFonts(patch.styles.css.fonts);
  if (hostContext.locale) root.lang = hostContext.locale;
  const insets = hostContext.safeAreaInsets;
  if (insets) for (const side of ["top", "right", "bottom", "left"] as const) root.style.setProperty(`--sb-safe-${side}`, `${insets[side] ?? 0}px`);
  setState({ hostContext });
  followDisplayMode(hostContext.displayMode);
}

// Until the host says its theme (or if it never connects), follow the system's.
document.documentElement.classList.toggle("dark", window.matchMedia("(prefers-color-scheme: dark)").matches);

app.ontoolinput = params => setState({ toolInput: params.arguments ?? null });
// Every result the view reads comes through here or `callTool`, with its structuredContent restored from its JSON
// text when the host dropped it.
app.ontoolresult = result => setState({ toolResult: withStructuredContent(result), failure: "" });
// A cancelled call sends no result: the card leaves its skeleton for a cancelled state that opens Studio.
app.ontoolcancelled = () => { if (!state.toolResult) setState({ toolResult: toolCancelled(studioOrigin), failure: "" }); };
app.onhostcontextchanged = patch => applyHostContext(patch);
/** Runs a host request; a rejection becomes the card's failure notice instead of an unhandled error. */
function guard<T>(request: Promise<T>): Promise<T | undefined> {
  return request.catch(error => {
    console.warn("The host refused a request from the card.", error);
    setState({ failure: "The host couldn’t complete that. Try again." });
    return undefined;
  });
}

window.addEventListener("unhandledrejection", event => {
  event.preventDefault();
  console.warn("The card hit an unexpected error.", event.reason);
  setState({ failure: "This card couldn’t finish that action. Try again." });
});

app.onteardown = async () => {
  for (const teardown of teardowns) teardown();
  teardowns.clear();
  stopSizeNotifications?.();
  stopSizeNotifications = null;
  return {};
};

export const bridge = {
  getState: (): BridgeState => state,

  subscribe(listener: () => void): () => void {
    listeners.add(listener);
    return () => { listeners.delete(listener); };
  },

  /** Connects to the host. A refusal, or no answer within CONNECT_WAIT_MS, shows the card's error state; a late connection still recovers. */
  async connect(): Promise<void> {
    const wait = window.setTimeout(() => { if (!state.connected) setState({ disconnected: true }); }, CONNECT_WAIT_MS);
    try {
      await app.connect();
    } catch (error) {
      console.warn("The card could not connect to its host.", error);
      setState({ disconnected: true });
      return;
    } finally {
      window.clearTimeout(wait);
    }
    setState({ connected: true, disconnected: false });
    applyHostContext(app.getHostContext() ?? {});
    window.setTimeout(() => {
      if (!isEntrypoint(bridge.toolName(), state.toolInput, state.toolResult)) return;
      void bridge.callTool("open_decisions", {}).then(result => { if (!state.toolResult) setState({ toolResult: result, entrypoint: true }); });
    }, ENTRYPOINT_WAIT_MS);
  },

  /** Calls a server tool through the host, in the project the card shown is from. Error results return as they are. */
  async callTool(name: string, args: Record<string, unknown>): Promise<ToolResultLike> {
    try {
      const result = await app.callServerTool({ name, arguments: inProject(name, args, cardProject(state.toolResult)) });
      return withStructuredContent(result);
    } catch (error) {
      console.warn(`The host could not run ${name}.`, error);
      return hostRefused();
    }
  },

  /** Shows a newer result the card fetched itself (a poll or an answer), keeping the card's kind and Studio link. */
  showFollowUp(result: ToolResultLike) {
    setState({ toolResult: followUpResult(state.toolResult, result), failure: "" });
  },

  /** Whether a list's Show all grows the card in place (`expandsInPlace`). */
  expandsInPlace(): boolean {
    return expandsInPlace(state.hostContext);
  },

  canExpand(): boolean {
    const modes = state.hostContext.availableDisplayModes;
    return !!modes?.includes("fullscreen") && state.hostContext.displayMode !== "fullscreen";
  },

  async expand(): Promise<void> {
    const result = await guard(app.requestDisplayMode({ mode: "fullscreen" }));
    if (result) applyHostContext({ displayMode: result.mode });
  },

  /** Whether the host shows the view fullscreen now. */
  isFullscreen(): boolean {
    return state.hostContext.displayMode === "fullscreen";
  },

  /** The host's locale for dates ("Nov 5"), when it sends one. */
  locale(): string | undefined {
    return state.hostContext.locale;
  },

  /** Replaces what the model knows about this card. Always sent: an update overwrites the last one. */
  async updateModelContext(text: string): Promise<void> {
    if (!app.getHostCapabilities()?.updateModelContext) return;
    await guard(app.updateModelContext({ content: [{ type: "text", text }] }));
  },

  /** Opens a Studio page. On ChatGPT a Studio URL skips the link prompt through openExternal; anything else, and every
   * other host, goes through ui/open-link. */
  async open(url: string): Promise<void> {
    if (!url) return;
    const openai = window.openai;
    if (isStudioUrl(url, studioOrigin) && isChatGPTHost(openai) && openai?.openExternal) {
      await guard(Promise.resolve().then(() => openai.openExternal?.({ href: url, redirectUrl: false })));
      return;
    }
    await guard(app.openLink({ url }));
  },

  /** Points ChatGPT's fullscreen "Open in" button at the card's main Studio page. */
  setOpenInAppUrl(href: string) {
    if (href && isStudioUrl(href, studioOrigin)) window.openai?.setOpenInAppUrl?.({ href });
  },

  /** The tool that opened the view, when the host says; entrypoint opens may not. */
  toolName(): string {
    return state.hostContext.toolInfo?.tool.name ?? (state.entrypoint ? "open_decisions" : "");
  },

  /** ChatGPT is recognised by its own `window.openai` extras, not by a host's `window.openai` shim. */
  isChatGPT(): boolean {
    return isChatGPTHost(window.openai);
  },

  /** The card's title as the server declares it, else the opening tool's title; empty when the host already shows it. */
  title(): string {
    if (hostShowsTitle(state.hostContext, state.entrypoint, bridge.isChatGPT())) return "";
    return cardMeta(state.toolResult).title || (state.hostContext.toolInfo?.tool.title ?? "");
  },

  /** Tells ChatGPT the first paint's height before the bridge connects, so the frame starts at the card's size. */
  reportFirstHeight() {
    if (!window.openai?.notifyIntrinsicHeight) return;
    const root = document.documentElement;
    const height = root.style.height;
    root.style.height = "max-content";
    const measured = Math.ceil(root.getBoundingClientRect().height);
    root.style.height = height;
    window.openai.notifyIntrinsicHeight(measured);
  },

  /** Registers cleanup for the host's teardown (polling timers). */
  onTeardown(callback: () => void): () => void {
    teardowns.add(callback);
    return () => { teardowns.delete(callback); };
  },
};
