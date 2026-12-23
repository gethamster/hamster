import { useEffect, useRef } from "react";
import { AppBridge, PostMessageTransport, type McpUiDisplayMode } from "@modelcontextprotocol/ext-apps/app-bridge";
import type { CallToolResult } from "@modelcontextprotocol/client";
import { putOver, shapedResult } from "./mcp-apps-fixtures.mjs";
import type { IndexState, Surface } from "./mcp-apps-index.mjs";
import decidedText from "./mcp-apps-decide-fixtures.json?raw";
/** The view's document as hosts receive it from `resources/read`, with Studio's own origin: the server's `shell`
 * output, pinned by `mcp_apps::tests`. It loads the same versioned bundle Studio serves to ChatGPT and Claude. */
import shell from "./mcp-apps/view-shell.html?raw";
import brandTokens from "./brand-tokens.css?raw";
import componentTheme from "./component-theme.css?raw";
import previewStyles from "./mcp-apps-preview.css?raw";

const fixtures = import.meta.glob<string>("./mcp-apps/fixtures/*.json", { query: "?raw", import: "default", eager: true });
/** decide_proposal's results, as the server test pins them (`mcp_apps::tests`). */
const decided = JSON.parse(decidedText) as Record<string, CallToolResult>;
/** The thread fixtures' shared walkthrough, put in place by `shapedResult`. */
const walkthrough = JSON.parse(fixtures["./mcp-apps/fixtures/walkthrough.json"]);
/** The project the fixtures' Studio links name; the index never opens them. */
const PROJECT = "11111111-1111-4111-8111-111111111111";
/** How long the host waits for a button it was asked to click. */
const ACT_WAIT_MS = 5_000;

/** A fixture's result, with `set` put over it by dotted path into `structuredContent` (`putOver`), as a flow step
 * shows its own copy on a shared fixture. */
function fixture(name: string, set: Record<string, unknown> = {}): CallToolResult {
  const text = fixtures[`./mcp-apps/fixtures/${name}.json`];
  if (!text) throw new Error(`No MCP Apps fixture named ${name}`);
  const result = shapedResult(text, { origin: window.location.origin, project: PROJECT, walkthrough });
  putOver(result.structuredContent, set, name);
  return result;
}

/** The host's answer to a tool call the card makes: a fixture, a decide result, or a call left running. */
function answer(state: IndexState, name: string): Promise<CallToolResult> {
  const reply = state.calls?.[name];
  if (!reply || reply === "hold") return new Promise(() => {});
  if (reply.startsWith("decide:")) return Promise.resolve(decided[reply.slice(7)]);
  return Promise.resolve(fixture(reply));
}

/** Clicks the card's button whose label starts with `label`, once it shows; a card that never shows it is an error. */
async function click(frame: HTMLIFrameElement, label: string, live: () => boolean) {
  const until = Date.now() + ACT_WAIT_MS;
  while (live() && Date.now() < until) {
    const button = [...frame.contentDocument?.querySelectorAll("button") ?? []].find(item => item.textContent?.trim().startsWith(label));
    if (button) { button.click(); return; }
    await new Promise(resolve => setTimeout(resolve, 50));
  }
  if (live()) throw new Error(`The card shows no “${label}” button to click`);
}

/**
 * One MCP Apps card, drawn by the real view in a frame this component hosts as an MCP Apps host would: the host
 * context (theme and display mode, no host styling), the tool's input and its fixture result, and answers to the
 * card's own tool calls. A state's `act` clicks the card's own button, so states like Accepting are the card's. The
 * card is bare: host chrome and fonts are ChatGPT's and Claude's to draw, not ours.
 */
export function McpAppCard({ surface, state, mode, theme, width, fullHeight, set, branded = false }: {
  surface: Surface; state: IndexState; mode: McpUiDisplayMode; theme: "light" | "dark"; width: number | "100%"; fullHeight: number;
  /** Copy put over the state's result fixture (see `fixture`). */
  set?: Record<string, unknown>;
  branded?: boolean;
}) {
  const frame = useRef<HTMLIFrameElement>(null);
  const full = mode === "fullscreen";
  useEffect(() => {
    const element = frame.current;
    if (!element?.contentWindow) return;
    let live = true;
    const tool = { name: surface.tool, inputSchema: { type: "object" as const } };
    const bridge = new AppBridge(null, { name: "studio-mcp-apps-index", version: "1.0.0" }, { openLinks: {}, serverTools: {}, updateModelContext: { text: {} } }, {
      hostContext: {
        theme, locale: navigator.language, platform: "web", displayMode: mode, availableDisplayModes: ["inline", "fullscreen"],
        safeAreaInsets: { top: 0, right: 0, bottom: 0, left: 0 }, containerDimensions: { maxHeight: 6000 }, toolInfo: { tool },
      },
    });
    bridge.onopenlink = async () => ({});
    bridge.onupdatemodelcontext = async () => ({});
    bridge.oncalltool = params => answer(state, params.name);
    bridge.onsizechange = ({ height }) => { if (!full && height !== undefined) element.style.height = `${height}px`; };
    // The index keeps each card in the display it was opened in; its controls change display.
    bridge.onrequestdisplaymode = async () => ({ mode });
    // A card stepped away from mid-handshake closes its bridge, which rejects the sends still pending: nothing to do.
    const closed = () => {};
    bridge.oninitialized = () => {
      bridge.sendToolInput({ arguments: state.input ?? surface.input ?? {} }).catch(closed);
      if (state.cancel) bridge.sendToolCancelled({}).catch(closed);
      if (!state.result) return;
      bridge.sendToolResult(fixture(state.result, set)).then(() => {
        if (state.act) void click(element, state.act.click, () => live);
      }, closed);
    };
    bridge.connect(new PostMessageTransport(element.contentWindow, element.contentWindow)).then(() => {
      if (live) element.srcdoc = branded
        ? shell.replace("<html", `<html class="component-brand" data-card="${surface.id}"`).replace("</head>", `<style>${brandTokens}\n${componentTheme}\n${previewStyles}</style></head>`)
        : shell;
    }, closed);
    return () => { live = false; void bridge.close(); };
  }, [surface, state, mode, theme, set, branded]);
  return <iframe ref={frame} title={`${surface.name}: ${state.label}`} sandbox="allow-scripts allow-same-origin allow-forms"
    className="mcp-app-card-frame" style={{ width, height: full ? fullHeight : 120 }} />;
}
