---
name: eval-repository
description: >-
  Use when a live eval on a `cargo dev` stack needs a real codebase behind the
  project: load a snapshot of a repository into the stack's Our Git with its own
  import command and connect it to the eval project, so Discovery research,
  handoffs and delivery threads run against representative source. Use it before
  judging how an agent searches, reads or changes code; do not push a large tree
  to the local Our Git over HTTP.
metadata:
  audience: "contributors"
---

Read [the canonical skill](../../../.agents/skills/eval-repository/SKILL.md).
