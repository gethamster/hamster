# Sandboxes

Sandboxes owns the execution and deployment Docker daemons, workspace mounting and isolation configuration, and AX/Substrate execution bindings. These are execution infrastructure, not another application or job runner.

## Sources and configuration

`compose/services.json` owns `sandbox-docker` and `deploy-docker`. `helm/ax-tunnels.yaml` owns the scoped AX management tunnel identities, role bindings, and projected tokens. Shared deployment inputs live in `../distribution`; native builder provisioning is under `../foundations/infra`.

`compose/studio-candidate.json` owns this module's resources in the existing Studio workspace installation profile. Its shared networks and volumes live under `../distribution/compose/studio-candidate-shared.json`; the distribution assembler preserves the same scoped runtime identities.

`native-agent/Dockerfile` builds the native agent's Docker sandbox base from Adam SDK commit `a642f5ee561619ab6c04a79c8e020bdaffb02eb6`, with its Debian base pinned to the qualified digest. The upstream Dockerfile SHA256 is `4972cedecb9482caa4e9becf8c1a0b4b1e8f0b9f0113f3e9a3319fa8d70cf6a6`. The distribution ships the verified image archive, so installation does not build it or need an Adam checkout. The installer binds the SDK-required `adam-sandbox-base:latest` alias to that verified image identity before starting the native agent.

