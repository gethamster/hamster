# Managed recipes

Recipes with `source_paths` fingerprint their own configuration and the shared
Dagger source. Include documentation in those paths when a build consumes it.
Other documentation changes reuse the existing component builds.

## Persistent Cargo caches

`dagger.json` declares `"releases": {"caches": "freshness-guarded"}`, so Releases
keeps this module's cache volumes between builds of one project and branch
instead of starting every commit cold. Every cargo run over those volumes (the
System helper, the model broker and the Agent package) goes through
`scripts/cache-guard.sh`. It holds a lock on the Cargo cache volume, empties a
volume over its bound (Cargo cache 12 GiB, each target 40 GiB) and stamps the
source newer than every cached output before cargo runs. Git checkouts carry a
1970 mtime and cargo judges workspace crates by mtime, so without that stamp a
changed crate would look fresh and the previous commit's binary would ship. The
helper and model broker builds also fail unless their binary was written by this
run. The Agent package builds from a fresh clone of the admitted commit, so the
guard only serialises and bounds its volumes. Targets are named by platform,
toolchain and profile. A recipe that adds a cargo run over a cache volume uses
the same guard and lists `scripts/cache-guard.sh` in its `source_paths`.
`scripts/cache-guard-test.sh` shows the failure and the guard:
`docker run --rm -v "$PWD/scripts:/scripts:ro" rust:1.98.0-bookworm sh /scripts/cache-guard-test.sh`.

## Studio build inputs

`tenant-service-studio.json` fingerprints the files consumed by Studio's image.
Keep its `source_paths` aligned with `apps/studio/Dockerfile` and the Dagger
module whenever build inputs change. Releases accepts at most 32 entries in a
recipe's `source_paths` and queues nothing for a recipe with more, so list a
directory instead of several files inside it when the list would grow past 32.

Studio uses `system-sandbox-access` as a test dependency. Its manifest, library
target, and build-script metadata support Cargo's dependency resolution.
`system-provider-library` also compiles its protocol definitions. The access
service's implementation and documentation publish through its own recipe.

The five `*-eval-contracts.md` files copied by the Dockerfile are frontend
inputs. Add newly imported contract files to the fingerprint alongside the
existing contracts.

`assembly.json` uses the controller's frozen `artifact_inputs` to prepare native
payloads for System assembly. It invokes `scripts/managed-assembly.py`; no Rust,
Go, or application toolchain is installed by this recipe. The native macOS worker
uses `NATIVE_RECIPE=.dagger/assembly-native.json` with the same script.

Set `ASSEMBLY_SPEC` to a JSON object containing `platform`, `system_commit`, and
`components`. Each component maps to an `input` name from the controller's
`artifact_inputs`, an `artifact` filename in that input, and its `source_commit`.
Zitadel also requires `identity_version`. For Agent or Zitadel, the controller's
`source.bundle` and `source-identity` must contain the selected System commit as
an ancestor of the accepted source. Assembly checks out that frozen revision to
supply its owning package verifier or runtime helpers. CLI evidence includes its
original archive through a relative path, so later jobs can reuse it after transfer.

The output contains `native-components.tar.gz` and `assembly-inputs.json` with
the measured component payloads and provenance. Full catalog assembly, signing,
and track qualification follow this step and use these retained outputs.
Publication credentials are not inputs to this recipe.

`native-catalog.json` composes the prepared Mac payloads with the unchanged
dependencies from a signed native baseline. Its `components` artifact input
selects the preceding assembly's `native-components.tar.gz` and
`assembly-inputs.json`. `CATALOG_SPEC` contains the baseline's immutable R2
`uri`, `sha256`, and `bytes`, plus the new `release_id` and `version`. The recipe
verifies the baseline signature and every reused archive before preserving the
complete service catalog. Its source inputs include `source.bundle` for System
and `releases.bundle`, `signals.bundle`, and `zitadel.bundle` for the selected
component revisions. The native worker uses `.dagger/native-catalog-worker.json`.
The output remains unqualified and unsigned until the existing release-track
qualification and publication steps complete.

