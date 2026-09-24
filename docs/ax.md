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

The AX deployment must include persistent Redis AOF, persistent Substrate
PostgreSQL, GCS snapshots, a private ClusterIP AX API/router, a non-Spot worker
pool, and the Docker-enabled gVisor runner bundle. Substrate's worker cache uses
host storage outside normal pod ephemeral-storage accounting. Keep a node free
space monitor and Horde's disk-pressure admission active before allowing agents
to fetch large caches. The control-plane installer checks for private AX
endpoints and a deployed controller; it cannot prove runtime health on its own.

Before accepting tenant work, complete these live checks without model-provider
calls:

1. Confirm AX and Substrate source revisions and immutable image receipts.
2. Verify persistent Redis, PostgreSQL, WorkerPool, and PVC readiness.
3. Create an AX worker for each intended Horde project and require authenticated
   Horde capability readiness.
4. Run Docker build and Docker Compose in a gVisor actor; ensure it has no host
   Docker socket.
5. Download a 30 GiB test cache, observe pressure, request cleanup, and confirm
   scheduling pauses before a node fills. Confirm a lost worker retains an
   uncertain reservation until reconciled.

These checks are release gates. `system` must not mark AX ready from a pod's
`Running` phase alone.
