# Foundry and Local

For a complete product installation, use `system install` and follow [the installation guide](install.md). This runbook documents the existing lower-level service commands.

Foundry builds system checkpoints and promotes their existing images into Local.
Local builds Hello, Calculator, and Notes on durable Git branches. Cloud remains
a later target.

Studio is the human application in [`apps/studio`](../apps/studio/README.md);
Foundry remains an installation scope. Its `foundry` executable and `FOUNDRY_*`
configuration retain their existing identities. Use
[Studio's runtime runbook](../apps/studio/docs/local-runtime.md) to qualify an
isolated application candidate. Source consolidation does not replace a running
Studio or native-agent installation, migrate its state, or refresh its image pins.

Both installations use the assembled `compose/compose.template.json`, embedded in the Rust
`system` CLI. The editable service fragments live in `discovery`, `delivery`,
`releases`, `signals`, `sandboxes`, and `foundations`; shared inputs and the
assembly manifest live in `distribution`. Keep the rendered service, network,
volume, and installation identities unchanged when reorganizing these sources.
`system local init` generates private configuration
outside this checkout; `system local render` renders the digest-pinned Compose
manifest. Configuration changes take effect on the next deployment; deployment
never builds or pulls an image. Bind-mounted settings are fingerprinted so
Compose recreates the affected service when their contents change.

## Prepare and start

Use the native-image bootstrap/publisher to create `images.json` in each private
state directory. Before full startup, bootstrap can provide `foundation-images.json` with only
the `registry` and `sandbox-docker` digest pins, then run the `foundations`
operation. It starts the registry and two scoped Docker daemons without
placeholder application images. The publisher supplies the full image lock
afterward.

The installer expects this format:

```json
{
  "schema_version": 1,
  "platform": "linux/arm64",
  "images": {
    "discover": "localhost:17350/system/discover@sha256:<64 hex characters>"
  }
}
```

Every runtime and dependency needs a digest. The required keys are `discover`,
`discover-runs`, `deliver`, `deliver-bridge`, `release`, `signals`, `walgit`,
`rustfs`, `aws-cli`, `registry`, `sandbox-docker`, and `clickhouse`. Supply
`clickstack` and `mongo` together to make the optional UI profile available.
The example above shows the shape, not a complete usable lock.

Install the CLI with `cargo install --locked --path packages/system --bin system`, then initialize each installation once:

```sh
system local init foundry "$HOME/.local/share/hamster-system/foundry"
system local init local "$HOME/.local/share/hamster-system/local"
```

The initializer generates independent tokens and attestation keys, project
allowlists, and settings for local identities, Release, WALGIT, and Signals.
Repeating it preserves credentials. Git initialization also creates separate
operator, per-project release, and per-project proxy credentials. Supply
authorized model-provider settings in the private
`config/discover-provider.env` file and register the scoped Deliver accounts before testing agent work. The
installer never reads cloud secrets or copies login sessions.

Package the native worker helper with Delivery using the System-owned
`delivery/containers/delivery-tools/Dockerfile`. The explicit publisher request supplies
`DELIVERY_IMAGE` as a previously verified digest; the overlay preserves Delivery's
runtime user and entrypoint. Acceptance publication invokes `system-worker`
inside this image. A plain Delivery image supplies the setup API but does not
include this System helper.

After the publisher has supplied and made the locked images available to the
host Docker daemon, start and inspect an installation:

```sh
cargo install --locked --path packages/system --bin system
system local up local "$HOME/.local/share/hamster-system/local"
system local status local "$HOME/.local/share/hamster-system/local"
```

`up` uses `--no-build --pull never`. A missing image fails deployment instead of
starting a build. `status` checks real HTTP endpoints and reports container
state; healthy endpoints do not establish that the agent delivery loop passed.
`down` stops the selected installation and preserves its volumes.
Use `system local foundations` with the same scope and state arguments to start
the foundation services. Mutating local commands acquire the installation lease.
Startup checks host and Docker free space and verifies Delivery setup support
before replacing the manifest. The optional final argument sets the minimum free
GiB, defaulting to four. Runtime containers do not bind scripts from this checkout.

Register repository policies through WALGIT's API after startup:

```sh
system setup git local "$HOME/.local/share/hamster-system/local"
```

## Apply Delivery setup through its API

Install the Rust CLI from this checkout with `cargo install --locked --path packages/system --bin system`.
The pinned Delivery image must be built from Horde 0.6.19 or later and include
`horde setup-serve`; older images cannot
serve these operations. Publish and select that image before starting the
updated Compose installation. Deployment probes the pinned binary without
network access or mounted data before replacing the Compose manifest. The setup listener binds to host loopback on
17407 for Local and 17307 for Foundry, on a dedicated container network.

After initialization and startup, apply the component settings:

```sh
system setup local-plan local "$HOME/.local/share/hamster-system/local"
system setup local-apply local "$HOME/.local/share/hamster-system/local" account-pool
system setup local-status local "$HOME/.local/share/hamster-system/local"
```

The default operation set configures workspaces, execution profiles, and
storage. Account pooling is separate and opt-in: append `account-pool` to the
command. The CLI reads the installation's private configuration and sends
settings to Delivery's authenticated API. Delivery owns its database, account
homes, credential helpers, and workspace layout. The setup token is mounted
only into the setup service, never into the agent execution container.

Setup, lifecycle operations, artifact publication, promotion, and acceptance use
the native CLI. See [setup boundaries](setup.md) for the protocol and ownership.

## Runtime boundaries

| Runtime | Local address | Foundry address |
|---|---|---|
| Discover | `http://local.localhost:17400` | `http://foundry.localhost:17300` |
| Discover Run API | `http://127.0.0.1:17401` | `http://127.0.0.1:17301` |
| Deliver bridge | `http://127.0.0.1:17402` | `http://127.0.0.1:17302` |
| Release | `http://127.0.0.1:17403` | `http://127.0.0.1:17303` |
| Signals | `http://127.0.0.1:17404` | `http://127.0.0.1:17304` |
| WALGIT | `http://127.0.0.1:17405` | `http://127.0.0.1:17305` |
| ClickHouse | `http://127.0.0.1:17406` | `http://127.0.0.1:17306` |
| Delivery setup API | `http://127.0.0.1:17407` | `http://127.0.0.1:17307` |
| Optional ClickStack | `http://127.0.0.1:17408` | `http://127.0.0.1:17308` |
| Artifact registry | `http://127.0.0.1:17450` | `http://127.0.0.1:17350` |
| Builder Docker API | `tcp://127.0.0.1:17451` | `tcp://127.0.0.1:17351` |

Local production endpoints use ports 17420 through 17422; previews use 17430
through 17432. Foundry reserves the corresponding 173xx ports. All published
ports bind to loopback. Local identity mode is explicit and requires the
installation's human token; it is intended for trusted local development.

Discover's browser delivery flow uses an authorized project selector and a Run
panel alongside chat. A conversation retains its Thread, Brief, and Run across
reloads. Review controls bind to the displayed checkpoint. Pending feedback,
stale revisions, or failed validation hold acceptance and release. Browser
writes use the existing session, origin checks, CSRF protection, and a persisted
operation identity. A lost response reconciles the original request.

Automatic previews require the explicit `preview-pipeline` setup operation
described in [component setup](setup.md). Deliver reviews and validates the
integrated revision, publishes its immutable artifact, and signs its checkpoint.
Discover prepares the preview through Release. The user decides when to accept
and release it.

The `browser-local-v2` observer records evidence for work performed in the
browser. It cannot submit, build, sign, or promote work. After a model has
submitted the Run in chat, attach the browser session and Run identities:

```sh
system acceptance local attach --scenario browser-local-v2 \
  --state-dir /private/local --key browser-cycle-001 --project hello \
  --session-id SESSION --run-id RUN
```

Use the same key and project for the observer's `preview`, `feedback`, and
`release` stages after the corresponding browser actions. Repeat sequentially
for Calculator and Notes, then run `verify-suite` with `--foundry-state-dir`
and the appropriate `--foundry-key`. The compatibility Foundry key remains
`signals-accept-001`. All three projects require fresh conversations, distinct
initial and revised previews, and browser acceptance and release.

`system acceptance local faults --state-dir /private/local --key FAULT_KEY`
runs bounded exercises against disposable service instances using the
installation's pinned images. The exercises preserve released apps, provider
credentials, and account limits. Their private receipts must pass before the
browser milestone is complete.

The controller executes trusted development work inside the Deliver sandbox
with its own Docker daemon. Codex normally uses its workspace-write sandbox.
Local enables Horde's trusted Docker Codex mode for these explicitly trusted
workers, allowing Git metadata writes inside the container. That mode requires
the opt-in flag, a network-enabled executor, and the sandbox Docker endpoint;
it does not expose the host Docker socket.
Deliver itself is not privileged. A named volume shares that daemon's Unix socket with Deliver; the
host's Docker socket is never mounted. Both containers mount the same
`/workspace` volume so Docker can bind application source at its actual path.
Cargo caches and workspaces survive attempts. Release uses a separate deployment daemon, whose application ports
are forwarded through its outer container. Agents cannot reach that daemon
through the sandbox execution network.

Discover and its Run API share a network namespace so the agent tools reach the
sidecar on loopback. They remain separate processes and own separate SQLite
volumes. Release and Signals keep their embedded control stores. ClickHouse
owns telemetry; WALGIT uses the installation's RustFS bucket and materialized
repository cache. Mongo is started only with the optional ClickStack profile.

Foundry and Local use separate Compose project names, networks, credentials,
and authoritative volumes. Registries use installation prefixes for trusted
local work; those prefixes are not registry authorization boundaries. Project
workers use the Deliver bridge's `/git/{project}` proxy with distinct Git
credentials. The bridge alone holds each upstream worker token; Release holds
a separate per-project source token. WALGIT's global token mode does not provide
repository read ACLs, so the proxy enforces the worker's repository path.

After WALGIT starts, initialize and verify its repository policies:

```sh
system setup git local "$HOME/.local/share/hamster-system/local"
```

This creates only the configured repositories, grants writes to the matching
worker and Release principal, reserves `main` for Release and the bootstrap
operator, and prohibits force pushes for everyone. Repository auto-creation
on push is disabled. The helper reads its operator token from private state
and never prints it. Runtime denial tests still need to verify these controls
against the live WALGIT and proxy implementations.



Configure project worktrees before starting agent work, then verify the sandbox:

```sh
system setup local-apply local "$HOME/.local/share/hamster-system/local" workspaces
system local probe-sandbox local "$HOME/.local/share/hamster-system/local"
```

After project accounts have been explicitly registered with Deliver, install their
execution profiles. This command reads the installation’s private Git proxy
credentials and sends them to only its Deliver container over stdin. It does
not import provider accounts or print tokens:

```sh
system setup local-apply local "$HOME/.local/share/hamster-system/local" execution
```

The profiles keep Git helper tokens on the controller data volume, put the
installed Rust toolchain and Cargo target cache in managed account homes, and
add the project repository’s Git metadata plus shared compiler caches to the
Codex workspace-write roots. Provider authentication stays in each account’s
existing `CODEX_HOME`; the installer neither reads nor replaces it. On every
Deliver container start, the entrypoint restores controller and managed profile
links from persistent data before the daemon schedules work. The explicit
command checks Cargo and project Git from an environment with provider and
interactive shell variables removed. A cache-root smoke test should use
`codex sandbox` without a model call; a successful write does not yet establish
a warm agent build timing.

The workspace helper places worktrees under `/workspace/.horde-workspaces/{UUID}`
and retains a link at the existing controller path. Moving existing worktrees
requires explicit `--quiesced`; stop work first. An unexpected link or two
existing locations holds the operation instead of overwriting either.
The probe checks the worker UID, user namespaces, and a real read-only Docker
bind mount using an already-cached image. It does not build or pull.

Foundry starts with one execution slot. Horde can balance over multiple granted,
authenticated accounts of the same provider when an executor has no `account`
pin: it chooses by active allocations relative to account concurrency, then by
last dispatch. Account enrollment is explicit and does not happen during install.
Once two genuinely distinct provider subscriptions are enrolled and granted to
the Foundry system project, the activation command checks live accounts and
applies the pool change:

```sh
system setup local-apply foundry "$HOME/.local/share/hamster-system/foundry" account-pool
```

Run it only after the reviewed recovery Deliver image has been deployed into
Foundry and its image pin matches the running container. It requires two
active, authenticated, unexpired account profiles with the same Codex provider,
auth mode, and endpoint. It drains Foundry, checks for no active attempts or
uncertain allocations, removes per-role account pins, raises both the project
and runtime execution limits to two, restarts only Foundry Deliver from its
existing digest with no build or pull, verifies the new state, and resumes it.
If an application step fails, it restores the previous project configuration,
project limit, private environment, and Compose manifest; failed rollback
leaves Foundry drained for operator repair. Local remains at one slot. The
installed access-token credentials expire and must be renewed from each
account’s own login; the installer does not copy a host login or refresh it.
Shared Cargo and BuildKit caches still need the build publisher’s per-installation
serialization lease for incompatible writers.

Local also uses granted account capacity without increasing its one-slot
project limits. After a second account has been explicitly enrolled and granted
to Hello, Calculator, and Notes, reconcile future Run settings with:

```sh
system setup local-apply local "$HOME/.local/share/hamster-system/local" account-pool
```

The command requires two active, authenticated, unexpired matching provider
profiles for each project, validates the pinned Deliver image, and removes only
the five executor account pins using Horde’s atomic project configuration API.
It leaves account grants, project budgets, existing task settings, and the
running Deliver container unchanged. A new Run can then choose any eligible
account; a previously submitted task keeps its captured settings.

The trusted Docker Codex mode is explicitly enabled only on the Foundry and
Local Deliver services. Horde checks that it runs in the owned Docker sandbox
with the sandbox daemon before selecting its full-access Codex profile. The
host Docker socket is never mounted into the worker or bridge.

Each installation is a trusted development boundary. Its single Deliver
container and Docker daemon share all its project workspaces, so they do not
provide filesystem secrecy between project agents. HTTP and Git proxy grants
still enforce project operations. Untrusted multi-tenant execution requires
separate project workers and daemons before it can claim that isolation.
Discover uses its own localhost hostname so preview pages on `127.0.0.1` do not
receive its host-only session cookie.

Signed module contracts use Horde's immutable project UUIDs. The installer
computes UUID5 from `https://horde.sh/installations/{scope}/projects/{slug}` and
saves the mapping in private `project-map.json`. Discover grants, approved
repositories, bridge operations, and Release settings use those UUIDs. Git
repository names, workspace directories, image prefixes, and Git proxy routes
retain the readable slugs. Checkpoint identities are never rewritten to bridge
these two representations.

## Disk admission and acceptance

Full deployment checks host free space and runs `df` inside both scoped Docker
daemons before replacing its manifest. The default minimum is 4 GiB. Start
Foundations first; missing or ambiguous daemon identities hold deployment.
These checks inspect only the installation's Docker containers and never prune
unrelated resources.

BuildKit garbage collection retains approximately 16 GB in Foundry and 4 GB in
Local. These are GC targets, not filesystem quotas. Persistent Cargo registry
and target caches remain available across attempts. After Deliver starts,
configure its runtime disk control:

```sh
system setup local-apply local "$HOME/.local/share/hamster-system/local" storage
```

Deliver warns below 6 GiB, pauses below 4 GiB, and resumes above 8 GiB. It watches
the workspace and Cargo cache filesystems. Its pressure cleanup hook prunes
only unused BuildKit cache on the sandbox-owned Docker daemon while preserving
the installation's cache target. It never removes application images, source
branches, or another installation's resources. Cargo caches have no hard quota;
free-space admission and runtime suspension bound further work under pressure.
Existing manually adjusted cache settings survive configuration refresh.

Before publishing a new artifact, the publisher must run the scoped gate:

```sh
system local artifact-admission foundry "$HOME/.local/share/hamster-system/foundry"
system local artifact-admission local "$HOME/.local/share/hamster-system/local"
```

Run only the scope being published. The command measures that registry’s actual
volume, then reserves 2 GiB for the incoming artifact. New publication pauses
above 12 GiB in Foundry or 6 GiB in Local. The operator may adjust these
positive numbers in private `config/artifact-policy.json` after measuring
artifact sizes. Reusing an existing digest and deploying a locked image do not
pass through this gate. A single push larger than the allowance can exceed the
threshold; it is publication admission, not a filesystem quota.

The registries retain immutable manifests and blobs after a release. BuildKit’s
GC setting does not cap that storage, and the current installation has no
safe automatic registry deletion policy. Keep the free-space admission and
runtime pause enabled. Before adding retention, a scoped inventory must protect
all digests in current image locks, running deployments, open Run previews, and
accepted Release records. Registry blob reclamation then needs an operator
maintenance window with the registry stopped. Neither deployment nor a healthy
Compose status implies artifacts have been reclaimed.

Foundry's initial Signals component preview writes its small SQLite control
file under `/tmp` inside the nonroot application container. Its preview target
has no named `/data` volume, so a fresh root-owned Docker volume cannot block
startup. Preview data is disposable; this stage does not promise persistence
through container recreation.

The local acceptance suite must prove real agent work, branch integration,
checkpoint verification, promotion of the same digest after a merge commit,
and health checks for all three applications. Cold and warm timings are
recorded separately. A green Compose process list is only a startup check.
