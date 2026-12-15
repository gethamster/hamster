# System repository

Read and apply the [shared contributor guide](.agents/oss-delivery/AGENTS.md),
copied here from the team's private oss-delivery repository at the revision in
[lock.json](.agents/oss-delivery/lock.json).
The complete pack is available locally in `.agents/skills/`; `.claude/skills/`
contains regular-file entrypoints to the same instructions.

Always apply [verified-delivery](.agents/skills/verified-delivery/SKILL.md) and
[workspace-cleanup](.agents/skills/workspace-cleanup/SKILL.md). Solve the requested
problem, use proportionate proof, run relevant existing staging smoke/evals,
and ship once the outcome and actual repository gates pass. Reuse valid evidence.
Temporary repro tests may be removed when they add no continuing value. Do not
add coverage quotas, mandatory test-first work, independent review, full-suite
reruns, or another approval round by default. Carry existing user authorization
through delivery; ask only for a genuinely missing decision or permission.

These notes and nested contributor files add repository facts and affected
commands, not extra process gates. Product authorization and data boundaries
remain part of correct behavior. Runtime-agent instructions describe agents
running inside the product and do not override this contributor workflow.
Maintainers update shared guidance in oss-delivery, then sync the pinned copy; do not fork
its managed files locally.

## Repository scope

This repository composes Studio, the Adam harness, native thread delivery, Releases,
Signals, and their installation resources. Product code and authoritative data
stay in their owning components. Keep installation configuration declarative
and pin deployable images by digest. Releases owns promotion of validated source
and artifacts; do not add a GitHub-triggered promotion bypass.

Current team work uses `system-agent` with separate Discovery and Delivery
manifests, the Adam runtime, and OpenShell sandboxes. New execution starts through
accepted native team scopes and `team.delegate`. The old Run/bridge APIs and
portable catalog assemblers are retained installation and history interfaces;
do not use them to recreate the retired Build workflow or restore
`system-worker`, `system-admission`, or a separate `system-minion` executable.
“Native” describes process packaging, not a service topology: inspect the explicit
host or tenant catalog. Keep the [runtime and installer distinction](README.md)
accurate in documentation, examples, and agent instructions. Instance names and
resource identifiers belong in operator configuration outside the source tree.
Renaming a scope or product must preserve stored project, principal, and binding
identities. Resolve packaged project IDs through the component catalog instead
of deriving replacements from renamed labels.

Never commit credentials, Kubernetes Secrets, local image locks, tfvars, state,
SQLite databases, or worker transcripts. Google Cloud access uses CLI tools with
an explicit project and exact Kubernetes context. If authentication expires, the
user or operator runs `gcloud auth login`; continue independent work.

Keep public ingress restricted to the configured authenticated user-facing host.
Keep internal services private. A green rollout is not a tenant canary;
[readiness requirements](docs/readiness.md) apply to production installation,
not every contributor edit.

## Relevant checks and local guidance

