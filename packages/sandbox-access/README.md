# Private sandbox access

`system-sandbox-access` is the private authorization and transport boundary
between tenant System services and the qualified System OpenShell build with
issuer-scoped federation. Zitadel owns human and service identities; each tenant
System owns its current resource authorization.

## Deployment

Run exactly one replica with a **Recreate** update strategy and a dedicated,
encrypted persistent volume mounted at `/data`; use `/data/state` as the owned state subdirectory. The process must run as an
unprivileged user. Its per-sandbox in-memory read/write fences protect name
replacement during active calls; multiple replicas require a distributed fence
and shared transactional store before they can be enabled.

Set `SANDBOX_ACCESS_CONFIG` to a mounted JSON file:

```json
{
  "listen": "0.0.0.0:8080",
  "issuer": "https://identity.example.com",
  "audience": "SYSTEM_API_PROJECT_ID",
  "gateway_endpoint": "https://openshell.internal.tryhamster.dev",
  "sandbox_image": "registry.example/qualified-guest@sha256:REPLACE_WITH_64_LOWERCASE_HEX_DIGEST",
  "studio_endpoint_template": "https://studio-internal.{team_namespace}.svc.cluster.local/internal/sandbox/authorize",
  "google_audience": "https://sandbox-access.internal.tryhamster.dev",
  "provisioner_emails": ["tenant-manager@oss-dashboard-512906.iam.gserviceaccount.com"],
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
client-secret file, and API introspection credentials. The installation service and policy identities must match the
configured issuer and audience; each tenant runtime retains its separately enrolled issuer and audience. Files must be owner-only regular files; projected
Secrets must be materialized privately by the installation. The policy principal
is distinct from the tenant runtime principal. Access holds no JWT signing key.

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

`/health` and `/healthz` report process health. `/ready` performs an actual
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

With `standard_runtime` configured, enrollment prepares the same workspace and
registered memberships in two separate gateways. Existing `gateway_endpoint`,
`sandbox_image`, and owner placements describe the Docker-capable gateway;
`standard_runtime` supplies the normal gateway, image, capacity, owner placements,
and optional project placements. Each normal owner placement has its own
process-enforced policy. Hosted normal templates pin `pool=standard-workers`;
Kata namespace admission is unchanged.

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

Provider credentials and refresh material remain in the original gateway.
Studio's `SYSTEM_SANDBOX_RUNTIME_MODE=dual` publishes the corresponding normal
process profiles with reference markers. The normal gateway uses the private
`sandbox-credential-relay` credential driver to resolve usable credentials through
the original gateway's operator-authenticated `GetProviderCredentials` API.
The relay stores only scoped opaque references and tombstones. It does not hold
refresh tokens or run another refresh loop; unsupported exports fail closed.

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
subjects and roles, and template shape before removing the managed template.
It removes both owned memberships, verifies that no members remain, then deletes
the workspace, tombstones the tenant identity. Cleanup also
removes an owned policy broker left after the network profile was disabled, and
accepts a partially completed removal on retry. Disabling the profile alone does
not change existing memberships. The service never deletes a foreign or modified
template. Namespace, workload and storage deletion remains with tenant-manager/IaC.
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
cancels both request and response directions on failure. A bounded response
producer drops the upstream stream independently of client backpressure. Gatekeeper calls are limited to 120/minute per tenant, with a separate
600/minute per tenant and caller role (runtime and owner) for ForwardTcp
streams, and 128 total concurrent calls; uncompressed protobuf messages are bounded to 16 MiB.

Gateway response headers have a 720-second deadline for Create/Start/Stop/Delete
Sandbox so real VM provisioning can complete. Other methods retain a 30-second
header deadline. The independent authorization watchdog remains active throughout
the wait and cancels it on revocation; a longer lifecycle deadline does not
extend credentials or suppress authority checks. Clients should allow a small
margin beyond the proxy deadline to receive its bounded failure response.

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

An owner CreateSandbox must name one of these templates and carry exactly its
native policy; the owner never chooses an image or resources. Policy files use the
OpenShell policy format and are encoded with `system-sandbox-placement-policy`,
which the owner shares; unsupported keys fail closed. Only `workload_template`,
`policy`, `providers` and `command` may be set. Providers must be operator-listed
installation providers (empty when a model broker serves models) or member
subscriptions named `claude-sub-<12 hex>`; member providers are forwarded to
Studio as `providers` for authorization against the requesting actor.

### Project snapshots

The owner places each thread of a project from that project's template,
`snap-<first 14 lowercase hex digits of the project UUID>` (OpenShell limits
template names to 19 characters). Access alone decides what that template is,
in this order:

1. An operator `project_placements` entry for the template (an override):

   ```json
   "project_placements": [
     {"project": "0123456789ab4def8123456789abcdef",
      "template": "snap-0123456789ab4d",
      "image": "registry.example/project@sha256:…"}
   ]
   ```

2. The snapshot Studio records for the thread's project on the placement's
   runtime, when Access accepts it (below).
3. Otherwise the `thread-minion` image under the project's template name.

Every project template has the `thread-minion` resources and native policy, so a
project cannot widen policy or capacity. A configured image must be pinned by
digest, and configured template names must be unique and match their project.

When an owner CreateSandbox names a project template, Access adds
`workload_template` and `runtime` (`standard` or `docker`, the runtime the
sandbox is placed on) to the Studio authorization request, and
`template_project` when the template is configured. Studio denies the placement
when the template, or the configured project, is not the thread's project. It
answers with the project's current ready snapshot for that runtime:

```json
{"authorized": true, "thread_id": "…",
 "snapshot": {"project": "01234567-89ab-4def-8123-456789abcdef",
              "image": "registry.example/snapshots/<tenant>/<project>@sha256:…",
              "base_image": "registry.example/thread-minion@sha256:…"}}
