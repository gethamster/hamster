# Local Docker composition

The explicit `composition_profile: "host-docker"` installation profile assembles
one scoped installation with eight persistent containers. Enabling
`features.clickstack` adds MongoDB as the ninth container. The existing profile
and published distribution locks remain compatible; this candidate does not
silently replace either running installation.

The planned installer defaults to native services with `system install`.
`system install docker` explicitly selects this Docker profile, without a
`--profile` flag. Subsequent `system start`, `system status`, and `system stop`
use the recorded installation profile. This positional interface is planned;
the published installer continues to use Docker until native qualifies.

| Container | Essential processes | Persistent state |
| --- | --- | --- |
| Studio | Studio Rust server serving its compiled web assets | PostgreSQL owns application records |
| Discovery | Adam conversation service, Adam Runs, qualified native System agent | Existing discover/runs volumes; scoped native state and observation spool |
| Delivery | Horde daemon, bridge/Git proxy, setup API, admission API, observation exporter | Existing Horde, Cargo/cache, admission, telemetry volumes; scoped host workspaces |
| Releases | Releases API, OCI registry | Existing release and registry volumes |
| Signals | Signals API; optional ClickStack API, frontend, and alert task | Existing Signals volume; dedicated ClickHouse; optional MongoDB |
| WALGIT | WALGIT server, RustFS; startup bucket initialization | Existing WALGIT cache and object volumes |
| PostgreSQL | PostgreSQL | Existing scoped `apps/postgres` directory, mounted at `/var/lib/postgresql` |
| ClickHouse | ClickHouse | Existing dedicated ClickHouse volume |

Module-owned `compose/host-docker.json` fragments and
`distribution/compose/host-docker-shared.json` are assembled through
`distribution/assembly.host-docker.v1.json`. The Rust build embeds the complete
template as `host-docker.template.json`; installed commands do not read source
checkout files. Helm and legacy Compose assembly are unchanged.

## Build inputs

Aggregate image recipes live under each module's `containers/host-docker`.
Studio builds from its declared `apps/studio` context. The aggregate recipes use
the repository root as their context. Adam, Adam Runs, Releases, and WALGIT link
Debian's glibc/libgcc/libm; Horde, Signals, RustFS, the bridge, and the registry
are static binaries. Signals uses the pinned ClickStack production image as its
runtime to retain Node and its native dependencies. Its entrypoint calls the
actual API, frontend, and alert commands directly; it does not start upstream
ClickHouse or MongoDB inside that container.

`system runtime build-images --repository <checkout> --inputs <images.json>
--native-package <directory> --output <new-file.json>` is the Rust build entrypoint.
Supply qualified Linux ARM64 upstream image IDs and a verified Linux ARM64
native-agent package from a clean Linux System checkout. The package must retain
its authored snapshots, manifest, source identity, compiler graph, binary hash,
and deployment identity. The Discovery build verifies all packaged bytes and
requires the actual Linux identity. A macOS package or generic sandbox image
cannot satisfy this gate. Rebuilt native identities require the existing explicit
session compatibility process; hashes are never manufactured to preserve affinity.

Build the Linux application with `system runtime build-native --repository <clean-system>
--sdk-repository <adam-checkout-containing-the-locked-commit> --execution-profile foundry
--platform linux/arm64 --sandbox-backend docker --model-provider tuara
--model-id google/gemini-4-argon --output <new-private-directory>`. The producer uses
real Git bundles and the owning native package script. Provider and model are
validated before external commands and compared with the exported package's
execution identity before returning a receipt. The existing defaults remain
`chatgpt` / `gpt-6.1-sol`; choosing Tuara without a model selects
`google/gemini-4-argon`. `--sandbox-backend process` produces a separate native
catalog input. Credentials are runtime inputs and cannot be passed as build options.
Build success does not qualify live Argon execution or change existing owners.

The build entrypoint checks each local input's exact Docker image ID and platform,
creates a build transport tag containing that full ID, and checks the tag again
before passing it to Docker. Those tags are not distribution pins. Candidate
output records actual aggregate image IDs, source commits, recipes, input IDs,
and the qualified native deployment identity. Normal publication binds those
identities into the reviewed private distribution; this command does not publish,
change versions, or update installations.

## Runtime boundaries

