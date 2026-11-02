// The same steps render the Settings tabs and /skill.md.

// Matches the name System MCP reports to clients in its server info.
export const agentServerName = "system";

/** Served at the origin root as text/markdown, per the skill.md convention for agent instructions. */
export const connectSkillPath = "/skill.md";
export const agentMessage = url => `Add this MCP server: ${url}`;
/** The prompt names the origin serving this page, which also serves the guide. */
export const setupPrompt = origin => `Read ${origin}${connectSkillPath} and follow the instructions to connect to my workspace.`;

/** Whether MCP clients may register themselves. Discovery failing leaves it unknown (null), so the page still loads. */
export async function discoverClientRegistration(loadMetadata) {
  try { return Boolean((await loadMetadata())?.registration_endpoint); } catch { return null; }
}

export const signInStep = "Sign in to the MCP server:";
const addStep = "Add the MCP server:";
const copyCommand = "Copy command";

export const agentClients = [
  {
    value: "claude-code", label: "Claude Code", provider: "claude",
    add: addStep, command: url => `claude mcp add --transport http ${agentServerName} ${url}`, copyLabel: copyCommand,
    signIn: `open \`/mcp\` and select \`${agentServerName}\`.`,
  },
  {
    value: "cursor", label: "Cursor", provider: null,
    add: addStep, copyLabel: "Copy config",
    command: url => JSON.stringify({ mcpServers: { [agentServerName]: { url } } }, null, 2),
    // Cursor's MCP install link adds the server; the config is for adding it by hand.
    openFallback: "Or add this to `.cursor/mcp.json`:",
    open: url => `cursor://anysphere.cursor-deeplink/mcp/install?name=${agentServerName}&config=${btoa(JSON.stringify({ url }))}`,
    signIn: `follow Cursor's sign-in prompt for \`${agentServerName}\`.`,
  },
  {
    value: "codex", label: "Codex", provider: "openai",
    add: addStep, command: url => `codex mcp add ${agentServerName} --url ${url}`, copyLabel: copyCommand,
    signIn: `follow the sign-in page Codex opens, or run \`codex mcp login ${agentServerName}\`.`,
  },
  {
    value: "grok-bot", label: "Grok Bot", provider: "grok",
    // Grok Bot calls MCP servers from xAI's cloud, so it needs a public HTTPS URL.
    cloud: true,
    add: "Send your Grok Bot this message:", command: agentMessage, copyLabel: "Copy message",
    // In the guide the reader is Grok Bot itself, so it adds the server rather than messaging itself.
    guideAdd: url => `Add \`${url}\` as a custom remote MCP server named \`${agentServerName}\`.`,
    signIn: "select Authorize on the consent page.",
  },
  {
    value: "opencode", label: "OpenCode", provider: null,
    add: addStep, command: url => `opencode mcp add ${agentServerName} --url ${url}`, copyLabel: copyCommand,
    signIn: `run \`opencode mcp auth ${agentServerName}\`.`,
  },
];

export const cloudUnreachable = label =>
  `${label} connects from the cloud, so it can't reach this local instance. Use it with a hosted workspace, or pick ${
    agentClients.filter(client => !client.cloud).map(client => client.label).join(", ").replace(/, ([^,]*)$/, " or $1")} here.`;

/** Whether a cloud-hosted agent can call this MCP URL: public HTTPS, not a loopback, link-local or private address. */
export function reachableFromCloud(url) {
  let parsed;
  try { parsed = new URL(url); } catch { return false; }
  const host = parsed.hostname.toLowerCase().replace(/^\[|\]$/g, "");
  if (parsed.protocol !== "https:" || host === "localhost" || host.endsWith(".localhost") || host.endsWith(".local")) return false;
  if (host.includes(":")) return !(host === "::1" || /^(fc|fd|fe80)/.test(host));
  const octets = host.match(/^(\d+)\.(\d+)\.\d+\.\d+$/);
  if (!octets) return true;
  const [a, b] = [Number(octets[1]), Number(octets[2])];
  return !(a === 0 || a === 10 || a === 127 || (a === 169 && b === 254) || (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168));
}

const mcpUrlPlaceholder = "<MCP_URL>";
const fence = text => `   \`\`\`\n${text.split("\n").map(line => `   ${line}`).join("\n")}\n   \`\`\``;

/** The agent-readable guide behind the setup prompt, served as /skill.md. It has no instance URL baked in. */
export function connectGuide() {
  const sections = agentClients.map(client => [
    `### ${client.label}`,
    "",
    ...(client.cloud ? [`${client.label} connects from the cloud, so it needs a public HTTPS MCP URL. If \`${mcpUrlPlaceholder}\` is on \`localhost\`, \`127.0.0.1\`, \`::1\`, a \`.local\` host or a private IP address, tell the user ${client.label} can't reach this instance and stop.`, ""] : []),
    ...(client.guideAdd ? [`1. ${client.guideAdd(mcpUrlPlaceholder)}`] : [
      `1. ${client.openFallback ? client.openFallback.replace(/^Or add/, "Add") : client.add}`,
      "",
      fence(client.command(mcpUrlPlaceholder)),
    ]),
    `2. ${signInStep} ask the user to ${client.signIn}`,
  ].join("\n"));
  return [
    "---",
    "name: connect-workspace",
    // Quoted: an unquoted ": " inside a YAML value doesn't parse.
    'description: "Connect your coding agent to a workspace over MCP: add the MCP server, then sign in."',
    "---",
    "",
    "# Connect this workspace",
    "",
    "Skip any step that is already done. Follow only the section for the agent you are running in.",
    "",
    "## Find the MCP URL",
    "",
    `Fetch \`/.well-known/oauth-protected-resource/mcp\` on the origin you fetched this guide from. Its \`resource\` value is the MCP URL. Use it wherever this guide says \`${mcpUrlPlaceholder}\`.`,
    "",
    `## Add the \`${agentServerName}\` MCP server`,
    "",
    sections.join("\n\n"),
    "",
    "## Check the connection",
    "",
    `Once the user has signed in, call \`threads_list\` on the \`${agentServerName}\` server. Then tell the user what you can do with this workspace.`,
    "",
    `If the \`${agentServerName}\` tools aren't available yet, ask the user to restart the agent, then call \`threads_list\`.`,
    "",
  ].join("\n");
}

const storageKey = userId => `agent-setup:${userId}`;
export function rememberedAgent(userId, storage = globalThis.localStorage) {
  try {
    const value = storage?.getItem(storageKey(userId));
    return agentClients.some(client => client.value === value) ? value : agentClients[0].value;
  } catch { return agentClients[0].value; }
}
export function rememberAgent(userId, value, storage = globalThis.localStorage) {
  try { storage?.setItem(storageKey(userId), value); } catch { /* Private mode: the pick lasts this visit. */ }
}
