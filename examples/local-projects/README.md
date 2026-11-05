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

## Project snapshot recipe

A project can commit `.system/sandbox.Dockerfile`. It builds that project's
sandbox snapshot: the thread image plus the toolchain and the dependency caches
the project needs. The snapshot prepares the environment, not the source: a
project with linked GitHub repositories gets their source when the thread clones
them into `/sandbox/repos`. See `notes/.system/sandbox.Dockerfile` (Rust),
`hello-node/.system/sandbox.Dockerfile` (Node), `hello-python` (uv) and `hello-go`.

The full guide, per ecosystem, is [the recipe guide](../../apps/agent/delivery/recipe-guide.md);
inside a thread `system-agent recipe guide` prints it. Check a recipe with
`system-agent recipe check [repository]` (no Docker, no network): it refuses a
recipe that does not start `ARG BASE`/`FROM ${BASE}`, copies `.`, a wildcard or a
secret, changes how the sandbox starts, writes a refused `sandbox.env` key, or
leaves out a manifest or lockfile of an ecosystem it caches. Studio applies the
same check to a Dockerfile a member uploads, and Delivery runs it before a trial
build. Each linked repository has its own recipe; the builder chains them, so a
recipe must not assume it runs first (install idempotently, append only its own
`sandbox.env` keys).

Rules:

- Start with `ARG BASE` and `FROM ${BASE}`. The builder supplies the thread image.
- The build context is the committed project tree (`git archive`), so ignored files
  such as `target/` and `node_modules/` are never sent. With `--allow-dirty` it is the
  working directory. Use `COPY` paths relative to the project root. For a project with
  a linked repository, build from a checkout of its default branch, so the caches
  match the lockfiles threads clone.
- Install every tool the project needs that the thread image lacks or pins
  differently. The image has Node (npm, pnpm, yarn, nvm), Bun, Go, Rust, Python with
  uv and a C toolchain under `/usr/local/toolchains`, linked from `/usr/bin`; tools a
  recipe links into `/usr/local/bin` come first on PATH. Hello Node installs its own
  `npm` there.
- Fill the dependency caches from the lockfiles, owned by `1000:1000`, at the path a
  thread uses (`/sandbox/.cargo`, `/sandbox/.npm`), then move them into the seed
  directory `/usr/local/share/system-minion/seed/` under the same name. Do not leave
  them in `/sandbox`: on hosted Kata `/sandbox` is an empty persistent volume mounted
  over the image, so nothing the image holds there is visible, and the sandbox
  filesystem policy admits writes only to `/sandbox` and `/tmp`, so a cache anywhere
  else in the image is unreadable. The thread entry copies each seed entry into
  `/sandbox` on first boot, unless the thread environment already has it (new
  downloads grow the copy on the volume, not the image's 1 GiB ephemeral root
  filesystem). The snapshot is a warm cache: a thread builds from it without
  downloading, and a thread that adds or bumps a dependency downloads it, because
  the thread policy admits crates.io for `cargo` and `registry.npmjs.org` for
  `node`, read-only. Other registries are not reachable from a thread.
  - Rust: `CARGO_HOME=/sandbox/.cargo cargo fetch --locked` for each workspace,
    then move `/sandbox/.cargo` to the seed directory, and `CARGO_HOME=/sandbox/.cargo`
    in `/etc/system/sandbox.env`.
  - npm: `npm ci --cache /sandbox/.npm` and move the cache, then `cache=/sandbox/.npm` and
    `prefer-offline=true` in npm's global config (`npm config get globalconfig`),
    which applies whatever `HOME` is. Keep `audit=false`: audit posts to the
    registry, which the policy refuses.
- Coding sessions and validation commands start with a cleared environment and
  their own `HOME`, so variables the tools need go in `/etc/system/sandbox.env`:
  `KEY=VALUE` lines, `#` comments and blank lines, values taken literally. Keys
  match `[A-Z_][A-Z0-9_]*`. The agent applies them before its own variables and
  accepts only cache and toolchain locations: `CARGO_HOME`, `RUSTUP_HOME`,
  `CARGO_NET_GIT_FETCH_WITH_CLI` (`true` or `false`), `GOMODCACHE`, `GOPATH`,
  `GOCACHE`, `PIP_CACHE_DIR`, `UV_CACHE_DIR`, `NPM_CONFIG_CACHE` (or
  `npm_config_cache`), `YARN_CACHE_FOLDER`, `PNPM_STORE_DIR`, `GRADLE_USER_HOME`,
  `BUNDLE_PATH`, `GEM_HOME`, `DENO_DIR`, `COMPOSER_CACHE_DIR` and `NUGET_PACKAGES`.
  Path values must be absolute. It refuses every other key, such as `PATH`,
  `NODE_OPTIONS`, `RUSTC_WRAPPER` or `NPM_CONFIG_REGISTRY`, and logs a warning.
  A file over 64 KiB or 128 entries is ignored.