The same `native-catalog.json` recipe accepts `linux/amd64` component inputs. It
uses `scripts/managed-linux-catalog.py` and the existing native host assembler,
preserving the signed baseline's complete catalog. This variant also requires a
controller-verified `sre.bundle` source input with the existing `scripts/native_release.py`
signature and native-image validator, plus the nonsecret `SYSTEM_PROJECT_ID` and
`SYSTEM_ARTIFACT_BUCKET` build variables required by that validator. The pinned Linux assembly environment resolves runtime shared
libraries without modifying the retained executables. Library hashes are included
in component provenance. No compiler runs during this assembly step.

## Dependency preparation candidate inputs

Current SRE publishes individual components with `scripts/release-system-components.py`.
For that path, build Studio with `scripts/native-local-darwin-build.py` or
`scripts/native-host-amd64-build.py`, adding `--preparation-inputs` (the verified
artifact-input directory described below) and `--preparation-sources` (the frozen
source-input directory). The owning builder packages preparation resources before
writing its archive, payload inventory, and provenance. Missing inputs fail before
the Studio build starts. Existing Studio components predating preparation remain
readable for historical/baseline use.

Pass the resulting Mac `build.json` to the existing SRE command
`release-system-components.py darwin --work WORK --darwin-build BUILD_JSON
--system-tools SYSTEM_CHECKOUT --system-version VERSION`. Its preceding `prepare`
and `linux` stages retain the canonical accepted source and publish the individual
runtime artifact to R2. The Mac stage consumes the owning payload unchanged;
`native-local-darwin-release.py` requires the packaged resources and adds the
preparation service to the candidate catalog before signing. Linux target
publication uses the owning Linux build output with the existing `--linux-build`
argument. These commands queue developer-preview component points through the
current trusted Foundry/SRE release-track publisher; they do not publish a replacement combined
cross-component release. Promote the matching native Releases component into the candidate baseline before
Studio adds its preparation service, so the installed host API supports the same
preparation contract. The hosted Studio image already contains the scanner;
its worker and API service are bound separately by the cohort described below.

The retained managed catalog recipe remains supported for installations using
that existing pipeline. Its input wiring is described here; it is not a substitute
for the current individual-component publisher.

The catalog producer packages the installation-owned implementation and controller
inside Studio resources. Its extra `preparation-worker` input is an ordinary
successful Releases application build, not a dependency-preparation job. Build
`oss-releases` with its existing `release.json`, `required_checks: ["test"]`, and
`platform: "linux/arm64"` for the Mac catalog or `"linux/amd64"` for the Linux
catalog. Preserve the enrolled project's source identity and normal source
approval rules. The output selected by the catalog is the `releases` executable;
`managed-component.py` verifies its receipt, tests, bytes, and executable architecture.
The host Releases component in the preceding component assembly must use the
same source commit as this Linux worker.

Qualification of PR-head local tools does not create accepted release receipts.
After the coordinated component changes are accepted through the normal source
workflow, update `distribution/dependency-preparation/sources.json` to those exact
canonical Releases and SRE commits. Then build the worker through the existing
managed application pipeline. Reconcile its enrolled project with
`POST /v1/managed/{tenant}/{worker-project}/reconcile`; wait for its successful
build detail from `GET .../{worker-project}/builds/{build-id}`. Retain that JSON
as `worker-detail.json`. Use the SRE project's accepted `MergedRevision`
(`schema_version`, `tenant_id`, `project_id`, `repository_id`, `branch_ref`,
`commit_sha`, `tree_sha`) as `sre-revision.json`. Do not construct a successful
receipt from a locally compiled binary or use preparation authority to bypass
application source approval.

For managed Mac Studio production, use the same helper with its existing
`.dagger/studio.json` project configuration before building Studio: the native
adapter passes the verified directories to `managed-studio.py`, whose retained
build key includes both frozen preparation receipts. For the retained catalog
path, fetch the existing catalog project's configuration through
`GET /v1/managed/{tenant}/{catalog-project}/configuration`, then freeze its added
inputs without changing the project, component input, baseline, or release ID:

