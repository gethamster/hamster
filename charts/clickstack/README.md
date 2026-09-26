# Private ClickStack operator canary

This opt-in chart installs one HyperDX application and one standalone MongoDB
beside the existing ClickHouse. It installs no collector, ClickHouse, Redis,
operators, ingress, or load balancer. It does not grant Adam or Horde access.
Default values render no resources. Enabling the chart requires two digest-pinned
images and three existing Secret references. The chart creates no Secrets and
accepts no inline credentials or connection JSON.

This is an investigation canary. MongoDB uses a bounded 2Gi `emptyDir`; replacing
its pod loses ClickStack users, personal keys, connections, sources, alerts, and
dashboards. ClickHouse observations and Signals' authoritative records are
separate. Mongo uses an explicit 0.25GiB WiredTiger cache within its 1GiB
container memory limit; total Mongo memory use is larger than that cache and
must be measured in the live canary. There is no persistence, recovery, or
availability guarantee.

## Upstream evidence and pins

The application is `2.39.1`, discovered through upstream chart `3.4.0`. The chart
archive's verified SHA256 is
`c41bc72f50d1da480dce388a43758a41cfb5728298ff053e732973d3792d0597`.
This repository's chart is a small standalone composition, not that upstream
chart or its operator dependencies. The example app pin resolves
`docker.hyperdx.io/hyperdx/hyperdx:2.39.1`; the Mongo pin resolves
`mongo:8.0.32-noble`, the current 8.0 patch listed in the Docker Official Images
metadata and MongoDB release notes when this candidate was selected. MongoDB
8.0.32 passed this operator bootstrap, session, and MCP query path on
2026-09-26; broader application compatibility remains untested. See the
[operator receipt](../../docs/observability.md). Resolve tags with `crane digest`,
record the output, and render the manifest before replacing either pin.

Relevant primary sources:

