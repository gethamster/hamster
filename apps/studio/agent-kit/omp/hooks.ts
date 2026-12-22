// hamster-oss-kit: OMP extension delegating to hooks.py --client omp.
// OMP runs no JSON command hooks, only extensions. This one names no instance: it runs the
// agent kit installed on this device, and stays quiet without it. Any failure lets the
// session go on: OMP blocks a tool call when a tool_call handler throws or times out.
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

// The parts of OMP's extension API used here (`@oh-my-pi/pi-coding-agent`, not installed
// where this file runs).
type Context = {
  cwd: string;
  agent?: { kind?: string };
  sessionManager: { getSessionId(): string };
};
type ToolEvent = {
  toolName: string;
  input: Record<string, unknown>;
  content?: { type: string; text?: string }[];
  details?: { serverName?: string; mcpToolName?: string };
  isError?: boolean;
  stop_hook_active?: boolean;
};
type Extension = {
  on(event: string, handler: (event: ToolEvent, ctx: Context) => unknown): void;
};
type Reply = {
  decision?: string;
  reason?: string;
  hookSpecificOutput?: {
    additionalContext?: string;
    permissionDecision?: string;
    permissionDecisionReason?: string;
  };
};

const MCP_VERB = /^(?:read|create|update|message)$/;

function hooksPy(): string | null {
  const base = process.env.HAMSTER_OSS_HOME || join(homedir(), ".hamster-oss");
  const path = join(base, "agent-kit", "current", "scripts", "hooks.py");
  return existsSync(path) ? path : null;
}

/** Runs one hook with Claude Code's payload shape, which hooks.py reads by default. */
async function run(
  event: string,
  ctx: Context,
  payload: Record<string, unknown> = {}
): Promise<Reply | null> {
  const script = hooksPy();
  if (!script) return null;
  try {
    const { promise, resolve, reject } = Promise.withResolvers<string>();
    const child = spawn("python3", [script, event, "--client", "omp"], {
      cwd: ctx.cwd,
      stdio: ["pipe", "pipe", "ignore"],
      timeout: 10_000,
    });
    let out = "";
    child.stdout.setEncoding("utf8").on("data", (chunk: string) => (out += chunk));
    child.stdin.on("error", () => {}); // the hook may exit before it reads
    child.on("error", reject);
    child.on("close", (code) => resolve(code === 0 ? out : ""));
    child.stdin.end(
      JSON.stringify({ cwd: ctx.cwd, session_id: ctx.sessionManager.getSessionId(), ...payload })
    );
    return JSON.parse((await promise) || "null");
  } catch {
    return null;
  }
}

/** The files an `edit` or `write` changes. `xd://` and other internal addresses are no files. */
function editedFiles(input: Record<string, unknown>): string[] {
  const paths: unknown[] = Array.isArray(input.paths) ? input.paths : [input.path];
  return paths
    .filter((path): path is string => typeof path === "string" && !!path && !path.includes("://"))
    .map((path) => (path.startsWith("~/") ? join(homedir(), path.slice(2)) : path));
}

/** The hooks.py payload for a finished tool, or null when the kit has nothing to learn. */
function finished(event: ToolEvent): Record<string, unknown> | null {
  const reply = (event.content ?? []).map((part) => part.text ?? "").join("\n");
  if (event.toolName === "bash") {
    return {
      tool_name: "Bash",
      tool_input: event.input,
      ...(event.isError
        ? { hook_event_name: "PostToolUseFailure", error: reply, tool_response: reply }
        : { hook_event_name: "PostToolUse", tool_response: { stdout: reply } }),
    };
  }
  // OMP folds the server into the tool name (`mcp__my_server_read`); the details keep both.
  const { serverName, mcpToolName } = event.details ?? {};
  if (!serverName || !mcpToolName || !MCP_VERB.test(mcpToolName)) return null;
  return {
    hook_event_name: "PostToolUse",
    tool_name: `mcp__${serverName}__${mcpToolName}`,
    tool_input: event.input,
    tool_response: event.isError ? { error: { code: "tool_error", message: reply } } : reply,
  };
}

export default function hamsterOss(pi: Extension) {
  // Kept until a turn starts, so a first message that is retried still carries it.
  let startContext: string | undefined;

  const start = async (_event: ToolEvent, ctx: Context) => {
    if (ctx.agent?.kind === "sub") return;
    startContext = (await run("start", ctx))?.hookSpecificOutput?.additionalContext;
  };
  pi.on("session_start", start);
  pi.on("session_switch", start);
  pi.on("session_compact", start);
  pi.on("before_agent_start", () =>
    startContext
      ? { message: { customType: "hamster-oss", content: startContext, display: false } }
      : undefined
  );
  pi.on("agent_start", () => {
    startContext = undefined;
  });

  pi.on("tool_call", async (event, ctx) => {
    if (event.toolName !== "edit" && event.toolName !== "write") return;
    const filePaths = editedFiles(event.input);
    if (!filePaths.length) return;
    const out = (await run("pre", ctx, { tool_name: "apply_patch", tool_input: { filePaths } }))
      ?.hookSpecificOutput;
    if (out?.permissionDecision === "deny") {
      return { block: true, reason: out.permissionDecisionReason };
    }
    if (out?.additionalContext) return { additionalContext: out.additionalContext };
  });

  pi.on("tool_result", async (event, ctx) => {
    const payload = finished(event);
    const context = payload && (await run("post", ctx, payload))?.hookSpecificOutput?.additionalContext;
    if (context) return { additionalContext: context };
  });

  pi.on("session_stop", async (event, ctx) => {
    const out = await run("stop", ctx, { stop_hook_active: event.stop_hook_active === true });
    if (out?.decision === "block" && out.reason) return { decision: "block", reason: out.reason };
  });
}
