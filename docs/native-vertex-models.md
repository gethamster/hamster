# Native Vertex model access

This document covers the retained operator-configured VM metadata and budget
admission path. Human-managed cloud credentials now use **Settings → Providers**
and the [Provider Library](../apps/studio/server/examples/THREAD_MINION.md#provider-connections),
which stores credential and refresh material in OpenShell. Adding a GCP provider
does not by itself configure or attest this separate VM model binding.

When the installation default is selected, Studio's native Agent uses the VM metadata credential source for the operator's
configured attached service account. It calls `gemini-4-argon` through Vertex AI
in the configured project, location `global`.
Settings → Models displays this model with the source **Installation configuration**.
An eligible personal Chief conversation uses its owner's explicit personal model
choice ahead of this fallback. Shared conversations use instance choices. See
[Studio model admission](model-studio-admission.md#connections) for that selection
and its host-only credential transport.
The Agent checks the returned principal and credential expiry before inference.
Google web sign-in supplies only the human's Studio identity; it never supplies
or refreshes model credentials. OpenShell sandboxing is independent of model
credential lookup.

Studio stores only the public model identity, selected connection and usage
ledger. Configure it with these nonsecret installation inputs, replacing the
example tenant, project, and account with the installation's values:

```text
STUDIO_VERTEX_BINDING_JSON={"tenant_id":"example-project","binding":{"project_id":"example-project","location":"global","model_id":"gemini-4-argon","service_account":"example-vertex@example-project.iam.gserviceaccount.com"}}
```

`STUDIO_VERTEX_POLICY_JSON` contains a finite policy, for example:

```json
{
  "max_calls": 20,
  "max_input_bytes": 2097152,
  "max_output_bytes": 1048576,
  "max_output_tokens": 32768,
  "duration_seconds": 1800,
  "aggregate": {
    "max_calls": 200,
    "max_input_bytes": 67108864,
    "max_output_bytes": 16777216,
    "window_seconds": 3600
  }
}
```

The existing private `STUDIO_HARNESS_SERVICE_SECRET` authenticates native Agent
callbacks. Vertex adds no enrollment authority, API key, operator certificate or
consumer-model OAuth flow. Credential export from an OpenShell provider is not
part of this path. Native Vertex configuration refuses to start beside
`STUDIO_MODEL_BROKER_AUTHORITY`.

## Hosted and self-hosted installations

Hosted production tenants, release-test tenants and the self-hosted profile use
this binding with `STUDIO_VERTEX_TRANSPORT=broker`. The trusted model broker then
claims each call, and `STUDIO_VERTEX_BROKER_AUTHORITY` holds its separate
authority, injected from the `model-broker-authority` Secret. Nothing enrolls the
platform connection into Studio.

Studio derives the id of the platform connection it adds from this configuration.
It is the RFC 4122 version 5 UUID, in the standard URL namespace, of the name
`model-connection/google.vertex.chat/<tenant_id>/<organization>`, at revision 1.
`<tenant_id>` is the binding's `tenant_id` as written, and `<organization>` is the
organization's lower-case hyphenated UUID. Neither contains `/`. Which id a broker
entry names depends on the profile:

- **Hosted production and release-test tenants:** the derived id of the
  installation's configured organization (`STUDIO_BOOTSTRAP_ORGANIZATION_ID`).
  Studio and whoever writes the broker entry compute it independently, with no
  message between them. Studio adds the connection at the organization's first
  model call.
- **Self-hosted:** whatever id Studio's database holds. Its broker sync publishes
  every bound row.

An organization that already has a platform Vertex row keeps it, whatever its id.
Self-hosted installations can have such a row from before this rule; their sync
publishes it, so it keeps working. A hosted instance whose connection was enrolled
by hand earlier moves to the derived id through the operator procedure in
[Replace an organization's Vertex connection](#replace-an-organizations-vertex-connection).
Hosted production instances have none: their blueprint never set this mode before.

The `STUDIO_MODEL_*` hosted mode in
[Studio model admission](model-studio-admission.md#operator-configuration) remains
for operator-enrolled OpenAI and Anthropic connections through the broker. No
hosted tenant runs it with this binding: the two configurations refuse to start
together.

The Agent uses these public target settings alongside the normal Studio profile:

```text
SYSTEM_AGENT_PROFILE=studio
SYSTEM_AGENT_SANDBOX_BACKEND=openshell
SYSTEM_AGENT_MODEL_PROVIDER=vertex
SYSTEM_AGENT_MODEL_ID=gemini-4-argon
SYSTEM_AGENT_NATIVE_BUDGETS=1
SYSTEM_AGENT_VERTEX_PROJECT=example-project
SYSTEM_AGENT_VERTEX_LOCATION=global
SYSTEM_AGENT_VERTEX_SERVICE_ACCOUNT=example-vertex@example-project.iam.gserviceaccount.com
```

## Authorize the configured model

With a configured Vertex binding, each organization starts with its platform
connection selected. Studio adds it on the organization's first model call, with
the derived id above. The operator authorized it by configuring the binding, so
Studio records no person as its `authorized_by`. By design, no person is checked
for any platform connection: not this one, not one an operator enrolled, and not
one an administrator created or selected. Its use never stops because an
administrator was demoted or left.

Studio adds the connection once: an organization that has had a connection for
the provider keeps it, and a database that lost the row adds the same id again on
the next call. A connection an administrator revoked stays revoked. On a hosted
instance that cannot be undone from the product: the broker's entry names only
the derived id, and Studio never re-adds it while the revoked row exists. An
operator restores it with the procedure in
[Replace an organization's Vertex connection](#replace-an-organizations-vertex-connection).

An administrator can also manage the connection through the retained authenticated
organization-admin admission API. These operations manage the configured VM
model binding, not the user-facing Provider Library:

```text
POST /api/v1/organizations/<org>/model-connections
{"operationId":"<new UUID>","provider":"google.vertex.chat","label":"Studio Vertex"}

POST /api/v1/organizations/<org>/model-connections/<connection>
{"action":"select","revision":1}
```

Both operations require the administrator's current session and CSRF token.
The server supplies the configured model binding. A caller cannot substitute a
project, principal, model, provider credential or verification timestamp.
`operationId` must be a random (version 4) UUID. A derived (version 5) id is
refused, so no administrator can take an organization's platform connection id.
Repeated creation with the same operation identity preserves the existing
connection and never revives a revoked connection. The create operation records
its administrator as `authorized_by`, and selecting records the selecting
administrator. A connection made through this API can make calls only where the
broker's entry carries its id. On hosted production and release-test tenants the
entry carries only the derived id, so such a connection cannot make calls while it
is selected. On the self-hosted profile its sync publishes such a row too.

An active connection denotes authorization to use the configured VM model. It
does not claim that a credential lookup or inference succeeded. Studio writes no
fabricated credential, OAuth-exchange or inference evidence when creating it.
Deployment qualification separately proves a real metadata-principal lookup and
Vertex inference, and a normal Agent conversation proves the composed path.
Runtime credential failures remain real failures and do not authorize a fallback.

## Replace an organization's Vertex connection

Studio adds the derived connection only while the organization has no Vertex
connection row at all, in any state. It never replaces or reactivates an existing
row, so a revocation stays final in the product. Two cases need an operator:

- a hosted instance whose connection was enrolled by hand with another id;
- an organization whose administrator revoked its platform connection.

Both use this procedure, and only this one. On a hosted instance, first make sure
the broker's entry names the derived id, because the next call uses it.

Run both deletes in one transaction. `<org>` is the organization's UUID, and
`<tenant>` is the binding's `tenant_id`:

```sql
BEGIN;
DELETE FROM model_call_permits
 WHERE org_id = '<org>'
   AND connection_id IN (SELECT id FROM model_connections
                          WHERE org_id = '<org>' AND tenant_id = '<tenant>'
                            AND provider = 'google.vertex.chat');
DELETE FROM model_connections
 WHERE org_id = '<org>' AND tenant_id = '<tenant>' AND provider = 'google.vertex.chat';
COMMIT;
```

The permits go first. `model_call_permits` refers to the connection through
`(org_id, connection_id)` with no delete action, so PostgreSQL refuses to delete
a connection that still has permits. No other table refers to a model connection.
Delete every Vertex row of the organization and tenant, not only the selected one,
because Studio adds nothing while any of them exists.

The deletion loses the record of every hosted model call made on those
connections. Each permit is one call: its reservation, the broker's claim, the
measured input, and the completion with its output bytes. The conversation
(interactive) and organization (aggregate) budget windows count calls and bytes
from these rows. Deleting them removes those calls from the current windows, so
the organization can make that many more calls before the windows end. Calls
through a Settings provider (`provider_model_calls`) are not affected. A call
still running on a deleted connection fails when the broker next reports it, so
run the procedure while the organization has no model call running.

The organization's next model call adds the derived connection. Confirm it:

```sql
SELECT id, revision, ownership, state, is_default, authorized_by
  FROM model_connections
 WHERE org_id = '<org>' AND tenant_id = '<tenant>' AND provider = 'google.vertex.chat';
```

Expect exactly one row: the derived id, revision `1`, `platform`, `active`,
`is_default` true and no `authorized_by`.

Change nothing else by hand. Do not unset `is_default`, change `state` or rewrite
an id: while any Vertex row exists, Studio adds nothing, and every model call of
the organization is refused.

## Reserve and settle calls

The existing authenticated native `budget.policy`, `budget.reserve` and
`budget.settle` operations retain Studio's resource authorization. Each call
receives a durable budget UUID and carries the
selected connection UUID and revision, a finite deadline, byte limits and output-token ceiling. Strict
preflight total-token policies are rejected because this Vertex adapter does not
provide exact preflight token counting.

Studio records the request hash before returning one send allowance. The Agent
receives no provider token or opaque hosted permit from this operation. Its SDK
adapter clamps output tokens to the reservation and settles observed bytes and
verified terminal usage. These limits bound calls, bytes and output tokens; they
do not claim a monetary or exact total-token budget.

Pending, interrupted and uncertain calls retain their reservation. Identical
settlement may be retried; changed receipts are rejected. A bound completion can
settle its existing call after revocation but cannot authorize another send.
Tenant-wide aggregate limits continue across policy updates and concurrent
conversations. Model credentials remain in the trusted native runtime and are
never attached to a sandbox guest.