- [Upstream chart metadata](https://clickhouse.github.io/ClickStack-helm-charts/index.yaml)
- [Pinned upstream deployment template](https://github.com/ClickHouse/ClickStack-helm-charts/blob/clickstack-3.4.0/charts/clickstack/templates/hyperdx/deployment.yaml)
- [API 2.39.1 Compose configuration](https://github.com/hyperdxio/hyperdx/blob/6db385cdeeddd91c947940b855fd0d4810737fe9/docker-compose.yml)
- [Docker Official Images Mongo metadata](https://github.com/docker-library/official-images/blob/master/library/mongo)
- [MongoDB 8.0 release notes](https://www.mongodb.com/docs/manual/release-notes/8.0/)
- [ClickStack MCP documentation](https://clickhouse.com/docs/clickstack/mcp)

## Secret and connection contract

Provision these Secrets in the release namespace through the normal secret
management path. Do not put credentials in Helm values, Git, command output, or
agent prompts.

| Values reference | Required Secret keys and purpose |
| --- | --- |
| `envSecret` | `MONGO_URI`, a MongoDB URI pointing to `<release>-mongo:27017`, authenticated for database `hyperdx`; `EXPRESS_SESSION_SECRET`, a random session signing secret of at least 32 bytes. Both keys are explicit required references. Secret values are never rendered into the release. |
| `configSecret` | `connections.json` and `sources.json`: JSON arrays supplied as `DEFAULT_CONNECTIONS` and `DEFAULT_SOURCES`. |
| `mongoSecret` | `MONGO_INITDB_ROOT_USERNAME`, `MONGO_INITDB_ROOT_PASSWORD`: Mongo image bootstrap credentials. For this isolated ephemeral canary the app URI may use that user with `authSource=admin`; do not reuse infrastructure credentials. |

The app's explicit environment fixes app/API ports to 3000/8000 and its backend
URL to loopback. `frontendUrl` defaults to `http://localhost:3000` for an operator
port-forward; use that same loopback hostname and port to retain bootstrap
cookies. Both `FRONTEND_URL` and `HYPERDX_APP_URL` use this value. The schema
permits only loopback HTTP origins in this canary. Session-secret length must be
checked when provisioning; Helm cannot inspect an existing Secret. There is no
`envFrom`, so unrelated Secret keys cannot override the application settings.
`USAGE_STATS_ENABLED=false` and `OTEL_SDK_DISABLED=true` disable usage reporting
and SDK export. Application egress has no internet grant.

The connection array needs a named scoped ClickHouse connection with host
`http://clickhouse.hamster-observability.svc.cluster.local:8123`, username, and
password. Use a distinct ClickHouse read-only user for this investigation.
Grant only the authorized project data, enforced with a row policy or a view
without permission to read its underlying table. Do not reuse Signals' writer
or ClickHouse administrative credentials.

A source array can map the existing table directly, without an OTel collector:

```json
[
  {
    "name": "Signals observations",
    "connection": "Scoped Signals",
    "kind": "log",
    "from": {"databaseName": "default", "tableName": "signals_observations_v1"},
    "timestampValueExpression": "observed_at",
    "displayedTimestampValueExpression": "observed_at",
    "bodyExpression": "message",
    "implicitColumnExpression": "message",
    "severityTextExpression": "severity",
    "serviceNameExpression": "project_id",
    "defaultTableSelectExpression": "observed_at,id,project_id,kind,severity,message,thread_id,run_id,source_ref"
  }
]
```

`connection` must match the connection array's name. Team bootstrap applies these
arrays; the live canary must verify that they actually became usable sources.
The mapping above is a candidate until that test passes.

## Private access

Both Services are ClusterIP only. The app Service exposes frontend port 3000
and backend port 8000. MCP is frontend `/api/mcp` or backend `/mcp`, using
Streamable HTTP POST with a personal API access key as Bearer authentication.
An ingestion key is a different credential. The pinned server is stateless;
GET and DELETE may return 405.

App ingress permits only pods labeled
`hamster.system/clickstack-operator: "true"` in `operatorNamespace`. Grant this
label only to trusted operator clients. App egress permits its own Mongo pod on
27017, the explicitly labeled ClickHouse pods on 8123, and kube-system kube-dns
pods on 53. Mongo ingress permits only this release's app; Mongo has no egress.
The cluster must enforce Kubernetes NetworkPolicy. Check the cluster's actual
DNS implementation before a live test; this selector does not permit every DNS
implementation. Set `dnsServiceIp` to the exact address from the app pod’s
`/etc/resolv.conf` when node-local DNS intercepts that Service address. This adds
only a `/32` allowance on UDP/TCP 53; no subnet or general egress is granted.

The existing ClickHouse chart denies this client until a separate narrow ingress
rule permits the ClickStack pod. This chart deliberately does not modify another
service's NetworkPolicy. There is no broad same-namespace allowance.

For a local operator test, forward frontend port 3000 to a loopback-only port and
connect to `<frontendUrl>/api/mcp` using the matching local port. Use private authenticated HTTPS
or a colocated authenticated adapter before worker access. A private cleartext
Service by itself does not satisfy that worker transport requirement. Do not
open the UI through a Google Cloud browser or start CLI authentication flows.

## Authentication and canary acceptance

First registration uses backend `POST /register/password` with email, password,
and confirmation, establishing an application session. `GET /me` with that
session exposes the user's personal access key. Handle those responses as
secrets; store the key in a dedicated Secret without printing it. Verify the
pinned application's registration behavior before automating it.

The pinned API scopes source and connection lookup to the user's current team.
Team membership does not isolate rows in a shared ClickHouse table. This version
also does not establish a project grant from `x-hdx-team`. Enforce the boundary
in ClickHouse credentials and test it with two tenants.

Start with this exact investigation tool set after discovering the deployed
server's actual tool names:
`clickstack_list_sources`, `clickstack_describe_source`, `clickstack_search`,
`clickstack_table`, `clickstack_timeseries`, `clickstack_get_alert`.
The upstream server registers mutation tools too. A client allowlist controls
model tool selection; it does not revoke server capabilities. This operator
canary therefore grants no worker access. An enforced tool restriction needs an
adapter or upstream server change before delegated access.

Before reporting the canary as working, prove missing/invalid-key denial,
authenticated initialize and tool discovery, one known observation with a fixed
time range and `maxResults: 10`, denial of a second tenant's source and rows,
key revocation, unrelated-pod network denial, bounded responses, and no secrets
in agent output. Record findings through Signals, which remains authoritative.
A green rollout or these local chart tests prove none of those live properties.

## Local validation and installation

```sh
helm lint charts/clickstack
helm template clickstack charts/clickstack --namespace hamster-observability \
  -f charts/clickstack/values.example.yaml
uv run --with pyyaml python -m unittest discover -s tests -p test_clickstack.py -v
```

For installation, use the example with pre-provisioned scoped Secret names,
review the rendered manifests, and pass the exact authorized kube context to
`helm upgrade --install`. This chart supplies no automatic installation or public
readiness claim.

## Operator CLI

Use `scripts/clickstack_mcp_canary.py` through an existing loopback API
port-forward. Supply a mode-0600 JSON file with `email`, `password`,
`observation_id`, `other_tenant_marker` (another tenant's observation ID),
`source_name`, `start_time`, and `end_time`. Use timezone-aware fixed timestamps.
Never include credentials in command arguments. The file must be regular and
must not be a symlink. Its content and response sizes are bounded.

```sh
python3 scripts/clickstack_mcp_canary.py \
  --api-origin http://127.0.0.1:18000 --config /private/operator.json --bootstrap
```

`--bootstrap` permits initial registration and key rotation. Without it, an
existing operator can log in and run read checks; an empty installation is
rejected. The CLI checks an unknown source ID and another tenant's row through
the selected scoped source. It does not create a second team or prove denial
against a valid second-team source. It sends no mutation tools and prints only
verification metadata. Its local tool restriction does not restrict the upstream
operator credential's capabilities.
