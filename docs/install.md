# System deployments and the retained installer

The native `system-agent` application executes Discovery and Delivery through
Adam in OpenShell environments. That execution architecture is separate from
installation packaging. Current deployments use an explicit operator-selected
host or tenant catalog, its verified artifacts, and private configuration.
The word `native` means OS processes; it does not identify the services in a
catalog or establish that a deployment contains only the new runtime.

For source development, use [Studio's local guide](../apps/studio/docs/local.md)
and the [agent guide](../apps/agent/README.md). Prepared Linux hosts use their
recorded `/etc/system/host.json` and its selected catalog; see
[native tenant hosts](#native-tenant-vm-hosts). Do not substitute a different
catalog or initialize over existing data.

## Standalone first-owner setup

The Standalone operator's provisioning
provisions a dedicated identity service in hosted mode. On a fresh installation
with no configured bootstrap subject, its private setup capability creates the
first human as an installation administrator with designated recovery sign-in.
It does not enable public sign-up.

After identity and Studio are ready:

1. On the installation host, read `/var/lib/system/identity/setup-token` using
   the operator account's administrative access. Keep this credential private.
2. Open the installation's HTTPS Studio origin at `/#setup=<code>`, replacing
   `<code>` with that file's contents. The fragment is not sent to the server.
3. Create the administrator's account with an email and password, then sign in,
   name your first project when Hamster asks for one, and open Settings to
   configure the installation's identity providers.

The capability works only while both Studio's user and organization stores are
empty. A second claim is refused, including after a restart. It cannot add
another administrator to an existing installation. Hosted installations with a
configured bootstrap subject continue to require their provisioned SSO owner;
the setup capability cannot replace that owner.

Keep `STUDIO_IDENTITY_SETUP_TOKEN_FILE` configured in the installation-owned
identity configuration after setup. Removing that setting without configuring
a replacement bootstrap owner revokes the recovery administrator's installation
authority on restart; it does not reopen setup.

### Self-hosting on your own domain

A default local install listens on `http://127.0.0.1:17410` (with its identity
service on `http://127.0.0.1:17481`). To serve Hamster OSS to a team on your
own HTTPS domain behind a reverse proxy (such as Caddy or nginx):

1. Terminate TLS at your reverse proxy and configure routing for your domain:
   - Forward `/.well-known/openid-configuration`, `/oauth/v2/*`, `/oidc/v1/*`,
     and `/idps/*` to `http://127.0.0.1:17481`, preserving the `Host` header,
     setting `X-Forwarded-Proto: https`, and stripping
     `x-zitadel-instance-host` and `x-zitadel-public-host`.
   - Block `/internal/*`, `/admin/v1/*`, `/management/v1/*`, `/system/v1/*`,
     `/v2/*`, and `/debug/*` (return `404`) so internal and identity
     administration endpoints are not exposed publicly.
   - Forward all other paths (including WebSocket upgrades) to
     `http://127.0.0.1:17410`, preserving the `Host` header.
2. Create a `0600` JSON configuration file setting `STUDIO_PUBLIC_ORIGIN` to
   your HTTPS origin, for example:

   ```json
   {
     "STUDIO_PUBLIC_ORIGIN": "https://hamster.example.com"
   }
   ```

3. Run `system install --config /private/path/system.json` on a fresh
   installation so identity and Hamster both initialize with your HTTPS origin.
   On an existing installation `system install` keeps the installed
   configuration, so when you start from the one-line installer, run it with
   `SYSTEM_SKIP_INSTALL=1` so that this command is the first install.
   Note that `system install` does not run Studio's built-in nginx proxy, so
   handle per-client rate limiting at your reverse proxy (see
   [Request limits behind a proxy](#request-limits-behind-a-proxy)).
4. Read the one-time setup code from
   `~/.local/share/hamster-system/local/config/studio-identity/setup-token`
   (or `<state-dir>/config/studio-identity/setup-token` when using `--state-dir`),
   open `https://<your-domain>/#setup=<code>` in your browser to complete
   first-owner setup, and then invite teammates as described below.

### Invite the team

Public sign-up remains closed.

Invitations are by email address. A new account needs the identity provider to
allow local password authentication. If it does not, Hamster refuses the
invitation before it creates an account; an address that already has an
account (for example, through single sign-on) can still be invited.

1. Sign in as the installation administrator.
2. Open Settings → People → Invitations → Invite a member, then enter the
   teammate's email and, optionally, their name.
3. Create the invitation. If the identity service sends mail, People shows
   "Invitation sent." and the teammate receives the link by email. Otherwise,
   People shows a link to share privately with the teammate:
   - For an address that already has an account, a join link. It works once,
     only for that account, for seven days. Inviting again gives a new link and
     stops the earlier one.
   - For a new account, an invitation link. Creating it requires a sign-in
     within the last five minutes, so complete reauthentication if prompted.

   An administrator can revoke an invitation before acceptance.
4. The teammate opens that installation's link. A new teammate sets a password;
   a teammate with an account signs in with it. They join
   the existing workspace with Editor and Executor access, not installation
   administration. Approval and Git access require separate roles.
5. On later visits, the teammate signs in at the same Hamster origin with their
   email and password. Do not use the first-owner setup capability or ordinary
   account creation to join the team.

### Optional integrations

Settings shows some integrations as not set up on a new install. This is what
each one needs on a native install (`system install`).

#### Signals telemetry

A new local install starts with Signals telemetry off, because ClickHouse,
ClickStack and MongoDB use about 1 GB of memory. To turn it on, run:

```sh
system signals on
```

Every project of your organization without a repository of its own then uses
this install's own Signals. You do not connect
anything: the Signals page and alerts include each project.
`system signals off` stops the telemetry services again and keeps their data.

An install from before this connection existed gets it the next time
`system update` installs a new release.

#### GitHub

A native install has no GitHub App, so Settings → Instance → Source says
"No GitHub app configured". Keep your projects' code in Built-in Git, this install's
own Git server: Settings → Project → Source creates a repository and shows its
clone address. A native install cannot connect a GitHub App yet.

Installations that run Studio with their own environment (for example on
Kubernetes) connect a GitHub App in one of two ways: give sandbox access the
App, or set `STUDIO_GITHUB_APP_ID`, `STUDIO_GITHUB_APP_SLUG`,
`STUDIO_GITHUB_CLIENT_ID`, `STUDIO_GITHUB_CLIENT_SECRET` and
`STUDIO_GITHUB_PRIVATE_KEY` (or `STUDIO_GITHUB_PRIVATE_KEY_FILE`) on Studio
together. See [Source](../apps/studio/docs/source.md).

#### Slack, Teams and project secrets

Slack and Teams apps, the Slack decision model key, project secrets, provider
connection keys and Git export tokens are kept in Studio's own database,
encrypted one secret at a time with AES-256-GCM. A database dump or backup
without the key holds only ciphertext; no API response, log line or error ever
holds a value.

The installer makes the key once, on the first install or the first refresh
after this release, and every refresh, update and reinstall keeps it:

- A native install (`system install`) keeps it at `apps/studio-secrets-keys` in
  the installation state directory (`~/.local/share/hamster-system/local` by
  default).
- A standalone host keeps it at `studio-secrets-keys` in the runtime
  configuration directory (`/etc/system-runtime` by default).
- A hosted tenant keeps it in the tenant's `studio-secrets-keys` Kubernetes
  Secret.

**Back up the key with the install.** Without it, people must enter their app
secrets again. Installations that run Studio with their own environment give
the key with `STUDIO_SECRETS_KEYS_FILE` (a file) or `STUDIO_SECRETS_KEYS`.
Without a key, Studio still starts, and Settings says this install has no
encryption key.

The key setting holds `<key id>:<base64 of 32 bytes>` pairs separated by commas;
the first is the current key. Make a key with
`printf 'install-1:%s\n' "$(openssl rand -base64 32)"`. To rotate, put a new pair
first, keep the old one after it, and restart Studio: it re-encrypts older
secrets in the background. Settings → Instance → Secrets and
`studio secrets keys` show how many secrets use each key; remove an old key only
when its count is 0.

Earlier releases kept these values in Google Secret Manager
(`STUDIO_PROJECT_SECRETS_GCLOUD` with `STUDIO_PROJECT_SECRETS_PROJECT`, or
`STUDIO_PROJECT_SECRETS_SECRET`). Studio still reads those references. An
operator moves them into the database once with `studio secrets move` (a check
that changes nothing), then `studio secrets move --apply`; `--verify` compares
every moved value with its Google copy, and `--reverse` puts the Google
references back. Reports name kinds, counts and row IDs only.

### Request limits behind a proxy

Studio limits requests for each client address. Where Studio runs its own proxy
(`STUDIO_PROXY_LISTEN`), set `STUDIO_PROXY_TRUSTED_PROXIES` to every proxy that
appends to `X-Forwarded-For` between the client and that proxy, as addresses or
ranges separated by commas, such as `10.0.0.0/8,192.0.2.0/24,2001:db8::/32,198.51.100.7`.
That proxy then takes the client address from `X-Forwarded-For`. With a proxy
missing from the list, everyone behind that proxy shares one budget. Without the
setting, or behind a proxy Studio does not run, the limits count the proxy's
address, so everyone behind it shares them.

## Retained portable installer

The portable `system install` path remains available for operating and migrating
recorded installations. On an unconfigured machine it still defaults to the
`native` profile, Local scope, and latest release. Complete portable catalogs
contain Studio, the native agent, identity, Releases, Signals, the Git service
and their dependencies.

System releases after v0.1.37 no longer ship the older Discovery/Run
composition: the Runs server, Horde with its setup listener and bridge, the
Adam `branch-agent` Discovery host, and the Codex CLI. The producers remove
them from every native and host-Docker catalog. Updating an installation to
such a release retires those services, stops their processes or containers,
and keeps their data on disk. Studio conversations that still belong to the old
`branch-agent` host, and their Run history, are no longer served after that
update.

No automatic runtime-ownership conversion is implemented by
selecting `native`, changing a version, or restarting. Preserve the exact selected catalog, platform, service
identities, data, credentials, and unfinished operations when maintaining an
existing installation.

The retained interface accepts `native` or `cloud`. `system install docker` is
no longer available. An existing Docker installation keeps working on the release
it already has: `start`, `stop`, and `status` still operate it, and `status`
reports that Docker is no longer updated. Update checks and the background
reconciler do not download a newer release. Reinstall with the native installer.
Its catalog selects the actual service set. Artifact verification and installation
checks must pass for that selected profile; one platform's packages cannot
substitute for another's. The portable path uses Git, GitHub CLI, Python, and gzip.

The following configuration and lifecycle instructions apply to those retained
catalogs. Use their reviewed release and private state directory explicitly.
They do not provision or qualify a different execution topology.

The current source supports independent local Studio accounts on loopback
installations. Local setup does not require the Dashboard or a Hamster/Google
account. The installer generates a private one-time setup code at
`config/studio-identity/setup-token` in the installation state directory
(`~/.local/share/hamster-system/local` by default; an older Docker installation
kept it at `config/studio-local-setup-token`); use it once to create the local
account in Studio. On a Mac terminal, `system install` opens Studio at
`/#setup=<code>`; the code stays in the URL fragment, so it never reaches a
server log, and Studio prefills it on the account-creation page
(`SYSTEM_NO_OPEN=1` disables opening). Existing users can add local sign-in
from personal Settings without changing their identity or history. See
[Studio's local setup](../apps/studio/docs/local.md) for the source launcher.
Older published distributions retain their prior behavior until upgraded to a
distribution containing this feature.

System sends one-minute summaries of platform usage and errors to
`https://telemetry.tryhamster.dev`. New installs and upgrades enable reporting
unless the operator has disabled it. A fresh interactive `system install` asks
whether to share these summaries. For unattended installations, pass
`--product-telemetry yes` or `--product-telemetry no` to set the preference.
Use `system telemetry status`, `system telemetry enable`, or
`system telemetry disable` against the same state directory. Disabling stops
capture and clears queued summaries as the running Studio observes the change.
Hamster OSS turns OpenShell's upstream telemetry off.

Each installation keeps its own traces in local Signals. System traces describe
the platform, Inference traces describe model execution, and Product traces
describe the application the customer builds. Fleet reporting sends only counts,
latency buckets, fixed outcome codes, and installed release information. Managed
installations use a provisioned write key, and standalone installations generate
a private key and enroll on first export.

Installation and initial setup require no model credential file. Inference is
configured separately through the supported provider and authentication method
for the selected runtime, including providers connected through Settings. The
agent stays available without model credentials; an inference request needs
access to its selected provider.

For retained packages that use an explicit ChatGPT access file, the following is
an optional configuration example, not an installation prerequisite:

```sh
system install --release-dir /private/path/reviewed-release --config /private/path/system.json
```

The configuration is a JSON object with string values and permissions `0600`:

```json
{
  "SYSTEM_AGENT_CHATGPT_ACCESS_FILE": "/private/path/access-only.json"
}
```

An existing Docker installation can still set `"SYSTEM_CLICKSTACK_ENABLED": "1"`
in this private configuration for ClickStack and its MongoDB container. That
does not update the installation to a newer release. Omit the setting, or use
`"0"`, to leave ClickStack off. Only the strings `"0"` and `"1"` are accepted.

Native System model configuration belongs to the selected agent package and its
operator-owned execution route. OpenShell provides the execution environment.
See [native package configuration](../apps/agent/docs/native-package.md)
for supported model providers and credential boundaries.

Preserve the existing native authored-owner upgrade gate: changing the agent
source revision requires a separate state directory or an explicitly supported
ownership migration. A package rebuild alone does not migrate retained sessions.

Optional Google sign-in needs `STUDIO_GOOGLE_CLIENT_ID`,
`STUDIO_GOOGLE_CLIENT_SECRET`, and an explicitly authorized Google subject
(`STUDIO_BOOTSTRAP_SUBJECT` for the bootstrap owner). Register Studio's
`/auth/callback` URL with that client. Hosted and tenant profiles retain their
required identity policy. The selected artifact declares its execution profile;
configure model access separately when needed. Installation does not copy ambient login sessions or invent provider
credentials. Acceptance and release remain explicit user decisions.
Studio creates the owning workspace on the first successful authorized sign-in.
In Studio, add a project by selecting one of the installed repositories, then
use Chief to plan and execute work.

To select an exact release while operating the retained portable installer:

```sh
system install --version REVIEWED_RELEASE_TAG --config /private/path/system.json
system install --release-dir /private/path/release --config /private/path/system.json
```

A release directory contains `distribution-manifest.json` and the assets it
references. Asset hashes and native deployment identities are checked before
use. Unchanged native packages keep their actual reviewed source and deployment
identities; a distribution version does not manufacture a new agent identity.

For release assembly, `scripts/package-distribution.py` accepts a repeatable
`--cli-archive TARGET=/private/path/production-evidence.json` input. This selects
an independently built CLI/bootstrap archive after the Native catalog defaults.
For example, use `aarch64-unknown-linux-gnu` for a Linux ARM64 helper built by the
existing component builder. The input is that builder's `production-evidence.json`,
with matching top-level and `artifacts.system-helper.sourceCommit` values,
archive path, SHA-256, byte length, platform, and per-member hashes and lengths.
The archive must contain exactly the executable regular file `bin/system`,
with matching platform headers.
Links, duplicate or extra members, and conflicting output provenance fail assembly.

The producer verifies the original commit in the local repository. An ancestor
is accepted only when every tracked path and file mode matches the distribution,
except the exact packaging script, its Python and Rust regression files, and this
installation document. Changes to build inputs, dependency pins, or other files
require rebuilding the CLI. The CLI retains its actual source commit; its published
provenance records the original source tree, builder-evidence digest, and archive
and member identities. Both CLI and provenance assets receive the manifest's
normal hash and length checks.

A CLI override leaves Native catalog documents, component archives, source and
deployment identities, and qualification claims unchanged. It preserves an input
`assembledConsumerQualified: false`; packaging does not qualify that consumer.
The override does not expand installer platform support or waive installation,
existing-session, model, owner-authorization, or production readiness gates.

```sh
system status
system stop
system start
```

Stop preserves persistent data. Start uses the recorded installation and existing
private configuration. Repeating installation preserves generated credentials
and workspace configuration. These commands manage only the selected
installation's recorded resources and application processes.

Native installations owned by a local user, on Apple Silicon macOS and on
Linux, support component and dependency updates through the same transactional
engine as Linux tenant hosts:

```sh
system update --plan
system update --component studio
system update --dependency postgresql
system update --pin --component studio --version RELEASE_TAG
system update --unpin --component studio
system update --rollback
```

Run these as the installation owner. Local is the default scope; add
`--scope standalone` or `--state-dir PATH` to select another installation. The
updater preserves persistent data, existing credentials, and the recorded port
offset. It verifies signed release metadata and restarts only affected services.
Unsupported schema or authored-agent ownership changes remain held.

A fresh distribution with signed update metadata registers its baseline during
installation. Running the installer again registers the baseline of an
installation that has none yet, then updates it to the current release of its
selected track; the installation keeps its data and settings. While it runs,
Studio checks for updates every minute. An older native installation without
signed metadata needs a matching signed baseline:

```sh
system update --adopt --version BASELINE_RELEASE
```

Adoption validates the installed artifact identities before registering update
state; it does not reinstall the product or replace its credentials. Subsequent
`system update` commands follow the latest published Mac release. Private
GitHub releases use the existing `gh` authentication; local users do not need
GCP credentials. See [native updates](native-updates.md) for offline mirrors,
pinning, rollback, release production, and qualification requirements.

Docker installations are frozen on their current release, so there is no Docker
upgrade. The notes below describe an installation that is already running.
Docker upgrades preserve conversations owned by an older authored agent revision:
the original verified package, listener, and state remain available, while new
conversations use the selected revision. Studio changes the connection transport
when reaching a retained host listener without changing its recorded owner or
signed assertions. Host-compatible retained packages use their recorded process
lifecycle. An ARM64 Mac Docker installation runs a retained Linux ARM64 package
in a private Compose service pinned to its original verified Discovery image.
The service preserves the package, state, credentials, and deployment identity,
and exposes its listener only on loopback. Missing provenance or a conflicting
container identity holds the upgrade.

The public runtime URL remains part of the owner's authenticated identity. The
Docker renderer preserves it and uses the configured current owner's private
container address only for transport. If a prior Linux renderer froze the shared
Discovery DNS address into a conversation, System captures an explicit alias
from that owner's private rendered configuration and verified package. The alias
binds the organization, tenant, project, application, and revision to the original
public owner. Stored conversations and grant bindings remain unchanged. Ambiguous
or missing owner provenance holds the operation; a newer current revision never
inherits the older owner's work.

Host Docker commands use the Unix socket recorded in the installation's private
`images.json`. Invalid recorded configuration holds the operation. When no image
lock exists, the installer uses `/var/run/docker.sock` only if it passes the same
validation; another socket requires explicit installation configuration.

Native installations retain their authored revision during
ordinary upgrades; changing that revision requires an explicit ownership migration.

Use `--scope standalone` for Studio. Use `--state-dir` to choose another private
location. For an isolated retained-catalog installation, select a separate state
directory and `--port-offset 1000`; this also selects separate Compose resource
names. This does not convert its service topology. Register the corresponding Studio callback URL before
signing in. Existing lower-level `system local` and component setup commands
remain available to operators.

Native installations seed their canonical repositories from the catalog's source
files without requiring or injecting a Dockerfile. Studio consumes the verified
`sourceArtifact`, using its root when the catalog omits `sourcePath`; Local uses
the bundled example sources. Existing clean repositories retain their commits,
and source seeding refuses to overwrite uncommitted work.

Cloud uses an explicit private configuration containing the stack and image lock;
see [cloud setup](../distribution/cloud/README.md). Installation retains the
existing production readiness gates. An existing Docker receipt keeps that
profile and is not updated; selecting another profile requires a separate state
directory and a native install.

Select the private distribution release for your platform. Publication requires
its artifact and installation qualification to pass. Published 0.1.1 retains
its Docker behavior; existing installations keep their recorded profile.

### Naming upgrade

The application contract uses `STUDIO_*`, `ADAM_STUDIO_*`, `studio-service`,
`studio_*` authorization attributes, and the `studio` acceptance issuer. The
self-hosted installation profile is `standalone`; its tenant identity, public
origin, cloud project, service account, storage buckets, and release catalog
remain operator configuration. Changing the profile name does not rename cloud
resources or create a new tenant.

Upgrade producers and consumers together. Supply the current installation's
public Vertex binding and publication locations explicitly. Keep its private
state directory and existing project, organization, account, and deployment
UUIDs. The packaged component catalog preserves its established UUIDs.
The Studio database migrator accepts only the exact recorded historical SQL
checksums and applies the canonical schema names in a forward migration.

Acceptance signing is a coordinated Studio/Releases contract change. Before
replacing the producer and verifier together, reconcile persisted acceptances
and drain dispatched release operations while the matching deployed pair is
still available. Read Releases' authenticated
`GET /v1/releases/{key}?tenant_id={tenant_id}&project_id={project_id}` using the
original release idempotency key and owning tenant/project. Match its receipt
to Studio's stored operation and accepted checkpoint; an unknown or unfinished
release needs reconciliation before rollout. Studio's `decisions.get` tool with
`decisionId` reads the owning human-decision receipt when applicable.

Preserve stored proof bytes, signatures, operation IDs, and immutable request
hashes. Re-signing an existing acceptance changes the request identity and is
not a migration. A restart or configuration rename does not migrate accepted
proofs. Completed successful releases support historical readback through the
authenticated Releases receipt and the exact stored acceptance; readback retains
the original issuer, payload, and signature and grants no new promotion authority.
**Production preflight is pending:** inventory retained acceptances,
resolve any that still require promotion, and record the completed release
reconciliation before deploying the new producer/verifier pair. Source checks
alone do not establish that production state is ready.

Private installer receipts and environment files require an operator migration
before this version can adopt an older installation. Update their profile and
configuration field names while preserving the stored identities, credentials,
resource URLs, and artifact hashes. Do not initialize a replacement installation
over existing data. Retained agent sessions still require the existing authored
owner compatibility procedure.

The browser uses the `studio` storage namespace and session cookie. On startup,
it migrates recognized drafts, preferences, and pending command records to the
canonical namespace, preserving their values and operation IDs. It removes a
source record only after verifying the copied value; conflicting records or
unavailable writes stop startup for recovery. An existing canonical value wins
and conflicting prior data is archived for recovery without reviving completed
commands. The migration never
replays a command.

## Native tenant VM hosts

Ubuntu 24.04 LTS Minimal AMD64 tenant images use systemd and the complete native
catalog, including helper processes. No container runtime is needed. `system host
prepare --config /etc/system/image.json` verifies the distribution archives and
prepares immutable software under `/opt/system/prepared`; it creates no tenant
state. The image must already contain `/usr/local/bin/system`, compiled Studio
assets, and the complete release directory. First boot compiles and downloads
nothing.

After mounting the separate `system-data` disk at `/var/lib/system`, run `system
host bootstrap --config /etc/system/host.json`. The private schema-1 host config
records the tenant ID, HTTPS public origin, data and release directories, native
catalog, artifact/status storage scopes, signed channel URI, and public-key PEM
path. `enrollment` must explicitly be `deferred`. Bootstrap generates a unique
installation ID and internal credentials on the data disk. It preserves them on
reboot and boot-image replacement, and does not invent OAuth credentials, model
keys, user identities, or project grants. Studio listens on port 8080, with its
existing login page and a minimal `/health` readiness endpoint. Enrollment and
credential-dependent operations remain unavailable.

Bare `system install`, `start`, `stop`, and `status` detect the host configuration
on Linux; explicit portable installations retain their existing behavior on other
hosts. `system host status --config /etc/system/host.json` reports each catalog
entry's systemd state, main PID, restart count, and readiness, with an aggregate
`healthy` flag. All catalog entries must pass; no reduced profile is qualified.

Services share one dedicated unprivileged `system` Unix identity within the
single-tenant VM trust boundary. The data-disk root is root:system mode 0750;
service state subdirectories are mode 0700 and secrets are mode 0600. This
protects root-owned update controls from service renames while allowing only the
dedicated group to traverse. Immutable code and
host service definitions are read-only in service namespaces, and root owns
installation and updates. Units execute the catalog's foreground commands,
initializers, readiness checks, and order; systemd supervises restart and graceful
shutdown. A common slice bounds memory and swap, task limits prevent uncontrolled
process growth, and journal storage and per-unit log rates are bounded. This
milestone does not split the catalog's shared private state across separate Unix
identities. Keep the initial 20 GiB boot disk, 10 GiB data disk, and 2 GiB maximum
swap; qualification determines whether the complete stack fits 1 or 2 GiB RAM.

A root update timer checks desired versions every minute with jitter. OS security
maintenance runs daily at 03:00 UTC, applies security-origin packages, and requests
a required reboot only before 04:00 UTC. Other unattended apt timers are disabled.
OS maintenance, direct lifecycle operations, and the signed application updater
share `/var/lib/system/.maintenance.lock`; a held lease blocks competing work.
Persistent `updates/quiesced.json` also prevents application starts and OS
maintenance across VM replacement. The independent update timer remains active
so the control plane can explicitly resume the matching operation.

The initial host profile reserves small database and runtime budgets while keeping
all catalog services enabled: PostgreSQL uses 16 MiB shared buffers and 20
connections; MongoDB uses a 0.25 GiB WiredTiger cache; each ClickStack Node process
has a 64 MiB old-space budget; ClickHouse uses a 256 MiB server budget, 128 MiB
query budget, and 8 MiB caches; RustFS uses two runtime workers and a 16 MiB object
cache. These are qualification inputs, not a claim that the complete stack fits
1 GiB. Heap and cache settings do not bound total process RSS. The implementation
uses the owning [PostgreSQL memory settings](https://www.postgresql.org/docs/17/runtime-config-resource.html),
[MongoDB cache setting](https://www.mongodb.com/docs/manual/core/wiredtiger/),
[Node heap setting](https://nodejs.org/docs/latest-v24.x/api/cli.html#--max-old-space-sizesize-in-mib),
and [pinned RustFS runtime settings](https://github.com/rustfs/rustfs/blob/6de965ae3c965a78ff819fbcd7acd4aa44177d92/crates/config/src/constants/runtime.rs).

Selecting the `system-helper` application also replaces `/usr/local/bin/system`
atomically from that verified artifact. The running updater finishes from its
existing executable; the next invocation uses the selected CLI. Compatible
rollback and VM replacement resume reconcile this root launcher with the retained
component selection, using the same verified artifacts and maintenance lease.
