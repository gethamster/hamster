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

# Rust Build Disk

Parallel Rust iteration multiplies disk use: every checkout gets its own
`target/`, every `target/` compiles the full dependency tree with debug info and
incremental caches, and nothing removes it when the work ends. In this
repository `apps/studio/server`, `apps/agent`, and `apps/minion` are excluded
from the root workspace, so one checkout builds several independent target trees.
A single run has reached 115 GB and a handful of runs filled a 460 GB disk.

Bound the problem in three places: the size of one build, the duplication across
checkouts, and the lifetime of build output. Follow
[workspace-cleanup](../workspace-cleanup/SKILL.md) for ownership and retirement;
this skill adds the Rust-specific setup that makes cleanup rare instead of urgent.

## Set up the machine once

The repository's `.cargo/config.toml` already trims debug info and disables
incremental compilation for every checkout. Apply
[Machine setup](references/machine-setup.md) for the per-machine part: route
`rustc` through sccache, with a hard size cap and the slot pool as base
directories. Confirm with `sccache --show-stats` that the cap and base
directories loaded before relying on them. Do not commit machine paths or the
sccache wrapper to the repository: Cargo fails on machines without sccache.

## Place agent checkouts in the slot pool

sccache keys Rust compilations on absolute paths. Both the checkout root (Cargo
runs `rustc` from the workspace root) and the target directory must fall under a
configured base directory, or a second checkout recompiles every dependency.
Base directories are read when the sccache server starts, so a per-process
`SCCACHE_BASEDIRS` has no effect while a server is already running.

Create each agent worktree, clone, or run directory at a free slot
`<pool>/<N>` and keep the default `target/` inside it. A multi-repository run
uses one slot as its root. The slot count is the upper bound on concurrent Rust
checkouts and therefore on target directories; when every slot is occupied,
retire a finished checkout before creating another rather than building outside
the pool. A checkout outside the pool still builds correctly, but shares nothing.

## Retire build output with its checkout

When a checkout's work is delivered or abandoned, retire it through its owner as
`workspace-cleanup` describes. `git worktree remove` deletes ignored files,
including `target/`; plain clones and run directories need their `target/`
directories removed explicitly. Do not leave a finished checkout's target in a
slot for a later task to inherit.

Under disk pressure, remove inactive target directories first: they are derived
and rebuild from source plus the shared cache. Check for running `cargo` and
`rustc` processes and for a `CACHEDIR.TAG` marker before deleting. Never treat
runtime state, databases, or evidence stored next to a build as disposable.

## Trade-offs to state

Incremental compilation is off so sccache can cache and target directories stay
small. A contributor hand-iterating on one checkout can opt back in with
`CARGO_INCREMENTAL=1`. Config-file profile settings override manifest profiles, so
`debug = "line-tables-only"` also applies where a manifest set `debug = 0`; that
keeps file and line backtraces at a small size cost. Workspace crates that change
between checkouts still compile per checkout; the cache saves the dependencies.
