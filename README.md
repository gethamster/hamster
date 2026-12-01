# System

System brings a team's workspace, agents, delivery, releases, and operational findings into one installation. [Studio](apps/studio/README.md) is the browser application and owning API for shared threads, documents, identity, permissions, and review decisions. The [System agent](apps/agent/README.md) runs discovery and thread delivery in OpenShell sandboxes using the pinned Adam SDK. Releases owns artifact promotion and Signals owns findings. Hamster OSS turns OpenShell's upstream telemetry off.

This repository owns those applications, the `system` CLI, integration contracts, distribution assembly, and installation tooling. Older delivery integrations remain in their explicitly scoped modules for historical reads and exact recorded-request reconciliation. New work uses native team delegation; fresh legacy Build requests are rejected.

## Source ownership

| Location | Responsibility |
| --- | --- |
| `apps/studio/web`, `apps/studio/server` | Browser application, identity, PostgreSQL product state, permissions, and reviews |
| `apps/agent` | Discovery and delivery definitions, product tools, and the shared native runtime |
| `apps/cli`, `packages/system` | Installation, artifact selection, update orchestration, and the CLI |
| `packages/sandbox-access` | Scoped OpenShell authorization, provisioning, and transport |
| `packages/sandbox-preview` | Authorized application preview transport |
| `packages/model-broker` | Trusted inference transport and credential handling |
| `discovery`, `delivery`, `releases`, `signals`, `sandboxes`, `foundations` | Component deployment resources |
| `distribution`, `contracts` | Distribution assembly and versioned integration contracts |

Services retain separate authority, credentials, and state. A thread connects the work cycle: clarify requirements, make committed source changes, validate them, inspect a preview, accept an exact artifact, and verify deployment. Sharing an executable does not combine service permissions or tenant data.

## Development and installation

Run the affected component's existing checks. `./scripts/check.sh` exposes the aggregate repository checks; Studio and the native agent also have checks under their application directories. The root Cargo workspace contains `packages/system` and shared identity code, while application manifests keep their own dependency locks.

Each checkout builds several independent Rust target trees, so parallel worktrees can fill a disk quickly. The repository's `.cargo/config.toml` keeps every build small: reduced debug info and no incremental caches. To cap the compile cache and speed up rebuilds of one checkout, install sccache once per machine with the [Rust build machine setup](.agents/skills/rust-build-disk/references/machine-setup.md); it does not share dependencies between checkouts.

For application development, follow [Studio's local guide](apps/studio/docs/local.md)
and the [native agent guide](apps/agent/README.md). Foundry push setup is in
[local development](apps/cli/README.md#local-development). Current deployments use an
operator-selected host or tenant catalog with its matching artifacts and private
configuration. See [deployment profiles](docs/deployment-profiles.md) and
[local operations](docs/local.md).

### Agent sessions on your machine

Claude Code and Codex sessions in this checkout work with your team's Hamster instance
as they go: they check for overlapping work and join the idea's thread before coding,
follow the team's decisions and terms, save lessons, and raise the pushed branch as a
change on the thread. Connect once (about two minutes):

```sh
# Claude Code: then run /mcp in Claude Code, pick the server, choose Authenticate
claude mcp add --transport http --scope user foundry https://foundry.tryhamster.dev/mcp
# Codex: the login opens the browser sign-in
codex mcp add foundry --url https://foundry.tryhamster.dev/mcp && codex mcp login foundry
```

Replace `foundry` with your instance name. Claude Code runs this repository's session
hooks as is. Codex reads the same steps from `AGENTS.md`; its project hooks are in
`.codex/hooks.json`, but Codex 0.163 did not load them in testing, so check `/hooks`
in Codex. The sign-in lasts 30 days; the session tells you when to
reconnect. Without a connection the hooks only suggest setup and never block; set
`HAMSTER_OSS_LOCAL_DEV=off` to silence them (the older `SUPABUILD_LOCAL_DEV` still
works). Details are in the [hamster-oss skill](.agents/skills/hamster-oss/SKILL.md),
which is the agent kit's skill in [`apps/studio/agent-kit`](apps/studio/agent-kit/README.md),
and its [setup guide](apps/studio/agent-kit/skills/hamster-oss/references/setup.md).

The portable `system install` path uses complete catalogs; its `native` default
describes process packaging. Releases after v0.1.37 no longer ship the older
Discovery/Run composition (Runs, Horde and its bridge, the Adam Discovery host
and the Codex CLI), and updating an installation retires those services. Use
the [retained installer guide](docs/install.md) when operating or migrating an
existing installation with its exact catalog.

Installation identities, cloud projects, artifact buckets, domains, credentials,
and live state belong in operator-owned configuration outside the checkout.
The `standalone` profile describes a deployment scope, not a fixed instance name.

The assembly manifest in `distribution/assembly.v1.json` combines deployment resources. Export the embedded bundle with:

```sh
cargo run --locked --bin system -- resources export /tmp/system-resources
```

Edit the owning module or distribution inputs instead of exported resources. Deployments consume verified artifacts pinned by digest. Runtime health alone does not prove tenant sign-in, authorization, or a completed delivery; record evidence for the selected release and actual user journey.

Google Cloud access uses only CLI tools with an explicit project and exact Kubernetes context. If authentication expires, the operator runs `gcloud auth login` in their own terminal. Keep private configuration, databases, credentials, and transcripts outside Git.

## License

Hamster-authored work and modifications are source-available under the
[Apache License 2.0 with the Commons Clause License Condition v1.0](LICENSE).
The Commons Clause restricts selling the software as defined in the license;
this combination is not an OSI-approved open-source license.

Third-party and upstream materials retain their own licenses and copyright
notices. Licenses already granted for earlier versions remain in effect.
