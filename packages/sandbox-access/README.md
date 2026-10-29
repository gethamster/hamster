# Private sandbox access

`system-sandbox-access` is the private authorization and transport boundary
between tenant System services and an unmodified OpenShell **v0.1.6** gateway.
It is not a human login service. Shared dashboard federation owns login;
tenant Foundry owns current Casbin authorization.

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
  "issuer": "https://sandbox-access.internal.tryhamster.dev",
  "audience": "openshell-cli",
  "gateway_endpoint": "https://openshell.internal.tryhamster.dev",
  "sandbox_image": "registry.example/qualified-guest@sha256:REPLACE_WITH_64_LOWERCASE_HEX_DIGEST",
  "foundry_endpoint_template": "https://studio-internal.{team_namespace}.svc.cluster.local/internal/sandbox/authorize",
  "google_audience": "https://sandbox-access.internal.tryhamster.dev",
  "provisioner_emails": ["tenant-manager@oss-dashboard-512906.iam.gserviceaccount.com"],
  "state_dir": "/data/state",
  "signing_key_file": "/run/identity/signing-key.pem",
  "jwks_file": "/run/identity/jwks.json",
  "signing_key_id": "platform-1",
  "private_ca_file": "/run/identity/ca.crt",
  "admin_client_cert_file": "/run/openshell-admin/tls.crt",
  "admin_client_key_file": "/run/openshell-admin/tls.key",
  "authorization_recheck_seconds": 30
}
```

The signing key is P-256 **PKCS8 PEM**. Explicit named-curve parameters are
required when generating with LibreSSL: `genpkey -algorithm EC -pkeyopt
ec_paramgen_curve:P-256 -pkeyopt ec_param_enc:named_curve`. Store the key privately;
the example is an algorithm specification, not a request to print it.
`jwks.json` contains matching public EC keys, including `kty`, `crv`, `x`, `y`,
`kid`, `alg: ES256`, and `use: sig`. Private JWK parameters are rejected. Startup
signs and verifies a token to reject mismatched key mounts. The signing-key file
must not be readable by other users (0400 or 0440 with the process group).

The outer private TLS proxy must preserve HTTP/2 gRPC on
`/openshell.v1.OpenShell/` using `grpc_pass`, while ordinary JSON/discovery routes
use HTTP proxying. Do not expose port 8080 directly outside its pod. The gateway
must trust the private CA for OIDC discovery and configure this issuer, audience,
`realm_access.roles`, user role `openshell-user`, and scopes claim `scope`.
Enable the gateway mTLS operator principal and mount the separate operator
certificate/key only into this service. Provisioning RPCs use that separate
mutually authenticated channel with **no Authorization header**; ordinary tenant
RPCs never attach it. The operator certificate must carry `OU=operator`.
Gateway client credentials are never passed to tenant System services.

`/health` and `/healthz` report process health. `/ready` performs an actual
OpenShell Health RPC over verified TLS. Health does not establish tenant
authorization or sandbox-runtime qualification.

## Enrollment

Only the configured Google service account can call
`PUT /v1/tenants/{id}/workspace` or `DELETE` on that path. ID tokens must have
the exact configured audience, a trusted Google issuer, an RS256 signature,
and a verified allowlisted service-account email.

Provision the tenant namespaces, its internal Foundry TLS endpoint and
`studio-tls` secret before enrollment. A PUT body is:

```json
{
  "workspace_id": "1h31c",
  "team_namespace": "team-1h31c",
  "sandbox_namespace": "sandbox-1h31c",
  "tenant_principal": "tenant:1h31c",
  "foundry_endpoint": "https://studio-internal.team-1h31c.svc.cluster.local/internal/sandbox/authorize",
  "foundry_ca_pem": "PUBLIC CERTIFICATE PEM"
}
```

Placement is derived from the tenant path parameter. Supplied placement fields
must match; arbitrary namespaces and destinations are rejected. Workspace IDs
retain the full valid tenant ID. IDs over 55 characters use the first 24 hex
characters of SHA-256 only for the namespace suffix. Certificate pins cannot be
changed through an idempotent retry.

The service creates an owned OpenShell workspace and grants `tenant:<tenant_id>`
**Workspace User** membership. When `network_profile_file` is configured,
enrollment also grants the separate `tenant:<tenant_id>:network-policy` subject
**Workspace Admin** membership in that tenant's workspace. The tenant subject
keeps its User role. The service derives both subjects from the validated tenant
binding; enrollment callers cannot choose subjects or roles.

Enrollment checks existing members before adding missing owned memberships and
always verifies the complete set afterward. It rejects duplicate subjects,
unexpected members and wrong roles without changing them. An existing User-only
workspace can gain its separate policy broker when the operator enables the
network profile. With the profile absent, enrollment requires only the User
membership.

The service also creates the workspace's `system-agent`
workload template from the operator-configured, digest-pinned `sandbox_image`,
with exactly 2 CPU, 4 GiB memory, no injected environment, no GPU, and no driver
configuration overrides. Enrollment callers cannot choose the image or template.
Existing templates must match that shape, workspace and platform ownership;
conflicts return 409 without overwriting anything. The template's observed
positive resource version is returned as a decimal string.

The operator-only `sandbox_resource_profile` configuration defaults to
`hosted-2cpu-4gib`, preserving the existing template. A local installation may
select `local-1cpu-2gib` for the qualified lightweight Kata VM. Both profiles
require exact immutable resource, image, environment and ownership matching.
Enrollment requests cannot select or enlarge resources. Switching this setting
does not adopt or overwrite an existing template with different capacities.

It persists a random credential before the
upstream effect and publishes enrollment only after confirmation. A response
contains placement fields plus `service_token`, `workload_template` (`system-agent`),
`workload_template_version`, and `sandbox_image`, marked `Cache-Control: no-store`.
The authorized provisioner must materialize this token into the tenant's private
Kubernetes Secret without logging the body. Identical retries return the same
credential; they never silently rotate it.

On the volume, `bindings.json` holds public placement/certificates and token
hashes. Separate mode-0600 files hold the credentials. Files are atomically
renamed and fsynced before acknowledgement. Partial enrollment reuses the saved
credential; missing/inconsistent enrolled state fails closed on restart.

DELETE rejects a nonempty workspace. It verifies workspace ownership, membership
subjects and roles, and template shape before removing the managed template.
It removes both owned memberships, verifies that no members remain, then deletes
the workspace, tombstones the tenant and removes its credentials. Cleanup also
removes an owned policy broker left after the network profile was disabled, and
accepts a partially completed removal on retry. Disabling the profile alone does
not change existing memberships. The service never deletes a foreign or modified
template. Namespace, workload and storage deletion remains with tenant-manager/IaC.
A deleted tenant
ID cannot be re-enrolled, preserving the platform's non-reuse rule.

## Tenant transport and authorization

The service preserves the native OpenShell gRPC wire protocol. System can import
`proto::openshell::v1` from this crate. Every request carries:

- `Authorization: Bearer <tenant credential>`
- `x-foundry-actor-id`, `x-foundry-organization-id`,
  `x-foundry-conversation-id`, `x-foundry-operation-id`: nonzero UUIDs
- Optional `x-foundry-project-id`: existing backend routing label
- Optional `x-foundry-external-grant-id`: existing delegated-grant UUID
- `x-openshell-sandbox-id`: immutable sandbox ID after initial creation/lookup

Supported methods are Create/Get/Delete/Start/StopSandbox, ExecSandbox,
ExecSandboxInteractive, ForwardTcp, CreateSshSession, scoped UpdateConfig and
GetSandboxPolicyStatus. UpdateConfig accepts only a versioned native policy,
nonzero expected resource version, and a request UUID identical to the Foundry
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

The stock gateway requires `config:write` and Workspace Admin authority for
UpdateConfig. After Foundry authorization and the policy/UUID checks, the proxy
mints a downstream JWT for the separate policy broker subject with only
`config:write`. Other sandbox RPCs retain the ordinary tenant User subject and
`sandbox:read sandbox:write` scopes. The access service sends the policy broker
token only to the private gateway; tenant services continue using their existing
access credential.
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

Foundry's `/internal/sandbox/authorize` endpoint requires this tenant's separate
service token (`FOUNDRY_SANDBOX_ACCESS_TOKEN`) and deployment tenant ID
(`FOUNDRY_SANDBOX_ACCESS_TENANT`). It resolves the actual project from the stored
conversation, checks current Casbin permission under the organization revision
lock, and reserves a durable sandbox-name binding on creation. Callers cannot
substitute another conversation or unbound sandbox. Delegated agent grants are
checked for expiry and revocation and narrow the authorization view.

The proxy uses only the enrolled tenant certificate to verify its private
Foundry connection. An independent per-call watchdog checks enrollment and
Foundry permission even when the client stops consuming response data. It
checks at least every 25 seconds with a five-second authority deadline, and
cancels both request and response directions on failure. A bounded response
producer drops the upstream stream independently of client backpressure. Gatekeeper calls are limited to 120/minute per tenant, with 128 total
concurrent calls; uncompressed protobuf messages are bounded to 16 MiB.

Gateway response headers have a 720-second deadline for Create/Start/Stop/Delete
Sandbox so real VM provisioning can complete. Other methods retain a 30-second
header deadline. The independent authorization watchdog remains active throughout
the wait and cancels it on revocation; a longer lifecycle deadline does not
extend credentials or suppress authority checks. Clients should allow a small
margin beyond the proxy deadline to receive its bounded failure response.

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
private credential fingerprint, then uses operator mTLS for current gateway
`GetWorkspace`, `ListWorkspaceMembers`, and `GetSandboxTemplate` calls. It never
prepares credentials, enrolls a workspace, or repairs a template. Responses,
including errors, use `Cache-Control: no-store`.

Successful responses contain `schema_version: 1`, `tenant_id`, `workspace_id`,
`team_namespace`, `sandbox_namespace`, `tenant_principal`, `foundry_endpoint`,
`foundry_ca_sha256`, `service_token_sha256`, `workload_template`,
`workload_template_version`, `sandbox_image`, `gateway_endpoint`,
`gateway_ca_sha256`, `gateway_issuer`, `gateway_audience`, `template_sha256`, and
`snapshot_sha256`. The nested `workspace` contains `id`, `name`,
`resource_version`, `labels`, and `members`; each member has `principal_subject`
and `role`. Versions are decimal strings. Credentials, PEM certificates and
private keys are never returned.

The live workspace must be active, have a stable nonempty ID and positive
version, and retain platform ownership labels. With no network profile, its
complete membership set must contain only `tenant:<tenant_id>` as `user`. With
the profile enabled, the set must also contain
`tenant:<tenant_id>:network-policy` as `admin`, while the ordinary tenant remains
`user`. Missing, duplicate, foreign or incorrectly assigned members fail the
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

## Native standalone Foundry

Set `SANDBOX_ACCESS_CONFIG` to the private operator JSON file. Explicitly select
`"deployment_profile": "standalone-foundry"` for the single native Foundry on one
VM. Omitting the field retains the hosted tenant and endpoint rules. The profile
accepts only tenant/workspace `foundry` and derives `team-foundry`,
`sandbox-foundry`, and principal `tenant:foundry`; these namespace names do not
select a Kubernetes DNS endpoint. Hosted deployments continue to reject the
reserved `foundry` tenant ID. Do not reuse hosted state with this profile.

The standalone configuration requires these exact values:

```json
{
  "deployment_profile": "standalone-foundry",
  "listen": "127.0.0.1:17320",
  "issuer": "https://127.0.0.1:17321",
  "google_audience": "https://127.0.0.1:17321",
  "gateway_endpoint": "https://127.0.0.1:29670",
  "foundry_endpoint_template": "https://127.0.0.1:17311/internal/sandbox/authorize"
}
```

These fields supplement the existing required signing-key, JWKS, private CA,
operator client certificate/key, provisioner allowlist, pinned sandbox image and
private state paths. A native TLS proxy fronts Access on `127.0.0.1:17321` and
Studio on `127.0.0.1:17311`. Both server certificates must include the IP SAN
`127.0.0.1`. The OpenShell gateway uses its own verified TLS authority at
`127.0.0.1:29670`; `private_ca_file` must trust that authority. Its issuer discovery
must trust the Access TLS certificate. Enrollment still requires a Google ID token
with the exact `google_audience` and an allowlisted verified service-account email.
The independent Studio web OAuth client is separate from this machine identity.

Enroll `PUT /v1/tenants/foundry/workspace` with the actual Studio public CA PEM
and, if supplied, the exact fixed authorization endpoint. Persist the returned
service token privately only after successful gateway enrollment. Native Agent
and Preview use that enrolled credential; they do not receive the gateway operator
key or model credentials. Every sandbox RPC still requires the original human,
organization, conversation and operation context, fresh Foundry authorization,
and the existing live-stream revocation checks. No local dogfood authority is
part of this deployment profile.

The operator may additionally set
`"sandbox_resource_profile": "foundry-32cpu-128gib"` to pin each `system-agent`
workload template to 32 vCPU, 128 GiB memory and no GPU. This resource profile is
rejected unless `deployment_profile` is `standalone-foundry`; enrollment callers
cannot select it. Existing hosted and local resource profiles and defaults are
unchanged. Existing templates with a different resource shape are rejected,
so changing the operator setting does not silently resize an enrolled template.

The matching native adapter selects its operator resource profile with
`OPENSHELL_KATA_RESOURCE_PROFILE=foundry-build`. Its VM policy retains profile
`docker-vm` and must independently enforce `vcpus: 32`, `memory_mib: 131072`, and
`disk_mib: 262144`; qualify the native guest before activation. OpenShell `SandboxResources` carries no disk
size, so Access does not transmit or independently verify the 256 GiB private
disk. A green enrollment or Access test does not establish adapter resource
qualification or host concurrency capacity.

## Standalone local owner enrollment

`deployment_profile: "standalone-local"` is a single local installation: tenant
and workspace `local`, `team-local`, and `sandbox-local`. It requires
`sandbox_resource_profile: "local-1cpu-2gib"`, no network profile, and these fixed
addresses:

- Access listener `127.0.0.1:17420`; existing TLS frontend/issuer `https://127.0.0.1:17421`.
- OpenShell gateway `https://127.0.0.1:29670`.
- Real Studio authorization `https://127.0.0.1:17411/internal/sandbox/authorize`.

