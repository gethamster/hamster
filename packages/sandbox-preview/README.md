# Authorized sandbox previews

`system-sandbox-preview` serves HTTP, SSE and WebSockets from an existing System-created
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
  "access_origin": "https://sandbox-access.internal.<domain>",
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

Omitting this optional list preserves existing enrollment. A sandbox without an
owner binding must match one entry as a complete tuple; mixed images/versions,
unlisted templates and unlisted revisions are denied. A sandbox with an owner
binding must run a digest-pinned image (`@sha256:<64 lowercase hex>`) from a
repository that an entry of its own owner template enrolls; any digest and
template revision is accepted there. A tag in the enrolled reference is part of
the repository match, so a build published under another tag is not admitted.
When the repositories enrolled for a template change, sandboxes placed from the
old repository are no longer previewable until they are replaced.
Access places owner sandboxes only from its own operator-configured templates (a
caller cannot choose the image), and
provisioner-assigned per-tenant images stay inside `owner_image_repository`.
Existing sandboxes keep the image of the build that placed them, so a retained
workspace stays previewable after a new build in the same repository. Duplicate
entries and incomplete tuples fail configuration validation. This list grants no
gateway selection or creation authority and does not change federation,
conversation or sandbox-UUID checks.

`preview_host_prefix` defaults to `pv`. An isolated hosted release may set it to
`pv-r<12 lowercase hex>` and must enroll the matching
`https://sandbox-access-r<same 12 hex>.internal.<domain>` Access origin.
A single-tenant deployment uses `pv-<tenant id>` (an id of at most 27 bytes, so
`pv-<id>-<32 hex>` fits one DNS label) and must enroll exactly that one tenant
with the shared Access origin. Only the configured prefix is accepted by the
public listener; tenant origins remain unchanged. Standalone installations
retain the `pv` prefix. A file configuration serves preview hosts on its
`domain`; it cannot name another preview domain.

Thread sandboxes placed from a project template carry that template's name in
their provenance. For a `thread-minion` owner binding the preview then accepts
only a digest-pinned image from an enrolled `thread-minion` repository or the
project's recorded snapshot `<prefix>/<tenant id>/<project UUID>@sha256:<64 hex>`,
with `project_id` from the owner binding. The prefix is the optional top-level
`snapshot_registry` (same rule as Access) or, by default, derived from each
enrolled `thread-minion` image as Access derives it:
`registry.example/team/dashboard/thread-minion` gives `registry.example/team/snapshots`.

### Tenant namespace source

With `SANDBOX_PREVIEW_CONFIG` unset and `SANDBOX_PREVIEW_SOURCE=tenant-env`, the
service builds one hosted tenant from env, with prefix `pv-<tenant id>`. Its
tenant origin defaults to a host under `tryhamster.dev`; its preview hosts default
to `pv-<tenant id>-<32 hex>.tryhamster.io`. Operators can set
`SANDBOX_PREVIEW_TENANT_DOMAIN` and `SANDBOX_PREVIEW_DOMAIN` for another installation.
The bases must be canonical DNS names on different registrable domains, checked
against the bundled Public Suffix List (including private suffixes), so app code
never shares a site with Studio. The signed tenant origin must be exactly one
host label beneath the configured tenant domain; a tenant origin on the preview
domain is refused. File-based and standalone configuration are unchanged.
No new Secret is needed, but the preview pod must be given these inputs: the tuple and owner keys come from the tenant's
`native-env` Secret, the runtime identity and `platform-ca` are the mounts the
native agent uses, and the rest are literals in the pod spec:

