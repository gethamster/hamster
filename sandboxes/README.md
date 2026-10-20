# Sandboxes

Sandboxes owns the execution and deployment Docker daemons, workspace mounting and isolation configuration, and AX/Substrate execution bindings. These are execution infrastructure, not another application or job runner.

## Local agent development on macOS

The `system dev` commands create an elastic APFS development volume and
independent agent checkouts. The volume shares free space with the startup APFS
container and reserves no capacity. Its `.fseventsd/no_log` marker suppresses
persistent FSEvents logging, and Spotlight indexing is disabled for that volume.
The setup remounts it and records a UUID-based `/etc/fstab` entry with
`rw,nobrowse,owners` so the mount survives reboots. Global FSEvents and Spotlight
remain enabled. This follows the volume-scoped approach described in
[elithrar's reference script](https://github.com/elithrar/dotfiles/blob/main/repos-volume.sh).

Build the CLI with `cargo build --locked --bin system`, then use that binary
(normally `target/debug/system`, or `$CARGO_TARGET_DIR/debug/system`) for these
commands. From a directory outside the future mount, first inspect the plan:

```sh
system dev volume plan "$HOME/.local/share/hamster-system/development"
```

The volume is **unencrypted when created**; FileVault on the startup volume does
not protect it. Do not place secrets there. Backup tools that use FSEvents may
require a full scan after this change. `no_log` suppresses persistent event logs,
not the global daemon or every live filesystem event. The setup does not move
existing projects, change package-manager configuration, or disable SIP.

Creation needs administrator access. Authenticate in your own terminal, then
run the setup as your login user:

```sh
mkdir -p "$HOME/.local/share/hamster-system"
sudo -v
system dev volume create "$HOME/.local/share/hamster-system/development"
system dev volume status "$HOME/.local/share/hamster-system/development"
```

The helper uses noninteractive `sudo` and fails if credentials are unavailable.
It verifies the recorded volume identity before mounting or changing it, refuses
occupied mountpoints and conflicting fstab entries, and preserves unrelated
fstab entries. Keep its private state directory: it identifies the owned volume.
If creation is interrupted, inspect the reported state and disk identity before
retrying; do not delete the record or create another volume to hide the failure.
Status reports live Spotlight state separately from the recorded configuration.
The root-owned FSEvents directory may prevent an unprivileged status check from
reading `no_log`; in that case its live state is unknown and
`noLogVerification` reports `requires-administrator`. Setup verifies it with
administrator access.

Create each agent's sandbox from a committed revision:

```sh
system dev sandbox create \
  "$HOME/.local/share/hamster-system/development/volume" \
  fix-example "/absolute/path/to/system" HEAD
```

The command returns the checkout path, branch, environment and Codex launch
arguments as JSON. Each checkout owns its Git metadata and objects; it does not
share a worktree index or depend on another checkout's object files. The source
repository's dirty files, ignored files, local configuration and remotes are not
copied. The new clone has no push remote.

Use the returned environment and launch arguments, for example:

```sh
sandbox="$HOME/.local/share/hamster-system/development/volume/sandboxes/fix-example"
TMPDIR="$sandbox/tmp" \
CARGO_TARGET_DIR="$sandbox/cache/cargo-target" \
npm_config_cache="$sandbox/cache/npm" \
codex --cd "$sandbox/repo" --sandbox workspace-write \
  --add-dir "$sandbox/cache" --add-dir "$sandbox/tmp"
```

The clone isolates Git state, while Codex enforces its execution sandbox.
Do not add the entire volume or the original repository as a writable root.
Package caches and build outputs belong in the individual sandbox's cache.
Provider credentials stay in their existing locations; they are not copied into
the development volume.

After reviewing the sandbox's commits, the coordinating checkout can fetch and
integrate them:

```sh
git fetch "/absolute/path/to/sandbox/repo" codex/fix-example
git cherry-pick <reviewed-commit>
```

Preserve a sandbox until its commits are integrated and no agent uses it.
`system dev volume unmount <private-state-directory>` refuses a busy volume;
`system dev volume mount <private-state-directory>` restores the recorded mount.
There is no automatic volume deletion or project migration.

Measure local file churn with:

```sh
system dev benchmark "/absolute/path/to/baseline-directory" \
  "$HOME/.local/share/hamster-system/development/volume"
```

The benchmark alternates five rounds of buffered create/write/read/stat/delete
work on each filesystem and reports the samples, medians and baseline-to-volume
ratio. A ratio above one favors the development volume for this workload.
It does not flush every write or establish overall build speed. Use real build
timings and observe daemon load for sustained agent workloads before claiming a
broader performance improvement.

## Sources and configuration

`compose/services.json` owns `sandbox-docker` and `deploy-docker`. `helm/ax-tunnels.yaml` owns the scoped AX management tunnel identities, role bindings, and projected tokens. Shared deployment inputs live in `../distribution`; native builder provisioning is under `../foundations/infra`.

`compose/studio-candidate.json` owns this module's resources in the existing Studio workspace installation profile. Its shared networks and volumes live under `../distribution/compose/studio-candidate-shared.json`; the distribution assembler preserves the same scoped runtime identities.

`native-agent/Dockerfile` builds the native agent's Docker sandbox base from Adam SDK commit `a642f5ee561619ab6c04a79c8e020bdaffb02eb6`, with its Debian base pinned to the qualified digest. The upstream Dockerfile SHA256 is `4972cedecb9482caa4e9becf8c1a0b4b1e8f0b9f0113f3e9a3319fa8d70cf6a6`. The distribution ships the verified image archive, so installation does not build it or need an Adam checkout. The installer binds the SDK-required `adam-sandbox-base:latest` alias to that verified image identity before starting the native agent.

## APIs and state

Execution uses the existing Docker and AX/Substrate APIs. Delivery owns work and checkpoint records; Releases owns preview and promotion records. Sandboxes owns daemon storage and workspace mounts. Shared workspace/cache volume declarations are installation inputs, with consuming services declaring their mounts. Persistent data and credentials must remain outside the source checkout.

Sandboxes depends on Foundations for registry and storage, Delivery for execution requests, and Releases for preview deployments. Execution and deployment networks stay separate. Existing privileged daemon requirements, loopback published ports, mount identities, and scope isolation are preserved; this move does not widen permissions.

## Verification

The root `../scripts/check.sh` checks composition and execution regressions. Qualification must demonstrate real execution and preview isolation, exact target identities, restart recovery, and cross-organization denial. A successful daemon startup or Helm rollout does not qualify tenant execution.
