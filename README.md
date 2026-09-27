# System

This repository installs Discovery, Delivery, Sandboxes, Releases, and Signals as one
versioned stack. Discovery is implemented in the Adam repository; Delivery is
implemented in the Horde repository. Each product remains independently built
and operated in its own repository. `system` owns deployment composition, pinned image references,
cross-service contracts, and whole-stack readiness checks. It does not contain
product source code. It may provision shared datastore servers; each module
owns a separate logical database and credentials.

The first target is a private GKE Standard cluster. Adam is the only component
that may receive public ingress, and the installer refuses public ingress until
the full conversational Adam host, OIDC verification, and an invite allowlist are
configured. Releases, Signals, Horde, AX, ClickStack, and WALGIT remain private.
The Adam conversation agent and Runs API run in one pod with separate retained
volumes and an authenticated local API between them. Discovery 0.1.4 has passed
live browser sign-in, conversation, reload, and sign-out checks. Project isolation and the complete delivery loop still need
live acceptance tests. This installation therefore
**cannot be called production ready yet**. See [readiness](docs/readiness.md)
for the exact remaining gates.
For a new operator or agent continuing this installation, start with the
[GCP handoff](docs/handoff.md). The next login and agent-observability integration
is recorded in [identity and transport](docs/identity-and-transport.md).

## Modules and the work cycle

| Module | Responsibility | Repository and runtime identifier |
| --- | --- | --- |
| Discovery | Conversations, Threads, Briefs, Goals, and feedback throughout a Run | `adam` |
| Delivery | Branch-based Runs, scheduling, coordination, and shared subscription capacity | `horde` |
| Sandboxes | Isolated agent execution, Docker, workspaces, and sandbox lifecycle | AX and Agent Substrate |
| Releases | Accepted checkpoint verification and promotion of an existing immutable artifact | `releases` |
| Signals | Telemetry, incidents, bugs, and maintenance findings that inform further work | `signals` |

A Thread connects the cycle. Discovery turns an idea or finding into a Brief
with a Goal. Delivery keeps one branch open through work, feedback, and previews.
Releases promotes an accepted checkpoint and its reviewed image digest; a
verified release closes the Run. Signals can feed another Brief into the same
Thread under explicit policy. Discovery remains the conversational home during
work and release.

These module names describe responsibilities. Existing repository names, API
paths, environment variables, Kubernetes resources, image references, and the
`adam.horde.sh` hostname retain their current identifiers. The `system`
repository composes these runtime groups. Foundations groups the backing
datastores and source/object-storage services, including WALGIT; it is a
deployment category, not another monolithic service or repository. ClickStack
provides the observability UI alongside Signals.

Sandboxes names the AX/Substrate execution layer. Reserve Run for the work
being coordinated, rather than an in-cluster runtime name. A branch-based Run
may use several sandboxes. This naming change does not relocate existing
Discovery Runs or Delivery metadata. Choose storage per module to reduce
operating complexity; natural SQLite use does not require a rewrite. See the
[storage direction](docs/identity-and-transport.md#storage-direction).

Releases is an independent Rust HTTP service and CLI in its own repository.
It owns preview/release records and the authority to verify and promote an
accepted checkpoint. Its image is pinned, but a permanent deployment and live
promotion acceptance remain unfinished.

## Install on GCP

1. The first integration uses the existing private
   `gke_horde-fleet_us-central1-a_horde-workers` cluster and its explicit
   `horde-fleet` project. For a separate installation, create an operator-owned
   GCP project and, from `infra/gcp`, run `tofu init`,
   `tofu plan -var-file=production.tfvars`, and
   `tofu apply -var-file=production.tfvars` after reviewing the plan. The module
   creates a private cluster, separate system and AX node pools, Artifact
   Registry, and storage buckets. Never commit tfvars or state.
2. Install AX and Agent Substrate at the pinned revisions in
   [AX prerequisites](docs/ax.md), including the Docker-enabled gVisor runner.
   Keep their APIs private. Prove Docker build and Compose inside an actor before
   admitting Docker-dependent Runs.
3. Configure bundled WALGIT using its [private GCS and OIDC setup](docs/walgit.md).
   The chart installs WALGIT by digest and retains its bounded cache PVC; the
   GCS bucket holds Git data. Install the private, single-replica ClickHouse
   chart described in [observability](docs/observability.md). The installer
   checks its ClusterIP identity, ready endpoints, and exact pod image against
   the lock. The full ClickStack UI is not required for Signals ingestion.
4. Copy `stack.example.json` and `images.lock.example.json` outside this Git
   checkout. Supply real component image digests, source revisions, existing
   Kubernetes Secret names, the exact non-AX system node pool, OIDC settings,
   and the full Adam host contract. Set `image_pull_secret` if the pinned images
   are in a private registry.
   No credentials go in either JSON file.
   Configure the Releases Workload Identity and each tenant's Cloud Run, GAR,
   and build identities using [Releases target setup](docs/releases.md).
5. Configure `gcloud` and `kubectl` for the target private cluster. Then run:

   ```bash
   python3 scripts/system.py preflight --stack /secure/stack.json --images /secure/images.lock.json
   python3 scripts/system.py install --stack /secure/stack.json --images /secure/images.lock.json
   python3 scripts/system.py status --stack /secure/stack.json --images /secure/images.lock.json
   ```

   `install` performs the same preflight, renders the pinned Helm values, waits
   for workload readiness, and runs `status`. It never builds or retags images.
   A failing preflight makes no cluster changes. `status` checks Kubernetes
   readiness and the private AX control plane; it does not assert that a model
   subscription or tenant deployment works. Preflight also checks that Adam and
   Releases share the acceptance key, Horde and Releases share the checkpoint
   key, and Adam's project tokens match the bridge's stored token hashes. It
   reports mismatches without printing secret values.

The installer uses only the Google Cloud CLI for GCP inspection. It does not
start login flows. If `gcloud` credentials expire, run `gcloud auth login` in
your own terminal, then retry. A deployment that has not passed the end-to-end
checks in [readiness](docs/readiness.md) is not a production-ready system.

## Structure

- `images.lock.example.json` records the published bootstrap digests for the
  `horde-fleet` registry and leaves unverified components blank. Copy it to a
  private installation lock and complete every entry before deployment. The
  deployer accepts only OCI references with a SHA-256 digest and a full source
  revision for each product.
- `stack.example.json` documents cluster identity, existing Secret references,
  per-service ports and health paths, and the public Adam authorization gate.
- `charts/system` places Adam conversation and Runs API containers in one
  StatefulSet, with separate retained PVCs and Services. The Runs API Service
  is private. Horde,
  Releases, and Signals each have their own private StatefulSet, Service, and
  PVC. WALGIT has a private StatefulSet and disposable cache PVC.
  A private Horde bridge sidecar shares the Horde Unix socket and accepts only
  Adam requests with per-project tokens. The optional conversational Adam
  ingress is gated by production preflight.
- `charts/clickhouse` installs one private ClickHouse pod for Signals, with no
  public Service or high-availability machinery.
- `infra/gcp` creates the shared GCP substrate; it does not install product
  workloads or read secrets.
- `contracts` contains versioned cross-service schemas and conformance checks.

The source repository can be WALGIT or an external Git remote. Releases selects
an immutable commit and artifact digest, verifies the expected `main` head,
and promotes without depending on a GitHub event. The system installer does not
change branch protection or bypass source policy.

Retained PVCs preserve service data across ordinary pod replacement. This
installation has no high-availability or storage-recovery requirement.