| Variable | Use |
| --- | --- |
| `SYSTEM_AGENT_OPENSHELL_WORKSPACE` | Tenant id and workspace; prefix becomes `pv-<id>`; an `r<12 hex>` id is rejected |
| `SYSTEM_AGENT_OPENSHELL_ENDPOINT` | Access origin; must be `https://sandbox-access.internal.<domain>` |
| `SYSTEM_AGENT_OPENSHELL_CA_FILE` | Access CA PEM (a public ConfigMap file) |
| `SYSTEM_AGENT_OPENSHELL_IMAGE`, `_WORKLOAD_TEMPLATE`, `_WORKLOAD_TEMPLATE_VERSION` | Native workload tuple |
| `SYSTEM_AGENT_OPENSHELL_DOCKER_IMAGE`, `_DOCKER_WORKLOAD_TEMPLATE`, `_DOCKER_WORKLOAD_TEMPLATE_VERSION` | Optional Docker tuple, all or none |
| `SYSTEM_AGENT_OPENSHELL_OWNER_WORKLOADS` | Optional JSON owner tuples |
| `SYSTEM_SERVICE_IDENTITY_FILE` | Runtime identity; its issuer is the tenant origin `https://<host label>.<tenant domain>` |
| `SANDBOX_PREVIEW_TENANT_DOMAIN` | Optional trusted tenant base domain; defaults to `tryhamster.dev` |
| `SANDBOX_PREVIEW_DOMAIN` | Optional untrusted preview base domain; defaults to `tryhamster.io`; must be on a different registrable domain |
| `SANDBOX_PREVIEW_STUDIO_CA_FILE` | Studio CA PEM |
| `SANDBOX_PREVIEW_SNAPSHOT_REGISTRY` | Optional snapshot prefix override |

The host label is the team's public slug, which usually differs from the tenant
id; the workspace, prefix and Studio address still use the tenant id. Studio
is `https://studio-internal.team-<id>.svc.cluster.local`. Without a
`thread-minion` owner workload or a snapshot registry the service still starts,
logs a warning and refuses every thread preview with "Thread previews are not set
up for this team." Every rule above applies; `check-config` validates either source.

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
valid tenant is enrolled; control `/version` names the component, its source commit
and the process instance. None of them proves a real product flow. Both listeners
share their port (`SO_REUSEPORT`), so a release can start the next instance before it
stops this one; sessions are held in memory, so a preview opened on the old instance
signs in again on the new one. On SIGTERM open requests finish for
`SYSTEM_SHUTDOWN_GRACE_SECONDS` (25 by default). When
`SYSTEM_SHUTDOWN_HANDOVER_SECONDS` is set (at most 60), the service first accepts
and serves on both listeners exactly as before for that time, and only then stops.
Set it where a rollout starts the next instance beside this one and still sends
this one connections after the SIGTERM (a Kubernetes rolling update), and give the
stop more than the handover time plus the grace (`terminationGracePeriodSeconds`).
Do not set it on Standalone: its handoff already serves when this instance is asked
to stop, so the time would only delay the update.
`system-sandbox-preview check-config` validates files without opening listeners.

## User flow and APIs

A thread's app opens from its stable link,
`/sandbox-previews/open/<lowercase thread UUID>/<port>`, on the tenant host. Without a
Studio session the page sends the member to `/auth/login?next=<that path>`, and
Studio returns them there after sign-in. The page then asks to resolve the thread
and port every 5 seconds, showing "Starting the app" while Studio wakes a
suspended sandbox. It waits for the owner's wait for a node, its sandbox start
window and the runtime's app ready window together, `PREVIEW_WAKE_WITHIN` in
`system-identity`; the agent reads all three windows from the same crate. The
session response carries it as `wakeWithinMs`. Once the app is ready it launches
and hands the ticket to the preview host in the same tab.

The release smoke drives the older control page: open the tenant's
`/sandbox-previews`, choose an authorized conversation, supply its exact sandbox
name and application port, then choose **Open preview**.

The control surface reuses Studio UI components. Its private routes are:

| Method and path | Operation |
| --- | --- |
| `GET /sandbox-previews` | Authenticated control page |
| `GET /sandbox-previews/open/<thread>/<port>` | A thread preview's open page; signs in first |
| `GET /sandbox-previews/session` | Current user, organizations, CSRF token, configured preview prefix/domain and the open page's wake wait |
| `GET /sandbox-previews/conversations?org_id=<UUID>` | Current user's authorized Chief conversations |
| `POST /sandbox-previews/resolve` | `{thread_id, port}`: wake the thread's sandbox if needed; answers `{ready}` |
| `POST /sandbox-previews/launch` | Create a bounded launch ticket |
| `POST /sandbox-previews/revoke` | Cancel an owned preview and its streams |

