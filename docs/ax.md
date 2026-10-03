# AX prerequisites

The first GCP integration uses the existing private
`gke_horde-fleet_us-central1-a_horde-workers` GKE Standard cluster. `system`
does not install or replace its AX and Agent Substrate control planes. The
operator must use Horde's
[GKE AX runbook](https://github.com/gethamster/horde/blob/main/docs/ax.md)
and the pinned source revisions in `images.lock.json`.
On this existing cluster, the node service account needs repository-scoped
Artifact Registry reader access to `hamster-system` so it can pull the pinned
control-plane and AX runner images. The OpenTofu module grants this access for
new clusters; the existing `horde-workers` node identity was granted it directly.
Substrate's image fetcher runs as the `atelet` Kubernetes ServiceAccount and
uses Workload Identity rather than the node's registry credentials. It also
needs repository-scoped Artifact Registry reader access. The OpenTofu module
grants this to `ate_namespace` / `atelet_service_account` (defaults
`ate-system` / `atelet`). The existing fleet received the same scoped grant
after a live runner pull failed without it.

The AX deployment needs a private ClusterIP AX API/router, a non-Spot worker
pool, and the Docker-enabled gVisor runner bundle. Existing persistent Redis,
PostgreSQL, and snapshots can remain; recovery is outside the current gates. Substrate's worker cache uses
host storage outside normal pod ephemeral-storage accounting. Keep a node free
space monitor and Horde's disk-pressure admission active before allowing agents
to fetch large caches. The control-plane installer checks for private AX
endpoints and a deployed controller; it cannot prove runtime health on its own.

## Horde controller network Secret

The system chart starts Horde's direct mTLS listener on its current Pod IP.
Set `components.horde.port` to `7443`, `config_secret` to the name of an existing
Secret, and `config_mount` to `/etc/horde-network`. The Secret must contain
`network.toml`, `runtimes.toml`, `ca.pem`, `runtime.pem`, `runtime.key`, and
`issuer.key`. Do not commit these files. Issue the controller certificate for
`horde.hamster-system.svc.cluster.local` with server and client authentication
usages, using a dedicated Horde CA. The issuer key must correspond to the CA.
See Horde's [networking](https://github.com/gethamster/horde/blob/main/docs/networking.md)
and [AX enrollment](https://github.com/gethamster/horde/blob/main/docs/ax.md)
instructions for certificate and project profile setup.

The Secret's `network.toml` must use these values. The chart replaces
`@POD_IP@` at startup; Horde itself rejects wildcard binds.

```toml
provider = "direct"
bind = "@POD_IP@"
port = 7443
ca_cert = "/run/horde-network/tls/ca.pem"
identity_cert = "/run/horde-network/tls/runtime.pem"
identity_key = "/run/horde-network/tls/runtime.key"
```

The `runtimes.toml` must point to the private Horde Service and include at
least one project-scoped AX profile. Horde currently parses the controller
address as an IP socket address, so the chart resolves the Service's IPv4
address when the pod starts. The TLS name stays the Service DNS name. Recreating
the Service with a different IP requires re-enrolling existing workers.

```toml
issuer_key = "/run/horde-network/tls/issuer.key"
controller_address = "@SERVICE_IP@:7443"
controller_tls_name = "horde.hamster-system.svc.cluster.local"

[profiles.project-worker]
provider = "ax"
project = "PROJECT_UUID"
endpoint = "http://127.0.0.1:9090"
ax_router_endpoint = "http://127.0.0.1:8001"
ax_revision = "d8ed0fe38bceb7842d3c47817d53d16ccdfcb601"
image = "PINNED_HORDE_AX_RUNNER_DIGEST"
ax_egress = ["*:443"]
cpus = 2
memory_mb = 4096
concurrency = 2
executor_roles = ["planner", "worker", "reviewer"]
```

At startup, the Horde container copies the key material into a private
container-only volume, sets mode 0600, writes the resolved `network.toml` and
`runtimes.toml`, and starts the daemon in an owned `/data/horde` directory. The
bridge sidecar cannot mount that private volume. Preflight checks the Secret's
keys and endpoint values; it does not prove certificate trust, worker
enrollment, or Docker capability. Those still require the live canaries below.

Horde rejects plain HTTP AX endpoints except on loopback. The current in-cluster
AX API and router Services use HTTP, so they need a loopback tunnel inside the
Horde pod or private HTTPS endpoints before `runtime create` can enroll a
worker. Do not point the profile directly at those HTTP Service DNS names.

Enable `ax_management_tunnels` in the stack configuration to use authenticated
Kubernetes API port-forwards. Supply `api_pod` and `router_pod` with the exact
current ready pods behind `ax-server` and `atenet-router`. Preflight checks the
names against ready Service endpoints on port 8080. The chart adds two pinned
kubectl sidecars listening only on `127.0.0.1:9090` and `127.0.0.1:8001`.
Use those loopback origins in every AX profile as shown above.

Only the tunnel containers mount the short-lived Kubernetes API token. Their
ServiceAccount can get the two named pods and open port-forwards to them; it
cannot list pods, read Secrets, or execute commands. Kubernetes RBAC permits
forwarding to any port on each named pod, so the selected control-plane pods
must remain dedicated to their management services. The API authenticates the
connection and encrypts the tunnel. Kubernetes readiness does not establish
that a tunnel or Horde worker can serve a Run.

This setup uses exact pod names to keep the grants narrow. If either deployment
replaces its pod, update the stack's pod name and rerun the installer. The
sidecars restart after a disconnected forward, but cannot discover replacement
pods. Both tunnels passed a live worker enrollment canary on 2026-09-26.

## Verified GCP execution canary

On 2026-09-26, the private canary Horde controller using the pinned images enrolled
`ax-5` with mTLS. Horde reported fresh authenticated readiness, `gvisor`
isolation, Docker and Compose, and one available execution slot. A scheduled
command task built a digest-pinned BusyBox image, started its HTTP service
with Compose, checked the response, and committed `proof.txt` on the worker's
task branch. The command checked that no Docker socket was mounted from the
host. Docker used its `vfs` driver. No model provider was called.

The controller task ID was `b44fd62a-0977-41e7-80de-6104e8e89e18`. The successful
command recorded commit `b4aac58`; result retrieval produced snapshot
`08080c4601c4daa23e4b1d0b18f1a45c8fe859f3b9e550cafd8730df6afe8320`
in a separate checkout with the verified receipt. Result retrieval materializes
a snapshot and does not preserve the worker's Git history.

The repeatable command fixture is in `packages/system/tests/fixtures/ax-docker`. Copy it into a
new temporary repository, commit it, register that repository with the canary
project, and validate `ax-canary` before submitting it to the AX worker. Use a
command-only template and a simulated executor to avoid provider usage.

The canary's LibreSSL-generated EC keys failed Horde's key parser. OpenSSL 3
RSA PKCS#8 signing and controller keys passed. Use Horde-generated keys or
verify manually generated keys with the live TLS and enrollment checks.
The chart's readiness probe now checks both the Unix socket and a bounded TLS
handshake against the controller identity. This proves local listener trust;
worker enrollment still establishes the actual authenticated control path.

This canary establishes one project's scheduled Docker execution. It does not
pass the shared-subscription, two-tenant budget, Run feedback,
preview, or release-promotion gates.

## Verified cache-pressure canary

Scheduled task `c2a07e32-c414-40ee-a04d-d363515cccd5` passed on the same AX
worker on 2026-09-26. The command started a separate disposable Horde daemon
inside the sandbox, allocated 32,212,254,720 bytes of real disk blocks, and used
thresholds relative to initial free space to exercise warning admission without
filling the node. It advertised zero available capacity, queued a command task
with a disk-space reason and zero attempts, then ran a bounded cleanup hook.
After cache removal, the same queued task succeeded without a daemon restart.
Result retrieval retained `storage-proof.json`; snapshot identity was
`2db14e2a8cc2098628f7b98ee30128b6e8df9f4d4fc36e58a269f5c7b95f6f22`.

The repeatable fixture is `packages/system/tests/fixtures/ax-storage`. It requires Linux AX,
`/workspace`, the native `system` CLI, and at least 64 GiB free. It consumes 30 GiB temporarily
and removes only its own disposable cache and daemon directory. It makes no
model-provider calls. This proves warning admission, cleanup, and resumption;
it does not prove critical process suspension, worker-loss reservations, or
cooperative agent mailbox cleanup.

The canary controller has a 1 GiB metadata PVC, so its host policy uses a
128 MiB minimum, 256 MiB warning, and 512 MiB recovery threshold. The default
2 GiB minimum would keep that small controller paused. These thresholds apply
only to the metadata canary; worker caches need their own larger reserves.

Before accepting tenant work, complete these live checks without model-provider
calls:

1. Confirm AX and Substrate source revisions and immutable image receipts.
2. Verify Redis, PostgreSQL, WorkerPool, and required volume readiness.
3. Create an AX worker for each intended Horde project and require authenticated
   Horde capability readiness.
4. Run Docker build and Docker Compose in a gVisor actor; ensure it has no host
   Docker socket.
5. Recheck the cache-pressure receipt above, then prove critical suspension
   of active owned processes and cooperative worker cleanup. Confirm a lost
   worker retains an uncertain reservation until reconciled.

These checks are release gates. `system` must not mark AX ready from a pod's
`Running` phase alone.
