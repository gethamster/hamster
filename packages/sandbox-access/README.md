# Private sandbox access

`system-sandbox-access` is the private authorization and transport boundary
between tenant System services and the qualified System OpenShell build with
issuer-scoped federation. Zitadel owns human and service identities; each tenant
System owns its current resource authorization.

## Deployment

Hosted installations may use a dedicated private provisioner token instead of
Google service-account tokens. Set `provisioner_token_file` in the Access
configuration, or `PLATFORM_ACCESS_TOKEN_FILE` in its environment, and leave
`google_audience` and `provisioner_emails` empty. The two file settings must
agree when both are supplied. `--capabilities` reports
`hosted-provisioner-token` when this configuration is supported.

The token file must be an absolute, regular, owner-only file containing 32 to
4096 printable ASCII bytes. Copy a projected Kubernetes Secret into a private
in-memory file before starting Access. Use a separate secret from model,
tenant, and service-identity credentials. The tenant manager reads the same
dedicated token through `TENANT_ACCESS_TOKEN_FILE` and still verifies Access's
TLS certificate. Keep Access behind its private TLS boundary.

This credential authenticates only the existing platform provisioning
operations. It does not authenticate a tenant, bypass Studio authorization,
or replace OpenShell's mTLS and workload identities. A configured token disables
the Google provisioner path; a wrong or missing token is refused.

Run one replica on a dedicated, encrypted persistent volume mounted at `/data`;
use `/data/state` as the owned state subdirectory. The process must run as an
unprivileged user.

During a release, the next instance may start and serve beside the instance it
replaces, on the same state directory and on the same host, until that instance
ends. Two locks make this safe, and a handover time closes the gap:

- Every change of the durable store holds an exclusive lock on the file
  `mutation.lock` in the state directory, as well as the lock inside the process.
  So one instance changes the store at a time, and each reads the files again
  under the lock. A starting instance takes the same lock before it rewrites
  anything. Reads take no lock; every file is published by a rename.
- The per-sandbox fence that protects name replacement during active calls is a
  read/write lock inside the process and also a lock on one file for each name in
  `fences/`: shared for a call, exclusive for `CreateSandbox` and `DeleteSandbox`.
  So a name is not replaced while the other instance has a live call on it. The
  last holder removes the file.
- When `SANDBOX_ACCESS_HANDOVER_SECONDS` is set (at most 60), a stop request
  first leaves the instance serving as before for that time, hosted model calls
  included. In that time the next instance starts and the platform sends new
  connections to it. Then the instance stops as described below. Set the variable
  only where the platform starts the next instance at about the time it asks the
  old one to stop (a Kubernetes rolling update with a surge). Where one instance
  stops before the next starts (systemd, **Recreate**), leave it unset: the time
  would only delay the restart. A proxy in front of the instance must keep
  accepting connections for a shorter time than this, and no longer.

The locks are advisory file locks (`flock`), so both instances must see the same
filesystem: a volume that one host mounts for both. This is for the handover of a
release, not for scale. Rate budgets, a device authorization in progress and
open streams belong to one instance: a stream on the old instance ends when that
instance exits, and its caller opens it again on the new one. More than one
replica as a steady state still needs a shared transactional store. An instance
built before these locks takes none of them, so the release that brings them must
stop the old instance before it starts the new one (**Recreate**); start instances
side by side only when every instance that can run has the locks.