Small shell entrypoints start the essential processes, forward TERM/INT, reap
children, and exit when any essential process exits. There is no added supervisor
package or Rust process manager. The Rust CLI owns artifact verification,
configuration, image builds, and installation lifecycle. Existing native package
verification and compiled-snapshot packaging utilities retain their authored
implementation; they are not the installation control plane. Discovery uses
`system runtime exec` to read each child's private environment
separately with a non-evaluating parser, because Adam and the native agent both own
`ADAM_DB` and application-root settings. Legacy quoted environment files are parsed
as literals; new Studio/native/PostgreSQL environment files use raw values so
JSON, dollar signs, and quoted secrets are preserved. Compose 2.30 or newer is
required for `env_file.format: raw`.

Delivery and Releases use the existing host daemon through an explicit Unix socket.
No persistent nested Docker engines are created. Temporary worker and preview
containers run on that same host engine. The scoped workspace directory is mounted
at the identical absolute path inside Delivery so Docker can resolve worker bind
sources on the host. The installer must prove the worker sees the same daemon ID
and can read/write the scoped mount before this profile is qualified.

Host Docker access is an explicit local development capability: mounting the socket
read-only does not restrict daemon operations. The entrypoints derive the mounted socket’s actual group before dropping
privileges. Production Helm
isolation and cloud worker configuration are separate and unchanged.

Existing private DNS aliases remain available: `discover-runs`, `deliver-bridge`,
`deliver-setup`, `registry-admission`, `deliver-observations`, `registry`, and
`rustfs`. The registry remains `registry:5000` for private HTTP verification.
The host daemon publishes through the actual loopback endpoint
`127.0.0.1:<scope-port+50>`; the publisher verifies its real transport digest
against the internal registry digest. Docker Desktop cannot resolve a Compose-only
registry name from its host daemon. Preview adapters must likewise use a reachable
host registry endpoint while retaining the canonical verified release identity.

Public host bindings remain loopback-only. Studio uses offset 10, native execution
16, PostgreSQL 13, and the registry 50; existing service offsets remain unchanged.
An install binds its selected port offset before publishing bootstrap configuration.
Plain `system local init` leaves fresh state unbound and preserves an existing
selection. Bootstrap reconciliation offsets pristine templates once, so a
preinitialized directory and interrupted installation retries retain the same
browser origins and preview ports, including offsets within the default port range.
The private `bootstrap-offset.json` selection rejects conflicting offsets; its
pending state permits recovery of partly written configuration. Only fields still
equal to pristine defaults migrate during that recovery. Custom operator origins,
preview allowlists, release settings, and storage policy remain operator-owned.
Native state and observations mount at their identical absolute host paths so
the SDK can bind its sandbox cache through the host daemon. Its scoped credential
file mounts read-only at `/config/chatgpt-access.json`. The native child retains
the actual unprivileged owner UID/GID of its state directory; Discovery does not
recursively change native history ownership. Adam and Runs retain UID 10001.
The root entrypoint reads each private child environment before dropping that
child’s identity. An installation whose native state belongs to root is rejected.

## Qualification and cutover gates

Tests verify the assembled resource set, optional MongoDB, lack of nested engines,
host socket/workspace paths, private service aliases, environment isolation, child
failure, and signal forwarding. Build every changed image from the declared recipe
and qualified inputs before publishing. Bounded recipe builds have verified the registry and RustFS static binaries
inside the Releases and WALGIT aggregate runtimes. Their version/help checks pass.
These are recipe checks, without installation state or a qualified user journey.
Discovery verifies the credential-free native snapshot before making only its
image directories readable and searchable by every runtime UID. A second build
verification runs without root or supplementary groups; package bytes, file
modes, deployment identities, credentials, and private state remain unchanged.
Source checks do not qualify a missing
Linux native package or an upstream preview adapter.

An isolated installation must prove Studio login, organization selection,
conversation/session affinity, shared documents, delivery through implementation,
preview, revision, acceptance, verified release, finding, and repair. Include
restart/lost-response recovery and cross-organization denial. Native Linux
session compatibility and host-daemon preview pulls must pass before Foundry or
Local is upgraded. Quiesce writers, retain consistent scoped backups and prior
artifacts, preserve all existing data and credentials, and roll back the affected
installation on failed qualification. No runtime mutation is performed by the
composition source migration itself.
