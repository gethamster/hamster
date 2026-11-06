import {
  AppBridge,
  PostMessageTransport,
  RESOURCE_MIME_TYPE,
  getToolUiResourceUri,
  type McpUiHostContext,
  type McpUiResourceCsp,
  type McpUiTheme,
} from "@modelcontextprotocol/ext-apps/app-bridge";
import { Client, StreamableHTTPClientTransport, type CallToolResult } from "@modelcontextprotocol/client";

/**
 * A minimal MCP Apps host: host page -> sandbox proxy on its own origin (CSP from the resource's
 * _meta.ui.csp) -> the view document. It talks to a real Studio MCP through the harness proxy,
 * which holds the OAuth bearer. `host` picks the shape: chatgpt (no style variables), claude
 * (claude.ai's style variables, from its MCP Apps design guidelines) or desktop (Claude Desktop:
 * the same variables, and tool results handed to the view without structuredContent).
 *
 * Query: tool, args (JSON), theme (light|dark), mode (inline|fullscreen), mcp (seeded|empty|claude|scratch),
 * host (chatgpt|claude|desktop; platform is "desktop" for desktop, else "web"),
 * result (a fixture name under /fixtures/, delivered as the tool result instead of calling the tool),
 * reject (tool names whose view calls the host answers with a bare JSON-RPC error, as ChatGPT
 * answers any `isError` result, without calling Studio), rejectOnce (the same for only the first
 * call of each named tool, like a brief outage), replies (JSON: tool name → the results its next
 * calls get, in order, each a fixture name or a result, without calling Studio).
 * Outcomes land in #host-* elements and body[data-status] for the harness to assert on; #host-calls
 * lists every tool call the view made, with its arguments.
 */

declare const __HARNESS_ORIGINS__: { host: string; sandbox: string; seeded: string; empty: string; claude: string; scratch: string };
const ORIGINS = __HARNESS_ORIGINS__;

const $ = (id: string) => {
  const el = document.getElementById(id);
  if (!el) throw new Error(`Missing #${id}`);
  return el;
};

const params = new URLSearchParams(location.search);
const toolName = params.get("tool") ?? "open_decisions";
const toolArgs = JSON.parse(params.get("args") ?? "{}") as Record<string, unknown>;
let theme: McpUiTheme = params.get("theme") === "dark" ? "dark" : "light";
const initialMode = params.get("mode") === "fullscreen" ? "fullscreen" : "inline";
const fixture = params.get("result");
const mcp = params.get("mcp");
const mcpOrigin = mcp === "empty" ? ORIGINS.empty : mcp === "claude" ? ORIGINS.claude : mcp === "scratch" ? ORIGINS.scratch : ORIGINS.seeded;
const shape = params.get("host");
const hostShape = shape === "desktop" || shape === "claude" ? shape : "chatgpt";
const rejected = new Set((params.get("reject") ?? "").split(",").filter(Boolean));
const rejectOnce = new Set((params.get("rejectOnce") ?? "").split(",").filter(Boolean));
const replies = JSON.parse(params.get("replies") ?? "{}") as Record<string, (string | CallToolResult)[]>;
const calls: { name: string; arguments: unknown }[] = [];
const fixtureResult = async (name: string) => (await fetch(`/fixtures/${encodeURIComponent(name)}.json`)).json();
document.body.dataset.displayMode = initialMode;
document.documentElement.dataset.theme = theme;
document.documentElement.dataset.host = hostShape;
$("display-mode").textContent = initialMode;
const iframe = $("app-frame") as HTMLIFrameElement;

function setStatus(status: string): void {
  $("host-status").textContent = status;
  document.body.dataset.status = status;
}

async function readUiResource(client: Client, uri: string): Promise<{ html: string; csp: McpUiResourceCsp | undefined }> {
  const { contents } = await client.readResource({ uri });
  const content = contents[0];
  if (!content || contents.length !== 1) throw new Error(`Expected one content item for ${uri}`);
  if (content.mimeType !== RESOURCE_MIME_TYPE) throw new Error(`Unsupported MIME type ${content.mimeType}`);
  const html = "text" in content ? content.text : atob(content.blob);
  const meta = content._meta as { ui?: { csp?: McpUiResourceCsp } } | undefined;
  return { html, csp: meta?.ui?.csp };
}