Omit `google_audience` and `provisioner_emails` in this profile. Hosted and
standalone Foundry profiles retain their existing Google provisioner checks.
Local mode does not register the privileged HTTP workspace enrollment, deletion,
or snapshot routes. Ordinary sandbox requests still require the enrolled service
credential, actual actor/organization/conversation/operation context, and current
Studio authorization. Enrollment grants only Workspace User and deny-all egress;
it does not grant human, organization, conversation, model, or network authority.

Use the installed production Access binary as the OS user that owns its private
configuration, signer/operator keys, and dedicated state directory:

```sh
system-sandbox-access enroll-local --config /absolute/access.json --foundry-ca /absolute/studio-ca.pem
system-sandbox-access remove-local --config /absolute/access.json
```

Configuration and private keys must be owner-only files. Public certificates and
JWKS may be owner-writable/public-readable. Paths must be absolute and cannot
traverse symlinks; the dedicated state directory must be mode 0700. Unsafe
existing permissions are rejected rather than silently changed. Commands use an
OS file lock, the production durable store, and the existing gateway operator
mTLS connection. Enrollment prints a nonsecret JSON receipt with a
`credential_file` reference; it never prints the token or key material. Retries
reuse the same credential and reject foreign workspace, membership, certificate,
or template state.

Removal refuses a nonempty or foreign workspace, reconciles the owned template
and memberships, then tombstones enrollment and removes its credential. A removed
`local` enrollment cannot be re-created with the same state directory. A failed
partial enrollment should be retried to completion before normal removal. The
commands do not create PKI or configure the TLS frontend, gateway, Studio, or
machine runtime; use their existing installation/configuration paths.
