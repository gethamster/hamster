# Native Vertex model access

This document covers the retained operator-configured VM metadata and budget
admission path. Human-managed cloud credentials now use **Settings → Providers**
and the [Provider Library](../apps/studio/server/examples/THREAD_MINION.md#provider-connections),
which stores credential and refresh material in OpenShell. Adding a GCP provider
does not by itself configure or attest this separate VM model binding.

When the installation default is selected, Studio's native Agent uses the VM metadata credential source for the operator's
configured attached service account. By default it calls `gemini-4-hydrogen` through Vertex AI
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
STUDIO_VERTEX_BINDING_JSON={"tenant_id":"example-project","binding":{"project_id":"example-project","location":"global","model_id":"gemini-4-hydrogen","service_account":"example-vertex@example-project.iam.gserviceaccount.com"}}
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

An optional `coding` object sets the budget of the built-in coding session; without
it Studio uses built-in defaults. See
[Coding budget class](model-studio-admission.md#coding-budget-class).

The existing private `STUDIO_HARNESS_SERVICE_SECRET` authenticates native Agent
callbacks. Vertex adds no enrollment authority, API key, operator certificate or
consumer-model OAuth flow. Credential export from an OpenShell provider is not
part of this path. Native Vertex configuration refuses to start beside
`STUDIO_MODEL_BROKER_AUTHORITY`.

## Hosted and self-hosted installations

The self-hosted profile, and a hosted instance whose blueprint applies the `vertex`
provider, use this binding with `STUDIO_VERTEX_TRANSPORT=broker`. Hosted instances on AWS
do not use it: they use Particle-1 through OpenRouter
([Model broker contract](model-broker-contract.md)). With this binding the trusted
model broker claims each call, and `STUDIO_VERTEX_BROKER_AUTHORITY` holds its separate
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
Self-hosted installations can have such a row with a random id, added by a Studio
that did not derive the id; their sync publishes it, so it keeps working. A hosted
instance whose platform Vertex row an operator enrolled by hand holds such a row.
The procedure in
[Replace an organization's Vertex connection](#replace-an-organizations-vertex-connection)
applies to it, once.

### `platform_connection` in the binding

The binding takes one optional field, `platform_connection`, whose only value is
`"derived"`. It means one thing: the broker serving this installation lists the
derived platform connection and nothing else. A hosted instance has exactly one
organization: a password signup after the first is refused when hosted
(`studio-identity` `auth/identity.rs`, `hosted && !first`), a sign-in adds a
personal organization only when not hosted (`new_local_account`), and a federated
sign-in is refused unless it names the configured `STUDIO_FEDERATION_ORGANIZATION_ID`
(`auth/federation/handoff.rs`), which the tenant manager sets to the same id as
`STUDIO_BOOTSTRAP_ORGANIZATION_ID`. The broker entry the platform job renders for the
instance names only that organization's derived connection, so the broker would
refuse a second organization on a hosted instance.

```text
STUDIO_VERTEX_BINDING_JSON={"tenant_id":"example-project","platform_connection":"derived","binding":{…}}
```

- **Who sets it.** The hosted blueprint, and release setup for release-test
  tenants. The standalone runtime never sets it. Its sync publishes every bound
  row, and its host scripts and Studio image update at different moments, so a
  newer script could meet an older Studio.
- **Any other value**, `null` included, stops Studio at start with "Invalid native
  Vertex configuration: Invalid native Vertex binding: platform_connection accepts
  only "derived"."
- **Without the field**, Studio behaves as described above, unchanged.
- **With the field**, only the derived connection is served, so Studio answers
  each state of the organization's Vertex rows with the sentence for the people who
  can act (HTTP 409). When another connection is selected, Studio issues no permit
  and logs one error line with the organization, the selected id and the derived
  id:

  | Vertex rows | Code | Who can act |
  |---|---|---|
  | None | none: the call adds the derived connection, selected | nobody needs to |
  | Derived active and selected | none: the call is admitted | nobody needs to |
  | Derived active, another selected (reachable only by switching an existing installation to the field, or by a database edit) | `platform_connection_not_added` | the operator, with the replacement procedure; an organization administrator's `select` call below also clears it |
  | Derived active, none selected | `hosted_model_not_turned_on` | the operator; an organization administrator only with the `select` API call below |
  | Derived revoked or otherwise not active, or no derived row beside a row made by hand (active or not, selected or not) | `platform_connection_not_added` | the operator, with the replacement procedure |

  Without the field (self-hosted), a state with nothing selected answers
  `hosted_model_not_turned_on`; an organization administrator can create or select
  a connection only through the API below, so the sentence names the people who run
  the installation.

  The person reads each refusal's sentence, in Chief's
  conversation and in a thread alike, whichever of the Agent's runtimes made the
  call (see
  [What the person reads](model-studio-admission.md#what-the-person-reads)):
  - Chief runs in its project's team workspace, a sandboxed runtime, on hosted
    and self-hosted installations alike: a Chief session always belongs to a
    project, and Studio sends its messages to that project's workspace sandbox.
    The exception is a project created within the last few seconds, before Studio
    has requested its workspace (every 10 seconds). Until then, its Chief messages
    go to the host runtime.
  - Both runtimes pass the code on as the failed turn's reason, and the web app
    shows the sentence for that code. It never shows the Agent's error text.
  - The operator finds the cause in Studio's log line.

  The check runs where every role's model call selects its connection
  (`budget.policy`, which `budget.reserve` runs first). When the derived connection
  is selected it costs no query; a refusal costs one.
- **With the field**, the admin create operation and the broker-authenticated
  enroll route refuse a Vertex connection with HTTP 400, "The platform provides
  this organization’s AI model connection. Nothing needs to be created." (or
  "enrolled"). Other providers are unaffected. The web app has no screen for
  these operations, so whoever calls the API reads the sentence directly.

**Rollout rule.** A Studio from before this field refuses a binding that carries
it: its binding is parsed with unknown fields refused, so it stops at start and
writes nothing. Every hosted release track must therefore carry a Studio with this
change before any blueprint emits the field. If an older Studio receives it, its
new pod does not start, the previous pod keeps serving, and the instance heals
when its track carries the new Studio. The start refusal is shown by a test
against a copy of the earlier binding type. That the previous pod keeps serving
and that the instance heals at release adoption are read from the tenant
blueprint and manager code, not run.

The `STUDIO_MODEL_*` hosted mode in
[Studio model admission](model-studio-admission.md#operator-configuration) is the
mode production runs until the switch to this binding (oss-sre
`model-broker/README.md`, "Install order", step 4); after the switch nothing sets
it. For every instance the platform job renders, the broker's entry holds only that
instance's derived Vertex connection, so an operator-enrolled OpenAI or Anthropic
connection is not served through the hosted broker for it; an entry the job cannot
render is kept as it was written. No hosted tenant runs the mode with this binding: the two configurations
refuse to start together.

The Agent uses these public target settings alongside the normal Studio profile:

```text
SYSTEM_AGENT_PROFILE=studio
SYSTEM_AGENT_SANDBOX_BACKEND=openshell
SYSTEM_AGENT_MODEL_PROVIDER=vertex
SYSTEM_AGENT_MODEL_ID=gemini-4-hydrogen
SYSTEM_AGENT_NATIVE_BUDGETS=1
SYSTEM_AGENT_VERTEX_PROJECT=example-project
SYSTEM_AGENT_VERTEX_LOCATION=global
SYSTEM_AGENT_VERTEX_SERVICE_ACCOUNT=example-vertex@example-project.iam.gserviceaccount.com
```

The platform defaults to `gemini-4-hydrogen`. It also accepts
`gemini-4-carbon` and `gemini-4-argon` as the configured Vertex model.
An installation update applies its configured default to existing platform
connections while preserving their connection and workload identities.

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
the next call. A connection an administrator revoked stays revoked. With
`platform_connection: "derived"` an administrator cannot revoke the derived
platform connection: the revoke operation answers 409 with "This AI model
connection belongs to the platform, so an administrator can’t revoke it." The row
is not changed. No procedure removes an active derived connection: while the
organization has no Vertex connection row, Studio adds it again at the
organization's next model call. A row revoked before this refusal existed stays
revoked: the broker's entry names only the derived id, and Studio never re-adds
it while the revoked row exists. An
operator restores it with the procedure in
[Replace an organization's Vertex connection](#replace-an-organizations-vertex-connection).
Without the field, an administrator can revoke a Vertex connection as before, and
can create and select another one.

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
broker lists its id, so creation applies only to installations without
`platform_connection` (self-hosted, whose sync publishes such a row). With
`platform_connection: "derived"` (hosted production and release-test tenants) the
create operation refuses a Vertex connection, and `select` is how an administrator
returns to the platform connection.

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

- a hosted instance whose connection an operator enrolled by hand with another id;
- an organization on a hosted instance whose administrator revoked its platform
  connection before Studio began to refuse that revoke.

Until the operator acts, every model call of that organization is refused. With
`platform_connection: "derived"`, Studio answers both cases with `platform_connection_not_added`, whose sentence
names the operator. The person
reads it in Chief's conversation and in a thread (see
[What the person reads](model-studio-admission.md#what-the-person-reads)).

Both use this procedure, and only this one. On a hosted instance, first make sure
the broker's entry names the derived id, because the next call uses it.

Run the lock, the read and both deletes in one transaction. `<org>` is the
organization's UUID, and `<tenant>` is the binding's `tenant_id`. Run the
statements one after the other, without pausing, and never leave the transaction
open. While it is open, every model call of that organization that selects a
locked row waits. Each waiting call holds one of Studio's database connections,
and enough of them waiting can hold up the whole instance.

The two `SET LOCAL` lines bound that wait, for this transaction only:

- **`idle_in_transaction_session_timeout = '60s'`.** If the session sits idle
  inside the transaction for 60 seconds, PostgreSQL ends the session and releases
  the lock. That is long enough to read the rows and paste the deletes, and short
  enough that a forgotten session cannot hold the instance. When it happens, your
  next statement reports that the connection was terminated, and nothing was
  deleted. Reconnect and start again from `BEGIN;`.
- **`lock_timeout = '5s'`.** A statement that waits more than 5 seconds for a
  lock fails, so the procedure never hangs behind a running call. The transaction
  is then aborted and nothing was deleted. Run `ROLLBACK;` and start again from
  `BEGIN;`, at a quieter moment if it keeps failing.

The `FOR UPDATE` statement locks the connection rows the deletes will remove. A
permit refers to its connection by a foreign key, so a new permit for one of
those rows waits until the transaction ends and is then refused, because its
connection is gone. A model call that selects one of those rows waits the same
way. The lock also waits for any call already writing a permit for them, so the
read that follows counts every permit.

The read lists exactly the rows the deletes remove, with the number of permits
each connection holds. The lock does not cover a connection row added after the
read. Without `platform_connection`, an administrator could create or enroll one
for the organization in that moment, and the deletes would remove it unshown (it
has no permits). So make no connection changes for that organization while you
run the procedure.

```sql
BEGIN;
SET LOCAL idle_in_transaction_session_timeout = '60s';
SET LOCAL lock_timeout = '5s';
SELECT id FROM model_connections
 WHERE org_id = '<org>' AND tenant_id = '<tenant>' AND provider = 'google.vertex.chat'
   FOR UPDATE;
SELECT o.name, o.slug, c.tenant_id, c.id, c.provider, c.ownership, c.state,
       c.is_default,
       (SELECT count(*) FROM model_call_permits p
         WHERE p.org_id = c.org_id AND p.connection_id = c.id) AS permits
  FROM model_connections c JOIN organizations o ON o.id = c.org_id
 WHERE c.org_id = '<org>' AND c.tenant_id = '<tenant>'
   AND c.provider = 'google.vertex.chat'
 ORDER BY c.id;
```

Go on only if the read shows all of this:

- the organization name and slug you mean, and the tenant you mean;
- only `google.vertex.chat` rows, all `platform`;
- the id you expect: the hand-enrolled id, or the revoked connection's id. Expect
  no row with the derived id unless that derived row is the revoked one.

If it shows anything else, or no row, run `ROLLBACK;` and stop. Otherwise delete
and commit. The deletes then remove exactly what the read showed:

```sql
DELETE FROM model_call_permits
 WHERE org_id = '<org>'
   AND connection_id IN (SELECT id FROM model_connections
                          WHERE org_id = '<org>' AND tenant_id = '<tenant>'
                            AND provider = 'google.vertex.chat');
DELETE FROM model_connections
 WHERE org_id = '<org>' AND tenant_id = '<tenant>' AND provider = 'google.vertex.chat';
COMMIT;
```

If any statement fails, PostgreSQL aborts the transaction and nothing is deleted:
run `ROLLBACK;` and start again from `BEGIN;`.

These statements, the `SET LOCAL` lines, the lock and the read included, are
tested as written: `postgres_operator_replacement_yields_the_derived_connection`
in `apps/studio/server/src/model_access/vertex/smoke.rs`. Its idle case changes
one thing: the idle timeout is shortened from 60 to 3 seconds, so the test does
not wait a minute.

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
