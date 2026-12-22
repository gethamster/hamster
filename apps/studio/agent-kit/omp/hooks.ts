// hamster-oss-kit: OMP extension delegating to hooks.py --client omp.
// OMP runs no JSON command hooks, only extensions. This one names no instance: it runs the
// agent kit installed on this device, and stays quiet without it. Any failure lets the
// session go on: OMP blocks a tool call when a tool_call handler throws or times out.
import { spawn } from "node:child_process";
import { existsSync, statSync } from "node:fs";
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
// The same quiet-path filter as capy/hooks.ts: most calls must not start Python.
const POST_TRIGGER =
  /git\s+(?:commit|push)\b|\.(?:png|jpe?g|webp|gif|mp4|webm|mov)\b|threads\/|thread[:=]|knowledge\/|discovery/i;
const READ_TRIGGER = /openFiles=|lesson-index|\/guidance/;
// What Claude's filter looks for in the output: a pipe can hide the failing exit code.
const FAILURE =
  /exited with code|Exit code|error:|FAILED|panicked at|fatal:|Traceback \(most|npm ERR!|database is locked/;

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

/** The paths an `edit` or `write` names. hooks.py decides which are files; a tool device
 * (`xd://<name>`, how OMP calls MCP tools) is skipped here so it does not start Python. */
function editedPaths(input: Record<string, unknown>): string[] {
  const paths: unknown[] = Array.isArray(input.paths) ? input.paths : [input.path];
  return paths.filter(
    (path): path is string => typeof path === "string" && !!path && !/^xd:\/\/[\w-]+$/.test(path)
  );
}

function hasInjectedLessons(cwd: string): boolean {
  return [".hamster-oss", ".supabuild"].some((folder) =>
    existsSync(join(cwd, folder, "lessons-injected.json"))
  );
}

function idleMarkerDue(cwd: string): boolean {
  const raw = process.env.HAMSTER_OSS_IDLE_MINUTES || process.env.SUPABUILD_IDLE_MINUTES || "30";
  const minutes = /^\d+$/.test(raw) && Number(raw) > 0 ? Number(raw) : 30;
  for (const folder of [".hamster-oss", ".supabuild"]) {
    const marker = statSync(join(cwd, folder, ".shared"), { throwIfNoEntry: false });
    if (marker) return Date.now() - marker.mtimeMs >= (minutes - 1) * 60_000;
  }
  return false;
}

/** The hooks.py payload for a finished tool, or null when the kit has nothing to learn. */
function finished(event: ToolEvent, cwd: string): Record<string, unknown> | null {
  const reply = (event.content ?? []).map((part) => part.text ?? "").join("\n");
  if (event.toolName === "bash") {
    const speaks =
      event.isError ||
      POST_TRIGGER.test(String(event.input.command)) ||
      FAILURE.test(reply) ||
      hasInjectedLessons(cwd);
    if (!speaks && !idleMarkerDue(cwd)) return null;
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
  if (
    mcpToolName === "read" &&
    !READ_TRIGGER.test(String(event.input.path)) &&
    !idleMarkerDue(cwd)
  ) {
    return null;
  }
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
    const { path, paths, input } = event.input;
    // OMP's `apply_patch` and `sloppy` edit modes give patch text and no path.
    const patch = !path && !paths && typeof input === "string";
    const filePaths = editedPaths(event.input);
    if (!patch && !filePaths.length) return;
    const tool_input = patch ? { command: input } : { filePaths };
    const out = (await run("pre", ctx, { tool_name: "apply_patch", tool_input }))
      ?.hookSpecificOutput;
    if (out?.permissionDecision === "deny") {
      return { block: true, reason: out.permissionDecisionReason };
    }
    if (out?.additionalContext) return { additionalContext: out.additionalContext };
  });

  pi.on("tool_result", async (event, ctx) => {
    const payload = finished(event, ctx.cwd);
    const context = payload && (await run("post", ctx, payload))?.hookSpecificOutput?.additionalContext;
    if (context) return { additionalContext: context };
  });

  pi.on("session_stop", async (event, ctx) => {
    const out = await run("stop", ctx, { stop_hook_active: event.stop_hook_active === true });
    if (out?.decision === "block" && out.reason) return { decision: "block", reason: out.reason };
  });
}
