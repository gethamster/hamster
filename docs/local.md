# Local System operation

Operate a deployment through its explicit host or tenant catalog and private
configuration. `system status`, `system stop`, and `system start` use the recorded
installation resources; prepared Linux hosts use `/etc/system/host.json`.
Preserve its state directory, port allocation, and runtime ownership.

The [portable installer](install.md) still defaults to the older hybrid catalog.
`native` describes process packaging; the selected catalog determines service
topology. It is not the fresh getting-started path for the current execution
architecture.

Studio owns identity, permissions, PostgreSQL workspace data, reviews, and
human decisions. The native `system-agent` executable contains separate
Discovery and Delivery definitions. System's lifecycle owner starts the bound
role in an OpenShell environment; Adam supplies the durable runtime. Releases
owns promotion and Signals owns findings. See [deployment profiles](deployment-profiles.md)
for the OpenShell helper, network policy, and qualification contract.

## Source development

Use [Studio's local guide](../apps/studio/docs/local.md) to build and run its API
and web assets with private configuration. Use the [agent guide](../apps/agent/README.md)
for the pinned SDK, runtime configuration, and native package. Keep credentials,
application databases, installation receipts, and transcripts outside Git.

A package rebuild does not transfer existing conversations to a new authored
runtime. Preserve their original application revision, session ownership, and
state until the supported owner migration succeeds; for native installations,
that is the signed update's in-place owner migration in
[native updates](native-updates.md). Health checks establish
service availability, not model execution, tenant isolation, or a completed
release. Qualification must include the actual user journey and failure recovery.

## Retained installation interfaces

The lower-level `system local` Compose and component `system setup` interfaces
remain in source for recorded installations. Their Discovery/Run sidecar and
Horde bridge are a retained composition, not the native System execution design.
Use only the matching recorded artifacts and configuration when maintaining one.
Do not point an existing Run at a new executor, infer a new request ID from a
renamed service, or copy live databases into another active writer.

[Setup boundaries](setup.md), [retained delivery APIs](../delivery/README.md), and
[versioned Run contracts](../contracts/v1/README.md) describe those interfaces.
They do not require a new Horde release to build or publish `system-agent`.
