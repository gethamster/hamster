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

# Eval repository

An eval that asks an agent about code, or to hand over or deliver a change to code,
says little when the project's repository is five seeded files. The agent finds
nothing to search, so it cannot be seen to search too much. Give the eval project a
real tree: this repository, or the one the change is about.

This skill adds a repository to a stack that [live-eval](../live-eval/SKILL.md)
already runs. It changes only the task-owned slot.

## What the stack runs

With `SUPABUILD_DEV_OUR_GIT=1` in `.env`, `cargo dev` runs Our Git for the slot:
WALGIT in the `supabuild-dev[-N]-our-git` container, storing every repository in a
RustFS bucket in the same container, behind a small edge on the machine's LAN
address. Studio and the sandboxes fetch from that edge. "Copying a repository into
RustFS" means loading it into that WALGIT store.

## Load it with import, not push

```sh
SUPABUILD_DEV_SLOT=N python3 -I .agents/skills/eval-repository/scripts/seed_repository.py \
  --from <checkout> [--ref origin/main] [--name <name>] [--project <id>] [--history]
```

The script does four things, each of which can be done by hand:

1. **Snapshot.** It writes one commit holding the tree of `--ref` (`git commit-tree
   <ref>^{tree}`) into a temporary bare repository on `main`, in one pack. One commit
   is enough for search, reads and a delivery thread's checkout. Pass `--history` when
   the eval needs the commits themselves.
2. **Copy.** `docker cp` puts the bare repository in the Our Git container, owned by
   the user the server runs as.
3. **Import.** `walgit import --config /config/walgit.toml --from <path> --refs
   refs/heads/main <owner>/<name>` loads the pack into the store and publishes the
   branch. The owner is the installation's own: `system-<organization id without
   dashes>`. Studio lists and enrolls only repositories under that owner.
4. **Connect.** It enrolls the repository and selects it for the project through
   Studio's Source API, as Settings > Source does. Repositories already selected stay.

It prints the repository's name, its `sourceId` for the research tools, the snapshot
commit and the file count.

Measured on a 2,500-file tree (6.5 MB packed): import took 150 ms. A `git push` of
the same tree to the edge stalled for minutes with no activity, and so did a 3 MB
push, although a five-file push had gone through earlier. Do not spend time on the
push; the reason it stalls is not known.

## Rules that cost time when missed

- **Import creates; it does not update.** A branch that exists is refused
  (`rejected refs/heads/main: Conflict { expected: "(new)" ... }`). Load a changed
  tree under a new `--name`. To make room, a repository can stay unselected; do not
  delete store objects by hand.
- **Pushing to `main` is policed.** A repository Studio created restricts `main` to
  the `source` principal (`rejected by rule 'system-source-main'` for `delivery`).
  Tokens for the slot are in `our-git/tokens.json` in its state directory. Never
  print one: pass it with `git -c http.extraHeader=...` and keep `ps` and trace
  output out of logs.
- **The member needs `git_read` on the project.** Reading the project's knowledge is
  not enough. Without it Chief's `research_list` returns no sources and `context`
  shows `canReadGit: false`, and the eval silently tests an agent with no code. A
  project the member created has it. For an older project, grant the role
  `Owner: git_read` on the project in Studio (Settings > Access), or with
  `POST /api/v1/admin/organizations/<org>/grants`
  (`resourceId` the project, `subjectType` `user`, `subjectId` the member, `roleId`
  that role).
- **Create and connect can fail once right after a stack starts**
  ("Could not store the Our Git credential"). Retry; a failed create leaves an
  unselected repository behind.
- **A repeated request is not a fresh one.** Discovery finds the scope and thread an
  earlier run of the same request left in the project and reuses them. For a
  benchmark, ask for something the project has not been asked before.
- **The snapshot is not the source of truth.** It is a copy at one commit with no
  history. A delivery thread's change to it proves the agent's behavior, not a change
  to the real repository. Do not submit or merge from it.

## Check before the eval

```sh
python3 -I .agents/skills/live-eval/scripts/live_eval.py call read '{"path":"source"}'
```

The repository is listed with `sourceReady: true`. Then run one ask that needs the
code, such as the code question in
`apps/studio/evals/collaboration/handoff.py --research --question "<text>"`, and
confirm from its transcript that `research_list` returned the source and that the
answer cites a real path and line. Record the snapshot commit with the results: the
eval's numbers describe that tree.

## Clean up

The repository lives in the slot's state. It goes when the slot is reset; leave it
while evals are still running against it, and say in the handoff that it is there
([workspace-cleanup](../workspace-cleanup/SKILL.md)).
