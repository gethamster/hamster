# Private Signals storage

Signals stores observations in a single ClickHouse pod. This installation has
one private ClusterIP Service and a 50 Gi persistent volume. It does not provide
high availability or a storage-recovery procedure. A private ClickStack operator canary is installed alongside it. Its scoped MCP
query and authentication checks passed on 2026-09-26; Adam and Horde worker
access remains gated as described below and in
[identity and transport](identity-and-transport.md).

Create the `hamster-observability` namespace and an existing Secret named
`clickhouse-auth` with a `password` key. Keep the password outside Git. Install
the pinned image from `distribution/images.lock.example.json`:

```bash
helm upgrade --install clickhouse signals/charts/clickhouse \
  --kube-context gke_horde-fleet_us-central1-a_horde-workers \
  --namespace hamster-observability --create-namespace \
  --wait --timeout 10m
```

Set `CLICKHOUSE_URL` to
`http://clickhouse.hamster-observability.svc.cluster.local:8123`,
`CLICKHOUSE_USER` to `signals`, and `CLICKHOUSE_PASSWORD` to the same Secret
value in the Signals environment Secret. The ClickHouse ingress policy accepts
traffic only from the Signals pod in `hamster-system`. Verify an observation
POST and a subsequent query through Signals before using telemetry to trigger
work. Signals' `/healthz` alone does not test ClickHouse.

On the `horde-fleet` cluster, the pinned ClickHouse StatefulSet reached 1/1
ready with a private Service and ready endpoint. A temporary Signals pod using
the pinned product image, the intended `hamster-system` namespace and pod
label, and the private ClickHouse Service returned HTTP 202 for an observation
POST and HTTP 200 with the same observation ID on GET. The canary pod and its
temporary Secret were removed after the test. A permanent Signals deployment
still needs the full system configuration and tenant credentials.

## ClickStack operator canary, 2026-09-26

The opt-in [ClickStack chart](../signals/charts/clickstack/README.md) deploys HyperDX
2.39.1 and MongoDB 8.0.32 beside the existing ClickHouse. Both images are pinned
by digest. Release `clickstack-canary` in `hamster-observability` has one ready
application and one ready MongoDB pod, private ClusterIP Services, no public
route, and no Adam or Horde client grant. MongoDB metadata uses a bounded
2Gi ephemeral volume and 0.25GiB WiredTiger cache; no recovery or HA work is
part of this installation.

This cluster intercepts DNS at `10.96.0.10` through node-local DNS. Allowing only
kube-dns pods timed out; the optional `dnsServiceIp` adds exactly that `/32` on
UDP/TCP 53. After the policy correction, restart the app to recover its MongoDB
session-store client if it failed during initial DNS resolution. A readiness
probe alone did not establish that this client had recovered.

The operator connection uses a new read-only ClickHouse identity, granted SELECT
only on a SQL SECURITY DEFINER view filtered to the synthetic canary tenant and
project. It has no underlying observation-table grant. The database caps query
time at 30 seconds, memory at 256MiB, and result rows at 10,000. ClickStack's
column introspection exceeded the initial 1,000-row cap; MCP search itself uses
`maxResults: 10`. Signals' writer credentials were never given to ClickStack.

Through a loopback Kubernetes port-forward, the
[canary CLI](../packages/system/src/clickstack/mod.rs) verified:

- A personal key authenticated MCP initialization and tool discovery; missing
  and invalid keys returned 401 even with an operator session cookie.
- Source discovery and a fixed-window search returned exactly the expected
  synthetic observation. A second tenant's synthetic observation returned no
  rows through the scoped view. An unknown source ID was denied.
- A temporary unlabeled pod in `hamster-system` could not open the API TCP
  connection; the same image with the explicit operator label could connect.
  Both temporary test pods were removed.
- Rotating the operator's personal key immediately denied the previous key and
  allowed the replacement. The CLI emitted verification metadata, not keys,
  cookies, passwords, or observation rows.

These checks establish this operator path and row filter. They do not prove
isolation against another team's valid source, enforced restrictions on mutation
tools, private TLS, Adam client compatibility, or every Horde executor's MCP
support. Complete those gates before granting worker access. The upstream
server exposes mutation tools; a model's tool allowlist does not revoke them.
Signals remains the authority for findings and policy-bound work requests; a
successful ClickStack investigation is not permission to release software.

The full system deployment and a permanent Signals deployment still await their
configuration. No public browser login or end-to-end feedback/preview/promotion
canary is claimed by this receipt.

## Signals finding credentials, 2026-09-26

