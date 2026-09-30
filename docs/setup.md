# Component-owned setup

System declares installation intent and calls component APIs. Each component
owns the changes to its database, accounts, and runtime files. Deployment
manifests create volumes, listeners, and the initial administrator credential.
They do not implement component setup by editing another service's database.

## Delivery API

The Rust `system` CLI uses Delivery's dedicated authenticated administration
listener. This listener is separate from the project-scoped agent bridge.
Compose puts it on a dedicated bridge network with no other service attached
and publishes port 8091 only on host loopback (Foundry 17307, Local 17407).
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
`account-pool`, `preview-pipeline`, and `operational-observations`. Delivery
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

## Native CLI and bootstrap

`system` is the Rust installation CLI. It initializes private declarative
configuration, renders Compose, manages local lifecycle operations, publishes
explicitly requested artifacts, promotes verified release receipts, and runs
acceptance checks. Cluster maintenance and contract validation are native too.
The `system-worker` helper is packaged by System as an overlay on the pinned
Delivery image; Horde does not depend on this repository. The overlay also includes
`system-admission`, which runs as a separate private service.

Delivery execution profiles, workspaces, storage settings, and account pools
use its setup API. WALGIT repositories and policies use its operator API.
Delivery restores persisted profiles itself when it starts.

Bootstrap still supplies listener settings, initial credentials, and the startup
configuration required by Discovery, Releases, and Signals. These services do not
yet expose general administration APIs for replacing that startup configuration.
System does not open their databases or represent generated configuration as an
API operation. Production readiness and the complete agent-to-release cycle
remain separate acceptance gates.

Discovery's Runs service receives the private Signals producer endpoint and
tenant credential through `ADAM_RUNS_OBSERVATIONS_URL` and
`ADAM_RUNS_OBSERVATIONS_TENANT_TOKENS_JSON`. Bootstrap reconciles those settings
on upgrade without exposing them to the browser or agent process. The service
owns its durable release observation outbox; a Signals outage does not change
the result of a release.

## Automatic previews

Preview automation is an explicit project policy. Bootstrap creates
`config/preview-pipeline.json` with an empty project list. Fill it with the
project IDs, pinned builder and runtime images, Dockerfile, validation argv,
trusted publisher path, review step, and admission endpoint before applying it:

```sh
system setup local-plan local /private/installation preview-pipeline
system setup local-apply local /private/installation preview-pipeline
system setup local-status local /private/installation preview-pipeline
```

The default `all` setup selection does not enable preview automation. Delivery
owns the durable jobs, integrates current `main` before agent review, and binds
publication to that reviewed commit and tree. It verifies the native publisher
receipt, signs the checkpoint inside its controller, and publishes through its
existing guarded Run operations. Discovery's reconciliation prepares the preview.
Feedback triggers another revision on the same branch. Acceptance and release
remain explicit browser decisions.

Before fresh worker publication, the native publisher validates the committed
Dockerfile against the policy's builder and runtime digests. External `FROM`
images must be those exact pins or globally declared `BUILDER_IMAGE`,
`GO_IMAGE` (builder alias), and `RUNTIME_IMAGE` inputs. The first stage must use
the builder, and the final runtime stage must consume a builder-stage artifact.
Ordinary named stages, numeric `COPY --from` indexes, and Local's cache mounts
are supported. External or dynamic stage sources, numeric `FROM`/mount sources,
frontend directives, nondefault escapes, heredocs, and ambiguous mount syntax
hold publication with an actionable recipe error. The pre-admission probe
validates this committed recipe before Delivery reserves publication capacity;
the publisher checks it again before admission verification, build, or push.
Unsupported recipes must be simplified to this bounded Dockerfile grammar.

An unpublished local image is rebuilt after validation; old cache labels do not
prove that image inputs were consumed. Already published digests retain their
existing provenance checks and remain reusable during publication pressure;
this validation does not retroactively attest their historical recipes. Receipt
identities remain compatible. This gate validates Docker image inputs, not shell
commands, dependency downloads, or general agent operating-system isolation.

Registry admission has a read-only registry volume and its own reservation
ledger. Its authenticated listener is reachable only from Delivery's private
admission network. It has neither a host Docker socket nor deployment access.
Reservations bind the Run, source commit, and recipe; expiry and reconciliation
release publication capacity. Pressure holds new publication while deployment
of an already published digest remains available. Local and Foundry retain
their existing registry limits and account capacity.

## Operational observations

Bootstrap creates a disabled `config/operational-observations.json` policy
with one source entry per installation project. Set `enabled` and an explicit
`start_cursor` for the desired source entries, then apply through Delivery:

```sh
system setup local-plan foundry /private/installation operational-observations
system setup local-apply foundry /private/installation operational-observations
system setup local-status foundry /private/installation operational-observations
```

The default `all` selection leaves this policy untouched. System binds the
destination to the installation's private Signals service, operator telemetry
project `system-operations`, and diagnostic Thread `<scope>-operations`.
Original application identity is diagnostic correlation, not a grant to act
on that application. Delivery owns the journal cursor and durable outbox;
repeated configuration must retain the original observation identities.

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
