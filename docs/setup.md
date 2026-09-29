# Component-owned setup

System declares installation intent and calls component APIs. Each component
owns the changes to its database, accounts, and runtime files. Deployment
manifests create volumes, listeners, and the initial administrator credential.
They do not implement component setup by editing another service's database.

## Delivery API

The Rust `system` CLI uses Delivery's dedicated authenticated administration
listener. This listener is separate from the project-scoped agent bridge.
Compose puts it on an isolated network and publishes it only on host loopback.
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

## Migration status

Delivery execution profiles, workspace placement, account pools, and storage
settings use this boundary. The old Python entry points delegate to the Rust
CLI. The Python execution-profile implementation and startup injection have
been removed; Delivery restores its own persisted profiles on startup.

The native CLI now renders Compose and manages local startup, status, and shutdown.
It embeds the template and runs the Delivery image directly, without mounting
checkout scripts. WALGIT repository registration and policy verification use its
HTTP API through `system setup git`. Local lifecycle and Git compatibility commands
delegate to Rust; promotion retains its existing lease-held implementation.

Private configuration initialization, image publication, promotion internals, and
setup for Discovery, Releases, and Signals still have Python implementations.
They need further migration to declarative bootstrap and component-owned APIs.
Kubernetes deployment and acceptance probes are
also unchanged. This change does not establish production readiness or prove
an agent's full build, preview, and release cycle.