Give the process more than 45 seconds to stop (`terminationGracePeriodSeconds: 60` on
Kubernetes, `TimeoutStopSec=120` on a Standalone unit) and stop it with SIGTERM. With
`SANDBOX_ACCESS_HANDOVER_SECONDS`, add that time. On
SIGTERM the service keeps serving every caller until the hosted model calls in progress
have their responses, for at most 45 seconds, then exits. The lifecycle owner tells it
about each call: `POST /v1/owner/model-calls` (an enrolled caller's token) answers 200
with a body that stays open, and the call is in progress until the caller closes that
request. After SIGTERM the route answers 503 `stopping`, so the owner sends no new call
through a service that is about to exit. A hosted model call cannot be sent again; every
other stream ends when the process exits and its caller reconnects.

The service writes warnings and errors to standard output; `RUST_LOG` changes the level.
A stop writes two warnings: `stop requested: waiting for hosted model calls in progress`
with the calls open (`model_calls`), then `stopping` with the calls it cut
(`unfinished_model_calls`) and the milliseconds it waited (`waited_ms`).

Set `SANDBOX_ACCESS_CONFIG` to a mounted JSON file:

```json
{
  "listen": "0.0.0.0:8080",
  "issuer": "https://identity.example.com",
  "audience": "SYSTEM_API_PROJECT_ID",
  "gateway_endpoint": "https://openshell.internal.example.com",
  "sandbox_image": "registry.example/qualified-guest@sha256:REPLACE_WITH_64_LOWERCASE_HEX_DIGEST",
  "studio_endpoint_template": "https://studio-internal.{team_namespace}.svc.cluster.local/internal/sandbox/authorize",
  "google_audience": "https://sandbox-access.internal.example.com",
  "provisioner_emails": ["tenant-manager@example-project.iam.gserviceaccount.com"],
  "state_dir": "/data/state",
  "service_identity_file": "/run/identity/service.json",
  "policy_identity_file": "/run/identity/policy.json",
  "private_ca_file": "/run/identity/ca.crt",
  "admin_client_cert_file": "/run/openshell-admin/tls.crt",
  "admin_client_key_file": "/run/openshell-admin/tls.key",
  "authorization_recheck_seconds": 30
}
```

Both identity files use the shared `system-identity::ServiceClient` contract:
a canonical Zitadel issuer and subject, API audience, OAuth client ID, private
client-secret file, and API introspection credentials.

The optional `tenant_issuer_transport_origin_template` (for example
`https://studio-internal.{team_namespace}.svc.cluster.local`) makes tenant token
checks reach each tenant's identity service through its in-cluster listener, not
its public issuer address. TLS to it trusts the tenant's enrolled Studio CA, the
same CA the Studio authorization call trusts, and requests name the public issuer
host. A tenant without that CA, or whose in-cluster route fails, falls back to the
public address. `tenant_issuer_transport_namespaces`, when set, limits the route to
the listed team namespaces for a canary. The configuration refuses keys it does not know, so deploy the
release that reads this key first. The installation service and policy identities must match the
configured issuer and audience; each tenant runtime retains its separately enrolled issuer and audience. Files must be owner-only regular files; projected
Secrets must be materialized privately by the installation. The policy principal
is distinct from the tenant runtime principal. Access holds no JWT signing key.

On a Standalone installation the policy identity names the identity service's
loopback listener: the installer sets `SYSTEM_ISSUER_TRANSPORT_ORIGIN` in the service's
environment, or the identity launcher writes `issuer_transport_origin` in the file (the
file wins). `SYSTEM_ISSUER_TRANSPORT_CA_FILE` names the CA for an HTTPS origin.
Sandbox access then reads the discovery document and the keys for a registered token
on that listener when the token's issuer is the policy identity's own issuer. The
token is still verified against the public issuer. An HTTPS origin in the file does
not change registered-token checks; the template above serves that case.

The outer private TLS proxy must preserve HTTP/2 gRPC on
`/openshell.v1.OpenShell/` using `grpc_pass`, while ordinary JSON/discovery routes
use HTTP proxying. Do not expose port 8080 directly outside its pod. The gateway must configure `federation_registry_url` to this service’s private
`/v1/federation/issuers` endpoint and keep `scopes_claim` empty. The endpoint
contains only operator-enrolled issuers, audiences, and runtime/owner subjects.
OpenShell verifies bounded Ed25519 tokens, represents each workspace member as
the compact JSON pair `[issuer, subject]`, and gives these identities only its
ordinary user role. Exact workspace membership supplies resource access.
Registry removal takes effect within 30 seconds; registry refresh failure denies
federated authentication. Keep this endpoint on the private service network.
Enable the gateway mTLS operator principal and mount the separate operator
certificate/key only into this service. Provisioning RPCs use that separate
mutually authenticated channel with **no Authorization header**; ordinary tenant
RPCs never attach it. The operator certificate must carry `OU=operator`.
Gateway client credentials are never passed to tenant System services.

`/health` and `/healthz` report process health. `/version` names the component,
its source commit, the process instance and the levels of its gateway interface it serves,
so Studio can ask the running version before it sends a newer form. `/ready` performs an actual
OpenShell Health RPC over verified TLS. Health does not establish tenant
authorization or sandbox-runtime qualification.

## Enrollment

`GET /v1/tenants/{id}/workspace/idle` uses the same provisioner authentication
and returns whether the existing workspace has no sandboxes. It never creates,
changes or deletes the binding, and its response is not cacheable. Suspension
uses this check to preserve sandbox work instead of stopping an active workspace.

Only the configured Google service account can call
`PUT /v1/tenants/{id}/workspace` or `DELETE` on that path. ID tokens must have
the exact configured audience, a trusted Google issuer, an RS256 signature,
and a verified allowlisted service-account email.

Provision the tenant namespaces, its internal Studio TLS endpoint and
`studio-tls` secret before enrollment. A PUT body is:

```json
{
  "workspace_id": "example-tenant",
  "team_namespace": "team-example-tenant",
  "sandbox_namespace": "sandbox-example-tenant",
  "identity": {
    "principal": {"issuer": "https://tenant.example.com", "subject": "RUNTIME_SUBJECT"},
    "audience": "TENANT_SYSTEM_API_PROJECT_ID",
    "owner_subject": "SANDBOX_OWNER_SUBJECT"
  },
  "studio_endpoint": "https://studio-internal.team-example-tenant.svc.cluster.local/internal/sandbox/authorize",
  "studio_ca_pem": "PUBLIC CERTIFICATE PEM"
}
```

This body and the service configuration both reject unknown fields, and
tenant-manager sends this body. Ship a new request field here before
tenant-manager sends it, and stop sending a field from tenant-manager before it
is removed here. A renamed request field or configuration key breaks enrollment
in either order until both sides run the new names, so release it as one change
window: deploy the access image with its matching configuration, deploy the
matching tenant-manager immediately after, then create one tenant and confirm
that enrollment succeeds. Merged source on both sides does not prove the
deployment; check the source revision of each running image.

Placement is derived from the tenant path parameter. Supplied placement fields
must match; arbitrary namespaces and destinations are rejected. Workspace IDs
retain the full valid tenant ID. IDs over 55 characters use the first 24 hex
characters of SHA-256 only for the namespace suffix. Certificate pins cannot be
changed through an idempotent retry.

The same authenticated provisioner can rotate Studio trust with
`PUT /v1/tenants/{id}/workspace/studio-trust`. Its body contains
`expected_sha256` (the current exact PEM bytes' SHA256) and `studio_ca_pem`
(one to sixteen certificate blocks, at most 64 KiB). The operation changes only
the trust bundle, preserves placement, principals and admission state, and returns
`tenant_id` and `studio_ca_sha256`. A stale fingerprint returns 409; an identical
retry returns the current result. Ordinary enrollment still cannot replace trust.

First publish a bundle containing both current and replacement certificates,
then reload other Studio clients with that bundle. Replace the Studio serving
certificate and verify its hostname, private identity requests and sandbox
authorization before replacing the trust bundle with the new certificate alone.
The snapshot hashes the exact bundle bytes, so its hash matches a single serving
certificate again after this final step. This route requires a sandbox-access
release serving `sandbox-access-studio-trust` level 1.

The service creates an owned OpenShell workspace and grants the registered
runtime principal **Workspace User** membership. A separately registered sandbox
owner also receives **Workspace User** membership. When `network_profile_file`
is configured, the installation's separate policy principal receives
**Workspace Admin** membership in that workspace. Every gateway subject is the
canonical JSON pair `[issuer, subject]`. Enrollment cannot choose the policy
principal or elevate runtime and owner roles.

Enrollment checks existing members before adding missing owned memberships and
always verifies the complete set afterward. It rejects duplicate subjects,
unexpected members and wrong roles without changing them. An existing User-only
workspace can gain its separate policy broker when the operator enables the
network profile. With the profile absent, enrollment requires only the registered
runtime and optional owner User memberships. During migration, enrollment adds
the registered memberships before removing the two deterministic subjects from
the retired local signer; unrelated members remain a conflict.

Enrollment then imports the fixed provider profiles `github-user` and
`github-installation` into the workspace, and linking a member's GitHub account
imports any a workspace enrolled earlier still lacks. Studio writes providers of these types
when a member links GitHub and when a project connects repositories, but it may
neither read nor import their profiles. The profiles are the files in
`apps/studio/server/examples/thread-minion/`, compiled into this service, so
each Access build imports the profiles of its own System commit. Enrollment
looks each one up with the operator identity and imports only an id the
workspace lacks. It never updates or replaces a stored profile, including one an
operator customised. If the gateway answers an import with "already exists",
for example because a concurrent enrollment imported it first, enrollment checks
that the profile is now stored and continues. A failed lookup or any other
refused import fails the enrollment with 502 (`provider_profile_lookup_failed`,
`invalid_provider_profile_response`, `provider_profile_import_failed` or
`provider_profile_import_refused`; 500 `fixed_profiles_invalid` if the compiled-in
files do not parse) before the binding is published, and a retry resumes safely.
When a release changes one of these files, an operator still updates the stored
copy on each gateway.

With `standard_runtime` configured, enrollment prepares the same workspace,
registered memberships and fixed provider profiles in two separate gateways.
Existing `gateway_endpoint`, `sandbox_image`, and owner placements describe the
Docker-capable gateway; `standard_runtime` supplies the normal gateway, image,
capacity, owner placements, and optional project placements. Each normal owner
placement has its own process-enforced policy. Hosted normal templates pin
`pool=standard-workers`; Kata namespace admission is unchanged.

New sandbox creation defaults to `standard`. Authenticated clients may request
`x-openshell-runtime: standard` or `docker`; this chooses only an operator-owned
destination. The access service records the choice and creation operation before
forwarding. Requests cannot change an existing sandbox's runtime. Existing
unrecorded sessions remain on the original Docker gateway. Promotion creates a
new sandbox and preserves the original until transfer commits.

Enrollment returns normal workload pins in the existing response fields and
Docker pins in `docker_workload_template`, `docker_workload_template_version`,
and `docker_sandbox_image`. Snapshots verify both gateways; deletion and idle
checks also include both. A deployment without `standard_runtime` retains its
original single-gateway behavior.

Enrollment and snapshots also return optional `owner_workloads`: the configured
`thread-minion` and `team-workspace` image, template name, and actual converged
version from each runtime. Each tuple has `sandbox_image`, `workload_template`,
and `workload_template_version` (a decimal string). Snapshots verify these
templates twice and include the tuples in the snapshot fingerprint. Callers
cannot supply these operator-owned choices.

`POST /v1/owner/workloads` (the enrolled owner's token) returns the same tuples
as `{"tenant_id", "owner_workloads"}` after converging each runtime's configured
owner placements, as a placement by the owner already does. A release that
changes only owner images changes no principal, so the runtime reads the new
pins for its preview through the owner instead of re-enrolling through the
provisioner. Runtime and Studio callers are refused.

A hosted operator may set `owner_image_repository` (`host/project/repository`).
The provisioner can then give an enrolled tenant its own owner images, the
delivery sandbox images of the release track the tenant follows:
`PUT /v1/tenants/{tenant}/workspace/owner-images` with
`{"docker": {"thread-minion": ..., "team-workspace": ...}, "standard": {...}}`
(`standard` exactly when the normal runtime is configured). Every image must be
digest-pinned and directly inside that repository; templates and sizes stay the
operator's, and a tenant's release may add its standard policies (below). Access
stores them beside the tenant's binding, converges the
tenant's owner templates to them, and returns `{"tenant_id", "owner_workloads"}`.
From then on that tenant's placements, owner refresh, enrollment, snapshots, start
images and dependency preparation use its images; other tenants keep theirs or the
operator images. Existing sandboxes keep their image. Removing the tenant removes
its images. Without the repository setting, assignment is refused.

The provisioner also gives an enrolled tenant its release's standard owner
policies: `PUT /v1/tenants/{tenant}/workspace/owner-policies` with
`{"standard": {"thread-minion": [<policy yaml>, ...], "team-workspace": [...]}}`,
one or two policies per owner template (the release's, and the one the owner
runs until it rolls). Access accepts that tenant's normal-runtime placements with
them as well as with the operator's policies, which stay accepted, and returns
`{"tenant_id", "owner_policies"}`. Each assignment replaces the tenant's previous
set; other tenants are unaffected, and removing the tenant removes it. A policy
that does not parse is refused with 400 `owner_policy_unreadable`; other shapes,
or an Access without the normal runtime, with 400
`owner_policies_outside_operator_templates`. A stored set Access can no longer
read or validate (a later parser refuses a policy, or the normal runtime was
removed) adds nothing: the tenant is served with the operator's policies alone,
as with no set, and the next good assignment replaces the stored set. Access
warns once per tenant per process, with the tenant and only the reason's class:
`record_unreadable` (with the I/O error kind), `record_unparsable` or
`record_invalid`, never the record's text. A good assignment does not re-arm the
warning, so a later bad set for the same tenant is not logged again until restart.

Provider credentials and refresh material remain in the original gateway.
Studio's `SYSTEM_SANDBOX_RUNTIME_MODE=dual` publishes the corresponding normal
process profiles with reference markers. The normal gateway uses the private
`sandbox-credential-relay` credential driver to resolve usable credentials through
the original gateway's operator-authenticated `GetProviderCredentials` API.
The relay stores only scoped opaque references and tombstones. It does not hold
refresh tokens or run another refresh loop; unsupported exports fail closed.
For hosted Vertex, sandbox-access copies the original gateway's token expiry
onto the normal record each minute, renewing it first when 15 minutes or less
remain; the normal profile has a stable placeholder, so a running sandbox
follows each renewal. While the shared upstream token has not rotated, the
original gateway refuses that renewal yet moves its held expiry by seconds;
such a move is not copied, nor is an expiry that has passed (as the placeholder
an enrollment sets) or, while a renewal fails, one that moved back or has less
than the relay's 300 seconds left. So the mirror's own writes make a running
sandbox fetch once per real renewal, not each minute before it, plus once
more ahead of it: while the renewal is refused, the first pass that finds the
normal record's expiry more than 8 and at most 11 minutes away writes that same
expiry back, once per expiry, if the original gateway holds as long. A
sandbox's supervisor otherwise fetches again on its own 300 seconds before
expiry (`expiry - min(remaining / 5, 300 s)`, set at each install), when the
relay refuses the token and the shared token has not yet rotated, and that
failed fetch revokes all of its credentials; the earlier fetch succeeds and
moves its next deadline to 94–132 seconds before expiry, after the rotation.
Other updates to the provider can still make it fetch. That refusal
("credential cannot meet the requested remaining lifetime") is logged when it
starts and when it
clears, and as an error once after 30 refused passes in a row, twice the
15-minute window: the gateway gives the same answer when the credential has no
refresh state, which never clears. Every other failure, a renewal reply without
an expiry included, is logged each pass, and as an error once after five
failed passes in a row.

The service also creates the workspace's `system-agent`
workload template from the operator-configured, digest-pinned `sandbox_image`,
with its configured resource profile, no injected environment and no GPU.
Hosted normal templates additionally contain the operator-owned worker selector. Enrollment callers cannot choose the image or template.
Existing templates must match that shape, workspace and platform ownership;
conflicts return 409 without overwriting anything. The template's observed
positive resource version is returned as a decimal string.

The operator-only `sandbox_resource_profile` configuration defaults to
`hosted-2cpu-4gib`, preserving the existing template. A local installation may
select `local-1cpu-2gib` for the qualified lightweight Kata VM. Both profiles
require exact immutable resource, image, environment and ownership matching.
Enrollment requests cannot select or enlarge resources. Switching this setting
does not adopt or overwrite an existing template with different capacities.

Enrollment registers the exact `(issuer, subject)` before gateway mutation, and
publishes placement only after confirming workspace membership. Its response
contains `principal: {issuer, subject}`, placement, `workload_template`,
`workload_template_version`, and `sandbox_image`, with `Cache-Control: no-store`.
It returns no credential. The runtime obtains renewable tokens from Zitadel.
Retries cannot reassign a principal or move it to another tenant.

`bindings.json` holds placement, public certificates and registered subjects;
`principals.json` holds the canonical issuer/subject mapping. Atomic writes are
fsynced before acknowledgment. Retired token fingerprints are discarded during
state decoding and confer no authority. Deletion tombstones the tenant identity.

DELETE rejects a nonempty workspace. It verifies workspace ownership, membership
subjects and roles, and template ownership before removing the managed template,
whatever image or resources an earlier release enrolled it with.
It removes both owned memberships, verifies that no members remain, then deletes
the workspace, tombstones the tenant identity. Cleanup also
removes an owned policy broker left after the network profile was disabled, and
accepts a partially completed removal on retry. Disabling the profile alone does
not change existing memberships. The service never deletes a foreign template.
Namespace, workload and storage deletion remains with tenant-manager/IaC.
A deleted tenant
ID cannot be re-enrolled, preserving the platform's non-reuse rule.

## Tenant transport and authorization

The service preserves the native OpenShell gRPC wire protocol. System can import
`proto::openshell::v1` from this crate. Every request carries:

- `Authorization: Bearer <Zitadel access token>`
- `x-studio-actor-id`, `x-studio-organization-id`,
  `x-studio-conversation-id`, `x-studio-operation-id`: nonzero UUIDs
- Optional `x-studio-project-id`: existing backend routing label
- Optional `x-studio-external-grant-id`: existing delegated-grant UUID
- `x-openshell-sandbox-id`: immutable sandbox ID after initial creation/lookup

Supported methods are Create/Get/Delete/Start/StopSandbox, ExecSandbox,
ExecSandboxInteractive, ForwardTcp, CreateSshSession, scoped UpdateConfig and
GetSandboxPolicyStatus. UpdateConfig accepts only a versioned native policy,
nonzero expected resource version, and a request UUID identical to the Studio
operation UUID; settings, annotations, merge operations and global scope are
rejected. Policy status requires an explicit nonzero revision. Administrative,
credential, cross-workspace listing, and unknown RPCs are denied. All create
requests must choose an explicit sandbox name. Direct public service exposures
are rejected; previews use authorized forwarding.

Public TCP networking is opt-in through optional absolute `network_profile_file`.
Startup reads the bounded version-one profile once; absent configuration permits
only empty native networking. Every create and policy update independently
validates exact endpoint/port subsets and the uncredentialed VM-wide TCP policy
shape. An update also remains within the immutable original create-time policy
from the UUID-pinned preflight lookup.

The gateway requires Workspace Admin authority for UpdateConfig. After current
System authorization and policy/UUID checks, Access obtains a short-lived Zitadel
token for its separate policy principal. Other RPCs retain the caller's original
verified token and subject. Access verifies signatures, audience and lifetime,
and resolves only a registered live tenant before discovering its issuer. System
introspects the token against that tenant’s Zitadel instance before approving
the requested operation; this check repeats throughout long-lived streams.
The proxy admits only the scoped network update described above through this
broker authority. See
[deployment profiles](../../docs/deployment-profiles.md#explicit-public-tcp-sandbox-networking)
for the shared native-agent configuration, semantic digest and runtime gates.

The proxy decodes every protobuf message, checks the named workspace against
enrollment, and prevents a bidirectional stream from changing its initial
target. It uses the actual protobuf sandbox name for authorization. Before
post-creation operations it checks the immutable sandbox ID. A shared fence
allows concurrent exec while excluding create/delete for that name until active
streams finish. Privileged direct gateway administration remains trusted.

Policy refusals at method selection and protobuf target validation return
trailers-only gRPC `PermissionDenied` (status 7, HTTP 200), not an HTTP 403 JSON
body. The gRPC message retains `method_denied` or `target_denied` and a bounded,
literal policy diagnostic. Access logs that same code and diagnostic without
request values, tokens, or private configuration; dynamic parser/configuration
errors use a fixed protocol diagnostic instead. These responses do not relax
method, target, template, or policy checks. Other HTTP errors retain their existing
behavior. REST errors remain `{"error":{"code":"…","message":"…"}}` with their
original HTTP status.

The new structured `sandbox_identity_refused` events use fixed reason codes;
`site` identifies the boundary, with tenant, sandbox, workspace and operation
identifiers where already available, and `upstream_status` where an upstream
answered. At
`access_authenticate`, `forward_identity_authentication` and `stream_renewal`,
`token_too_large`, `token_payload_missing`,
`token_payload_encoding_invalid`, `token_payload_invalid` and
`token_principal_invalid` identify the corresponding token size, payload, encoding,
JSON or principal validation failure; `registration_lookup_failed`,
`registration_missing`, `registration_serialization_failed` and
`authority_configuration_invalid` identify a failed registry read, an unenrolled
principal, unusable registration data or invalid authority configuration;
`verified_principal_mismatch` means verification returned a different principal.
These owner sites and Studio's `studio_principal_auth` report typed verification
causes as `invalid_principal` (invalid identity), `invalid_trust` (unusable trust
or credential configuration), `invalid_token` (invalid, expired, revoked or
inconsistent token), `identity_unavailable` (identity service or local verification
prerequisite unavailable), `identity_rejected` (identity service rejected the
request), `identity_not_served` (issuer discovery returned not found), or
`identity_failed` (another unusable identity response). These typed causes do not
distinguish expiry from revocation, or issuer failure from introspection failure.
Token validation itself emits nothing: each new-call or renewal owner emits the
single event for its refusal.
Studio also records `service_identity_file_unavailable` when its identity-file
environment setting is missing or unusable, `service_identity_load_failed` when
the identity file cannot be read or validated, `service_identity_cache_unavailable`
when its identity cache cannot be locked, and `issuer_mismatch` when the loaded
identity does not match the configured issuer.
At `authorization_refusal`, `studio_unavailable` means Studio gave no decision,
`studio_unauthorized` means Studio rejected the caller's identity,
`studio_http_denied` means another unsuccessful Studio status, and
`authorization_failed` means another authorization failure. New-call refusals
are WARN events. The `authorization_watchdog` owns recheck events:
`studio_unauthorized` is DEBUG for expected token expiry, while `studio_refused`
and `studio_undecided` are WARN for another refusal or no decision. Shared
authorization emits no event of its own. At
`gateway_identity_lookup`, `gateway_<code>` retains the original gRPC code:
`gateway_unauthenticated` is a gateway authentication refusal,
`gateway_permission_denied` a gateway access refusal, and `gateway_not_found`
an absent sandbox; other suffixes retain their standard gRPC meaning (including
an unexpected `gateway_ok`). At `stream_renewal`, `renewal_principal_mismatch`
means another caller's token, `studio_unauthorized` an identity refusal,
`studio_undecided` no authorization decision, and `studio_refused` an authorization
refusal that ends the stream. Renewal refusal events are WARN. These reason codes
and the exclusion of tokens, credentials, header values and upstream error text
apply only to the new structured events, not to older log lines; public responses
and renewal behavior remain unchanged.

System's `/internal/sandbox/authorize` endpoint requires the registered runtime
service principal and configured deployment tenant ID. It resolves the project
from the stored conversation, checks current Casbin permission under the
organization revision lock, and reserves a durable sandbox-name binding on
creation. Callers cannot substitute another conversation or unbound sandbox.
Delegated agent grants are checked for expiry and revocation. Each request names
the OpenShell `method` as well as its action, and a TCP `ForwardTcp` names its
`forward_port`: on a thread sandbox, Studio admits a member who did not start the
thread only for `GetSandbox` and a `ForwardTcp` to a port the thread declared.

The proxy uses only the enrolled tenant certificate to verify its private
Studio connection. An independent per-call watchdog checks enrollment and
Studio permission even when the client stops consuming response data. It
checks at least every 25 seconds with a five-second authority deadline, and
cancels both request and response directions on a refusal. The watchdog presents
the call's current token, and a caller's token lives 300 seconds at most. A call
ends at the first check after its token expires, unless its caller replaced the
token in time (see [Stream token renewal](#stream-token-renewal)).

A check has three outcomes (`src/recheck.rs`):

| Outcome | When | Result |
|---|---|---|
| Authorized | Studio answers `authorized: true`. | The call stays open. |
| Refused | Studio answers 401, another 4xx status, or a body that does not say `authorized`; or the tenant's enrollment in sandbox access changed. | The call ends at once. |
| No decision | Studio is not reached (connection refused, TLS or transport error), it does not answer in five seconds, or it answers with a 5xx status. | The call stays open on the token it holds. Sandbox access asks Studio again after about 2, 4, 8 and 16 seconds and then at the normal interval; each wait is shortened at random by up to half. The call ends when that token expires. |

Studio gives no decision while it restarts. Sandbox access then knows nothing new
about the caller, so an open call keeps the authorization it has: the token it
holds, which Studio accepted. That token's own expiry, verified by sandbox access
when it took the token, is the bound. A call takes a newer token only with
Studio's answer, so a Studio that gives no decision never moves the bound. The
waits between asks do not move it either. A call can outlast its token by the five
seconds of an ask in progress when the token expires. A new call still needs
Studio's answer to open.

A check that ends a stream logs the tenant, the method, the sandbox, the seconds
the stream was open, the number of newer tokens it took (`renewals`) and the reason:
`open stream ended: its token is no longer accepted` at debug level for Studio's
401, `open stream ended: its authorization recheck failed` at warn level for any
other refusal, and `open stream ended: Studio gave no decision before its token
expired` at warn level. A stream that Studio's refusal of a newer token ends logs
`open stream ended: Studio refused its newer token` at warn level. A stream that stays open without a decision logs
`open stream kept: Studio gave no decision, so it stays open until its token
expires` once at warn level with `token_seconds_left`, and
`open stream kept: Studio authorizes it again` at info level with
`undecided_seconds` when Studio next authorizes it. A bounded response
producer drops the upstream stream independently of client backpressure. Gatekeeper calls are limited per tenant and caller role: 120/minute
for the runtime and for Studio, 600/minute for the lifecycle owner, and a separate
600/minute per role (runtime and owner) for ForwardTcp
streams, with 128 total concurrent calls; uncompressed protobuf messages are bounded to 16 MiB.
Each role has its own window, so the owner's calls after a restart do not spend Studio's
provider updates. The owner's limit is higher because its calls grow with the tenant's
environments: about one a minute for each environment it tracks, and about a dozen for each
after it restarts. A call Access goes on to refuse (a denied authorization, a method policy
rejects) still spends its window. A gateway started with `--grpc-rate-limit-requests` has one
limit for all its callers together, so set it to at least what its tenants' owners need.
The first call a window refuses logs `admission window exhausted` at warn level with the
window, the refused caller and the calls it admitted by role and method, for example
`spent=owner:GetSandbox=420 owner:ExecSandboxInteractive=180`. With
`RUST_LOG=system_sandbox_access::limits=debug`, every window logs the same tally when it
closes (`admission window closed`), which shows a tenant's spending before it reaches the limit.

Gateway response headers have a 720-second deadline for Create/Start/Stop/Delete
Sandbox so real VM provisioning can complete. Other methods retain a 30-second
header deadline. The independent authorization watchdog remains active throughout
the wait and cancels it on revocation; a longer lifecycle deadline does not
extend credentials or suppress authority checks. Clients should allow a small
margin beyond the proxy deadline to receive its bounded failure response.

### Stream token renewal

A `ForwardTcp` stream can stay open after the token that opened it expires. Its
caller sends a newer token inside the stream before the old one expires.

- Sandbox access answers every `ForwardTcp` call with the response header
  `x-system-stream-renewal: 1`. A sandbox access older than this rule sends no such
  header.
- A caller that read the header sends a renewal frame when its token is due: a
  `TcpForwardFrame` whose only field is number 50001, a string that holds the newer
  token. OpenShell's own frame uses fields 1 and 2.
- Sandbox access consumes the frame. The gateway never receives it.
- Sandbox access takes the newer token only when it is a valid token of the same
  registered principal that opened the stream, and Studio authorizes the stream's
  operation with it. It asks Studio at once. From then on the watchdog presents the
  newer token.
- Sandbox access drops a token that is not a valid token of that principal, one
  Studio no longer accepts (401) and one Studio gives no decision on, with the warning
  `open stream kept its token: the newer one was not accepted` and the reason. The
  stream keeps the token it has and ends when that token expires. A stream takes
  at most one newer token a second.
- When Studio refuses the caller on the newer token (403, another 4xx status, or
  `authorized` not true), the stream ends at once. Studio decided, and the stream
  does not wait for its next check to hear it again.
- The frame travels in order with the stream's data. If the sandbox reads none of
  that data for longer than the token has left, sandbox access does not reach the
  frame and the stream ends.

Renewal changes only which token the watchdog presents. Studio still decides at
every check, so while Studio answers, a stream whose authorization is revoked ends
within one check: 30 seconds at most, which is the 25 seconds between checks and
the five-second answer deadline. A caller whose identity is withdrawn at the issuer
gets no newer token, so its streams end within 300 seconds, plus one check.

While Studio gives no decision, sandbox access takes no newer token: it drops the
renewal frame with the same warning. A revoked stream then ends at its first ask
that Studio answers, which is 30 seconds at most after Studio answers again, or
when the token it holds expires, whichever comes first. That is 305 seconds at
most after Studio last accepted a token for it: the token's 300 seconds and the
five seconds of an ask in progress when it expires. A caller that renews as
`system-agent` does keeps its stream through a Studio restart shorter than 80
seconds, because at most one of its renewals is lost. A longer one can lose two
renewals in a row, and then the stream ends when its token expires.

The two sides can be at different versions:

| Caller | Sandbox access | Result |
|---|---|---|
| Sends renewals | Older | No header, so the caller sends no renewal frame. The older sandbox access would end the stream on that frame. The stream ends when its opening token expires: 240 to 300 seconds for a caller that opens with `ServiceClient::stream_token`. |
| Older | Takes renewals | The caller sends no frame. The stream ends when its opening token expires. |
| Sends renewals | Takes renewals | The stream stays open until one side closes it, Studio revokes it, or sandbox access restarts. |

`system-agent` sends renewals on every `ForwardTcp` stream it opens: the lifecycle
owner's tunnels to a sandbox (model relay, callback polls) and the runtime's
tunnels to a thread agent. It renews after one third of the lifetime its token has
left (80 to 100 seconds with a 300-second token), so sandbox access can lose one
renewal and still get the next in time. The preview runtime
(`packages/sandbox-preview`) sends none yet: one of its streams, such as a
WebSocket, ends when its opening token expires. `ExecSandbox` and
`ExecSandboxInteractive` streams take no renewal and keep the 300-second bound.

## Owner placements and member credentials

Every tenant principal is resolved to its registered role. The **runtime**
principal keeps the method set above. The optional **sandbox owner**
(`identity.owner_subject`, the System lifecycle owner) may only
Create/Get/Delete/Start/StopSandbox, ExecSandbox(Interactive) and ForwardTcp.
The optional **Studio** principal (`identity.studio_subject`) may only
Create/Update/DeleteProvider. Each call still carries its own tenant Zitadel
token, the `x-studio-*` context headers, and fresh Studio authorization; the
Studio subject is not published to the gateway federation registry.

Every deployment configures exactly two owner placements, enrolled as immutable
workload templates beside `system-agent`: `thread-minion` (one per thread) and
`team-workspace` (one per project). Each pins the image, the resource profile
(`owner-4cpu-8gib`: 4 vCPU, 8 GiB) and the policy file:

```json
"owner_placements": [
  {"template": "thread-minion", "image": "registry.example/thread-minion@sha256:…",
   "resources": "owner-4cpu-8gib", "policy_file": "/etc/access/thread-minion.yaml"},
  {"template": "team-workspace", "image": "registry.example/team-workspace@sha256:…",
   "resources": "owner-4cpu-8gib", "policy_file": "/etc/access/team-workspace.yaml"}
],
"owner_installation_providers": ["vertex"]
```

On the hosted normal runtime a placement can instead name
`owner-4cpu-8gib-reserve-1cpu-4gib`. The sandbox keeps the same limits but reserves
1 vCPU and 4 GiB, so that more sandboxes fit on one server. It applies to sandboxes
created afterwards; existing ones keep the reservation they were created with. Sizes
declared beside it (Small, Large, Extra large) still reserve their whole limit.

An owner CreateSandbox must name one of these templates and carry exactly its
native policy; the owner never chooses an image or resources. Policy files use the
OpenShell policy format and are encoded with `system-sandbox-placement-policy`,
which the owner shares; unsupported keys fail closed. Only `workload_template`,
`policy`, `providers` and `command` may be set. Providers must be operator-listed
installation providers (empty when a model broker serves models) or member
subscriptions named `claude-sub-<12 hex>`; member providers are forwarded to
Studio as `providers` for authorization against the requesting actor.

### Dependency preparation images

Every delivery sandbox uses its runtime's pinned `thread-minion` placement. Access
reports that exact image in the `x-system-start-image` header on admitted
`CreateSandbox` responses as `{"source":"thread-image","image":"...","reason":"standard-image"}`.
The lifecycle owner records it with the thread and uses it to match prepared
dependencies before startup.

`GET /v1/owner/preparation-targets` requires the enrolled owner identity and returns
`tenantId` and `runtimes`, each containing `runtime` and `threadImage`. The owner
uses these installation-controlled inputs when requesting automatic preparation.

`GET /v1/owner/thread-image?runtime=<runtime>` exports only that runtime's pinned
thread image as a verified OCI archive. Set `image_read` to `aws_ecr` for a private
ECR image, `google_metadata` for the service's Google registry identity, or `none`
for a local development registry. ECR access uses the service's AWS workload role
and a fresh `GetAuthorizationToken` exchange for each export; the account and
region come from the pinned private registry address. Give the role
`ecr:GetAuthorizationToken` plus repository-scoped `ecr:BatchGetImage` and
`ecr:GetDownloadUrlForLayer`. No AWS command-line executable or saved registry
password is needed. The exporter checks every document and blob against its digest and
keeps registry credentials outside builders and threads. Dependency preparation
workers can import this archive without registry access.

Tenant removal also retires owned project templates left by earlier installations.
Existing running sandboxes retain their resources until their normal lifecycle
ends. New placements accept only the configured thread and team templates.

## Platform GitHub App

With `github_app` in the configuration, this service alone holds the platform
GitHub App's private key and client secret for every tenant's Studio. A Studio
with no GitHub setting of its own learns the App from `GET /v1/github/app`:

```json
"github_app": {
  "app_id": 123456,
  "client_id": "Iv23liExample",
  "slug": "hamster-system",
  "callback_url": "https://tryhamster.dev/api/v1/github/callback",
  "private_key_file": "/run/github-app/private-key.pem",
  "client_secret_file": "/run/github-app/client-secret"
}
```

`slug` is the App's URL name, which Studio links to for installing it.
`callback_url` is optional: the one `https://<host>/api/v1/github/callback`
every Studio's GitHub authorization returns through, for an App shared by Studios
at `<label>.<host>`; without it each Studio uses its own callback. When the App
enables "Request user authorization (OAuth) during installation", the shared
callback must be the App's first callback URL. Both files must
be absolute, owner-only regular files; the App loads once at startup, so a
rotation replaces the files and restarts this service. `api_url` and `web_url`
default to GitHub's, and must equal each tenant Studio's `STUDIO_GITHUB_API_URL`
and `STUDIO_GITHUB_WEB_URL` (GitHub's when unset): Studio does not learn them. The client secret also goes, as secret refresh material, into each
linked member's `github-user-<member>` provider in the Docker gateway, which
refreshes their user token there; rotating the client secret needs each member
to reconnect once.

A tenant may hold its own GitHub App in place of the platform App. Its Studio
gives it with `PUT /v1/github/app` (an installation administrator creates it
from System's manifest in Studio Settings, or gives an App it already has), and
returns to the platform App with `DELETE /v1/github/app`. This service keeps
that App, its private key and client secret included, in
`github-app-<sha256>.json` in the state directory (owner-only), deletes it with
the tenant, and uses it for every one of that tenant's `/v1/github/*` calls, on
the platform App's GitHub hosts (GitHub's without one). It has no shared
callback, so GitHub returns to the tenant's own Studio. Nothing here is set by
an operator, and no other tenant is affected.

Only a tenant's registered Studio subject reaches `/v1/github/*`, and only for
its own tenant. Per tenant, this service records only what it saw first-hand, in
`github-<sha256>.json` in the state directory, deleted with the tenant under the
same lock: each linked member's GitHub account, and what GitHub listed that
member reaching with their own token at linking (per installation of this App,
the repositories they can push to). Access keeps its own record of each member's
link and reach because one App serves every tenant and a tenant's Studio must not
be able to name another tenant's member or installation; Studio's copy only
drives its own listing. An installation is connected for a tenant
only while one of its linked members reaches it, and a member lists only what
they reach, so an unlink leaves nothing that member brought. Which repositories a
project uses stays Studio's record; every request names the binders it stands on
and changes nothing here. The routes, bodies and every refusal's status and code
live once in `system_github_authority::wire`, which this router, Studio's client
and its test stand-in all use. This service cannot tell which member chose a
repository: a Studio can stand only on members linked in its own tenant, on
installations one of them reaches, and on repositories those members can push to
at that moment, checked against GitHub's own name for the repository id being
minted. Every `/v1/github/*` call but the App lookup counts in the tenant's own
window of 120 calls a minute, apart from its lifecycle calls. The window counts
calls, not the GitHub requests each makes, all against the rate limit of the App
the tenant uses (its own, else the platform App), which GitHub's 429 or
rate-limit 403 reports here as unavailable. A token request
reads the installation, then makes up to three permission or user lookups per
named binder, plus the mint, a coverage listing of up to 20 pages when GitHub
omits it, and a revoke and a narrowed re-mint when a binder lost write. After a
422 it adds a metadata mint, a listing of up to 20 pages, a revoke and the mint
of what remains. A repository listing reads the installation, mints, reads up to
20 pages and revokes.

Only this service checks requested permissions against what the installation
granted; a key-mode Studio asks only for its own fixed sets. Policy still lets a
tenant Studio write `github-user-<member>` through the proxy, because key mode and
the normal-gateway mirror both write it; this service never takes that provider
as proof of a link.

- `GET /v1/github/app` names the App held here for the tenant: its ID, client ID,
  slug, shared callback, and `own`, whether it is the tenant's own App. It makes
  no GitHub request and is not counted in the tenant's window. A Studio
  with no GitHub setting of its own asks the first time it needs GitHub, keeps
  the App it learns, and asks again whenever it shows the App or hands its slug,
  client ID or callback to a person. After this answers `github_not_configured`,
  Studio's token work waits 30 seconds before it asks again; a page that shows
  the App asks at once. While this can't answer, a Studio that already knows its
  App keeps using that App, and asks again 30 seconds later. A sandbox access
  without `own` cannot hold a tenant's own App, and Studio refuses to give it one.
- `PUT /v1/github/app` takes `{"manifest": {"code"}}`, the code GitHub returns
  for an App created from System's manifest, which this service exchanges, or
  `{"credentials": {"appId", "clientId", "slug", "privateKey", "clientSecret"}}`.
  GitHub must answer `GET /app` signed with that key with that ID, client ID and
  slug, and must know the client secret as that App's (a token request with no
  code, which grants nothing); otherwise it answers 400 `github_app_refused` and
  nothing changes. The App changes only while the tenant's record holds no
  member's link: another App than the one held, or `DELETE` from the tenant's
  own App, answers 409 `github_app_connected` while one is linked, decided and
  written under the store's lock. A manifest code is not spent while a link
  is already recorded. A link that is recorded while GitHub converts the code
  still refuses the change, and that code is spent: GitHub then has an App
  that this service does not hold. The same App with a new key or client
  secret is always taken and keeps the record. `DELETE` returns the tenant
  to the platform App.
- `POST /v1/github/link` exchanges a member's authorization code, reads what they
  reach, and imports the `github-user` and `github-installation` profiles into every
  gateway whose workspace lacks them (as enrollment does). Then, under the
  store's lock, it records the member and their reach (a relink replaces it)
  and writes their `github-user-<member>` provider with refresh into the Docker
  gateway. If the tenant's App changed since the link started, it writes
  nothing and answers 409 `github_code_refused`: the member authorizes again.
  A credential that fails to save leaves the link recorded, so it can be
  unlinked.
  The answer names the installations they can push in, for an organization flow
  to connect. An installation GitHub cannot answer for fails the link, so a
  relink never shrinks the stored reach on a passing error. Studio mirrors the
  provider to the normal gateway.
- `POST /v1/github/device` (`{"member"}`) starts a member's GitHub device
  authorization, after it imports the same profiles. It answers the `userCode` the
  member enters at `verificationUri`, and a `handle`. The device code stays in this
  service's memory, bound to the tenant, member and App: whoever holds it gets the
  member's token once they approve. A restart forgets it, and the member starts
  again. GitHub refuses it (403 `github_refused`) while the App's device flow is off.
  `POST /v1/github/device/link` (`{"handle","member"}`) asks GitHub once. It answers
  409 `github_device_pending` until the member approves, then links them exactly as
  `POST /v1/github/link` does. An expired, denied or unknown handle, or one from
  another tenant or member, is 409 `github_code_refused`.
  `DELETE /v1/github/links/{member}` removes the member's provider from the
  tenant's gateways, then forgets the member and all they reached, under the
  same lock. A provider that is not there is removed. While a running sandbox
  still uses it the answer is 409 `github_credential_attached`, and any other
  failure is 502 `credential_store_failed`; the member stays linked.
- `POST /v1/github/tokens` returns a one-hour token standing on the named binders,
  within the installation's own permissions, with one outcome per binder. A binder
  this tenant never linked is `notLinked` and never asked about. A linked binder
  is checked on the repository GitHub lists for the minted token under that id,
  and is `denied` when their account (asked under its current login) answers
  `read` or `none`, or is gone. A binder whose repository is no longer in the
  installation is `notCovered`: its scope changed, not the binder's access. The
  token covers exactly the repositories with a `write` binder. A 403, 429, 5xx or
  network failure mints nothing. `POST /v1/github/checks` decides the same
  outcomes and returns no token. A refused authorization code answers 409.
- `POST /v1/github/tokens` and `checks` name repository ids; one that has left the
  installation makes GitHub refuse the whole mint (422), so it is `notCovered` and
  the rest are minted.
- `GET /v1/github/links` lists the linked members and the installations they
  reach. `GET /v1/github/installations/{id}` answers only for an installation
  connected for the tenant; `DELETE` on it drops it from every member's reach.
  `GET /v1/github/links/{member}/installations/{id}/repositories` lists what that
  member reaches there, current names from GitHub.
- `POST /v1/github/pulls` opens a pull request on GitHub as the named member
  using their stored `github-user-<member>` provider token in the calling
  tenant's gateway workspace (requested with a 60-second minimum remaining
  lifetime so the gateway refreshes on demand). It validates all fields and
  checks that `api` matches sandbox access's own GitHub API host before reading
  any credential, does not require sandbox access to hold a GitHub App (so key
  mode and access mode share one path), sends one fixed `POST /repos/{fullName}/pulls`
  without retries or redirects, verifies both `base.repo.id` and `head.repo.id`
  against `repositoryId`, drops the token, and never logs or returns the token
  or GitHub's raw response body.

## Verification and limits

```sh
./packages/sandbox-access/scripts/check.sh
cargo doc --manifest-path packages/sandbox-access/Cargo.toml --no-deps
TEST_DATABASE_URL=postgresql://... cargo test --manifest-path apps/studio/server/Cargo.toml \
  postgres_authority_binds_names_and_observes_revocation -- --ignored
```

The repository check script and CI both invoke this check, which runs formatting,
locked tests, and Clippy with warnings denied.

The local TLS/HTTP2 tests exercise actual network requests, downstream token
verification, cross-workspace denial before forwarding, and mid-stream
revocation. The PostgreSQL test creates and removes an isolated schema and
tests real HTTP authorization, sandbox binding, and membership revocation.
They do not claim hosted Kata isolation, real Google customer sign-in, or a
complete deployed System flow; those remain deployment acceptance gates.

This service does not implement VM filesystem, process or egress enforcement.
The OpenShell adapter/runtime must qualify those independently before admitting
untrusted workloads. Copying a valid policy is not proof of enforcement.

## Read-only workspace adoption

`GET /v1/tenants/<tenant>/workspace` accepts the same Google OIDC provisioner
identity and admission limits as enrollment. It reads the durable binding and
canonical principal mapping, then uses operator mTLS for current gateway
`GetWorkspace`, `ListWorkspaceMembers`, and `GetSandboxTemplate` calls. It never
prepares credentials, enrolls a workspace, or repairs a template. Responses,
including errors, use `Cache-Control: no-store`.

Successful responses contain `schema_version: 2`, `tenant_id`, `workspace_id`,
`team_namespace`, `sandbox_namespace`, `tenant_principal`, `studio_endpoint`,
`studio_ca_sha256`, `principal`, `owner_principal`, `policy_principal`, `workload_template`,
`workload_template_version`, `sandbox_image`, `gateway_endpoint`,
`gateway_ca_sha256`, `gateway_issuer`, `gateway_audience`, `template_sha256`, and
`snapshot_sha256`. The nested `workspace` contains `id`, `name`,
`resource_version`, `labels`, and `members`; each member has `principal_subject`
and `role`. Versions are decimal strings. Credentials, PEM certificates and
private keys are never returned.

The live workspace must be active, have a stable nonempty ID and positive
version, and retain platform ownership labels. With no network profile, its
complete membership set must contain the registered runtime and optional owner
principals as `user`. With the profile enabled, the set must also contain the
installation's policy principal as `admin`. Missing, duplicate, foreign or incorrectly assigned members fail the
snapshot. The response sorts all observed members by subject and records their
actual roles, so enabling the broker changes `snapshot_sha256`.

The immutable template must match the configured pinned image
and resource profile. A second collection compares the complete workspace,
membership and template objects, rejecting observed drift even when the workspace
version stays unchanged.
`template_sha256` binds the verified template metadata and complete supported
specification. `snapshot_sha256` hashes the entire response except itself, using
recursive sorted object keys, compact UTF-8 JSON and lowercase SHA-256 hex.
Certificate hashes cover exact mounted/stored public PEM bytes, including
newlines. Membership and template evidence are included because a workspace
version alone does not describe their changes.

Only a missing durable registration returns HTTP 404 with
`error.code=workspace_binding_not_found`. A missing live workspace or template,
foreign/elevated member, malformed result, unsupported RPC or outage fails
closed with a conflict or gateway/service error. An unsupported HTTP route must
never be interpreted as absence. Adoption must compare the complete expected
placement and pins, then repeat the read and compare the fingerprint at commit;
a read does not reserve gateway state against subsequent changes.

## Native standalone installation

Set `SANDBOX_ACCESS_CONFIG` to the private operator JSON file. Explicitly select
`"deployment_profile": "standalone"` for a single native installation. Set
`instance_id` to its operator-chosen tenant ID. Omitting the profile retains the
hosted tenant and endpoint rules. The standalone profile
accepts only the configured tenant/workspace and derives its `team-<instance_id>`
and `sandbox-<instance_id>` placement and registered Zitadel runtime principal.
These namespace names do not select a Kubernetes DNS endpoint. Hosted deployments continue to reject the
reserved `studio` tenant ID. Do not reuse hosted state with this profile.

The standalone configuration requires these exact values:

```json
{
  "deployment_profile": "standalone",
  "instance_id": "instance-a",
  "listen": "127.0.0.1:17320",
  "issuer": "https://instance.example.com",
  "google_audience": "https://127.0.0.1:17321",
  "gateway_endpoint": "https://127.0.0.1:29670",
  "studio_endpoint_template": "https://127.0.0.1:17311/internal/sandbox/authorize"
}
```

These fields supplement the required service/policy identity files, private CA,
operator client certificate/key, provisioner allowlist, pinned sandbox image and
private state paths. A native TLS proxy fronts Access on `127.0.0.1:17321` and
Studio on `127.0.0.1:17311`. Both server certificates must include the IP SAN
`127.0.0.1`. The OpenShell gateway uses its own verified TLS authority at
`127.0.0.1:29670`; `private_ca_file` must trust that authority. Its federation registry URL points to Access; issuer discovery uses the
installation’s Zitadel TLS trust. Enrollment still requires a Google ID token
with the exact `google_audience` and an allowlisted verified service-account email.
The independent Studio web OAuth client is separate from this machine identity.

A single Mac installation with no Google identity sets
`"local_provisioner_token_file": "/absolute/path/provisioner-token"` in the `local`
profile instead. The file holds one owner-only (mode `0600`) bearer token of at
least 32 printable ASCII bytes, read once at startup; Access refuses to start if
group or others can read it. Enrollment then accepts exactly
`Authorization: Bearer <token>` (compared in constant time) and refuses Google ID
tokens. The setting is rejected for `hosted` and `standalone`, for a non-loopback
`listen`, and for a relative path. With it set, `google_audience` and
`provisioner_emails` may be omitted; without it they behave as before. The local
profile also needs no `snapshot_registry`, `snapshot_push` or
`owner_installation_providers`.

Enroll `PUT /v1/tenants/<instance_id>/workspace` with the actual Studio public CA PEM
the registered runtime/owner identity, and, if supplied, the exact fixed
authorization endpoint. Enrollment returns public identity metadata only. Native Agent
and Preview use renewable tokens for their enrolled runtime principal; they do not receive the gateway operator
key or model credentials. Every sandbox RPC still requires the original human,
organization, conversation and operation context, fresh Studio authorization,
and the existing live-stream revocation checks. No local dogfood authority is
part of this deployment profile.

The operator may additionally set
`"sandbox_resource_profile": "standalone-32cpu-128gib"` to pin each `system-agent`
workload template to 32 vCPU, 128 GiB memory and no GPU. This resource profile is
rejected unless `deployment_profile` is `standalone`; enrollment callers
cannot select it. Existing hosted and local resource profiles and defaults are
unchanged. Existing templates with a different resource shape are rejected,
so changing the operator setting does not silently resize an enrolled template.

The matching native adapter selects its operator resource profile with
`OPENSHELL_KATA_RESOURCE_PROFILE=standalone-build`. Its VM policy retains profile
`docker-vm` and must independently enforce `vcpus: 32`, `memory_mib: 131072`, and
`disk_mib: 262144`; qualify the native guest before activation. OpenShell `SandboxResources` carries no disk
size, so Access does not transmit or independently verify the 256 GiB private
disk. A green enrollment or Access test does not establish adapter resource
qualification or host concurrency capacity.

Tenant teardown may explicitly call `DELETE /v1/tenants/{tenant}/workspace?cascade=true`.
The provisioner verifies workspace ownership, revokes its workload memberships,
and queues deletion of at most 100 owned sandboxes per request. It returns
`workspace_cleanup_pending` until the gateway reports no remaining sandboxes;
retries then remove the template, memberships, workspace and stored binding.
If a sandbox deletion RPC fails, Access re-reads the authorized workspace catalog.
Only the captured sandbox ID's absence or matching `Deleting` state permits `workspace_cleanup_pending`.
A replacement, ownership mismatch, non-deleting target, or failed re-read preserves the original deletion error.
This does not confirm completed cleanup; the binding stays until the normal absence checks pass.
Reconciliation shares at most 12 seconds across all pages, finishing by 22 seconds from request start.
This reserves 3 seconds within the 25-second response budget, before the caller's 30-second timeout.
Earlier work consumes this allowance; Access skips proof reads if less than 2 seconds remain.
Late or incomplete proof preserves the original error. Earlier RPCs retain their existing bounds.
Without `cascade=true`, nonempty workspaces remain protected. A binding enrolled
before the policy principal was stored is torn down without re-enrollment: its
broker is the retired local signer's deterministic subject.
