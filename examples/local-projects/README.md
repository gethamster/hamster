# Local example projects

`hello`, `calculator`, and `notes` are standalone Rust repository seeds. Each
contains its own manifest, lockfile, toolchain pin, and source. `hello-node` is
a Node project with one npm dependency and `node --test` tests. `hello-python`
(uv, one dependency, pytest) and `hello-go` (one test dependency, `go test`) are
recipes for a project with a linked repository: they copy only manifests and
lockfiles. These four are fixtures for the project snapshot recipe; they have no
HTTP server. Register them as
separate WALGIT repositories and project grants; do not make their branches a
shared source repository. Shared dependency versions allow the builder to reuse
Cargo caches without sharing application data.

All applications listen on port 8080. `GET /healthz` reports health and
`GET /identity` reports the project, package version, built commit, and deployed
image digest. Deployment supplies `IMAGE_DIGEST`; the build embeds
`BUILT_COMMIT`. Neither value substitutes for verified build provenance.

- Hello serves its greeting at `/`.
- Calculator serves a form at `/` and adds finite numbers at
  `/calculate?a=2&b=3`.
- Notes serves its page at `/` or `/notes`, accepts plain text through
  `POST /notes`, and persists in `SQLITE_PATH` (default `/data/notes.sqlite`).

These intentionally small applications use a bounded, sequential HTTP server
for local acceptance projects. They are not public production HTTP servers.
Notes limits requests to 4096 bytes and HTML-escapes persisted content.

## Build explicitly; deploy existing images

`build.Dockerfile` works for each standalone repository. The builder and runtime
images are supplied by immutable digest; use a Linux ARM64 Rust 1.98.1 builder
and compatible Debian runtime. BuildKit retains registry, Git, and target caches
with exclusive writer locks. Tests run before release compilation. Only the
compiled executable enters the runtime image, under an unprivileged UID.

For a new registry artifact, the host driver checks this installation's registry
usage after a sandbox image reuse probe and before dispatching publication. A
local image cache hit skips the gate only when the registry tag has the same
immutable manifest digest. If a prior build succeeded but its push failed, the
retry still needs admission before the push. If the push succeeded but its
response was lost, the publisher pulls the registry tag to reconcile the digest
and verifies the source labels before reusing it. Neither path deletes images
or caches.

Use the system's explicit Local acceptance `publish` stage for project builds.
It archives the committed Run checkpoint inside Deliver and publishes through
Local's sandbox Docker daemon. The general `system build request.json` publisher
is reserved for the external bootstrap stage. Neither is a deployment hook.

## Automatically prepared dependencies

Link a repository and start a Delivery thread. The standard image supplies the
toolchains. Threads install and test their own checkout normally while the
installation prepares reusable dependencies from the default branch.

Commit reproducible dependency inputs: `uv.lock` or fully pinned requirements,
a supported Node lockfile, `Cargo.lock`, or Go module/workspace pins. Each
supported workspace is prepared independently. A later fresh thread restores
matching caches before installation, then runs the project's own tests. Branch
dependency changes use ordinary installation until merged to the default branch.
No repository Dockerfile or Dagger recipe is needed.

See [dependency preparation](../../sandboxes/README.md#dependency-preparation)
for outputs, compatibility and fallback behavior.

## Native verification

Use a shared target directory to reuse dependencies:

```sh
CARGO_TARGET_DIR=/tmp/local-examples cargo test --locked --manifest-path hello/Cargo.toml
CARGO_TARGET_DIR=/tmp/local-examples cargo build --locked --manifest-path hello/Cargo.toml
```

Repeat for Calculator and Notes, then run:

```sh
system acceptance examples /tmp/local-examples/debug
```

The HTTP checks start local processes, verify all three endpoints and identity,
exercise malformed requests, and restart Notes to verify persistence. No agent
provider or Docker build runs during these checks.

## Retained staged Local acceptance

This driver exercises the older Discover/Run/Deliver composition. It remains a
fixture for those callable APIs, not qualification of native System/OpenShell
delivery. Use the exact recorded artifacts and identities; do not provision this
stack as a prerequisite for the native agent.

The system driver `system acceptance local` uses credentials from the private
Local state directory without printing them. Give it one stable `--key` and
`--project hello`, `calculator`, or `notes`. Its operations are explicit:

1. `seed` registers Git policies and pushes the independent seed repository.
   After installing scoped Git helpers, `workspace` clones it into Deliver.
2. `agent` asks Discover to submit the bounded project objective and records the
   confirmed tool result. Repeating this operation observes its saved session.
3. `wait` observes Deliver until the worker commits a changed branch; `status`
   observes Discover. `integrate` then merges the current main into that branch.
   If an agent authored and tested a change but left its `implement` step failed
   without a commit, `recover` asks Horde to validate and commit that exact
   worker change on the same branch. It requires the failed Run and current head;
   the operator does not commit the worker's files directly.
4. `publish` builds that committed branch inside Deliver against Local's sandbox
   Docker daemon; provide immutable `--builder-image` and `--runtime-image`.
   The private receipt records the actual first-checkpoint build time and later
   checkpoint times separately, without claiming a cold cache that was not measured.
5. `checkpoint --build-receipt PATH` verifies the exact source/tree through
   Deliver and publishes the branch. Discover reconciles the signed checkpoint.
   `preview` waits for a healthy URL whose built commit and digest match it.
6. `feedback` targets that exact reviewed preview commit. `continue-feedback`
   observes Horde's native worker wake-up first; if none is pending, it adds one
   deterministic agent step to the same Run. A lost response is reconciled from
   that exact step. Repeat `wait`, `integrate`, `publish`, `checkpoint`, and
   `preview` for the feedback-driven revision. `wait` requires the new agent
   step to complete with a real attempt and a changed branch head.
7. `release` records acceptance of the final preview, promotes through Discover,
   checks the merge tree and deployment identity, then checks idempotent replay.

Every completed stage records timing in Signals. Secret-free private receipts
record identities and timings. A published artifact alone does not prove that
an agent performed the changes or that Studio promoted Local; the driver keeps
its overall readiness flag false until those separate gates have evidence.
