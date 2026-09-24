# Private Signals storage

Signals stores observations in a single ClickHouse pod. This installation has
one private ClusterIP Service and a 50 Gi persistent volume. It does not provide
high availability or a storage-recovery procedure. The full ClickStack UI is
outside this initial installation.

Create the `hamster-observability` namespace and an existing Secret named
`clickhouse-auth` with a `password` key. Keep the password outside Git. Install
the pinned image from `images.lock.example.json`:

```bash
helm upgrade --install clickhouse charts/clickhouse \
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
ready, its Service had a ready endpoint, and a local Signals process using a
port-forwarded ClickHouse connection returned HTTP 202 for an observation POST
and HTTP 200 with the same observation ID on GET. That canary confirms the
application write/read path. A deployed Signals pod and its network path still
need a cluster canary when the full system configuration is supplied.