```

`snapshot` is `null` when the project has no ready snapshot on that runtime. A
`snapshot` with another shape fails the authorization (closed): it is a broken
Studio, not a missing snapshot. Studio is trusted to authorize tenants, not to
choose images, so Access serves the recorded image only when all of these hold
for the placement's runtime profile:

- the image is `<repository>@sha256:<64 hex>`;
- `project` is the project of the placement's `snap-` template;
- the repository is exactly `<snapshot prefix>/<tenant id>/<project UUID>`, where
  the tenant id is the enrolled tenant Access authorizes the placement for
  (`tenant_id` of its enrollment binding) and the project UUID is the
  `project` of the record, hyphenated and lowercase. Another tenant's or
  project's path, a deeper or shallower path, a case variant, `..` and
  percent-encoding all differ from that string and are refused;
- `base_image` has the same digest as the runtime's current `thread-minion`
  image, so a snapshot built on an earlier thread image is never served.

Otherwise the template is the `thread-minion` placement, exactly as for a
project without a snapshot.

Snapshots never live in the thread-minion image's repository. Artifact Registry
permissions are per repository, so a writer of snapshots there could overwrite
release images. Each runtime therefore derives its snapshot prefix, with no
operator input, as the `snapshots` repository beside the parent of its
`thread-minion` repository: the last path segment of the parent is replaced by
`snapshots`. Only a pusher with write access to that repository, and only below
a tenant's own path, can supply an image Access serves.

| thread-minion image | snapshot prefix | the one accepted repository |
| --- | --- | --- |
| `us-central1-docker.pkg.dev/oss-foundry/dashboard/thread-minion@sha256:…` | `us-central1-docker.pkg.dev/oss-foundry/snapshots` | `us-central1-docker.pkg.dev/oss-foundry/snapshots/<tenant>/<project>` |
| `ghcr.io/org/thread-minion@sha256:…` | none | none (set `snapshot_registry`) |
| `localhost:5000/thread-minion@sha256:…` | none | none (set `snapshot_registry`) |

The derived prefix must keep a namespace below the host. A thread image with
fewer than three path segments has no prefix, because `<host>/snapshots` is
another owner's namespace on GHCR or Docker Hub. A thread image without a host
(a local `sha256:` image ID, or a bare repository name) has no prefix either.
Without a prefix that runtime serves no Studio records, and Access logs this at
startup. An optional
`snapshot_registry` (top-level for Docker, `standard_runtime.snapshot_registry`
for the normal runtime) overrides the derived prefix, for example on a
`cargo dev` stack whose thread image is a local image ID
(`SUPABUILD_SNAPSHOT_REGISTRY` sets it there; the local tenant is `local-team`,
or `local-team-N` in slot N). The override binds tenant and project the same way.

Before each placement Access converges the named template to the chosen image:
an owned template with another image is deleted and created again, under the
same lock as enrollment. Existing sandboxes keep the image they were created
with; only the next created sandbox (a new thread, a replacement, or a Docker
promotion successor, which asks for the Docker runtime's record) uses the
current snapshot. Removing a tenant deletes all of its project templates.
Other templates and other actions send none of these fields.

A `CreateSandbox` from a project template returns the decision in the response
header `x-system-start-image`, as compact JSON, because OpenShell's response
has no field for it. Admission holds the store mutation lock until the gateway
answers, so the header names the image the new sandbox was created from:

```json
{"source": "snapshot", "image": "<the served record's image>"}
{"source": "operator", "image": "<the configured project placement's image>"}
{"source": "thread-image", "image": "<the thread-minion image>", "reason": "stale-base"}
```

`reason` is `no-snapshot` (Studio returned none), `stale-base` (built on an
earlier thread image), or a refusal: `other-project`, `no-snapshot-repository`,
`not-digest-pinned`, `outside-repository`, `base-not-pinned`,
`thread-image-not-pinned` or `unverified`. The header is absent for other
templates, and when the runtime changed between authorization and placement.
The lifecycle owner forwards it, as `startImage`, with the activation that makes
the sandbox the thread's; Studio keeps one `thread.start_image` event per
sandbox on the thread and shows it as a line in the thread timeline.

### Building project snapshots

The lifecycle owner builds its tenant's snapshots; no operator is involved.

1. `GET /v1/owner/snapshot-targets` (owner token) returns the tenant ID and, per
   runtime, the current `thread-minion` image, the snapshot prefix and whether
   the runtime has the optional `snapshot-builder` owner placement.
2. The owner claims a queued build from Studio
   (`POST /internal/project-snapshots/claim`, reporting each runtime's thread
   image; Studio queues a `base` build for every ready snapshot built on another
   image). Claims are atomic and leased for 60 minutes.
3. It places `sb-<12 hex of the project>` from `snapshot-builder` on the Docker
   runtime, with the project's source provider only (Studio authorizes the name
   for System's placement actor while the project has a claimed build). The
   template's pinned policy admits `git` to GitHub (the only credential) and,
   as interim build egress, a curated list of public toolchain and image hosts
   as plain TCP (open public egress for this template awaits Kata support for
   it); Our Git brings its own provider endpoint. The
   sandbox clones the default branch, builds the recipe on the thread image with
   the runtime's Docker daemon, runs `/etc/system/sandbox.verify` with networking
   off, and saves the snapshot and its base with `docker save`.
4. The owner downloads the archive and uploads it to
   `POST /v1/owner/project-snapshots?runtime=<runtime>&project=<uuid>` (owner
   token, at most 24 GiB). Access accepts it only if it holds the runtime's
   current thread image (matched by manifest or config digest) and exactly one
   other image whose layers extend it and which keeps its working directory,
   user, entrypoint, command, environment and platform. Access pushes only that
   image, as an OCI manifest, to `<prefix>/<tenant ID>/<project UUID>` (it never
   takes a repository from the request) with its own credential
   (`snapshot_push`: `google_metadata` for its Workload Identity or VM service
   account, `none` for a local registry) and answers
   `<repository>@sha256:<digest>`. Without `snapshot_push`, access accepts no
   uploads.
5. The owner records the image as ready in Studio, which refuses an image
   outside `<…>/<tenant>/<project>`.

### Member credentials

Studio may write member subscriptions: type `claude-subscription`, name
`claude-sub-<12 hex>`, exactly one `CLAUDE_CODE_OAUTH_TOKEN` credential, and
`profile_workspace` empty or the tenant workspace. The authorization action is
`credential` with the provider name as `sandbox_ref`. Provider mutations need
Workspace Admin, so Access forwards them with its separate policy principal token
after Studio approves, exactly as for scoped UpdateConfig. The policy principal is
therefore always enrolled as Workspace Admin. Enrollment requires both
`identity.owner_subject` and `identity.studio_subject`. The gateway keeps
placeholder injection, so guests see only placeholders.

The `local` deployment profile (one `instance_id`, loopback listener) is for
`cargo dev`. It changes transport only: the issuer, gateway and Studio
endpoints must be loopback and may use plain HTTP, a loopback HTTP Studio needs
no pinned CA, and guest images may be local image IDs (`sha256:…`). Token
verification, Google provisioner enrollment and Studio authorization are
unchanged.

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
Without `cascade=true`, nonempty workspaces remain protected. A binding enrolled
before the policy principal was stored is torn down without re-enrollment: its
broker is the retired local signer's deterministic subject.
