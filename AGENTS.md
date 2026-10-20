# System repository

This repository composes Discovery (Adam), Delivery (Horde), Releases, and
Signals. Use the module names for product responsibilities; retain existing
repository and runtime identifiers unless a migration explicitly changes them. Product code and
authoritative product data stay in their own repositories. Keep installation
configuration declarative and pin every deployable image by digest. Do not add a
GitHub-triggered promotion path; Releases promotes verified commits and image
digests through its own API.

Never commit credentials, Kubernetes Secrets, local image locks, tfvars, state,
SQLite databases, or worker transcripts. Use only the Google Cloud CLI for GCP
inspection and changes. Always pass an explicit GCP project and exact kube
context; never use the default project. If CLI auth expires, ask Andrew to run
`gcloud auth login` himself, and continue local work.

Run `./scripts/check.sh` before a PR. Keep public ingress limited to the full
OIDC-protected Adam host. Keep Horde, the bridge, Releases, Signals, AX,
ClickStack, and WALGIT private. Do not treat a green Helm rollout as a live
tenant canary. Production install remains blocked
until the gates in `docs/readiness.md` pass.

## Local agent work

For new local coding tasks on macOS, use independent sandbox checkouts on the
managed development volume. Do not create new Git worktrees. Preserve existing
worktrees and their uncommitted work; this rule does not change Horde's deployed
workspace contracts.

Use the CLI built from this branch (`cargo build --locked --bin system`):

```sh
system dev volume status "$HOME/.local/share/hamster-system/development"
system dev sandbox create \
  "$HOME/.local/share/hamster-system/development/volume" \
  task-name "/absolute/path/to/source-repository" HEAD
```

If the volume is not configured, follow [the development volume setup](sandboxes/README.md#local-agent-development-on-macos).
Never substitute an ordinary directory when the volume is unavailable.
Use a unique task name and an explicit committed revision. The returned
`repository` is the agent's working directory and has its own `codex/task-name`
branch and Git object store. Dirty, untracked and ignored source files are not
copied; commit required inputs before creating another agent's sandbox.

Launch Codex with the returned `agentCommand` and `environment`, including
`--sandbox workspace-write`. Give each agent only its checkout, cache and temp
directories as writable roots. An independent clone isolates Git state; Codex's
sandbox supplies execution restrictions. Do not disable those restrictions or
grant writes to the whole volume or source repository. Keep credentials and
provider state in their existing locations. Use the returned per-sandbox
`CARGO_TARGET_DIR` and `npm_config_cache` so build churn stays on the volume.

Commit and validate inside the sandbox. To integrate, fetch the sandbox's
`codex/task-name` branch into the coordinating checkout and cherry-pick its
reviewed commits; the helper does not configure a push remote. Keep the sandbox
until its changes are integrated. Do not delete another agent's checkout or
unmount the volume while any agent or build uses it.

Studio uses the pinned `tsrs` compiler through `npm --prefix apps/studio/web run
build`. Do not replace it with `tsgo`, `tsc` or a global compiler.