[Signals PR8](https://github.com/gethamster/signals/pull/8) passed CI and merged
as `8c79706c7d882a033bda7a8a45984c18ce8d8324`. The native publisher released
Signals 0.1.3 to the existing immutable-tag GAR repository. The system lock pins
`signals@sha256:dd6895539db48a6f04f0885b4659d90d58982739cfa5eafd2d15ab2f0447dfae`;
the published image's source label matches the merged commit.

A disposable Docker container running that exact digest on a loopback port
passed its health check and finding API checks with three dedicated credentials:
two projects within one tenant and one project in another tenant. Each credential
could write its own project's finding. Cross-project and cross-tenant requests
returned 403, as did tenant-wide reads and action creation. An unknown credential
returned 401. Repeating the same finding and idempotency key returned the same
finding with 200; changing content returned 409. The existing operator credential
could still read findings. The temporary container and generated credentials
were removed.

These checks verify the published artifact's finding-write boundary. No worker
credential or permanent Signals deployment was installed, and no finding-to-Adam
work request was exercised. ClickStack worker access retains its separate gates.

## Go MCP client probe, 2026-09-27 UTC

The opt-in [operator SDK canary](../signals/probes/clickstack-sdk-canary/README.md)
reproduces the bounded read with an operator-supplied private key file; its
mocked tests are separate evidence from the live receipt below.

The official [Go MCP SDK v1.3.1](https://github.com/modelcontextprotocol/go-sdk/tree/v1.3.1)
connected to the existing private operator canary at `/api/mcp`. ClickStack
reported `2.39.1-beta` and negotiated protocol `2025-06-18`. Tool discovery
returned 30 tools, including the expected source and search tools. The probe
selected the configured canary source and completed one search with
`maxResults: 1`; its row matched the expected tenant and project.

The client made five POST requests and consumed four POST/SSE responses plus
one lifecycle acknowledgment. Standalone SSE and retries were disabled. Benign
request-ID and trace headers were attached; downstream propagation was not
independently verified. The probe used existing operator authentication through
a loopback Kubernetes port-forward. Its private temporary directory, credential
input, and port-forward were removed. It printed verification metadata only.
No mutation tool, grant, key rotation, or cloud-resource change was performed.

This verifies the SDK's operator-path compatibility. It does not verify an Adam
or Horde client, the proposed adapter, private HTTPS, or server-enforced tool
restrictions. The [worker boundary proposal](identity-and-transport.md#clickstack-worker-boundary-proposal)
describes the remaining enforcement work.

## Adam MCP client probe, 2026-09-27 UTC

Adam's `McpConnectionClient`, through its public `ConnectionClient` interface,
connected to the same private ClickStack operator canary. The tested Adam source
was `861299e589284ed5bc7ce620a8a3469833e42b47`. Its default Auto lifecycle worked;
no protocol-discovery override was needed or tested. Client-side tool filtering
returned exactly one search tool. One search with `maxResults: 1` returned an
observation whose ID, tenant, and project matched the expected canary metadata.

The probe supplied a static bearer header and configured no OAuth authorization. It used an
existing operator login and access key over a loopback Kubernetes port-forward.
Proxy environment variables were disabled for the subprocess. A 40-second
operation deadline and 110-second outer deadline bounded the run. The temporary
probe directory, credential input, and port-forward were removed. No provider
call, browser launch, mutation tool, grant, or key rotation occurred.

This verifies Adam's operator-path compatibility. Its tool filter does not
enforce permissions at the server. The native client still uses default redirect
behavior and configures no explicit response-size cap, so this trusted loopback test does not
establish worker transport safety. HTTPS, the proposed adapter, and each Horde
executor retain their separate acceptance gates.


## Native Signals 0.1.4 publication and scope canary

[Signals PR 9](https://github.com/gethamster/signals/pull/9) passed CI and merged
as `a6a852e57fb7ee9ded27e91ffa56432011a839d1`. The native service publisher
built that exact source on `horde-build`, using the existing private publisher
identity and serialized cache. Compilation/export took 29 seconds; total Job
time was 46.43 seconds. Signals 0.1.4 is published as
`signals@sha256:2ee32c00f62ab821ef7c8e10a190148d0d36875b12b8e2a33ac0ce309729a4af`.
Registry manifest/config checks verified source, version, platform, and immutable
digest. A separate receipt reuse performed metadata reads only. The build Job,
pods, and publisher lock were confirmed absent; the cache PVC was retained.

A temporary pod running that exact image in `hamster-system` used the private
ClickHouse Service. A dedicated `observations:create` credential wrote one
synthetic observation within its configured operator system tenant/project.
An identical retry returned the same observation; changed content conflicted.
A separate operator credential read back its ID. Cross-project/tenant writes,
producer reads, finding/action access, and invalid credentials were denied.
Another tenant's operator credential could not read the system tenant.

The pod and its temporary Secret were removed. This canary proves the published
writer grant and storage path; it does not install permanent producer credentials,
collect real runtime telemetry, grant ClickStack access, or prove inter-service
HTTPS. ClickHouse outage independence was tested locally, not by interrupting
the live database. Permanent Signals and collection remain readiness gates.