`environments/Dockerfile` is the one recipe for the two environments the System lifecycle owner places: `--target thread-minion` (one sandbox per thread: the pinned Claude Code, Codex and Cursor harnesses and the project toolchains) and `--target team-workspace` (one shared sandbox per project: Chief). The images carry no agent. They declare the sandbox contract they offer (`environments/contract`, installed as `/usr/local/share/system-sandbox/contract`) and `/usr/local/bin/system-agent` is a small launcher (`environments/agent-launcher.c`) that runs the agent the owner delivers into `/sandbox/.system-agent` at every start, from the installed release (`apps/agent/scripts/sandbox_bundle.py`, `apps/agent/src/sandbox_owner/agent_bundle.rs`). The sandbox policies keep naming `/usr/local/bin/system-agent`: OpenShell matches a process's executable or any ancestor's. So a Studio or agent release never waits for these images; only a change of contract, toolchain or base does. They are always a release build for the native architecture (`linux/amd64` in release, `arm64` locally). The [release images](../docs/releases.md#system-release-images) workflow builds them from the verified Git bundle (`SOURCE=bundles`) and publishes both images by digest; `cargo dev` builds them from the working tree (`SOURCE=checkout`) and builds the delivered agent with `agent/Dockerfile`. Sandbox access pins each published digest in its `owner_placements` templates. The thread image is the shared toolchain foundation; every thread uses it directly.

Both environment images include the static `kata-workspace` executable from
`oss-openshell-kata` at `6b620028c86e1db43ab0a7fdaeffaedb99f9c991`. The build verifies
its `openshell-kata-workspace/1` protocol before packaging it. The managed build
(`.dagger/environments.json`) instead passes `WORKSPACE_HELPER=external` and installs
the helper from its `kata` source input, which its check verifies the same way. The lifecycle owner
uses this executable for workspace transfer and recovery during image updates;
it is required in both the source and destination environment.

### When a new team-workspace image replaces running workspaces

A new image digest replaces nothing. The digest changes on every build (the release
build labels each image with its commit), whether or not a workspace uses what changed.
The lifecycle owner copies a team workspace into a sandbox from the installed image only
when the workspace image revision changes
(`apps/agent/src/sandbox_owner/workspace/image.rs`). The revision has two parts:

- the sandbox contract the installed agent needs (`apps/agent/sandbox/contract`);
- `WORKSPACE_IMAGE_REVISION` in that file. Raise it in the change that running
  workspaces must receive: a new operating system base, a fixed `kata-workspace` or
  Kata guest layer. This is how a security fix in the image reaches workspaces. An owner
  test fails when the pinned base or helper in `environments/Dockerfile` changes
  without that decision.

A team workspace takes the contract and launcher, `kata-workspace`, the operating
system base and `rg` from its image. It takes no toolchains (those are in the thread
image) and no agent.

The owner never ends every workspace at a release. It ends one at a time, each once
Studio has seen it quiet for five minutes, or after 24 hours behind if it is never
quiet. A workspace that was lost for another reason is replaced at that start. A stopped
workspace wakes in place and is replaced when next quiet. The rule is the same on
`cargo dev`, Standalone and hosted tenants: the owner takes the revision from its own
release, not from an installer argument. `--workspace-image-revision` is still accepted
and has no effect.

## Dependency preparation

Studio observes linked GitHub and Our Git default branches and discovers Python,
Node, Rust and Go workspaces. The installation supplies the preparation module;
customer repositories need no Dagger recipe or application Releases enrollment.
Releases owns preparation jobs, receipts, bounded logs, artifact storage and
retirement. SRE runs isolated Linux Dagger workers outside Delivery environments:
local Docker uses Linux ARM64 on Apple Silicon, and hosted workers use their
actual target architecture. Toolchain versions and the immutable standard image
are part of compatibility, so artifacts never cross incompatible runtimes.

Releases keeps one job for each workspace of a repository and platform (a slot)
until Studio requests the slot again or retires it. Studio requests it again when
the source or the installation's thread image changes. Every 30 seconds Studio also
retires each slot whose result nothing reads any more: the repository is unlinked,
the workspace is gone, or the project is archived or deleted. A job that has not
run and names the thread image of an earlier release can never run on this
installation's worker. Studio retires that slot too, and requests it again when it
can read the repository. A request Releases did not take is made again, after one
minute at first and at most one hour later each time; until then the slot keeps a
job that can still run. While a release replaces Studio, two Studios run: only the
one that started last requests and retires slots, and the other takes over when
that one has stopped for five minutes.

Python preparation builds/downloads wheels and package-manager caches. Node
preparation exports the selected manager's cache/store. Rust exports Cargo
downloads and bounded compiler-cache results from the development/test profile;
Go exports module downloads and compilation cache. Virtual environments and
Node installations are recreated against each thread's checkout. Package
scripts and tests run in that thread. Credentials and source checkouts are not
exported as dependency artifacts.

After cloning and checkpoint restoration, the lifecycle owner stages authorized
artifacts. Initialization verifies their receipt digests, sizes and compatibility,
rejects unsafe archive entries, and restores caches before coding begins. The
30-second budget includes transfer; partial or incompatible material falls back
to ordinary installation. A thread never waits for a background preparation job.
Only later fresh threads benefit from a newly finished artifact.

Project Settings → Dependencies shows preparation status and actionable reasons.
Members may view status; project approval authority controls retries. Thread
provenance records the observed reuse or ordinary-install result. Unsupported
inputs, missing OS libraries, failed builds and oversized artifacts leave normal
Delivery installation available. Automatic OS-package installation is not part
of preparation.

The owned cache defaults live in `apps/agent/src/sandbox_env.rs`. Python keeps
hardlink behavior on the writable thread volume; Rust uses bounded `sccache`
with incremental builds disabled. Standard-image toolchain seeding remains part
of initialization. Project snapshot image recipes, builders, registry writes,
placement overrides and trial tools are retired. Historical snapshot database
records and thread evidence remain readable; they cannot select a runtime image.

## APIs and state

Execution uses the existing Docker and AX/Substrate APIs. Delivery owns work and checkpoint records; Releases owns preview and promotion records. Sandboxes owns daemon storage and workspace mounts. Shared workspace/cache volume declarations are installation inputs, with consuming services declaring their mounts. Persistent data and credentials must remain outside the source checkout.

Sandboxes depends on Foundations for registry and storage, Delivery for execution requests, and Releases for preview deployments. Execution and deployment networks stay separate. Existing privileged daemon requirements, loopback published ports, mount identities, and scope isolation are preserved; this move does not widen permissions.

## Verification

The root `../scripts/check.sh` checks composition and execution regressions. Qualification must demonstrate real execution and preview isolation, exact target identities, restart recovery, and cross-organization denial. A successful daemon startup or Helm rollout does not qualify tenant execution.
