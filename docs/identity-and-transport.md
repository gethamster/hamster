# Identity, transport, and the first ClickStack connection

The current runtime authorization design and its cutover status are recorded in
[Runtime authorization](authorization.md). Historical deployment receipts below
retain their original scope.

The current application source is Studio in `apps/studio`, with native agent
behavior in `apps/agent`. Studio owns member identity, shared objects and review
authority; upstream Adam owns headless execution and history. See the
[current integration baseline](agent-integrations.md#current-implementation-and-ownership-baseline).
The deployment observations below retain their actual installed identifiers and
versions. Importing application source into System does not update those
installations or broaden their qualification.

The agreed architecture uses Google sign-in for people entering Discover
(Adam), with explicit invitations and project grants. Discover, Deliver
(Horde), Release, and Signals use scoped service credentials for module APIs.
Versioned HTTP carries durable operations; MCP provides agent-facing adapters,
and Deliver retains its existing mTLS worker protocol. Discover 0.1.4 is deployed at `adam.horde.sh`; invited browser
sign-in, replies, remembered context after reload, sign-out, and sign-in again
passed. Whole-system readiness remains false. See [readiness](readiness.md)
for the remaining integration and isolation gates. Existing technical identifiers
retain the Adam and Horde names; the [module map](../README.md#source-ownership)
defines product responsibilities.

## Current interfaces

| Connection | Transport and authority today | Remaining work |
| --- | --- | --- |
| Person to Adam conversation and Runs | Conversation browser uses opaque sessions; public Runs routes require OIDC bearer tokens; both check explicit subject/tenant/project grants | Browser login and chat passed; prove cross-project and cross-conversation denial live |
| Adam conversation to Runs | Local HTTP and dedicated sidecar token; Runs rechecks subject grants; the conversation host/session runtime enforces Eve ownership | Prove the configured browser path's identity and tenant isolation live |
| Adam Runs to Horde | Private HTTP bridge; per-project bearer tokens; local Horde Unix socket | Align caller scopes and error/retry contracts |
| Horde controller to AX worker | mTLS federation; authenticated project-bound worker identity | Keep the working protocol and complete fleet acceptance |
| Adam Runs to Release | Private HTTP; Release API bearer token and signed checkpoint/acceptance proofs | Reduce broad credential scope and prove tenant separation |
| Signals to Adam | Private HTTP action intents; project-bound tokens and policy checks on both sides | Configure a permanent deployment and test replay and denial |
| Clients to Signals | HTTP; tenant operator tokens, or dedicated project-bound finding-write credentials in Signals 0.1.3 | Provision scoped credentials and private transport before giving workers access |
| Agents to ClickStack | Private operator MCP canary, Go SDK, and actual Adam client probes passed; no worker grants | Enforce source/tool grants and HTTPS, then verify the hardened Adam path and each Horde executor |

The cluster has ClickHouse plus a private ClickStack operator canary.
See the [operator receipt](observability.md#clickstack-operator-canary-2026-09-26).
Signals writes a custom `signals_observations_v1` table; connecting ClickStack
will also require an explicit source mapping. Signals findings, proposals, and
action events remain authoritative in Signals' SQLite store.

## Approved transport convention

Use private HTTP APIs for durable product operations, Streamable HTTP MCP for
agent tools, and the existing mTLS worker protocol for Horde execution. MCP is
an adapter to the owning product's operations, not a separate implementation
of Run or release state. A retry through either interface must resolve to the
same durable operation.

Each service keeps its own database, versioned API, health endpoint, and private
Service address. Keep the existing cursor-based event polling for the first
installation. Modules may share a datastore server, with separate logical
databases and credentials. Introduce no shared tables, cross-module database
queries, message broker, or service mesh.

Apply the following conventions at every service boundary:

- Derive the caller from verified credentials. Tenant/project fields select a
  resource; they never grant permission. Keep human and service identities distinct.
- Give a service credential one caller, one destination, and explicit tenant,
  project, and operation grants. Keep worker grants limited to the assigned work.
- Carry Thread, Brief, Run, checkpoint, artifact, and release identifiers from
  the owning service. A Thread links the cycle; it is not an authorization token.
- Preserve idempotency keys for retried writes and event IDs for replay. Return
  a conflict when the same operation ID is reused with different content.
- Propagate a request ID and W3C trace context. Keep credentials out of logs and
  model-visible tool arguments. Bound timeouts and query/output sizes.
- Use consistent unauthenticated, forbidden, conflict, and retryable-unavailable
  outcomes. Health checks do not certify tenant isolation or downstream readiness.

The current per-service token formats need a staged alignment. Do not replace
all tokens with one installation-wide secret or forward a person's Google token
to every service. Product checkpoint and acceptance signatures remain separate
from transport credentials. TLS authenticates the peer and protects transport;
project grants still decide which operations that peer may perform.

Signals 0.1.3 supports `SERVICE_GRANTS_JSON`, with one caller, tenant, project,
SHA-256 credential hash, and `findings:create` permission per grant. A service
credential may write findings only for its configured project; it cannot read
tenant-wide data, ingest observations, or create actions. The existing tenant
operator credentials remain separate. Configure the service grants in the Signals
environment Secret; the standalone chart uses the optional `serviceGrantsJson`
key. Keep the credential itself in the authorized caller's private configuration.
Finding retries preserve the existing idempotency key, with 200 for replay and
409 for changed content. See the [published-image checks](observability.md#signals-finding-credentials-2026-09-26).

Private cluster APIs may retain their existing HTTP transport for the initial
canaries with explicit service grants and network policy. Before exposing an
agent MCP endpoint across workers or outside the cluster, provide authenticated
HTTPS. Adam's MCP server guard accepts cleartext only on loopback; this
does not establish the external MCP client's policy. Verify the exact client
and upstream server behavior before installing the connection. Choose private
TLS or a colocated authenticated adapter for the selected endpoint before granting worker access.

## Storage direction

Choose each module's backend to reduce operating complexity. Andrew accepts
natural SQLite use and requires a reason for changing it. SQLite runs inside
the application and does not add a database server. Moving its state to
PostgreSQL can remove database-specific volumes, but adds connection settings,
credentials, and a network dependency; repositories and caches still need disk.
One server does not automatically mean fewer operating responsibilities.

The installation may share PostgreSQL servers, with separate databases and
logins for each consumer. Each module owns its migrations, transaction
boundaries, and event cursors. Other modules access state through the owning
HTTP API. Discover's conversation/workflow store and Runs store need separate
databases if moved to PostgreSQL because their table names overlap.

Use the following starting decisions until a concrete requirement changes them:

| Store | Initial direction and reason |
| --- | --- |
| Discover conversation/workflow | Evaluate the existing PostgreSQL backend on the already-required server; this needs configuration and validation rather than a new backend implementation. Keep the working SQLite deployment until the state transition is deliberate. |
| Discover Runs and browser sessions | Keep the current embedded SQLite initially. A PostgreSQL port needs a demonstrated reduction in storage operations or a requirement for concurrent service instances. |
| Deliver coordination | Keep SQLite for the current single-controller design. Its claims, scheduling, and reservations depend on transaction behavior; fleet workers alone do not require a shared controller database. Revisit when controller or storage requirements justify the work. |
| Release and Signals control state | Keep their small embedded stores initially. Share PostgreSQL only if it simplifies installation/storage management enough to justify the backend and concurrency changes. Signals observation volume is handled separately by ClickHouse. |
| Sandboxes | Preserve the upstream AX/Substrate storage choices and local SQLite where useful. Share their existing PostgreSQL/Redis infrastructure only through supported configuration and isolated credentials. |

These decisions supersede the earlier blanket PostgreSQL migration direction.
Before choosing a port, record the specific benefit, its implementation cost,
and the remaining server/volume/credential responsibilities. Multiple tenants
or fleet workers alone do not establish a need for multiple database writers.

Sandboxes uses AX and Agent Substrate for execution. Its PostgreSQL and Redis may
use the same installation-wide servers with dedicated credentials and logical
isolation, subject to the upstream clients' configuration requirements. Keep
SQLite for local execution state where a file-backed store is useful. A worker's
local cache or process journal must not become the authoritative shared
Deliver state. Existing filesystem workspaces and artifact caches remain
filesystem data after a metadata migration.

Signals continues to put observations in ClickHouse. Its findings, action
intents, and dispatch history remain in its owned control store. ClickStack retains its MongoDB
dependency with its own database and user. Redis consumers need dedicated
key prefixes and restricted users, with a command allowlist verified against
each client's behavior. Sharing a server does not grant cross-module access.

Foundations names the deployment group for these backing stores and source/
object-storage services. Storage alone is too narrow for WALGIT's Git API;
Knowledge would imply a product that curates information, which these runtime
dependencies do not provide. Foundations adds no process and owns no module's
data or authorization. Sandboxes replaces the earlier AX/Substrate Run label;
Run remains outside the list of in-cluster runtime groups. No existing Runs
API, metadata store, repository, or network endpoint is relocated by this name.

Discover's Runs/browser-session stores, Deliver, Release, and Signals still
use SQLite. Discover's workflow engine already has a PostgreSQL backend;
the deployed conversation remains on SQLite until its image/configuration
path is validated. The current installer still requires retained SQLite paths.
Do not substitute a database URL into a file-path setting or remove the current
volumes before the matching backend is implemented and verified.

If a PostgreSQL port is chosen, deliver it in service-owned changes. Verify independent
credentials and migrations, transaction conflicts, concurrent idempotency-key
replay, durable event cursors, and restart behavior against a real PostgreSQL
instance. Deliver additionally needs claim/reservation and branch ownership
tests; Discover needs session expiry and one-time OAuth callback tests;
Release needs accepted-head holds and lost-response reconciliation. Signals
must retain scoped grants and dispatch idempotency. Deployment consumes the
resulting published image digests and never builds them.

Use a single-instance installation initially. HA, backup/recovery systems,
cross-cloud replication, and an installation-wide transaction coordinator are
outside the current scope. Each module must still run independently when given
its own datastore connection. Sharing PostgreSQL infrastructure does not make
Deliver a multi-controller scheduler; that requires separate scheduling and
lease semantics.

## Module independence and agent access

The agreed module contract is versioned HTTP with JSON request and response
bodies. Deployed module connections use authenticated HTTPS; loopback adapters
inside one workload may use HTTP. MCP exposes the same owning API operations
to agents. Discover hosts most agent-facing connections and the conversation,
but Deliver, Release, and Signals remain independently configurable and
operable through their own APIs. A service does not require a Discover process
to answer health checks, expose its state, or perform its authorized operations.

Each module owns its database and authorization. Discover passes a scoped
service identity plus verified actor context when appropriate; it does not
forward a browser session or Google bearer as another module's credential.
Destinations independently check grants. Agent adapters do not duplicate durable
Run, finding, or release logic, and do not broaden the caller's permissions.

The shared contract must define structured errors with stable codes and
retryability, request IDs and trace context, bounded calls, and operation status
for long work. Existing durable operation identifiers remain valid during
migration. A lost response is reconciled using the same operation identity;
changed content conflicts rather than creating another Run or release.
Cursor-based events remain the first replay mechanism.

Current clients do not yet implement this full convention. The Deliver bridge
has project-level credentials and plain-text errors; its caller and bridge use
different timeout limits. The Release caller uses a broad token and long
synchronous calls. Align these boundaries with contract tests before claiming
consistent transport. HTTPS between deployed modules remains a migration gate;
the existing private HTTP canaries are evidence only for their current paths.

## Observability of the system itself

Signals owns both application telemetry and a separate operator-owned system
scope. For the first installation, represent that logical namespace using a
dedicated tenant and project grant, rather than adding a second authorization
model. Its identity must come from provisioning; an application-supplied
`namespace` label does not grant access. The existing Kubernetes namespace
`hamster-observability` hosts storage and ClickStack; it is a deployment boundary,
not the tenant authorization boundary.

System telemetry covers Discover, Deliver, Release, Signals, AX, workers,
and supporting infrastructure. Correlate service versions and deployment
identity with request/trace IDs and, where applicable, Thread, Brief, Run,
checkpoint, artifact, and release IDs. Track request failures and latency,
queues, reservation/account pressure, sandbox failures, disk capacity,
builds, previews, and release health. Credentials and raw conversations do not
belong in these observations.

Provision separate write credentials for each producer and explicit operator
read grants. Tenant users and ordinary agents receive no implicit access to
system telemetry. Operator agents in Discover can investigate through a scoped
Signals or ClickStack MCP adapter; server-side source and operation restrictions
remain required. A system finding can start maintenance work only through an
explicit policy and an authorized repository. It cannot itself authorize
release or acquire deployment privileges.

Services retain local structured logs and health endpoints when Signals is
unavailable. Telemetry delivery must be bounded and must not prevent work from
completing. Monitor Signals itself through infrastructure checks as well as its
own observations. The permanent Signals deployment, system producer credentials,
collection adapters, operator MCP grants, and failure behavior still need
implementation and live acceptance; the existing synthetic telemetry canaries
do not prove this system scope is operational.

## Google browser login

Use Google sign-in with explicit invitations by stable Google subject (`sub`) and
per-tenant/project roles. There is no Google Workspace domain restriction and no
email-suffix authorization. A valid Google identity without an invitation gets
no application access. Google describes the stable identity in its
[OIDC guide](https://developers.google.com/identity/openid-connect/openid-connect).

Adam Runs owns the authorization-code exchange, PKCE verifier, one-use state,
nonce validation, and opaque server-side sessions. The conversation host exposes
`GET /auth/login`, `GET /auth/callback`, `GET /auth/session`, and
`POST /auth/logout`; it calls the Runs browser adapter through authenticated
loopback HTTP. `/internal/browser/*` stays private. Google tokens never become
conversation credentials or model-visible tool arguments.

Sessions use Secure, HttpOnly, SameSite=Lax host cookies. Cookie-authenticated
writes require the exact application origin and a session-bound CSRF token.
Expiry, logout, and invitation removal revoke access. Existing bearer clients
keep their separate authentication path. This change protects the conversation
API; public Runs product routes still require bearer authentication. The embedded
browser chat obtains its session-bound CSRF token before unsafe requests, and
the Eve ownership guard checks supplied session IDs. The public multi-user
canary must verify those controls together; a project grant alone does not
authorize another person's conversation.

Enable `public_adam.browser_login_enabled` only with images that implement the
browser flow. Its default is `false` so the existing bearer canary configuration
remains usable; browser environment keys are rejected when the flag is disabled.
The flag does not attest readiness or change image pins. When enabled:

- Set `public_adam.oidc_issuer` to `https://accounts.google.com` and its audience
  to the Google OAuth web client ID.
- Both Adam Secrets need `ADAM_BROWSER_PUBLIC_ORIGIN` exactly equal to
  `https://<public_adam.host>`, with no trailing slash, and matching OIDC/grants
  settings. Use `https://www.googleapis.com/oauth2/v3/certs` for the JWKS URL.
- Only the Runs Secret holds `ADAM_BROWSER_GOOGLE_CLIENT_ID` and
  `ADAM_BROWSER_GOOGLE_CLIENT_SECRET`. The conversation Secret must contain
  neither OAuth client setting. Add the applicable keys to each component's
  `required_secret_keys` list; preflight checks values without printing them.
- Register `https://<public_adam.host>/auth/callback` as the Google web client's
  redirect URI. Supply the client ID and a secret reference, never the secret
  value in a document or conversation.

Use `adam.horde.sh` for this installation's `public_adam.host` and
`https://adam.horde.sh` for both Secrets' `ADAM_BROWSER_PUBLIC_ORIGIN`. Register
`https://adam.horde.sh/auth/callback` as the Google OAuth redirect URI. The OAuth
client ID and secret are available from the pinned Secret Manager version below.
TLS and the application environment are configured; anonymous denial and
invited browser access passed. Complete valid-but-uninvited denial,
cross-project and cross-conversation denial, CSRF rejection, expiry, and logout.
Preview authorization remains a separate gate: a Run preview must honor project
grants while isolating preview software's cookies and redirects. Existing
bearer/JWKS tests do not constitute a browser login canary.

## Prepare DNS and HTTPS before application installation

The initial hostname resolves to `34.120.5.209`. This is the reserved global
Premium IPv4 address `adam-public` in `horde-fleet`. Configure
`public_adam.static_ip_name` as `adam-public` so GKE uses that address. Choose
exactly one TLS mode: an existing `tls_secret`, or a
`managed_certificate_name`. The latter creates a Google `ManagedCertificate`
for the configured host; it needs no certificate Secret. Both modes include
the `kubernetes.io/ingress.class: gce` annotation required by GKE.

The network-only bootstrap lets Google provision HTTPS while OAuth and product
configuration are prepared. Save this non-secret configuration locally:

```json
{
  "cluster": {
    "gcp_project": "horde-fleet",
    "name": "horde-workers",
    "zone": "us-central1-a",
    "namespace": "hamster-system",
    "kube_context": "gke_horde-fleet_us-central1-a_horde-workers"
  },
  "public_adam": {
    "host": "adam.horde.sh",
    "static_ip_name": "adam-public",
    "managed_certificate_name": "adam-public",
    "tls_secret": ""
  }
}
```

Run `system cluster edge render --stack /path/to/adam-edge.json` for
local rendering, then use the explicit `prepare` action to create the edge.
Preparation verifies the named global address and DNS before inspecting the
four resources. It creates only a `ManagedCertificate`, Ingress,
`BackendConfig`, and Service
in `hamster-system`. The Service selects no application workload. Existing
unowned, changed, or live resources are refused; retries leave identical
bootstrap resources intact. A partial create can be retried after inspecting
its result. It creates no application, credential, or readiness flag.

These resources carry ownership metadata for the later `hamster-system` Helm
installation. The scoped [Adam deployment](adam.md) may attach the private pair
after its identity and authentication checks; the full installer also requires
its OAuth, invitation, Secret, and product checks. Certificate status must
be `Active` and a real HTTPS request must validate the host and chain before
calling HTTPS ready. A missing application backend during preparation is
expected; TLS readiness does not prove Google login or tenant isolation.

The Google OAuth client credentials are stored in
`projects/697923010092/secrets/adam-google-oauth-client/versions/1`, with payload
keys `client_id` and `client_secret`. The upload used the corrected downloaded
web-client configuration and verified readback without printing credentials.
Only the Runs environment may receive the client-secret value. The live login
canary remains required; secret storage alone does not prove the callback.

### Live edge receipt, 2026-09-27 UTC

System PR25 merged as `a658d6ec4bfdcc00f959257964bf2b77afd78899`. Its network-only
preparation created the three resources at `04:17:27 UTC` in
`gke_horde-fleet_us-central1-a_horde-workers`, namespace `hamster-system`.
A repeat preparation created zero resources and left their specifications intact.
The ingress received reserved IP `34.120.5.209`.

At `04:29:31 UTC`, `ManagedCertificate/adam-public` and Google certificate
`mcrt-d44179b7-cc6c-4a8d-a270-793ea6031f2b` both reported active for
`adam.horde.sh`. Python's default trust store verified the hostname and chain
over TLS 1.2. A separate normal `curl` request also validated HTTPS. Requests
returned 502 because the closed Service had zero application endpoints.
The certificate's observed expiry is `2026-12-26 04:17:31 UTC`. The controller's
initial missing-Service warning was transient and did not repeat after creation.

DNS, the reserved ingress address, managed certificate, and OAuth credential
storage are now verified. No application was installed by this preparation.
Configure the product environment and invitations, then run the live Google
login and tenant-isolation canaries before changing application readiness.

## Adam container publication, 2026-09-27 UTC

[Adam PR191](https://github.com/gethamster/adam/pull/191) merged after all nine
CI jobs passed. The merged commit `639c781d9a82bfe26f87add12a170f044a9e6fd7`
exactly matches the tested source tree. Cloud Build
`6f571780-32e4-40e8-a536-4ff005f9bbe6` in `horde-fleet/us-central1` published
the following images from a private archive of that commit:

| Image | Immutable digest |
| --- | --- |
| `adam-branch-agent` | `sha256:0b765503bcceef9d4dc34b1abb065d67013d8e462ec556e2533867759fc9dd90` |
| `adam-runs` | `sha256:24f2e99171f13b90d9c96efc0283c0ce0264f5be459b30320978ddf4903a0bf4` |

Both published images were pulled by digest and their source/revision labels
verified. Together they passed a localhost smoke: Runs health returned 204 and
anonymous API access returned 401; Adam served the sign-in browser shell
at `/` and `/s` with `no-store`, served real JS/WASM with correct MIME types and
WASM magic, and returned 404 for an unknown asset. Anonymous `/auth/session` and
Eve info requests returned 401. The smoke used configured test OIDC values and
empty grants. It made no Google login or model call and removed its temporary
containers and credentials.

These checks verify the published browser bundle and configured anonymous
denials. They do not establish a live Google login, invited user access,
cross-tenant conversation isolation, or public deployment readiness. The public
application environment and invitations remain required for that canary.

The established [CLI 0.1.1 release](https://github.com/gethamster/adam/releases/tag/v0.1.1)
also completed from the same commit. Release workflow `36290686402` passed all
jobs. The four platform archives, four individual checksums, and `SHA256SUMS`
were downloaded; every archive matched both checksum forms and contained the
binary and README. The native Darwin binary returned version `0.1.1`. The remote
`v0.1.1` tag points to the merged commit above. Other platform binaries were
verified as packaged artifacts, not executed in this canary.

## Minimal ClickStack MCP integration

Self-hosted ClickStack exposes Streamable HTTP at `/api/mcp` with a personal API
access key as a bearer token. This is distinct from the telemetry ingestion key.
The backend also has an MCP path, but the frontend path is the documented
connection entry point. See the official [MCP setup](https://clickhouse.com/docs/clickstack/mcp).

Keep the app private and connect it to the existing ClickHouse instance. Pin
its application and any required dependency images. Do not install a second
ClickHouse by default. Upstream supports external ClickHouse configuration;
review its [deployment options](https://clickhouse.com/docs/clickstack/deployment/helm)
before selecting the smallest app-only deployment.

Start with operator investigation, then permit Adam and assigned Horde agents
to list relevant sources, query logs/traces/metrics, and inspect alerts. Discover
the pinned server's actual tool names and configure an exact allowlist. Do not
expose dashboard deletion, alert changes, or broad raw SQL by default.

A tool allowlist is not a tenant data boundary. Bind the upstream identity and
data-source credentials to the authorized tenant/project. Team selection alone
must not be treated as row isolation for shared tables. Prove denial against a
second tenant before delegating this connection to workers. Workers receive
neither operator keys nor ingestion credentials; revoke temporary access when
their work ends.

Use ClickStack MCP for investigation. To record an actionable result, call the
Signals finding API with the relevant Thread/Run identity and a source link.
Signals then proposes work to Adam under policy. The first connection needs no
new MCP wrapper around Signals and no telemetry-to-release shortcut.

Acceptance for this connection requires authenticated tool discovery, an allowed
query of a known observation, bounded results, denial for an unrelated tenant,
and no credential exposure in the agent output. Horde CLI harnesses and native
workers must be checked separately; an Adam MCP success does not prove every
Horde executor has an external MCP client.

The [actual Adam client probe](observability.md#adam-mcp-client-probe-2026-09-27-utc)
passed over trusted operator loopback with the default protocol lifecycle. It
does not replace the worker checks above: the client-side tool filter is not a
server permission boundary, and redirect and response-size controls still need
verification on the eventual worker path.

## ClickStack worker boundary proposal

The [Go SDK probe](observability.md#go-mcp-client-probe-2026-09-27-utc) shows that
a small Signals-owned MCP adapter can reuse the existing ClickStack protocol.
This adapter is proposed, not implemented. The system repository would install
its pinned image, private endpoint, grants, and TLS Secret references. It would
add no product database or telemetry store.

The pinned upstream [tool registration](https://github.com/hyperdxio/hyperdx/blob/6db385cdeeddd91c947940b855fd0d4810737fe9/packages/api/src/mcp/mcpServer.ts)
includes mutation tools for authenticated personal-key users. Builder query
tools also accept SQL filters and expressions, so excluding `clickstack_sql`
alone cannot enforce read-only inputs. Dashboard prompts expose team-wide
source metadata. A transparent proxy or client allowlist would preserve those
surfaces.

Start with three locally registered tools: source listing synthesized from the
caller grant, a curated description of a granted source, and a bounded search.
The adapter would derive tenant/project from its credential grant and generate
fixed columns and literal filters. Callers would receive no upstream key and
could supply no SQL, connection override, or arbitrary column expression.
Reject unknown tools, prompts, resources, and JSON-RPC batches before invoking
upstream. Validate result identities and project only approved fields before
returning data. Authenticate every request over private HTTPS and bound request
size, output, concurrency, time windows, and deadlines.

ClickStack resolves mutable source and connection configuration when it executes
a query. A preceding description check cannot atomically bind that execution.
For the first worker connection, use a project-specific application/configuration
domain whose ClickHouse credentials can read only that project's filtered views.
Treat source and connection settings as trusted operator configuration; revoke
worker grants before changing them. Description checks detect drift but do not
provide the data boundary. Sharing a mutable app across projects needs a stronger
binding mechanism; another project-specific app is the unmodified-upstream
fallback. Both may use the existing ClickHouse installation.

Before granting workers access, prove direct-upstream denial, invalid/expired
credential denial, cross-project source denial, zero upstream calls for forbidden
operations, bounded malformed/SSE results, and TLS peer verification. Test source
changes during a query and document the configuration trust boundary. Then test
the exact Adam client and one Horde executor independently. Existing operator
and finding-write checks do not satisfy these gates.

## Implementation order

1. Use the approved Google invitation and transport conventions above. The
   hostname and OAuth credential reference are available; configure the
   application environment and invitations before the live login canary.
2. Configure the shipped browser sign-in and session handling; run the invite and
   project-isolation canaries with the public host still gated until they pass.
3. Install private ClickStack against existing ClickHouse, configure one scoped
   investigation connection, and prove its MCP/auth/data-source canary.
4. Wire Adam to that connection, then one Horde executor. Verify their own
   transport guards and grant enforcement before expanding to the fleet.
5. Align service credentials and API outcomes incrementally. Complete a Signals
   finding-to-Thread-to-Run loop with stable IDs, replay, and policy denial tests.

These steps do not replace the outstanding subscription, worker-loss, preview,
and promotion evidence recorded for the selected release.
