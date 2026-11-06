# Authorized sandbox previews

`system-sandbox-preview` serves HTTP and SSE from an existing System-created
OpenShell sandbox. It is a separate trusted service; it changes no sandbox image,
native agent, SDK, access proxy or gateway contract. It compiles the exact
OpenShell 0.1.6 protobuf sources already pinned under `sandbox-access/proto`.
The access runtime is not linked; the shared identity client owns renewable credentials.

## Configuration and deployment

Set `SANDBOX_PREVIEW_CONFIG` to an absolute private regular JSON file. Configuration
and identity files must have no group/other permissions and cannot be symlinks. Copy
one reviewed Kubernetes Secret revision into private 0600 files in a 0700 tmpfs
directory before startup. No secret payload enters Terraform, image layers or
build arguments. The SRE materializer owns enrollment from trusted placement,
certificate and native-template records.

For hosted enrollment, select published tenant records whose public issuer is
reachable. A staged tenant with publication disabled cannot renew tokens through
that public issuer yet. Copy only its registered runtime identity and referenced
credential files; do not copy the tenant's bootstrap or administrative keys.
When using the SRE materializer, update `SANDBOX_PREVIEW_CONFIG_SHA256` to the hash
of the exact new `config.json` bytes before restarting the workload. The
materializer rejects a Secret revision that differs from that reviewed digest.

```json
{
  "schema_version": 1,
  "domain": "tryhamster.dev",
  "access_origin": "https://sandbox-access.internal.tryhamster.dev",
  "access_ca_pem": "<public PEM bundle>",
  "tenants": [{
    "tenant_id": "example-tenant",
    "origin": "https://example-tenant.tryhamster.dev",
    "studio_origin": "https://studio-internal.team-example-tenant.svc.cluster.local",
    "studio_ca_pem": "<public tenant certificate>",
    "service_identity_file": "/run/preview/example-tenant.json",
    "workspace_id": "example-tenant",
    "sandbox_image": "<qualified registry/image@sha256:digest>",
    "workload_template": "system-agent",
    "workload_template_version": "1"
  }]
}
```

For a dual-runtime enrollment, each tenant may also include the complete
`docker_sandbox_image`, `docker_workload_template`, and
`docker_workload_template_version` tuple. Preview validation accepts either exact
enrolled tuple and rejects mixtures of image and version. Access chooses the
recorded sandbox runtime; preview callers cannot select a gateway.

To preview lifecycle-owner environments, enroll up to four `owner_workloads` per
tenant. Each entry has `sandbox_image`, `workload_template`, and
`workload_template_version`; the only accepted owner template names are
`thread-minion` and `team-workspace`. Enroll each runtime's exact image digest and
positive template version from operator-owned Access placement records. For example:

```json
{
  "owner_workloads": [{
    "sandbox_image": "<qualified normal owner image@sha256:digest>",
    "workload_template": "team-workspace",
    "workload_template_version": "1"
  }]
}
```

Omitting this optional list preserves existing enrollment. Every owner entry is
matched as one complete tuple; mixed images/versions, unlisted templates and
unlisted revisions are denied. Duplicate entries and incomplete tuples fail
configuration validation. This list grants no gateway selection or creation
authority and does not change federation, conversation or sandbox-UUID checks.

`preview_host_prefix` defaults to `pv`. An isolated hosted release may set it to
`pv-r<12 lowercase hex>` and must enroll the matching
`https://sandbox-access-r<same 12 hex>.internal.tryhamster.dev` Access origin.
A single-tenant deployment uses `pv-<tenant id>` (an id of at most 27 bytes, so
`pv-<id>-<32 hex>` fits one DNS label) and must enroll exactly that one tenant
with the shared Access origin. Only the configured prefix is accepted by the
public listener; tenant origins remain unchanged. Standalone installations
retain the `pv` prefix.

Thread sandboxes placed from a project template carry that template's name in
their provenance. For a `thread-minion` owner binding the preview then accepts
only an enrolled `thread-minion` image or the project's recorded snapshot
`<prefix>/<tenant id>/<project UUID>@sha256:<64 hex>`, with `project_id` from the
owner binding. The prefix is the optional top-level `snapshot_registry` (same
rule as Access) or, by default, derived from each enrolled `thread-minion` image
as Access derives it: `…/oss-foundry/dashboard/thread-minion` gives
`…/oss-foundry/snapshots`.