Launch JSON is either `{conversation_id, sandbox_name, port, operation_id}` for the
control page or `{thread_id, port, operation_id}` for a thread; any other field is
refused. Mutations require the exact enrolled tenant Origin and `X-Studio-CSRF`.
The response is `{url,ticket}`; `url` is a fresh
`https://<prefix>-<32 lowercase hex>.<preview domain>/__preview/launch`.
The 64-hex ticket is sent through a top-level form POST with field `ticket` and
the owning tenant Origin. It is never placed in a URL, referrer or persistent
browser storage. Its lifetime is 60 seconds and consumption is atomic. Identical
unconsumed operation retries return the same ticket; changed or consumed operations
conflict. Revoke JSON is `{preview_host}` and requires the same initiating user
and original tenant session. Opening a thread again when the member already holds
two previews replaces their oldest one, because the open page has no revoke control.
Errors are `{error}` JSON with a short message. When the preview session cap is
full, the 429 also carries `"code":"sessions_full"`. The open page stops waiting on
that code; it waits through any other 429 or 503.

The isolated host answers the ticket with a 200 page that sets a separate
`__Host-preview` Secure, HttpOnly, SameSite=Strict cookie and refreshes to `/`.
That navigation starts on the preview host itself, so the browser sends the
Strict cookie even when the preview domain is a different site from the tenant
origin; a redirect started by the tenant's cross-site POST would not carry it.
The preview hostname is never reused. The guest cannot
set a parent-domain `__Host-` cookie, and duplicate exact authentication cookies
are rejected. The guest response cannot set cookies or clear browser site state.
The window has no opener; framing is denied. The control response uses
`Referrer-Policy: strict-origin` so browsers retain a verifiable form Origin
without sending paths or query strings, and its CSP allows forms only to the
preview domain. Guest requests receive no Referer.

A preview host keeps no record once its session ends, so a later request finds
nothing there, the same as after a restart. A top-level navigation (Fetch Metadata
`navigate` to a `document`) still gets the usual 403, with a short HTML page that
says the preview went to sleep and to reopen it from its thread. For a
`pv-<tenant id>` host the page links to that tenant's origin; `pv` and release
cohort hosts name no tenant, so their page has no link. Every other request keeps
the `{error}` JSON.

## Authorization and boundaries

The service extracts only the owning tenant's computed host-only Studio session
cookie. It sends that single cookie to the tenant's fixed pinned-TLS
`/auth/session` and derives the human actor from the verified response. For the
control page it reads the exact conversation through the existing Studio API. For
a thread it calls `/internal/sandbox/preview/resolve` with
`{tenant_id, actor_id, thread_id, port}` and the runtime bearer; Studio answers
`{organization_id, conversation_id, sandbox_name, ready}` and asks the owner to
wake a suspended sandbox. Either way it then asks `/internal/sandbox/authorize`
for **execute**. For a control-page target, Studio checks execute on that
conversation, actual project and bound sandbox. A thread target also sends
`port`; Studio checks execute on the thread's project and on the thread instead
of the starter's conversation, checks the port against the ports the agent
declared for the current sandbox generation, and records the use.
Read permission alone is insufficient. The
tenant service credential never substitutes a System actor. Current dedicated
Studio identity sessions are accepted independently of the legacy
`federationMode` bridge hint; pinned TLS, the authenticated actor, CSRF token and
organization membership remain required.

An authenticated access-proxy `GetSandbox` verifies workspace, conversation label,
Ready state, immutable UUID, guest image and workload-template provenance. Every
`ForwardTcp` carries that same human context and sandbox UUID and targets only
`127.0.0.1:<selected port>` inside the sandbox. Existing access-proxy Casbin checks
remain authoritative. No direct gateway/operator connection is used.

