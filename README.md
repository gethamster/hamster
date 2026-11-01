# System

System brings a team's workspace, agents, delivery, releases, and operational
findings into one composed installation. The human application is
[Studio](apps/studio/README.md); its React frontend and Rust server own shared
threads, documents, identity, permissions, and review decisions. The
[native agent](apps/agent/README.md) coordinates work through those owning APIs.
Adam supplies its execution runtime, and Horde runs delivery jobs. Adam, Horde,
Releases, and Signals remain independently maintained upstream repositories.

This repository owns Studio, the native agent application, the `system` CLI,
component integration, digest-pinned distribution, cross-service contracts, and
whole-system qualification. The source import preserves application history and
dependency locks. It does not update an installed application or qualify a new
release. The final product brand, repository visibility, and public marketing
launch remain deferred.

Install the complete local product with `system install`; the [installation guide](docs/install.md) covers prerequisites, credentials, and lifecycle commands.
The [deployment profiles](docs/deployment-profiles.md) separate the reduced local
Docker composition, native agent-sandbox runtime, and cloud deployment plans.
Use the [local runbook](docs/local.md) for lower-level service operations or
[Studio's local runtime runbook](apps/studio/docs/local-runtime.md) for an isolated
application candidate. The former dashboard prototype and `system-web` host are
retired; Studio uses its owning APIs and durable product state. No desktop shell
is included. A future desktop application can reuse Studio after its own design
and qualification.

## Source ownership

| Location | Responsibility |
| --- | --- |
| `apps/studio/web`, `apps/studio/server` | Browser application and owning API, identity, PostgreSQL product state, permissions, and reviews |
| `apps/agent` | Native application, agents, skills, product tools, and package verification; depends on the pinned Adam SDK |
| `apps/cli` | `system` command entrypoint |
| `packages/system` | Shared installation, setup, acceptance, build, and promotion orchestration |
| `discovery` | Discovery composition and authenticated agent ingress integration |
| `delivery` | Horde composition, private bridge, worker helpers, and delivery image overlay |
| `releases` | Composition and configuration for the upstream promotion service |
| `signals` | Signals composition, ClickHouse/ClickStack charts, and observability probes |
| `sandboxes` | Execution and deployment sandbox composition and AX integration |
| `foundations` | Source/object storage, registry, and shared infrastructure composition |
| `distribution` | Assembly inputs, component catalogs, stack examples, and image lock examples |
| `contracts` | Versioned cross-service schemas and conformance fixtures |

The six component directories hold integration and deployment sources; they do
not vendor the upstream products. Studio and the native agent are System-owned
applications. Keeping their source together does not merge their processes,
databases, credentials, or authority. Studio owns organization and shared-work
state; Adam owns execution history; Horde owns Runs; Releases owns preview and
promotion records; Signals owns findings. Each service retains its storage
boundary, including separate logical databases and credentials on shared servers.

A Thread connects the work cycle: discuss and refine a Brief, run branch-based
work, inspect a preview, approve an exact checkpoint, promote its existing image,
and verify the release. Findings can start follow-up work under explicit policy.
The [agent integration brief](docs/agent-integrations.md) records the supported
interfaces and qualification evidence. The [marketing brief](docs/marketing-website.md)
owns the separate website's scope and deferred public launch.

## Develop and assemble

Run `./scripts/check.sh` from the repository root before a PR. The root Cargo
workspace contains `packages/system`; Studio's server and the native agent keep
independent Cargo manifests and lockfiles. Their application checks are available
at `apps/studio/scripts/check.sh` and `apps/agent/scripts/check.sh`.

Install the CLI from the repository root:

```sh
cargo install --locked --path packages/system --bin system
```

The assembly manifest in `distribution/assembly.v1.json` joins the six
component Compose fragments and shared configuration, and collects their Helm
templates during the Rust build. Run `cargo run --locked --bin system -- resources export /tmp/system-resources` to export the embedded deployment bundle. Edit module or distribution inputs and run `./scripts/check.sh`; do not hand-edit exported resources.
The separate observability charts live under `signals/charts` and the GCP
infrastructure under `foundations/infra/gcp`.

The source paths and the Studio name do not rename installed resources. Existing
`foundry` and `local` scopes, `foundry` server executable, `FOUNDRY_*` settings,
API routes, project IDs, image references, ports, volumes, and Kubernetes names
remain compatible. Keep runtime configuration, credentials, databases, private
image locks, and transcripts outside the checkout. Consult the
[setup boundaries](docs/setup.md) before changing component configuration.

## Foundry and Local

Foundry and Local are the two scoped Docker Compose installations on native
ARM64. Foundry builds system components and promotes accepted artifacts into
Local; Local builds Hello, Calculator, and Notes. These installation names are
independent of the Studio application name. Deployment consumes pinned images
and never builds. Cloud, including the existing GKE installation, follows the
local acceptance gates.

The [local progress record](docs/local-progress.md) and
[readiness gates](docs/readiness.md) describe actual installed qualification.
An imported source tree, a passing build, and healthy services do not establish
production sign-in or a verified end-to-end delivery. The
[GCP handoff](docs/handoff.md) preserves the hosted installation's separate status.

## Install on GCP

Production installation remains blocked until [readiness](docs/readiness.md)
passes. Use only the Google Cloud CLI, with an explicit project and exact kube
context; if authentication expires, run `gcloud auth login` in your own terminal.

1. The existing integration uses the private
   `gke_horde-fleet_us-central1-a_horde-workers` context and `horde-fleet`
   project. For a separate installation, provision an operator-owned project
   through `foundations/infra/gcp` with reviewed OpenTofu configuration. Never
   commit tfvars or state.
2. Follow [AX prerequisites](docs/ax.md), [WALGIT setup](docs/walgit.md),
   [observability](docs/observability.md), and [Release target setup](docs/releases.md).
   Keep their APIs private and qualify Docker builds and Compose in a sandbox
   before admitting Docker-dependent Runs.
3. Copy `distribution/stack.example.json` and
   `distribution/images.lock.example.json` outside the checkout. Supply verified
   image digests and full source revisions, exact infrastructure identifiers,
   existing Secret references, and the full OIDC-protected Adam host contract.
   No credentials belong in either JSON file; unverified image entries must be
   completed before deployment.
4. Run the preflight, installation, and status commands against those private inputs:

   ```sh
   system cluster preflight --stack /secure/stack.json --images /secure/images.lock.json
   system cluster install --stack /secure/stack.json --images /secure/images.lock.json
   system cluster status --stack /secure/stack.json --images /secure/images.lock.json
   ```

Installation repeats preflight, renders pinned Helm values, waits for workloads,
and checks status. A failed preflight makes no cluster changes. Checks include
shared acceptance/checkpoint keys and project-token consistency without printing
secrets. Cluster readiness does not establish model access or tenant delivery.

The chart preserves the private Runs API and all private downstream services;
only the full authenticated Adam host may receive public ingress. Retained PVCs
preserve service data across ordinary pod replacement. This installation has no
high-availability or storage-recovery requirement.

Releases promotes an accepted immutable checkpoint and artifact through its API.
Source may live in WALGIT or an external Git remote. Promotion does not depend on
a GitHub event, change branch protections, or bypass source policy.

## License

Hamster-authored work and modifications are source-available under the
[Apache License 2.0 with the Commons Clause License Condition v1.0](LICENSE).
The Commons Clause restricts selling the software as defined in the license;
this combination is not an OSI-approved open-source license.

Third-party and upstream materials retain their own licenses and copyright
notices. Licenses already granted for earlier versions remain in effect.