### Tenant namespace source

With `SANDBOX_PREVIEW_CONFIG` unset and `SANDBOX_PREVIEW_SOURCE=tenant-env`, the
service builds one hosted `tryhamster.dev` tenant from env, with prefix
`pv-<tenant id>` and preview hosts on `domain`. No new Secret is needed, but the
preview pod must be given these inputs: the tuple and owner keys come from the
tenant's `native-env` Secret (this source requires the tenant manager to write
`SYSTEM_AGENT_OPENSHELL_OWNER_WORKLOADS` there from Access's owner workloads;
that writer lives outside this repo), the runtime identity and `platform-ca` are
the mounts the native agent uses, and the rest are literals in the pod spec:

| Variable | Use |
| --- | --- |
| `SYSTEM_AGENT_OPENSHELL_WORKSPACE` | Tenant id and workspace; prefix becomes `pv-<id>`; an `r<12 hex>` id is rejected |
| `SYSTEM_AGENT_OPENSHELL_ENDPOINT` | Access origin; must be `https://sandbox-access.internal.tryhamster.dev` |
| `SYSTEM_AGENT_OPENSHELL_CA_FILE` | Access CA PEM (a public ConfigMap file) |
| `SYSTEM_AGENT_OPENSHELL_IMAGE`, `_WORKLOAD_TEMPLATE`, `_WORKLOAD_TEMPLATE_VERSION` | Native workload tuple |
| `SYSTEM_AGENT_OPENSHELL_DOCKER_IMAGE`, `_DOCKER_WORKLOAD_TEMPLATE`, `_DOCKER_WORKLOAD_TEMPLATE_VERSION` | Optional Docker tuple, all or none |
| `SYSTEM_AGENT_OPENSHELL_OWNER_WORKLOADS` | JSON owner tuples; must include `thread-minion` |
| `SYSTEM_SERVICE_IDENTITY_FILE` | Runtime identity; its issuer must be the tenant origin `https://<tenant id>.tryhamster.dev` |
| `SANDBOX_PREVIEW_STUDIO_CA_FILE` | Studio CA PEM |
| `SANDBOX_PREVIEW_SNAPSHOT_REGISTRY` | Optional snapshot prefix override |

Studio is `https://studio-internal.team-<id>.svc.cluster.local`. Every rule above
applies; `check-config` validates either source.

Unknown fields, unsupported origins, invalid template identities and credential
reuse across tenants fail startup. The service accepts at most 128 tenants and
1 MiB of configuration. Each tenant identity uses the shared `ServiceClient` configuration for its
registered Zitadel runtime principal. The service renews short-lived Ed25519
tokens and sends the unchanged verified identity through sandbox access. The service receives no Google, Kubernetes, provider or platform-admin
credential and cannot enroll tenants or create a sandbox.

`SANDBOX_PREVIEW_CONTROL_BIND` defaults to `127.0.0.1:8080`;
`SANDBOX_PREVIEW_PUBLIC_BIND` defaults to `127.0.0.1:8081`. The SRE deployment binds
the Pod interfaces explicitly and terminates both external transports through
its TLS sidecar. The control listener is reachable only through enrolled tenant
TLS proxies. The public listener receives the isolated wildcard preview hosts.
Do not expose the control listener through the public backend. No TLS bypass,
ambient HTTP proxy, redirect following or caller-selected upstream is allowed.

Network policy must allow DNS and HTTPS to the enrolled public Zitadel issuers,
as well as the configured private System and Access endpoints. Private-endpoint
rules alone cannot reach an issuer that resolves to public addresses. Preserve
the blocks on metadata, loopback, and unrelated private networks when adding
issuer HTTPS egress. Verify token issuance and introspection from the Preview
network boundary; process readiness alone does not exercise those connections.

`SANDBOX_PREVIEW_WEB_DIR` defaults to `/app/web`. The container runs as UID/GID
65532. `/healthz` returns 200; control `/readyz` returns 503 until at least one
valid tenant is enrolled. Neither endpoint proves a real product flow.
`system-sandbox-preview check-config` validates files without opening listeners.