Use the affected component’s existing check commands; `scripts/check.sh` is the
aggregate local check. Foundry is the canonical Git upstream
([maintainers' push setup](apps/cli/README.md#local-development)), and Dagger/Releases
own build and release execution. GitHub remains a supported customer Source
provider; GitHub Actions is not the contributor build path. Do not run all components locally for an unrelated bounded fix or
guidance-only change. Preserve required CI and use its results without duplicate
qualification. A merged guidance change does not require an application release.

[Studio notes](apps/studio/AGENTS.md) and
[agent application notes](apps/agent/AGENTS.md) retain local ownership details.
Skills under `apps/agent/agent/skills/` are runtime product behavior, not this
contributor pack. The former BeautifulRust-only copy is superseded by the pinned
oss-delivery pack, including its adapted Rust skills and preserved MIT licenses.
[rust-build-disk](.agents/skills/rust-build-disk/SKILL.md) is repository-local,
outside the pinned pack: apply it when creating Rust worktrees or agent runs.
Build size settings live in `.cargo/config.toml`. Before the first Rust build on
a machine, run `sccache --show-stats`; if sccache is missing or shows no cache
size cap, apply its
[machine setup](.agents/skills/rust-build-disk/references/machine-setup.md)
for the user and report what changed.
[pre-pr](.agents/skills/pre-pr/SKILL.md) is also repository-local: apply it before
opening or updating a pull request. A pull request adds at most one Studio migration.
[user-messages](.agents/skills/user-messages/SKILL.md) is repository-local: apply it
when writing error, status, or recovery text that a person or an agent reads.
[impeccable](.agents/skills/impeccable/SKILL.md) is repository-local: a vendored, offline copy of
the Apache-2.0 impeccable design commands (critique, audit, polish and others), applied after
interface-design, which wins where they disagree. Its source and edits are in its `SOURCE.md`.
[provider-profiles](.agents/skills/provider-profiles/SKILL.md) is repository-local:
apply it when a sandbox workload needs a credential.
[live-eval](.agents/skills/live-eval/SKILL.md) is repository-local. For tenant
iteration, run the affected live smoke on the deployed tenant while watching
correlated traces. Use `cargo dev` when the requested target is a local stack.
[eval-repository](.agents/skills/eval-repository/SKILL.md) is repository-local: use it
when a live eval needs a real codebase in the stack's Our Git, loading a snapshot with
WALGIT's import command.
[system-mcp-routes](.agents/skills/system-mcp-routes/SKILL.md) is repository-local: apply it
when adding or changing what agents can do through the System MCP. A new capability is a
route on a noun path under the five verbs, not a new tool.
[network-egress](.agents/skills/network-egress/SKILL.md) is repository-local: apply it
whenever a change reaches a new host at runtime or while building images, so the
matching oss-sre (private) egress change ships for Standalone and hosted tenants.
[interface-compatibility](.agents/skills/interface-compatibility/SKILL.md) is repository-local: apply it
whenever a change alters what one released component sends to or accepts from another. Add first and
remove one release later: `contracts/interfaces.json` never raises a `min` and a `max` in one change,
and a `speaks` rises only after its provider's `max` is published.

## Local sessions and your Hamster instance

Inside a Hamster OSS delivery sandbox or Chief's workspace, ignore this section and the
hamster-oss skill: the instance already runs this loop there.

A developer's own agent session (Claude Code, Codex or another client) on an oss-system
branch applies [hamster-oss](.agents/skills/hamster-oss/SKILL.md). It is the agent
kit's skill (`apps/studio/agent-kit/`, the generic skill, hooks and client settings
every instance serves), plus this repository's rules: run [pre-pr](.agents/skills/pre-pr/SKILL.md)
before a push and push to Our Git, never GitHub. At session start, read the team's
Hamster instance over MCP and say how many teammate messages wait; help connect it when
it is missing, without blocking other work. Before writing code for a larger feature,
look for the idea's thread (`threads?q=`), open changes and open proposals; stop and
tell the developer when someone is actively on it, otherwise join the matching thread,
or ask Chief to open one with no delivery sandbox and join that. Follow the guidance and
terms the knowledge context returns, and stop before coding against an accepted
decision. Save each lesson as its own note, raise real design choices as decision
proposals, and close out by pushing the branch to Our Git and raising it as a change on
the thread. A thread is a record of one idea started from Chief, not an agent (accepted
decision `6cbd22ee`), and delivery runs in a delivery sandbox; do not open a thread any
other way. Claim notes remain only as a fallback for an instance without joins. Talk to
the developer in plain words, never naming tools, paths or ids, call the product Hamster
OSS, and publish nothing without their go-ahead. Session hooks in `.claude/settings.json`
and `.codex/hooks.json` run the kit's `hooks.py` with `--project-hook`: they prompt these
steps, stay quiet when the instance is not connected or in delivery, and give way to the
user-level agent kit when it is installed. The work folder is `.hamster-oss/` (an older
`.supabuild/` still works); `HAMSTER_OSS_LOCAL_DEV=off` silences the hooks. Edit the
skill and hooks in `apps/studio/agent-kit/` and keep them generic; test them with
`python3 -I apps/studio/agent-kit/scripts/hooks_test.py`.

For contributor changes, fetch canonical `origin/main`, make the smallest complete
change, and use the affected local checks. Follow the user's authorized workflow
and enforced repository protections. Commit to canonical `main` through Foundry's
existing accepted-main operation. Let Foundry build the changed inputs once and
deploy its retained artifacts to the requested tenant or configured contributor
test tenant. Watch correlated traces while running the affected smoke and report
commit-to-working-tenant time. Follow [tenant iteration](docs/releases.md#tenant-iteration)
for the existing runtime selection operation. Broader release-track promotion
proceeds when that destination is requested.