```sh
python3 scripts/preparation-catalog-inputs.py \
  --configuration catalog-current.json \
  --worker-detail worker-detail.json \
  --sre-revision sre-revision.json \
  --output catalog-candidate.json
```

Submit that file to the same configuration endpoint with `PUT`, using the existing
installation application-release service authority, and reconcile that project.
The helper increments its configuration revision and disables input following for
this qualification candidate. It rejects a foreign-tenant worker, dependency job,
wrong architecture, missing check evidence, or commit that differs from the
installation pins. The Releases API then independently verifies the source and
artifact authorization. Preserve these frozen inputs throughout qualification;
restore any operational following policy only through a later configuration change.

The existing controller downloads `preparation-worker/receipt.json` and
`preparation-worker/artifacts/releases` through its authenticated artifact path.
It downloads the exact `sre.bundle` and writes its frozen identity as `sre.json`
through the source-input mechanism. No operator-created bundle, customer Dagger
recipe, or new project identity is required. `.dagger/native-catalog.json` passes
both input directories to the existing Mac/Linux catalog scripts; its native
worker adapter uses the same files via `RELEASE_ARTIFACT_INPUTS` and
`RELEASE_SOURCE_INPUTS`. Candidate Studio assembly fails closed if the worker is
missing. Catalog assembly retains source/receipt provenance for the worker,
controller, implementation, and packaged Python runtime before existing signing,
Foundry-owned developer-preview and early-release qualification, and cleanup steps.

For the hosted API, use the existing `oss-releases` `release-image` command from
its canonical clean checkout (see that repository's “Publish the Releases image
explicitly”). It accepts the selected canonical commit, immutable version,
Artifact Registry repository, Cloud Build bucket, and explicit builder/submitter
service accounts, then returns `image_ref` and the build receipt. This is separate
from the retained Linux worker executable: do not infer an API image digest from
the executable hash. The tenant recipe overrides the image command to
`/usr/local/bin/releases` and supplies `managed-serve` arguments, because the
image's default entrypoint serves the ordinary promotion API.

Pass that verified image digest through SRE's existing
`preparation_build.api_image` cohort field and Dashboard's dedicated
`dependency_preparation_image` binding; it is not an extra entry in `system_images`.
The complete cohort `preparation_build` binds `system_revision`,
`releases_revision`, `sre_revision`, `worker_sha256`, `implementation_sha256`,
`base_image_sha256`, `engine_image`, and `api_image`. The first three are accepted
canonical commits; worker SHA is the selected executable's artifact SHA256;
implementation SHA is `module.tar` from the catalog package; base SHA is the
exact standard-image tar exported by the owning Access installation. Supply the
same implementation/base archive and hashes to the SRE dispatch runtime. Existing
cohort service verification compares the observed tenant API image, its own
Studio broker and secret, and Studio's runtime pins before recording readiness.
Cache-reuse smoke evidence remains a separate required acceptance step.

## Component inputs

`environments.json`, `model-broker.json` and the three per-component
tenant-service recipes declare
`source_paths`, like the Studio and Agent recipes: Releases queues a build only
when one of those files or trees, the recipe, or the project's configuration or
inputs changes, and otherwise reuses the build it already holds for that exact
content. Each list is every file its build reads, so add a path in the same
change that makes the build read it; an omitted path ships a stale artifact.

Releases reuses a build only while it is the project's newest non-failed
build. Reverting a listed input therefore queues a new build of the restored
content instead of reusing the earlier one.

- `environments.json`: the environment Dockerfile, contract and launcher
  (`sandboxes/environments`) and the dependency restore the images carry.
