---
name: rust-build-disk
description: >-
  Use when creating Rust worktrees, clones, or agent runs, when setting up a
  contributor machine for parallel Rust iteration, or when Cargo build output is
  filling the disk. Keep each build small, bound sccache, cap the number of
  live checkouts, and retire build output with its checkout.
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

Bound the problem in three places: the size of one build, the number of live
checkouts, and the lifetime of build output. Follow
[workspace-cleanup](../workspace-cleanup/SKILL.md) for ownership and retirement;
this skill adds the Rust-specific setup that makes cleanup rare instead of urgent.

## Set up the machine once

The repository's `.cargo/config.toml` already trims debug info and disables
incremental compilation for every checkout. Apply
[Machine setup](references/machine-setup.md) for the per-machine part: route
`rustc` through sccache with a hard size cap. Confirm with `sccache --show-stats`
that the cap loaded. Do not commit machine paths or the sccache wrapper to the
repository: Cargo fails on machines without sccache.

## Do not expect sharing across checkouts

Each checkout compiles its own dependencies. sccache keys Rust compilations on
absolute paths, and on sccache 0.19 its `basedirs` setting did not change that:
a second checkout got no Rust cache hits. sccache still helps a checkout that
rebuilds at the same path, for example after its `target/` was removed.

A shared `CARGO_TARGET_DIR` reuses third-party crates but saves no time: the
repository's own crates and the final link dominate each build, and builds in
different checkouts then wait on one lock. Measured on 23 November 2026, a second
worktree added 1.0 GB for Studio instead of 2.6 GB and took as long.

So the number of live checkouts is the bound. Most of a checkout's size comes
from test builds, not from `cargo dev`: one worktree held 17 GB of Studio output,
of which `cargo dev` needs about 2.6 GB. The
[team note on what a cargo dev slot costs](https://foundry.tryhamster.dev/#knowledge&doc=f25d0e5f-19b3-4d75-af10-eeef12dafa77) (private)
has the measurements.

## Retire build output with its checkout

When a checkout's work is delivered or abandoned, retire it through its owner as
`workspace-cleanup` describes. `git worktree remove` deletes ignored files,
including `target/`; plain clones and run directories need their `target/`
directories removed explicitly. Do not leave a finished checkout's target for a
later task to inherit.

Under disk pressure, remove inactive target directories first: they are derived
and rebuild from source plus the cache. Check for running `cargo` and
`rustc` processes and for a `CACHEDIR.TAG` marker before deleting. Never treat
runtime state, databases, or evidence stored next to a build as disposable.

## Trade-offs to state

Incremental compilation is off so sccache can cache and target directories stay
small. A contributor hand-iterating on one checkout can opt back in with
`CARGO_INCREMENTAL=1`. Config-file profile settings override manifest profiles, so
`debug = "line-tables-only"` also applies where a manifest set `debug = 0`; that
keeps file and line backtraces at a small size cost. Every crate compiles once per
checkout; the cache saves rebuilds at the same path.
