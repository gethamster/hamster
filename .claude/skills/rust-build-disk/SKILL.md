---
name: rust-build-disk
description: >-
  Use when creating Rust worktrees, clones, or agent runs, when setting up a
  contributor machine for parallel Rust iteration, or when Cargo build output is
  filling the disk. Keep each build small, share compiled dependencies across
  checkouts through a bounded sccache, place agent checkouts in a fixed slot
  pool, and retire build output with its checkout.
metadata:
  audience: "contributors"
---

Read [the canonical skill](../../../.agents/skills/rust-build-disk/SKILL.md).
Follow its instructions and resolve resources from that directory.