## User flow and APIs

After actual System work has created its sandbox, open the tenant's
`/sandbox-previews`. Choose an authorized conversation, supply its exact sandbox
name and application port, then choose **Open preview**. Explicit sandbox names
are a pilot requirement; an operator inventory is not discovery authority.

The control surface reuses Studio UI components. Its private routes are:

| Method and path | Operation |
| --- | --- |
| `GET /sandbox-previews` | Authenticated control page |
| `GET /sandbox-previews/session` | Current user, organizations, CSRF token and configured preview prefix/domain |
| `GET /sandbox-previews/conversations?org_id=<UUID>` | Current user's authorized Chief conversations |
| `POST /sandbox-previews/launch` | Create a bounded launch ticket |
| `POST /sandbox-previews/revoke` | Cancel an owned preview and its streams |

Launch JSON is `{conversation_id, sandbox_name, port, operation_id}`. Mutations
require the exact enrolled tenant Origin and `X-Studio-CSRF`. The response is
`{url,ticket}`; `url` is a fresh `https://pv-<32 lowercase hex>.tryhamster.dev/__preview/launch`.
The 64-hex ticket is sent through a top-level form POST with field `ticket` and
the owning tenant Origin. It is never placed in a URL, referrer or persistent
browser storage. Its lifetime is 60 seconds and consumption is atomic. Identical
unconsumed operation retries return the same ticket; changed or consumed operations
conflict. Revoke JSON is `{preview_host}` and requires the same initiating user
and original tenant session.

The isolated host receives a separate `__Host-preview` Secure, HttpOnly,
SameSite=Strict cookie. The preview hostname is never reused. The guest cannot
set a parent-domain `__Host-` cookie, and duplicate exact authentication cookies
are rejected. The guest response cannot set cookies or clear browser site state.
The window has no opener; framing is denied. The control response uses
`Referrer-Policy: strict-origin` so browsers retain a verifiable form Origin
without sending paths or query strings. Guest requests receive no Referer.

## Authorization and boundaries

The service extracts only the owning tenant's computed host-only Studio session
cookie. It sends that single cookie to the tenant's fixed pinned-TLS
`/auth/session`, derives the human actor from the verified response, and reads
the exact conversation through the existing Studio API. It then asks
`/internal/sandbox/authorize` for **execute** permission on that conversation,
actual project and bound sandbox. Read permission alone is insufficient. The
tenant service credential never substitutes a System actor. Current dedicated
Studio identity sessions are accepted independently of the legacy
`federationMode` bridge hint; pinned TLS, the authenticated actor, CSRF token and
organization membership remain required.

An authenticated access-proxy `GetSandbox` verifies workspace, conversation label,
Ready state, immutable UUID, guest image and workload-template provenance. Every
`ForwardTcp` carries that same human context and sandbox UUID and targets only
`127.0.0.1:<selected port>` inside the sandbox. Existing access-proxy Casbin checks
remain authoritative. No direct gateway/operator connection is used.

The original 43-character Studio bearer is retained only in bounded process RAM
for at most ten minutes. A separate timer revalidates the same user session and
current execute permission every 20 seconds, with a five-second total deadline.
Every HTTP request also revalidates. Revocation, logout, authority outage, expiry
or sandbox replacement closes access, including stalled headers, backpressured
bodies and idle SSE. A process restart invalidates all tickets and previews.
There is no session credential backup or automatic replay.

HTTP is parsed over an authenticated `ForwardTcp` connection, with one request
per connection and no blind retries. Browser Cookie/Authorization, Referer,
platform identity and hop-by-hop headers are removed before the guest. Response
Set-Cookie, CORS authority and site-clearing headers are removed. Unsafe methods
require the preview's own exact Origin; same-site sibling previews cannot use
the victim's cookie. Cross-origin embedded Fetch Metadata requests are denied.
CONNECT, upgrades, unsupported framing and ambiguous authority are rejected.
HTTP/SSE is supported; WebSockets and guest-cookie applications are outside this
pilot surface.