The original 43-character Studio bearer is retained only in bounded process RAM.
A preview session lives 60 minutes after its last successful check. While the
preview is in use (a request since the last lease, or an open stream) a lease
revalidates the same user session and current execute permission every 20
seconds, with a five-second total deadline, and each success renews the session.
An open live-reload socket counts as use. One check runs at a time per preview.
An idle session is not checked, so Studio records use only while someone looks;
its next request checks first when the last check is 20 seconds old. Requests
inside one lease make no session or authorize call from this service, so its own
cost for a page of hundreds of files is the lease alone. Sandbox access still
authorizes each forwarded call with Studio: one authorize per guest request, plus
one per Access recheck interval while a stream such as a live-reload socket stays
open. Revocation, logout, authority outage, expiry or sandbox
replacement closes access within one lease plus the 5 second check interval
and one Studio round trip (about 35 seconds at worst), including stalled headers,
backpressured bodies, idle SSE and WebSockets. A process restart invalidates all
tickets and previews. There is no session credential backup or automatic replay.

HTTP is parsed over an authenticated `ForwardTcp` connection, with one request
per connection and no blind retries. Browser Cookie/Authorization, Referer,
platform identity and hop-by-hop headers are removed before the guest. Response
Set-Cookie, CORS authority and site-clearing headers are removed. Unsafe methods
require the preview's own exact Origin; same-site sibling previews cannot use
the victim's cookie. Cross-origin embedded Fetch Metadata requests are denied.
A WebSocket handshake (version 13 GET) needs the same cookie and the preview's
own exact Origin, because browsers apply no CORS to WebSockets. It takes its own
`ForwardTcp` connection, the guest's 101 answer keeps only the WebSocket
negotiation headers, and the connection closes when access ends. Dev servers
such as Vite and Next send live reload over it. CONNECT, other upgrades,
unsupported framing and ambiguous authority are rejected. Guest-cookie
applications are outside this surface.

Fixed bounds are 64 pending/active previews globally, eight per tenant, two per
actor, eight concurrent streams per preview (HTTP responses and WebSockets; a
request past them waits up to 30 seconds for one), 128 active operations
globally, 32 KiB/100 headers, 32 MiB request body and 64 MiB response body, and
for a WebSocket 32 MiB toward the guest and 64 MiB from it over its lifetime,
after which it closes and the dev server reconnects. Control calls and the
ticket handoff are limited to 120 per tenant per minute, shared by its members;
the open link's sign-in check and the page's wake polls spend a separate window of
the same size, so waiting members cannot block launches. A control call without a
well-formed session cookie spends no window; a well-formed one spends it before
Studio validates the session. The ticket handoff spends the tenant's window once
its ticket is pending. Guest
traffic has no request window, because a cap on request count blocks a normal
page load. Each guest request opens one `ForwardTcp`, which Access counts in the
tenant's runtime window (600 a minute). That window is the preview's own: the
lifecycle owner's probes and tunnels use the owner window, and the native agent
opens no `ForwardTcp`. Unknown hosts cannot allocate rate-limit
identities. The ingress may enforce a narrower body limit. Final guest bytes are
drained on successful gRPC EOF; errors and bounds cancel immediately.

## Checks and delivery

Install the existing Studio web lockfile dependencies, then run:

```sh
CARGO_TARGET_DIR=/absolute/shared/bounded/target packages/sandbox-preview/scripts/check.sh
cargo audit --file packages/sandbox-preview/Cargo.lock
```

The component builds its own control bundle from the existing shared UI source.
The check includes unit, authorization/HTTP flow, actual pinned-TLS HTTP/2 gRPC
(a thread preview sends its port at launch and in the lease, and 200 requests
add no authorize call from this service), and headless Chromium tests: the
control page's form, cookie and revocation on one site, and the open page's
sign-in redirect, "Starting the app", cross-site `.io` handoff with a Strict
cookie, and a WebSocket
echo that closes on revoke, and that the open page stops on a `sessions_full` 429 but
waits through one without that code. Set `PREVIEW_PROOF_DIR` to save the open page's
screenshots. Chromium uses a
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
gateway result, and checks that the image is digest-pinned in a repository the
owner template enrolls. It
pins the binding in the preview grant and rechecks it on requests and lease
renewal. Revocation or promotion ends an old preview; it never retargets the
existing grant. Generic sandbox bindings retain their conversation-label check.
