# Component-owned setup

System declares installation intent and calls component APIs. Each component
owns the changes to its database, accounts, and runtime files. Deployment
manifests create volumes, listeners, and the initial administrator credential.
They do not implement component setup by editing another service's database.

## Source and state ownership

The CLI entrypoint is in `apps/cli`, with its orchestration library in
`packages/system`. Install it from the repository root with
`cargo install --locked --path packages/system --bin system`.
Studio (`apps/studio`) owns shared product state and authorization; the native
agent (`apps/agent`) calls those APIs. Adam is the agent SDK; Releases and Signals are upstream services with their own
state. System runs its native Discovery and Delivery roles through Adam and OpenShell; Settings → Models sets the Discovery model, which Delivery runs on too, and it falls back to the Default row ([Connections](model-studio-admission.md#connections)). The older Horde Run integration remains separate and still has callers. The six component directories and
`distribution` declare how the services are composed; they do not grant access
to another component's database.

`standalone` and `local` are installation scopes. Studio's executable and
`STUDIO_*` environment variables name the application. A source move
does not replace stored project bindings, credentials, volumes, or receipts.
Keep all private installation data outside the complete System checkout,
including outside sibling application directories.

## Retained Delivery administration API

The following setup, observation, and registration instructions apply to the
retained component composition. They are not prerequisites for the native
System/OpenShell runtime and do not authorize a new Horde release. Preserve
existing operation IDs and component-owned state when maintaining that composition.

The Rust `system` CLI uses Delivery's dedicated authenticated administration
listener. This listener is separate from the project-scoped agent bridge.
Compose puts it on a dedicated bridge network with no other service attached
and publishes port 8091 only on host loopback (Studio 17307, Local 17407).
The bridge is not marked `internal`: Docker Desktop can suppress published
ports on internal networks. Separation from worker networks, the explicit
loopback binding, and administrator authentication protect this listener;
the bridge does not enforce an outbound traffic restriction.
Its explicit name, `hamster-<scope>-setup-api`, creates a new network when
upgrading an installation that used the old internal setup network, so Compose
can move the administration container without replacing other service networks.
The administrator token is read from a private installation file and mounted
only into the administration container.

The versioned protocol provides:

- `GET /v1/setup/capabilities` for version and operation support.
- `PUT /v1/setup/operations/{id}` for a typed operation.
- `GET /v1/setup/operations/{id}` for its durable receipt.

The supported operations are `workspace`, `execution-profile`, `storage`,
`account-pool`, `operational-observations`, and explicit
`project-registration`. Delivery
validates their inputs and performs its own changes.
Account pooling is explicit; default local setup does not opt accounts in.

A generic manifest has this shape. Keep manifests containing credentials in the
private installation directory, outside Git:

```json
{
  "installation_id": "example-local",
  "endpoint": "http://127.0.0.1:17407",
  "token_file": "config/delivery-admin-token",
  "operations": [
    {
      "key": "workspaces-v1",
      "kind": "workspace",
      "payload": {"projects": [{"id": "11111111-1111-4111-8111-111111111111"}]}
    }
  ]
}
```

Replace the example project ID with an existing Delivery project ID.

Use `system setup plan`, `apply`, or `status` followed by the manifest path.
Relative token paths resolve against the manifest directory. Remote endpoints
require HTTPS; HTTP is accepted only for numeric loopback addresses. Redirects
and environment-configured proxies are disabled.

Operation IDs include the installation identity, key, kind, and payload. A
repeated successful operation is not run again. If a request times out, the
client reads its receipt without blindly repeating the mutation. A `running`
or `failed` receipt requires investigation. Multi-project filesystem changes
are not atomic across a crash or I/O failure; a failed receipt can accompany
partial changes and requires manual reconciliation before another operation. If a newer operation of the same
kind superseded the original, reverting a manifest does not falsely report the
old settings as current: inspect the current configuration and use a new
operation key to express the new intent. CLI reports contain operation IDs,
kinds, and states, without settings or credentials.

## Retained composition bootstrap

`system` is the Rust installation CLI. It initializes private declarative
configuration, renders Compose, manages local lifecycle operations, publishes
explicitly requested artifacts, promotes verified release receipts, and runs
acceptance checks. Cluster maintenance and contract validation are native too.
Delivery execution profiles, workspaces, storage settings, and account pools
use its setup API. WALGIT repositories and policies use its operator API.
Delivery restores persisted profiles itself when it starts.

Bootstrap still supplies listener settings, initial credentials, and the startup
configuration required by Discovery, Releases, and Signals. These services do not
yet expose general administration APIs for replacing that startup configuration.
System does not open their databases or represent generated configuration as an
API operation. Production readiness and the complete agent-to-release cycle
remain separate acceptance gates.

The host-Docker `discover` container runs only System's native agent. Releases
after v0.1.37 no longer include the standalone Adam conversational service,
Runs, or the Delivery container (Horde, its bridge and the Codex CLI); an
update removes those containers and keeps their volumes. UI conversations and
maintenance use the native agent's owning route. An expired borrowed ChatGPT
credential stops the container; System does not renew it.
Selecting an API-key native profile preserves an existing private
`apps/chatgpt-access.json` mount without reading or replacing its contents. Only
a fresh installation with no such mount receives an inert empty object. This
preservation does not qualify the credential or move existing sessions to a new
provider.

In the retained `system local` composition, Discovery's Runs service receives
the private Signals producer endpoint and tenant credential through
`ADAM_RUNS_OBSERVATIONS_URL` and `ADAM_RUNS_OBSERVATIONS_TENANT_TOKENS_JSON`.
Bootstrap reconciles those settings on upgrade without exposing them to the
browser or agent process.

## Retained composition builds

The delivery agent builds, validates, and publishes artifacts from its OpenShell
sandbox. Installation does not register a separate publisher executable or
registry reservation service.

## Retained composition observations

Bootstrap creates a disabled `config/operational-observations.json` policy
with one source entry per installation project. Set `enabled` and an explicit
`start_cursor` for the desired source entries, then apply through Delivery:

```sh
system setup local-plan studio /private/installation operational-observations
system setup local-apply studio /private/installation operational-observations
system setup local-status studio /private/installation operational-observations
```

The default `all` selection leaves this policy untouched. System binds the
destination to the installation's private Signals service, operator telemetry
project `system-operations`, and diagnostic Thread `<scope>-operations`.
Original application identity is diagnostic correlation, not a grant to act
on that application. Delivery owns the journal cursor and durable outbox;
repeated configuration must retain the original observation identities.

Studio creates no project or Chief workspace for installation telemetry. Startup
archives a previously generated private System Operations project when it matches
the configured installation binding and has no repository. Its stored identity,
conversations, and telemetry remain retained; the existing archive lifecycle stops
its workspace and prevents further execution. Customer project Discovery reads
only that project's Product telemetry. Provider diagnostics use the explicit
private Platform Operations connection.

Ordinary project Chief workspaces are always on by default where the installation
sets no thread sandbox budget. Where it sets one (`STUDIO_THREAD_SANDBOX_CONCURRENCY`
and `STUDIO_THREAD_SANDBOX_LIMIT`), a workspace with no Chief traffic for 30 minutes
sleeps, so its sandbox's room goes back to the threads; the next message wakes it.
The workspace used most recently stays on, so an installation with one project is
unchanged.
`STUDIO_WORKSPACE_IDLE_SECONDS` sets the period for every workspace (at least 5
seconds), and `0` keeps workspaces always on. Sleeping
retains sandbox files and stored conversation history. Telemetry ingestion and
diagnostic visibility run independently of Chief compute.

A separate producer credential grants only `observations:create` within that
operator scope. The bootstrap helper copies it and an immutable destination
configuration into a private volume with mode 0600. Only Delivery's separate
observation service mounts that volume, read-only. The controller, model workers,
builders, browser, and deployment services do not mount it. The observation
service validates persisted requests against its private configuration before
reading the credential or sending a request. It runs without model or scheduler
startup, a Docker socket, public ports, or Release credentials. Existing
credentials, other producer grants, and operator policy survive bootstrap
reconciliation. This transport isolation does not establish general filesystem
isolation between the existing controller and model processes.

Signals incident detection requires explicit startup policy rules matching
the authenticated producer, operator tenant/project, diagnostic Thread, and
one supported failure kind. Findings remain available from SQLite during a
ClickHouse outage. Detection does not create a release decision or authorize
unrestricted repair work. Worker failures and held previews are the initial
coverage; service probes, controller heartbeat monitoring, and recovery of a
failed host require separate evidence.

## Retained component registration

The native binary embeds `distribution/catalogs/component-catalog.v1.json` and validates it
against the independent packaged `legacy-bindings.v1.json`. There is no catalog
file or environment override. The catalog separates owning repository identity,
source subdirectory, Delivery repository slug, and WALGIT namespace/name.
Component identity is not an artifact label. Local Hello, Calculator and Notes
retain absent/null components; Studio `system` retains the legacy Signals
canary UUID `cf138992-6bec-59f7-bbe8-8218a9ed3312`. This change does not touch its
original Run `f4ffa6a3-8351-467a-a170-7c7576cf12fc`.

Select only the proposed owning Studio entries `discover` (gethamster/adam),
`deliver` (gethamster/horde), `signals` (gethamster/signals), and `system-source`
(gethamster/system):

```sh
system setup component-plan studio <state-dir> deliver system-source
system setup component-apply studio <state-dir> deliver system-source
system setup component-status studio <state-dir> deliver system-source
```

Plan needs no token. Apply and status use the existing private loopback endpoint
and `<state-dir>/config/delivery-admin-token`. One batch uses a scope-qualified
key derived from sorted selected project IDs; selection order does not change
the operation ID. UUIDv5 inputs remain
`https://horde.sh/installations/{scope}/projects/{slug}`. Registration uses native
isolation, local runtime and project concurrency one without changing account or
global limits. Every selected checkout must already exist under Delivery's
operator-owned execution workspace root. Delivery validates repository ownership
and quiet state; System does not provision, clone, or repoint repositories.

These entries permit explicit bootstrap planning only. All automatic eligibility
is false. Catalog presence and operator eligibility confer no execution or
publication authority. Existing `local-* all` still selects only workspace,
execution-profile and storage. Registration changes no bootstrap templates,
WALGIT policies, accounts, provider defaults, browser/release grants or publisher
admission. Installation source mapping remains a subsequent operator gate.

Raw manifests may explicitly use `project-registration` with the config described
by `contracts/v1/project-registration.schema.json`. Strict decoding rejects
unknown and duplicate fields; semantic validation enforces canonical UUIDs,
identity uniqueness, integer tokens and UTF-8 name byte bounds. The catalog
schema defines ASCII identity bounds; native validation also enforces immutable
legacy compatibility and deterministic UUIDs. Raw manifests cannot redefine the
packaged catalog.

The capability preflight requires version 1, idempotency and
`project-registration`; missing support causes zero PUTs. Both direct success
and recovered GET success must match the full requested tuple, count and order,
with valid unique repository UUIDs and `created`/`reconciled` dispositions.
Delivery assigns the initial repository UUID: an otherwise valid different UUID
cannot be rejected on first contact. A client instance rejects changed UUIDs for
bindings it has already verified. Across CLI invocations immutable authenticated
Delivery receipts supply the durable identity guarantee; System does not keep a
second receipt database.

An uncertain attempt sends at most one PUT followed by GET of the original ID.
Running, failed, superseded, absent-after-uncertainty and mismatched successes
block subsequent operations. A later invocation can issue another PUT if its
initial lookup is absent; this relies on Delivery's qualified durable
idempotency, not a global client-side no-second-PUT guarantee. Registration
receipts are independent of other registration batches and are not kind-wide
superseded. Reports and errors omit result payloads and server diagnostics.

Fake HTTP tests qualify client validation and recovery logic only. The integration
owner must run the actual native System producer against the actual candidate
Delivery server, package-context checks, coverage and full repository gates
before publication. Fixtures do not qualify that producer/consumer boundary.

## Connecting a retained Run component to Studio

A registered owning component can receive a separate Horde-only Studio repository
connection through System's private installation owner:

```sh
system setup component-connection-enroll studio <state-dir> discover
system setup component-connection-status studio <state-dir> discover
```

These commands currently support an already installed Studio host-Docker profile.
That profile is no longer updated; reinstall natively for a current release. They
select one owning entry from the compiled component catalog and require its
existing successful authenticated Delivery registration receipt. They do not
register a missing project. Run enrollment during quiescent installation
maintenance: do not concurrently install, start, stop or refresh an execution
owner. Its lock serializes connection commands; it is not a transaction across
all installation writers or across the independently rendered files.
For Adam, use `discover`, backend project
`79d83c80-4c88-56b3-a722-4d8246d18b8c`, with an independent checkout at
`<state-dir>/workspaces/discover`. Preserve the original `system` project and its
Runs. A repository already owned by another Horde project cannot be transferred
by adding one of its worktrees.

Enrollment retains a new project-specific bridge credential in a private
installation receipt before rendering the bridge's SHA-256 grant, Studio's
backend binding, and its derived environment file. Retries reconcile those same
inputs with the original credential. Changed organization, project, checkout
identity, existing credential or repository binding holds the operation. Raw
credentials, receipts, runtime configuration and Studio's environment remain
mode 0600 regular files without symlinks or hard-link aliases. Bootstrap's
hash-only bridge configuration and setup-service token may retain their existing
mode 0644 inside owner-only state and configuration directories; enrollment
preserves the bridge's container-readable mode. Status creates no files and
reports incomplete rendering after an interruption.
Credentials are never printed or placed in CLI arguments.

The connection persists through the existing application configuration owner, so
an installation refresh retains it. Bootstrap upgrades also retain valid extra
bridge grants, reconcile known legacy project aliases, and reject duplicate
identities or conflicting installation-owned hashes. It grants only Horde access:
Releases and Signals credentials are absent, and their derived scopes include only separately
provisioned Releases connections. Enrollment does not change native model
credentials, retained execution owners, account grants, Git policies, application
release targets or automatic-delivery qualification.

The result reports `configured`, `reloadRequired: true` and
`activationVerified: false`. It does not restart services or claim the running
Studio/bridge has loaded the configuration. Use the normal controlled installation
lifecycle after quiescence and verify the reloaded project scope before admitting
work; preserve all owner compatibility and installation-readiness gates.

After reload, create a distinct Studio project through the owning
`organization.create_project` operation, with a stable `operationId` and
`repositoryId: "79d83c80-4c88-56b3-a722-4d8246d18b8c"`. The authenticated
administration project-create API uses the same owner. Its returned Studio project
ID is distinct from the backend project ID. Connecting an existing System project
to a different repository is rejected.
