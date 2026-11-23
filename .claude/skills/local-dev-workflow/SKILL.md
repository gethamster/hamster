---
name: local-dev-workflow
description: >-
  Not for Supabuild delivery sandboxes or Chief's workspace, where Supabuild
  already runs this loop. Use in a developer's own Claude Code, Codex or other
  agent session on an oss-system branch, at session start and whenever a
  larger feature is built locally outside Supabuild delivery. Connects the
  team's Supabuild over MCP, checks for overlapping work and joins the idea's
  thread before any code, pulls the guidance and terms it must follow, saves
  lessons, design choices and screenshots as they happen, and closes out by
  raising the pushed branch as a change on that thread with evidence attached.
metadata:
  audience: "contributors"
---

Read [the canonical skill](../../../.agents/skills/local-dev-workflow/SKILL.md).
Follow its instructions and resolve resources from that directory.
