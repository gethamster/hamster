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

The supported operations are `workspace`, `execution-profile`, `storage`, and
`account-pool`. Delivery validates their inputs and performs its own changes.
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
Delivery image; Horde does not depend on this repository.

Delivery execution profiles, workspaces, storage settings, and account pools
use its setup API. WALGIT repositories and policies use its operator API.
Delivery restores persisted profiles itself when it starts.

Bootstrap still supplies listener settings, initial credentials, and the startup
configuration required by Discover, Release, and Signals. These services do not
yet expose general administration APIs for replacing that startup configuration.
System does not open their databases or represent generated configuration as an
API operation. Production readiness and the complete agent-to-release cycle
remain separate acceptance gates.
