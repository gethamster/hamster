---
name: hamster-oss
description: >-
  Not for Hamster OSS delivery sandboxes or Chief's workspace, where the
  instance already runs this loop. Use in a developer's own Claude Code, Codex
  or other agent session on an oss-system branch, at session start and whenever
  a larger feature is built locally. Connects the team's Hamster instance over
  MCP, checks for overlapping work and joins the idea's thread before any code,
  pulls the guidance and terms it must follow, saves lessons, design choices
  and screenshots as they happen, and closes out by raising the pushed branch
  as a change on that thread with evidence attached.
metadata:
  audience: "contributors"
---

# Hamster OSS (oss-system)

Read and follow [the agent kit's skill](../../../apps/studio/agent-kit/skills/hamster-oss/SKILL.md),
and resolve its references from that directory. It is the same skill every Hamster
instance serves in its agent kit; this entry point only adds oss-system's own rules:

- **Before a push**, follow [pre-pr](../pre-pr/SKILL.md).
- **Studio UI** is built from shadcn/ui components and Tailwind tokens
  ([apps/studio/web/AGENTS.md](../../../apps/studio/web/AGENTS.md)): use the shadcn component first (the shadcn
  MCP server is in the repository's MCP config), add no hand-written CSS file and no one-off pixel value. Post
  light, dark and phone-width screenshots of a changed screen on the thread.
- **Push to Our Git, never GitHub.** Push the branch to the Foundry remote (`origin`).
  Do not open a GitHub pull request or push to a GitHub remote for this repository.
- **Hooks.** This repository ships the kit's session hooks itself
  (`.claude/settings.json`, `.codex/hooks.json`, run with `--project-hook`), so they
  speak here even before the instance's repository list is saved. When the developer
  has the agent kit installed for their client, the project hooks stay quiet and the
  kit's hooks speak instead.
- **Editing the skill:** change the kit's copy under `apps/studio/agent-kit/`; keep it
  generic (no oss-system paths), and put oss-system rules here or in `AGENTS.md`.