- `agent.json`: `apps/agent`, `packages/identity`, `scripts/managed-agent.py`
  and the root `Cargo.toml`, whose workspace `exclude` keeps `apps/agent` out of
  the root workspace when `cargo fetch` runs at the checkout root. The root
  `Cargo.lock` and `.cargo` are not inputs: the package compiles in a staged copy
  of `apps/agent` with its own lock, outside the root configuration.
  On Linux, `managed-agent.py` writes only the listed files of its clone, for this
  recipe and for `sandbox-agent-darwin.json`, so a file missing from the list fails
  the build and the error names the list. The Mac agent package
  (`agent-native.json`) still builds from the whole checkout.
  It also declares `artifact_inputs_argument`. An `oss-verdict` artifact input is
  an ordinary successful Releases application build of oss-verdict, with its
  `release.json`, `required_checks: ["test"]` and the Agent project's platform,
  selecting the `oss-verdict` executable and `LICENSE`. `managed-agent.py` checks
  the receipt, the required checks, the bytes and the executable's architecture,
  and the sandbox agent then delivers `bin/oss-verdict` with its license. The
  input is part of the retained build's identity. An Agent project configured
  without it builds exactly as before, with no `oss-verdict` in the sandbox.
- `model-broker.json`: the broker, its `model-federation` path dependency and
  the root `.cargo` configuration Cargo reads from the mounted source.
- `tenant-service-studio.json`, `tenant-service-sandbox-access.json` and
  `tenant-service-sandbox-preview.json`: identical to `tenant-service.json`
  (`build-tenant-service`, `test-tenant-service`, `publish-tenant-service`)
  plus the inputs of one `COMPONENT`, so each builds exactly what the shared
  recipe builds for it. Each list is the `COPY` lines of that component's
  Dockerfile (`apps/studio/Dockerfile`, `packages/sandbox-access/Dockerfile`,
  `packages/sandbox-preview/Dockerfile`) and what `services.py` reads from the
  source directly; for Studio that is all of `apps/studio`, which holds its
  Dockerfile, provider-client pins and migrations. Keep the recipe's `COMPONENT`
  variable matching its file name.

`tenant-service.json` declares none and rebuilds on every revision. The
`oss-system-studio-linux-amd64`, `oss-system-sandbox-access-linux-amd64` and
`oss-system-sandbox-preview-linux-amd64` projects build through it until they
are re-enrolled to their per-component recipe with the same variables; remove it
once no project uses it. Re-enrolling changes the recipe, so each project builds
once more.

All also name `.dagger`, `dagger.json` and `LICENSE`; those that build a
Dockerfile name the root `.dockerignore`, which a Dockerfile build may apply to
its context. `agent.json` and `environments.json` name their recipe JSON,
`.dagger/pyproject.toml` and the whole `.dagger/src/system_build` package
(`main.py` imports every module in it) instead of all of `.dagger`, so edits to
other recipes' JSON no longer rebuild them.

## Delivery sandbox images

