# Identity, transport, and the first ClickStack connection

This document records the current interfaces and a proposed next implementation.
The login provider, invitation boundary, and common transport choice are pending
Andrew's input. No public login or new service credential is configured by this
change. Use [readiness](readiness.md) for deployment gates.

## Current interfaces

| Connection | Transport and authority today | Remaining work |
| --- | --- | --- |
| Person to Adam conversation and Runs | HTTP; OIDC bearer verification plus explicit subject/tenant/project grants | Browser sign-in, session handling, and a live invite canary |
| Adam conversation to Runs | Local HTTP; dedicated sidecar token; Runs rechecks subject grants | Preserve verified caller identity through the browser session path |
| Adam Runs to Horde | Private HTTP bridge; per-project bearer tokens; local Horde Unix socket | Align caller scopes and error/retry contracts |
| Horde controller to AX worker | mTLS federation; authenticated project-bound worker identity | Keep the working protocol and complete fleet acceptance |
| Adam Runs to Releases | Private HTTP; Releases API bearer token and signed checkpoint/acceptance proofs | Reduce broad credential scope and prove tenant separation |
| Signals to Adam | Private HTTP action intents; project-bound tokens and policy checks on both sides | Configure a permanent deployment and test replay and denial |
| Clients to Signals | HTTP; tenant bearer token and tenant header | Add project-scoped credentials before giving workers access |
| Agents to ClickStack | No deployment or connection yet | Install the app, configure data access, and test MCP |

The cluster currently has ClickHouse, not the full ClickStack application.
Signals writes a custom `signals_observations_v1` table; connecting ClickStack
will also require an explicit source mapping. Signals findings, proposals, and
action events remain authoritative in Signals' SQLite store.

## Proposed transport convention

Use private HTTP APIs for durable product operations, Streamable HTTP MCP for
agent tools, and the existing mTLS worker protocol for Horde execution. MCP is
an adapter to the owning product's operations, not a separate implementation
of Run or release state. A retry through either interface must resolve to the
same durable operation.

Each service keeps its own database, versioned API, health endpoint, and private
Service address. Keep the existing cursor-based event polling for the first
installation. Introduce no shared database, message broker, or service mesh.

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

Private cluster APIs may retain their existing HTTP transport for the initial
canaries with explicit service grants and network policy. Before exposing an
agent MCP endpoint across workers or outside the cluster, provide authenticated
HTTPS. Adam's MCP server guard accepts cleartext only on loopback; this
does not establish the external MCP client's policy. Verify the exact client
and upstream server behavior before installing the connection. Choose private
TLS or a colocated authenticated adapter after the transport choice is agreed.

## Human login choices

The first choice is Google sign-in with explicit invited accounts, Google
Workspace with an organization restriction plus explicit invites, or a broader
multi-provider login. Google is a plausible first provider, not a configured
requirement.

Adam should own the browser login callback and application session. Keep OIDC
verification and authorization separate: a valid identity without a project
grant gets no access. Use a verified issuer/subject pair as the stable identity;
email is a display or invitation attribute, not the durable actor ID.

For Google Workspace, validate Google's hosted-domain claim when restricting
an organization; an email suffix or an authorization-request domain hint does
not enforce that boundary. Google documents the stable subject and domain
claims in its [OIDC guide](https://developers.google.com/identity/openid-connect/openid-connect).

The browser flow needs request-state and nonce checks, server-side token
verification, secure session cookies, expiry/logout, and CSRF protection for
cookie-authenticated writes. Keep provider tokens out of browser storage and
agent prompts. The preview gateway must authorize the same tenant/project
identity while isolating preview software's cookies and redirects.

Decide the first provider, allowed identities/organization, public Adam hostname,
and invitation administration with Andrew before implementing that flow. Then
prove anonymous denial, invited access, valid-but-uninvited denial, cross-project
denial, session expiry, and preview authorization. Existing bearer/JWKS tests
are useful but do not constitute a browser login canary.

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

## Implementation order

1. Agree on login and transport choices with Andrew and record them here.
2. Implement browser sign-in and session handling in Adam; run the invite and
   project-isolation canaries with the public host still gated until they pass.
3. Install private ClickStack against existing ClickHouse, configure one scoped
   investigation connection, and prove its MCP/auth/data-source canary.
4. Wire Adam to that connection, then one Horde executor. Verify their own
   transport guards and grant enforcement before expanding to the fleet.
5. Align service credentials and API outcomes incrementally. Complete a Signals
   finding-to-Thread-to-Run loop with stable IDs, replay, and policy denial tests.

These steps do not replace the outstanding subscription, worker-loss, preview,
and promotion gates in the [handoff](handoff.md).
