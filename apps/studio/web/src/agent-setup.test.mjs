import test from "node:test";
import assert from "node:assert/strict";
import { agentClients, cloudUnreachable, connectGuide, discoverClientRegistration, reachableFromCloud, rememberAgent, rememberedAgent, setupPrompt } from "./agent-setup.mjs";
import { connectSkillPlugin } from "./connect-skill-plugin.mjs";

const url = "https://studio.example.com/mcp";
const client = value => agentClients.find(item => item.value === value);

test("agents follow the install docs order", () => {
  assert.deepEqual(agentClients.map(item => item.label), ["Claude Code", "Cursor", "Codex", "Grok Bot", "OpenCode"]);
});

test("each agent gets its own setup for the instance URL", () => {
  assert.equal(client("claude-code").command(url), `claude mcp add --transport http system ${url}`);
  assert.deepEqual(JSON.parse(client("cursor").command(url)), { mcpServers: { system: { url } } });
  assert.equal(client("codex").command(url), `codex mcp add system --url ${url}`);
  assert.equal(client("grok-bot").command(url), `Add this MCP server: ${url}`);
  assert.equal(client("opencode").command(url), `opencode mcp add system --url ${url}`);
});

test("Cursor's install link carries the server URL", () => {
  const link = new URL(client("cursor").open(url));
  assert.equal(link.protocol, "cursor:");
  assert.equal(link.searchParams.get("name"), "system");
  assert.deepEqual(JSON.parse(atob(link.searchParams.get("config"))), { url });
});

test("the setup prompt points the agent at the skill.md on the page's own origin", () => {
  assert.equal(setupPrompt("http://localhost:28766"), "Read http://localhost:28766/skill.md and follow the instructions to connect to my workspace.");
});

test("client registration is unknown, not an error, when discovery fails", async () => {
  assert.equal(await discoverClientRegistration(async () => ({ registration_endpoint: "https://studio.example.com/oauth/register" })), true);
  assert.equal(await discoverClientRegistration(async () => ({})), false);
  assert.equal(await discoverClientRegistration(async () => { throw new Error("Request failed (502)"); }), null);
});

test("the connect guide is a skill built from the same steps as the tabs", () => {
  const guide = connectGuide();
  assert.ok(guide.startsWith('---\nname: connect-workspace\ndescription: "Connect your coding agent to a workspace over MCP: add the MCP server, then sign in."\n---\n'));
  for (const client of agentClients) {
    assert.ok(guide.includes(`### ${client.label}`), client.label);
    const step = client.guideAdd ? client.guideAdd("<MCP_URL>") : client.command("<MCP_URL>").split("\n").map(line => `   ${line}`).join("\n");
    assert.ok(guide.includes(step), client.label);
  }
  assert.ok(guide.includes("1. Add `<MCP_URL>` as a custom remote MCP server named `system`."), "Grok Bot adds the server itself.");
  assert.doesNotMatch(guide, /Send your Grok Bot/);
  assert.doesNotMatch(guide, /MCP Server/);
  assert.match(guide, /oauth-protected-resource\/mcp/);
  assert.match(guide, /If the `system` tools aren't available yet, ask the user to restart the agent, then call `threads_list`\./);
  assert.match(guide, /^[\x09\x0a\x20-\x7e]*$/, "Served without a charset in production, so ASCII only.");
});

test("the build emits skill.md", () => {
  const emitted = [];
  connectSkillPlugin().generateBundle.call({ emitFile: file => emitted.push(file) });
  assert.deepEqual(emitted, [{ type: "asset", fileName: "skill.md", source: connectGuide() }]);
});

test("the picked agent is remembered per person and unknown values fall back", () => {
  const values = new Map();
  const storage = { getItem: key => values.get(key) ?? null, setItem: (key, value) => values.set(key, value) };
  assert.equal(rememberedAgent("a", storage), "claude-code");
  rememberAgent("a", "codex", storage);
  assert.equal(rememberedAgent("a", storage), "codex");
  assert.equal(rememberedAgent("b", storage), "claude-code");
  values.set("agent-setup:a", "devin");
  assert.equal(rememberedAgent("a", storage), "claude-code");
});

test("cloud agents only get setup steps for a public HTTPS URL", () => {
  for (const url of ["http://localhost:28765/mcp", "https://localhost/mcp", "https://127.0.0.1/mcp", "https://[::1]/mcp", "https://studio.local/mcp",
    "https://10.0.0.5/mcp", "https://172.20.1.1/mcp", "https://192.168.1.10/mcp", "https://169.254.1.1/mcp", "http://studio.example.com/mcp"]) {
    assert.equal(reachableFromCloud(url), false, url);
  }
  for (const url of ["https://studio.example.com/mcp", "https://172.32.0.1/mcp", "https://8.8.8.8/mcp"]) assert.equal(reachableFromCloud(url), true, url);
  assert.deepEqual(agentClients.filter(client => client.cloud).map(client => client.label), ["Grok Bot"]);
  assert.equal(cloudUnreachable("Grok Bot"), "Grok Bot connects from the cloud, so it can't reach this local instance. Use it with a hosted workspace, or pick Claude Code, Cursor, Codex or OpenCode here.");
});