function loadSandbox(csp: McpUiResourceCsp | undefined): Promise<void> {
  iframe.setAttribute("sandbox", "allow-scripts allow-same-origin allow-forms");
  const { promise: ready, resolve } = Promise.withResolvers<void>();
  const onMessage = (event: MessageEvent) => {
    if (event.source === iframe.contentWindow && event.data?.method === "ui/notifications/sandbox-proxy-ready") {
      window.removeEventListener("message", onMessage);
      resolve();
    }
  };
  window.addEventListener("message", onMessage);
  const url = new URL("/sandbox.html", ORIGINS.sandbox);
  if (csp) url.searchParams.set("csp", JSON.stringify(csp));
  iframe.src = url.href;
  return ready;
}

/** Claude's color style variables, light and dark, from claude.com's MCP Apps design guidelines. */
const CLAUDE_COLORS: Record<string, [light: string, dark: string]> = {
  "--color-background-primary": ["#FFFFFF", "#30302E"],
  "--color-background-secondary": ["#F5F4ED", "#262624"],
  "--color-background-tertiary": ["#FAF9F5", "#141413"],
  "--color-background-inverse": ["#141413", "#FAF9F5"],
  "--color-background-info": ["#D6E4F6", "#253E5F"],
  "--color-background-danger": ["#F7ECEC", "#602A28"],
  "--color-background-success": ["#E9F1DC", "#1B4614"],
  "--color-background-warning": ["#F6EEDF", "#483A0F"],
  "--color-text-primary": ["#141413", "#FAF9F5"],
  "--color-text-secondary": ["#3D3D3A", "#C2C0B6"],
  "--color-text-tertiary": ["#73726C", "#9C9A92"],
  "--color-text-inverse": ["#FFFFFF", "#141413"],
  "--color-text-info": ["#3266AD", "#80AADD"],
  "--color-text-danger": ["#7F2C28", "#EE8884"],
  "--color-text-success": ["#265B19", "#7AB948"],
  "--color-text-warning": ["#5A4815", "#D1A041"],
  "--color-border-primary": ["rgb(31 30 29 / 40%)", "rgb(222 220 209 / 40%)"],
  "--color-border-secondary": ["rgb(31 30 29 / 30%)", "rgb(222 220 209 / 30%)"],
  "--color-border-tertiary": ["rgb(31 30 29 / 15%)", "rgb(222 220 209 / 15%)"],
  "--color-ring-primary": ["rgb(20 20 19 / 70%)", "rgb(250 249 245 / 70%)"],
};
/** Claude's font family, heading size and weight, radius and border width variables, the same in both themes. */
const CLAUDE_SHAPES: Record<string, string> = {
  "--font-heading-md-size": "16px",
  "--font-heading-md-line-height": "1.4",
  "--font-weight-semibold": "600",
  "--font-sans": "Anthropic Sans, sans-serif",
  "--border-radius-sm": "6px",
  "--border-radius-md": "8px",
  "--border-radius-lg": "10px",
  "--border-radius-xl": "12px",
  "--border-width-regular": "0.5px",
};

/** The host context's `styles` for a theme: Claude's variables for claude and desktop, none for chatgpt. */
function withStyles(forTheme: McpUiTheme): Pick<McpUiHostContext, "styles"> {
  if (hostShape === "chatgpt") return {};
  const colors = Object.fromEntries(Object.entries(CLAUDE_COLORS).map(([name, pair]) => [name, pair[forTheme === "dark" ? 1 : 0]]));
  return { styles: { variables: { ...colors, ...CLAUDE_SHAPES } as NonNullable<McpUiHostContext["styles"]>["variables"] } };
}

/** Claude Desktop hands the view a tool result without structuredContent; the view reads the JSON text instead. */
function asHost(result: CallToolResult): CallToolResult {
  if (hostShape !== "desktop") return result;
  const { structuredContent: _, ...rest } = result;
  return rest;
}

