# Studio runtime operation

Studio's native Rust service serves the API and React assets. PostgreSQL holds
its authoritative workspace, identity bindings, operations, and decisions. The
native System agent runs Discovery and Delivery through Adam in OpenShell;
Releases and Signals retain separate service authority and data.

Use [local setup](local.md) for source builds and private configuration, or the
[retained installer guide](../../../docs/install.md) for an existing catalog.
The portable native profile still includes the older hybrid composition; it is
not a deployment path for only the current OpenShell services.
Use the installed profile's lifecycle commands and ports instead of copying a
former candidate's Compose file or hardcoded port table.

## Private state and restart

Keep environment files, identity credentials, signed-operation keys, databases,
agent state, and installation receipts outside the repository. Give each
installation its own state directory, service identities, database, and origins.
Stop only its recorded processes. Preserve state and original runtime ownership
through restarts and upgrades; never activate two credential refresh owners or
two writers for one database. A failed start is not permission to initialize
replacement state.

## Current execution and retained Run APIs

System's lifecycle owner creates, wakes, and stops the OpenShell environment,
installs the generation's binding, and launches the shared `system-agent` binary.
The binding chooses Discovery or Delivery; `chief` and `minion` name the separate
compiler outputs, not two executable products. See [thread lifecycle](../server/examples/THREAD_MINION.md)
and the [agent runtime roles](../../agent/README.md#runtime-roles).

Historical reads and exact recorded-request reconciliation still use the retained
project-scoped Run API through `STUDIO_HORDE_URL`. Fresh legacy Build requests
are rejected before reservation. New work uses native team delegation. Preserve any existing Run's endpoint,
opaque request IDs, checkpoint bytes, and receipts until it is reconciled.
The [retained bridge](../../../delivery/README.md) describes that boundary.

## Verification

Use Studio's existing checks and isolated database/browser fixtures. A source
check, healthy listener, or successful mock does not establish production sign-in,
a real model reply, an OpenShell execution, or an accepted release. Verify each
changed boundary on the selected installation and record its actual revision.

For an upgrade, verify sign-in, a model response and reload, existing-session
recovery, the exact accepted artifact, and the owning release status. Preserve
uncertain operations for reconciliation rather than submitting replacements.
The [naming upgrade](../../../docs/install.md#naming-upgrade) includes the
coordinated acceptance-signing preflight.