Fixed bounds are 64 pending/active previews globally, eight per tenant, two per
actor, four concurrent HTTP streams per preview, 128 active operations globally,
120 operations per validated identity per minute, 32 KiB/100 headers, 32 MiB
request body and 64 MiB response body. Unknown hosts cannot allocate rate-limit
identities. The ingress may enforce a narrower body limit. Final guest bytes are
drained on successful gRPC EOF; errors and bounds cancel immediately.

## Checks and delivery

Install the existing Studio web lockfile dependencies, then run:

```sh
CARGO_TARGET_DIR=/absolute/shared/bounded/target packages/sandbox-preview/scripts/check.sh
cargo audit --file packages/sandbox-preview/Cargo.lock
```

The component builds its own control bundle from the existing shared UI source.
The check includes unit, authorization/HTTP flow, actual pinned-TLS HTTP/2 gRPC,
and a headless Chromium form/cookie/redirect/revocation test. Chromium uses a
disposable local CONNECT proxy and self-signed TLS fixture; certificate bypass is
confined to that isolated test browser, with no external destination permitted.
This fixture is not evidence of Google sign-in or a hosted Compose preview.

Use the release's immutable image digest and reviewed SRE configuration. Before
public rollout, qualify the exact service image against a real authenticated
tenant System sandbox and adversarial sibling tenant. Preserve public route
ownership, cookie isolation, stream revocation and current provider/runtime
evidence. The existing adapter helper alone does not establish product completion.

## Native standalone installation

A single-VM installation explicitly sets `deployment_profile` to
`standalone` in its private `SANDBOX_PREVIEW_CONFIG` JSON. Omission keeps
the hosted configuration unchanged. The standalone profile requires an explicit
`instance_id`, exactly one matching tenant, and an operator-selected public
`domain`. The private loopback origins remain fixed:

```json
{
  "schema_version": 1,
  "deployment_profile": "standalone",
  "instance_id": "instance-a",
  "domain": "instance.example.com",
  "access_origin": "https://127.0.0.1:17321",
  "access_ca_pem": "<Access public CA PEM>",
  "tenants": [{
    "tenant_id": "instance-a",
    "workspace_id": "instance-a",
    "origin": "https://instance.example.com",
    "studio_origin": "https://127.0.0.1:17311",
    "studio_ca_pem": "<Studio public CA PEM>",
    "service_identity_file": "/run/studio/preview/instance-a.json",
    "sandbox_image": "<qualified registry/image@sha256:digest>",
    "workload_template": "system-agent",
    "workload_template_version": "<actual enrolled positive version>"
  }]
}
```

The certificate authorities are pinned independently. Each private server
certificate requires IP SAN `127.0.0.1`; TLS verification, proxy rejection and
redirect rejection remain enabled. The service identity must match actual Access enrollment. The sandbox image
and template version must come from enrollment and the configured guest image.
No Kubernetes tenant DNS alias or local fixture receipt is required or accepted
as enrollment evidence.

Set `SANDBOX_PREVIEW_CONTROL_BIND=127.0.0.1:17322`,
`SANDBOX_PREVIEW_PUBLIC_BIND=127.0.0.1:17323`, and
`SANDBOX_PREVIEW_WEB_DIR` to the absolute native web asset directory. Route the
Studio host's `/sandbox-previews` to the private control listener and dedicated
`*.studio.tryhamster.dev` preview hosts to the public listener through TLS.
Generated preview hosts are `pv-<32 lowercase hex>.studio.tryhamster.dev`;
`tryhamster.dev`'s shared tenant wildcard remains independent. The existing
Studio session, CSRF, conversation authorization, exact sandbox inspection and
stream revocation requirements apply to every native preview.

Preview reads `/api/v1/conversations/{id}/metadata` for the authenticated user's
conversation identity. That read never routes to an agent or synchronizes its
transcript, so a busy or paused agent does not delay authorization.

For owner-managed thread and team workspaces, Studio authorizes the actual
user, organization and conversation against the current persisted binding. The
authorization response carries its binding ID, generation, sandbox UUID and
owner template name. Preview checks that UUID and owner template against the
gateway result and the enrolled immutable image/template/version tuples. It
pins the binding in the preview grant and rechecks it on requests and lease
renewal. Revocation or promotion ends an old preview; it never retargets the
existing grant. Generic sandbox bindings retain their conversation-label check.