`environments.json` builds `thread-minion` and `team-workspace` from
`sandboxes/environments/Dockerfile` with the verified `source` bundle. The images
carry no agent: the lifecycle owner delivers the installed release's agent at
sandbox start, so the `images` check proves each image's declared sandbox contract
and runs a stand-in delivered agent through its launcher.
Its `kata` source input is oss-openshell-kata: the build also retains that
revision's Kata guest layer (`runtime/Dockerfile.layer`) as `kata-layer.json`,
the final `FROM ${BASE}` stage as ordered steps, plus the files it copies
(`kata-layer-<n>.file`, from the layer's `helper` and `compose` stages or its
source). Each image is retained as two archives: `<image>-base.oci.tar`, the
Dockerfile's `<image>-base` stage built from the Dockerfile alone (no source, no
bundle, no commit; `WORKSPACE_HELPER=external`, so the Dockerfile's own
`kata-workspace` compile is skipped), and `<image>-system.oci.tar`, its
`<image>-system` stage: the launcher, the contract and, for `thread-minion`, the
dependency restore. The image is the base plus that revision's `kata-workspace`
helper, its Docker request wrappers, the System files and the revision label; its
Kata guest is the base plus the Kata layer, the System files and the revision label.
The normal runtime has no Docker daemon, so in both images `docker` and
`docker-compose` are System's docker gate (`sandboxes/environments/docker-gate`) in front
of the Kata revision's `runtime/docker-request` and `runtime/docker-compose-request`
(retained as `docker-request-<n>.file`, installed as `/usr/libexec/openshell/<tool>-request`),
as its `runtime/Dockerfile.standard-layer` installs them. The gate says when the project
turned Docker off in Settings > Delivery and fails the call; otherwise the wrappers run: help and version run locally
through the real CLI (the thread image's) and the layer's Compose plugin under
`/usr/libexec/openshell/`, with the musl loader that Alpine plugin needs
(`docker-request-musl.file`, from the layer's `compose` stage), and any
other call asks the owner to move the session to its Kata guest. The Kata guest
keeps the real CLI, or a call there would ask to move again. The `images` check
proves both: the image's `docker run` exits 125 and leaves the Docker request
`kata-workspace capabilities` reports (and, with Docker off, exits 1 with the plain line and
no request), and the guest's `docker` is not a wrapper. The `images` check and
publication build both the same way, so the layer's package installation runs on
a base that a System commit does not change, and the engine can reuse it from its cache. The check
runs the helper's protocol and the launcher on each image and builds each guest,
which runs the layer's own smoke steps. The build measures the retained archives
against the 2 GiB managed transfer allowance as it exports them, so an oversized
image fails the build and the check exports no archive. Publication pushes the two
images and their Kata guests (`thread-minion-kata`, `team-workspace-kata`) under
`REGISTRY_BASE`, tagged `<commit>-amd64-<build id>`, and returns each
digest-pinned reference. Four image archives would exceed the 2 GiB managed
transfer allowance, so the guests are built at publication from the retained
bases. A layer instruction the plan does not recognize fails the build instead of
being skipped. SRE resolves the four references by tag and pins them into
Standalone releases and hosted Access through the release track.

## Mac local sandbox access

`sandbox-access-darwin.json` is the Releases recipe of the Mac sandbox access
project; its `source_paths` are the access service's own inputs, so a merged
change to them builds once. The project's `NATIVE_RECIPE` is
`.dagger/sandbox-access-native.json`: the `test` check runs the service's
`config::` tests and the build compiles `system-sandbox-access` and packages it
with `scripts/package-sandbox-access.py` as `sandbox-access-darwin-arm64.tar.gz`
(`bin/system-sandbox-access` and `LICENSE`, the Mac `local-sandbox-access`
payload). The Mac developer-preview publisher makes that archive the component's
point, so a merged fix reaches Mac installs without a hand-made release.

## Mac sandbox agent

`sandbox-agent-darwin.json` is the Releases recipe of the Mac `sandbox-agent`
component: the Linux agent a Mac owner delivers into its team workspace and
thread sandboxes. Enroll it with `platform: "linux/arm64"`, the local Linux
agent's execution settings (`local`, `process`, and the same local model) and
only arm64 artifact inputs. A Mac workspace has no hosted Vertex service account
or Bedrock broker. The required `p384-session` check verifies the embedded model
settings and runs the packaged agent's session proof. Its `source_paths`
and `sdk` source input are the agent recipe's, so a merged agent change builds it
too. `build-sandbox-agent` builds the Agent package and keeps only its
`sandbox/agent.json` and `sandbox/agent.tar.gz`; that directory is the
`--upstream-source` of `scripts/native-local-darwin-build.py sandbox-agent`, whose
build report the Mac developer-preview publisher takes like any other component.

## Hosted agent for AWS

The Linux AMD64 hosted Studio and OpenShell recipe retains a second
`agent-bedrock.oci.tar` alongside the Vertex image. Each package compiles its
own sandbox definitions and model settings from the same admitted source,
SDK and artifact inputs. The Bedrock model pin lives in `hosted_agent.py`.
The existing native archive remains the Vertex package.

Publication pushes the Bedrock image first. The Vertex image carries its
immutable digest in `com.tryhamster.hosted.bedrock`. Both images identify the
same source and managed build. The AWS channel publisher follows this binding,
checks the Bedrock deployment and sandbox identities, and signs the resulting
Kubernetes target. No tag lookup is needed to select the AWS package.
