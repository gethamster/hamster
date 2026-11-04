# Sandboxes

Sandboxes owns the execution and deployment Docker daemons, workspace mounting and isolation configuration, and AX/Substrate execution bindings. These are execution infrastructure, not another application or job runner.

## Sources and configuration

`compose/services.json` owns `sandbox-docker` and `deploy-docker`. `helm/ax-tunnels.yaml` owns the scoped AX management tunnel identities, role bindings, and projected tokens. Shared deployment inputs live in `../distribution`; native builder provisioning is under `../foundations/infra`.

`compose/studio-candidate.json` owns this module's resources in the existing Studio workspace installation profile. Its shared networks and volumes live under `../distribution/compose/studio-candidate-shared.json`; the distribution assembler preserves the same scoped runtime identities.

`native-agent/Dockerfile` builds the native agent's Docker sandbox base from Adam SDK commit `a642f5ee561619ab6c04a79c8e020bdaffb02eb6`, with its Debian base pinned to the qualified digest. The upstream Dockerfile SHA256 is `4972cedecb9482caa4e9becf8c1a0b4b1e8f0b9f0113f3e9a3319fa8d70cf6a6`. The distribution ships the verified image archive, so installation does not build it or need an Adam checkout. The installer binds the SDK-required `adam-sandbox-base:latest` alias to that verified image identity before starting the native agent.

`environments/Dockerfile` is the one recipe for the two environments the System lifecycle owner places: `--target thread-minion` (one sandbox per thread: Delivery, the pinned Claude Code, Codex and Node harnesses) and `--target team-workspace` (one shared sandbox per project: Chief). It is always a release build for the native architecture (`linux/amd64` in release, `arm64` locally), with `MODEL_PROVIDER`/`MODEL_ID` build arguments baked into the compiled definitions and `model.env`. The [release images](../docs/releases.md#system-release-images) workflow builds it from the verified Git bundles (`SOURCE=bundles`) and publishes both images by digest; `cargo dev` builds it from the working tree (`SOURCE=checkout`). Sandbox access pins each published digest in its `owner_placements` templates. The thread image is a generic environment. Project-specific toolchains and dependency caches are per-project snapshots: each is a separate template (`snap-<first 14 hex of the project ID>`, within OpenShell's 19-character limit) built on the thread image, not a change to this recipe. A project describes its snapshot in `.system/sandbox.Dockerfile`; see "Project snapshot recipe" in `../examples/local-projects/README.md`. `system snapshot build` builds it and records it in `snapshots.json`; sandbox access pins it as a `project_placements` entry. A snapshot holds the environment, not the source: its caches under `/sandbox` (`/sandbox/.cargo`, `/sandbox/.npm`) let the repositories a thread clones into `/sandbox/repos` build offline, and it is rebuilt only when the base image, the recipe or the files the recipe copies (normally the lockfiles) change.

A hosted installation places only images pinned by digest. System's own snapshot (`.system/sandbox.Dockerfile`, a toolchain plus Cargo and npm caches for every workspace) is built by the [release images](../.github/workflows/release-images.yml) workflow on each thread image it publishes: the `snapshot` output records `system-snapshot@sha256:<digest>` and its `base`. The image names no project. For another project, an operator runs `system snapshot build --project <uuid> --repo <checkout of the default branch> --base <thread-minion image>@sha256:<digest> --registry snapshots.json --push <registry>/<repository>`; a recipe with private git dependencies reads the BuildKit secret `github_token` (from `GITHUB_TOKEN`, else `gh auth token`). To place a snapshot, the operator:

1. Adds `{"project": "<uuid>", "template": "snap-<first 14 hex of the ID>", "image": "<repository>@sha256:<digest>"}` to `project_placements` in the sandbox access configuration and restarts access. Access refuses other fields and any image that is not `<repository>@sha256:<64 hex>`. The gateway's Docker daemon must be able to pull that image.
2. Gives the minion owner `--snapshots <file>` with `{"snapshots": [{"project": "<uuid>", "template": "snap-…"}]}` and restarts it. The owner then places that project's threads from its template, and other projects' threads from `thread-minion`.
3. Repeats step 1 with the new snapshot when a release changes the thread image. A snapshot on an old base runs the old agent code.

## APIs and state

Execution uses the existing Docker and AX/Substrate APIs. Delivery owns work and checkpoint records; Releases owns preview and promotion records. Sandboxes owns daemon storage and workspace mounts. Shared workspace/cache volume declarations are installation inputs, with consuming services declaring their mounts. Persistent data and credentials must remain outside the source checkout.

Sandboxes depends on Foundations for registry and storage, Delivery for execution requests, and Releases for preview deployments. Execution and deployment networks stay separate. Existing privileged daemon requirements, loopback published ports, mount identities, and scope isolation are preserved; this move does not widen permissions.

## Verification

The root `../scripts/check.sh` checks composition and execution regressions. Qualification must demonstrate real execution and preview isolation, exact target identities, restart recovery, and cross-organization denial. A successful daemon startup or Helm rollout does not qualify tenant execution.