- Copy the lockfiles and manifests and fill the caches first. Copy only the files
  that step needs: the builder fingerprints the base image, the recipe and the
  files the recipe copies, so a code-only commit needs no rebuild while a
  lockfile change does.
- Only a project without a linked repository puts its source at
  `/usr/local/share/system-minion/app/`, after the cache step. The thread copies it
  to `/sandbox/app`, a local git repository, on first boot. Copy the project's
  `.gitignore` with it, so the commit holds no build output or `node_modules`.
  This source is a build input, so a change to it rebuilds the snapshot.
- Do not change the base image's entrypoint (`/usr/local/bin/system-minion-entry`).
- Do not assume an architecture. The builder builds for the platform of the
  thread image (`linux/arm64` locally, `linux/amd64` in release), so download
  tools for `uname -m`.
- End with `WORKDIR /sandbox`, and do not set `USER`, `ENTRYPOINT`, `CMD` or `ENV`.
  The sandbox policy makes the image's working directory writable, so a different
  `WORKDIR` makes `/sandbox` read-only and the thread cannot start. Commands get
  `PATH=/usr/local/bin:/usr/bin:/bin`, so put tools there (Notes links its
  toolchain into `/usr/local/bin`) and other variables in
  `/etc/system/sandbox.env`. The builder refuses a snapshot that starts
  differently from its base.
- Optionally ship an offline check as an executable `/etc/system/sandbox.verify`.
  The snapshot builder runs it in the new image with networking off, the
  variables of `/etc/system/sandbox.env`, and a copy of the commit as the working
  directory `/sandbox/repos/<repository>`; a failure fails the build. Notes runs
  `cargo fetch --locked --offline`, Hello Node `npm ci --offline`.
- A recipe cannot read private sources: the snapshot builder holds no credential
  for them, so the BuildKit secret `github_token` exists only for operator builds.

Studio builds a project's snapshot itself (see "Project snapshots" in
[sandbox access](../../packages/sandbox-access/README.md#project-snapshots)): on a
member's rebuild, when the default branch moves (unchanged recipe inputs make that
a check, not an image build), daily, and when a release changes the thread image.

Build a snapshot for the running dev stack:

```sh
cargo dev snapshot <project-uuid> examples/local-projects/notes
```

This uses the stack's thread image and writes `snapshots.json` in the dev state
directory. The files the recipe copies must be committed (or pass `--allow-dirty`).
If the base image, the recipe and those files are unchanged, the command prints
"snapshot up to date". A recipe that copies `.`, uses a wildcard or bind-mounts
the build context is fingerprinted on the whole repository.
Restart `cargo dev up` to apply the snapshot; there is no hot reload.

Each registry entry records its base image ID and repository path. When
`cargo dev up` builds a new thread image, it rebuilds each snapshot on that base
before it starts the stack ("Rebuild snapshot `<template>`: base image changed").
If a rebuild fails, or the entry has no recorded repository, `cargo dev up`
stops: a thread must not run an old base image. Fix the recipe, or run
`cargo dev snapshot` again, or remove the entry from `snapshots.json`.

`--push <registry/repository>` also pushes the snapshot as
`<repository>:<template>` and records the image as `<repository>@sha256:<digest>`.
Hosted installations need this form; see `../../sandboxes/README.md`.

Prove a recipe offline the way the builder does (Python shown; Go runs
`go test` with `GOPROXY=off`):

```sh
docker build --build-arg BASE=<thread-minion image> -t proof -f hello-python/.system/sandbox.Dockerfile hello-python
docker run --rm --network none -u 1000:1000 --tmpfs /sandbox/repos:uid=1000,gid=1000,exec \
  -v "$PWD/hello-python:/src:ro" --entrypoint sh proof -c \
  'cp -R /src /sandbox/repos/hello-python && cd /sandbox/repos/hello-python &&
   env -i PATH=/usr/local/bin:/usr/bin:/bin HOME=/tmp/h $(cat /etc/system/sandbox.env) \
     sh -c "/etc/system/sandbox.verify && uv run --frozen --offline pytest -q"'
```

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
