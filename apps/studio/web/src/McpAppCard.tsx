import { useEffect, useRef } from "react";
import { AppBridge, PostMessageTransport, type McpUiDisplayMode } from "@modelcontextprotocol/ext-apps/app-bridge";
import type { CallToolResult } from "@modelcontextprotocol/client";
import { hostChrome, hostStyles, type HostShape } from "./mcp-apps-hosts";
import { shapedResult } from "./mcp-apps-fixtures.mjs";
import type { IndexState, Surface } from "./mcp-apps-index.mjs";
import decidedText from "./mcp-apps-decide-fixtures.json?raw";
/** The view's document as hosts receive it from `resources/read`, with Studio's own origin: the server's `shell`
 * output, pinned by `mcp_apps::tests`. It loads the same versioned bundle Studio serves to ChatGPT and Claude. */
import shell from "./mcp-apps/view-shell.html?raw";

const fixtures = import.meta.glob<string>("./mcp-apps/fixtures/*.json", { query: "?raw", import: "default", eager: true });
/** decide_proposal's results, as the server test pins them (`mcp_apps::tests`). */
const decided = JSON.parse(decidedText) as Record<string, CallToolResult>;
/** The project the fixtures' Studio links name; the index never opens them. */
const PROJECT = "11111111-1111-4111-8111-111111111111";
/** How long the host waits for a button it was asked to click. */
const ACT_WAIT_MS = 5_000;

function fixture(name: string): CallToolResult {
  const text = fixtures[`./mcp-apps/fixtures/${name}.json`];
  if (!text) throw new Error(`No MCP Apps fixture named ${name}`);
  const walkthrough = JSON.parse(fixtures["./mcp-apps/fixtures/walkthrough.json"]);
  return shapedResult(text, { origin: window.location.origin, project: PROJECT, walkthrough });
}

/** The host's answer to a tool call the card makes: a fixture, a decide result, or a call left running. */
function answer(state: IndexState, name: string): Promise<CallToolResult> {
  const reply = state.calls?.[name];
  if (!reply || reply === "hold") return new Promise(() => {});
  if (reply.startsWith("decide:")) return Promise.resolve(decided[reply.slice(7)]);
  return Promise.resolve(fixture(reply));
}

/** Clicks the card's button whose label starts with `label`, once it shows. */
async function click(frame: HTMLIFrameElement, label: string, live: () => boolean) {
  const until = Date.now() + ACT_WAIT_MS;
  while (live() && Date.now() < until) {
    const button = [...frame.contentDocument?.querySelectorAll("button") ?? []].find(item => item.textContent?.trim().startsWith(label));
    if (button) { button.click(); return; }
    await new Promise(resolve => setTimeout(resolve, 50));
  }
}

/**
 * One MCP Apps card, drawn by the real view in a frame this component hosts as an MCP Apps host would: the host
 * context (theme, display mode, Claude's style variables), the tool's input and its fixture result, and answers to the
 * card's own tool calls. A state's `act` clicks the card's own button, so states like Accepting are the card's.
 */
export function McpAppCard({ surface, state, host, mode, theme, width, fullHeight, onExpand }: {
  surface: Surface; state: IndexState; host: HostShape; mode: McpUiDisplayMode; theme: "light" | "dark"; width: number;
  fullHeight: number; onExpand?: () => void;
}) {
  const frame = useRef<HTMLIFrameElement>(null);
  // The latest handler, so a parent re-render doesn't re-host the card.
  const expand = useRef(onExpand);
  expand.current = onExpand;
  const full = mode === "fullscreen";
  useEffect(() => {
    const element = frame.current;
    if (!element?.contentWindow) return;
    let live = true;
    const tool = { name: surface.tool, inputSchema: { type: "object" as const } };
    const bridge = new AppBridge(null, { name: "studio-mcp-apps-index", version: "1.0.0" }, { openLinks: {}, serverTools: {}, updateModelContext: { text: {} } }, {
      hostContext: {
        theme, locale: "en-US", platform: "web", displayMode: mode, availableDisplayModes: ["inline", "fullscreen"],
        safeAreaInsets: { top: 0, right: 0, bottom: 0, left: 0 }, containerDimensions: { maxHeight: 6000 }, toolInfo: { tool },
        ...hostStyles(host, theme),
      },
    });
    bridge.onopenlink = async () => ({});
    bridge.onupdatemodelcontext = async () => ({});
    bridge.oncalltool = params => answer(state, params.name);
    bridge.onsizechange = ({ height }) => { if (!full && height !== undefined) element.style.height = `${height}px`; };
    bridge.onrequestdisplaymode = async () => { expand.current?.(); return { mode }; };
    // A card stepped away from mid-handshake closes its bridge, which rejects the sends still pending: nothing to do.
    const closed = () => {};
    bridge.oninitialized = () => {
      bridge.sendToolInput({ arguments: state.input ?? surface.input ?? {} }).catch(closed);
      if (state.cancel) bridge.sendToolCancelled({}).catch(closed);
      if (!state.result) return;
      bridge.sendToolResult(fixture(state.result)).then(() => {
        if (state.act) void click(element, state.act.click, () => live);
      }, closed);
    };
    bridge.connect(new PostMessageTransport(element.contentWindow, element.contentWindow)).then(() => {
      if (live) element.srcdoc = shell;
    }, closed);
    return () => { live = false; void bridge.close(); };
  }, [surface, state, host, mode, theme, full]);
  const { background, edge } = hostChrome(host, theme);
  return <div className="mcp-app-card-canvas" data-mode={mode} style={{ background }}>
    <iframe ref={frame} title={`${surface.name}: ${state.label}`} sandbox="allow-scripts allow-same-origin allow-forms"
      className="mcp-app-card-frame" style={{ width, height: full ? fullHeight : 120, borderColor: edge }} />
  </div>;
}
