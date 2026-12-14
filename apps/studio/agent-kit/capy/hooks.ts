// hamster-oss-kit: native Capy plugin hooks delegating to hooks.py --client capy.
// The plugin holds no instance and no machine path: it runs the agent kit installed on this
// device (`hooks.py install --client capy --url <instance>/mcp`), and stays quiet without it.
import { existsSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { definePlugin } from "@capy/plugin-sdk";

function hooksPy(): string | null {
  const base = process.env.HAMSTER_OSS_HOME || join(homedir(), ".hamster-oss");
  const path = join(base, "agent-kit", "current", "scripts", "hooks.py");
  return existsSync(path) ? path : null;
}
const POST_TRIGGER =
  /git\s+(?:commit|push)\b|\.(?:png|jpe?g|webp|gif|mp4|webm|mov)\b|threads\/|thread[:=]|knowledge\/|discovery/i;
const MEDIA_EXT = /\.(?:png|jpe?g|webp|gif|mp4|webm|mov)$/i;
const MCP_WRITE_TOOL = /(?:^|__|[./:])(?:create|update|message)$/;
const MCP_READ_TOOL = /(?:^|__|[./:])read$/;

function hasInjectedLessons(repoDir: string): boolean {
  for (const folder of [".hamster-oss", ".supabuild"]) {
    try {
      statSync(join(repoDir, folder, "lessons-injected.json"));
      return true;
    } catch {
      // no lessons injected yet
    }
  }
  return false;
}

function idleMarkerDue(repoDir: string): boolean {
  const raw = process.env.HAMSTER_OSS_IDLE_MINUTES || process.env.SUPABUILD_IDLE_MINUTES || "30";
  const minutes = /^\d+$/.test(raw) && Number(raw) > 0 ? Number(raw) : 30;
  for (const folder of [".hamster-oss", ".supabuild"]) {
    try {
      const mtimeMs = statSync(join(repoDir, folder, ".shared")).mtimeMs;
      return Date.now() - mtimeMs >= (minutes - 1) * 60_000;
    } catch {
      // marker absent in this folder
    }
  }
  return false;
}

async function runHook(
  ctx: {
    repoDir: string;
    exec: (
      command: string,
      args?: string[],
      options?: { cwd?: string; timeoutMs?: number; input?: string }
    ) => Promise<{ exitCode: number; stdout: string; stderr: string; timedOut: boolean }>;
  },
  event: string,
  payload: Record<string, unknown>
): Promise<Record<string, unknown> | null> {
  const script = hooksPy();
  if (!script) {
    return null;
  }
  const res = await ctx.exec("python3", [script, event, "--client", "capy"], {
    cwd: ctx.repoDir,
    input: JSON.stringify({ cwd: ctx.repoDir, ...payload }),
    timeoutMs: 10_000,
  });
  if (res.timedOut || res.exitCode !== 0 || !res.stdout.trim()) {
    return null;
  }
  try {
    const parsed = JSON.parse(res.stdout.trim());
    return parsed && typeof parsed === "object" ? parsed : null;
  } catch {
    return null;
  }
}

export default definePlugin({
  name: "hamster-oss",
  hooks: {
    sessionStart: [
      {
        id: "hamster-oss-start",
        description: "Check Hamster OSS instance status and thread context at session start",
        timeoutSeconds: 15,
        async run(event, ctx) {
          const out = await runHook(ctx, "start", {
            source: event.source,
            threadCode: ctx.threadCode,
          });
          if (typeof out?.context === "string" && out.context) {
            return { context: out.context };
          }
        },
      },
    ],
    userPrompt: [
      {
        id: "hamster-oss-pre-inv",
        description: "Deliver any pending Hamster OSS thread nudge before a turn",
        timeoutSeconds: 15,
        async run(event, ctx) {
          const out = await runHook(ctx, "pre-inv", {
            text: event.text,
            threadCode: ctx.threadCode,
          });
          if (typeof out?.context === "string" && out.context) {
            return { context: out.context };
          }
        },
      },
    ],
    beforeTool: [
      {
        id: "hamster-oss-pre-edit",
        description: "Require joining a Hamster thread (or marking scale: small) before editing code",
        match: ["edit", "write", "apply_patch"],
        onFailure: "open",
        timeoutSeconds: 15,
        async run(event, ctx) {
          const out = await runHook(ctx, "pre", {
            tool: event.tool,
            input: event.input,
            threadCode: ctx.threadCode,
          });
          if (typeof out?.block === "string" && out.block) {
            return { block: out.block };
          }
          if (typeof out?.context === "string" && out.context) {
            return { context: out.context };
          }
        },
      },
    ],
    afterTool: [
      {
        id: "hamster-oss-post-tool",
        description: "Nudge for thread progress comments and media after commits, pushes, writes, MCP calls, or idle periods",
        timeoutSeconds: 15,
        async run(event, ctx) {
          const tool = typeof event.tool === "string" ? event.tool : "";
          const input = (event.input && typeof event.input === "object"
            ? event.input
            : {}) as Record<string, unknown>;
          let shouldRun = false;
          if (tool === "bash") {
            const command = typeof input.command === "string" ? input.command : "";
            const failed =
              event.isError === true ||
              (typeof event.exitCode === "number" && event.exitCode !== 0);
            shouldRun =
              POST_TRIGGER.test(command) ||
              failed ||
              hasInjectedLessons(ctx.repoDir) ||
              idleMarkerDue(ctx.repoDir);
          } else if (tool === "write") {
            const filePath = typeof input.filePath === "string" ? input.filePath : "";
            shouldRun = MEDIA_EXT.test(filePath) || idleMarkerDue(ctx.repoDir);
          } else if (MCP_WRITE_TOOL.test(tool)) {
            shouldRun = true;
          } else if (MCP_READ_TOOL.test(tool)) {
            const path = typeof input.path === "string" ? input.path : "";
            shouldRun =
              path.includes("openFiles=") ||
              path.includes("lesson-index") ||
              path.includes("/guidance") ||
              idleMarkerDue(ctx.repoDir);
          } else {
            shouldRun = idleMarkerDue(ctx.repoDir);
          }
          if (!shouldRun) {
            return;
          }
          const out = await runHook(ctx, "post", {
            tool: event.tool,
            input: event.input,
            isError: event.isError,
            exitCode: event.exitCode,
            summary: event.summary,
            threadCode: ctx.threadCode,
          });
          if (typeof out?.context === "string" && out.context) {
            return { context: out.context };
          }
        },
      },
    ],
    stop: [
      {
        id: "hamster-oss-stop",
        description: "Check thread join, progress comments, lessons, and close-out before ending a turn",
        timeoutSeconds: 15,
        async run(event, ctx) {
          const out = await runHook(ctx, "stop", {
            session_id: ctx.threadCode,
            reason: event.reason,
            attempt: event.attempt,
            maxAttempts: event.maxAttempts,
          });
          if (typeof out?.block === "string" && out.block) {
            return { block: out.block };
          }
        },
      },
    ],
  },
});