async function main(): Promise<void> {
  const client = new Client({ name: "supabuild-harness-host", version: "0.0.0" });
  await client.connect(new StreamableHTTPClientTransport(new URL("/mcp", mcpOrigin)));

  const { tools } = await client.listTools();
  const tool = tools.find((candidate) => candidate.name === toolName);
  if (!tool) throw new Error(`Server has no ${toolName}`);
  const uri = getToolUiResourceUri(tool);
  if (!uri) throw new Error(`${toolName} has no _meta.ui.resourceUri`);

  const resource = await readUiResource(client, uri);
  $("resource-uri").textContent = uri;
  $("resource-csp").textContent = JSON.stringify(resource.csp ?? null);
  await loadSandbox(resource.csp);

  const bridge = new AppBridge(
    client,
    { name: "supabuild-harness-host", version: "0.0.0" },
    { openLinks: {}, serverTools: {}, updateModelContext: { text: {} } },
    {
      hostContext: {
        theme,
        locale: "en-US",
        platform: hostShape === "desktop" ? "desktop" : "web",
        displayMode: initialMode,
        availableDisplayModes: ["inline", "fullscreen"],
        safeAreaInsets: { top: 0, right: 0, bottom: 0, left: 0 },
        containerDimensions: { maxHeight: 6000 },
        toolInfo: { tool },
        ...withStyles(theme),
      },
    },
  );

  bridge.onopenlink = async ({ url }) => {
    $("opened-links").textContent += `${url}\n`;
    return {};
  };
  bridge.onupdatemodelcontext = async (update) => {
    const text = (update.content ?? []).flatMap((block) => (block.type === "text" ? [block.text] : [])).join("\n");
    $("model-context").textContent = text;
    return {};
  };
  bridge.onsizechange = ({ height }) => {
    if (height !== undefined && document.body.dataset.displayMode !== "fullscreen") iframe.style.height = `${height}px`;
  };
  bridge.onrequestdisplaymode = async ({ mode }) => {
    const next = mode === "fullscreen" ? "fullscreen" : "inline";
    document.body.dataset.displayMode = next;
    $("display-mode").textContent = next;
    bridge.sendHostContextChange({ displayMode: next });
    return { mode: next };
  };

  $("toggle-theme").addEventListener("click", () => {
    theme = theme === "dark" ? "light" : "dark";
    document.documentElement.dataset.theme = theme;
    bridge.sendHostContextChange({ theme, ...withStyles(theme) });
  });

  const { promise: initialized, resolve: onInitialized } = Promise.withResolvers<void>();
  bridge.oninitialized = () => onInitialized();
  await bridge.connect(new PostMessageTransport(iframe.contentWindow!, iframe.contentWindow!));
  // connect() points tools/call at the client; the rejection and reply knobs, the call log and Desktop's result shape
  // wrap that forwarding.
  bridge.oncalltool = async (call) => {
    calls.push({ name: call.name, arguments: call.arguments ?? {} });
    $("host-calls").textContent = JSON.stringify(calls);
    if (rejected.has(call.name) || rejectOnce.delete(call.name)) throw new Error(`{"detail":"Error calling MCP tool ${call.name}"}`);
    const reply = replies[call.name]?.shift();
    if (reply !== undefined) return asHost((typeof reply === "string" ? await fixtureResult(reply) : reply) as CallToolResult);
    return asHost((await client.callTool(call)) as CallToolResult);
  };
  await bridge.sendSandboxResourceReady({ html: resource.html, ...(resource.csp ? { csp: resource.csp } : {}) });
  await initialized;

  bridge.sendToolInput({ arguments: toolArgs });
  const result = fixture ? await fixtureResult(fixture) : await client.callTool({ name: toolName, arguments: toolArgs });
  $("tool-text").textContent = (result.content as { type: string; text?: string }[])
    .flatMap((block) => (block.type === "text" && block.text ? [block.text] : []))
    .join("\n");
  $("tool-meta").textContent = JSON.stringify((result._meta as Record<string, unknown> | undefined)?.["supabuild/card"] ?? null);
  await bridge.sendToolResult(asHost(result as CallToolResult));
  setStatus("ready");
}

main().catch((error: unknown) => {
  $("host-error").textContent = error instanceof Error ? (error.stack ?? error.message) : String(error);
  setStatus("failed");
});
