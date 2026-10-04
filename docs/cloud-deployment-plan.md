# Cloud deployment plan

System's cloud profile composes private GKE services, AX/Substrate execution,
Artifact Registry images, GCS-backed WALGIT, and tenant-owned Cloud Run targets.
This profile is separate from the Docker and native installation profiles. It
is a deployment candidate, not evidence that the complete cloud product is
ready. The production gates in [readiness](readiness.md) remain in force.

The Rust `system` CLI owns configuration validation, artifact verification,
rendering, preflight, installation, and status. Cloud operations reuse the existing
Rust cluster engine and explicit GCP CLI integration; no Python infrastructure
runner or container supervisor is introduced. Upstream service languages remain
unchanged. Declarative Helm and infrastructure inputs stay module-owned.

The supported candidate interface remains `system cluster
<render|preflight|install|status> --stack <path> --images <path>`. The planned
`system install cloud` entrypoint will delegate to that engine after the full
profile qualifies. Profile selection is positional: `system install` defaults
to native services, while `system install docker` explicitly selects Docker.
Lifecycle commands use the profile recorded in installation state. These are
planned interfaces; the published installer still uses Docker until native
qualifies, and cloud is not an available unified installer option yet.

## Current configuration and target

| Responsibility | Current implementation | Target in this candidate |
| --- | --- | --- |
| Applications | Public OIDC-protected Adam with private Runs sidecar; Studio/native run locally | Optional private Studio Service and Deployment, connected to an explicitly supplied private native endpoint |
| Discovery | Adam and Runs SQLite volumes; explicit OIDC/project grants | Preserve those identities and grants; Studio keeps its Google sessions, organization permissions and PostgreSQL migrations |
| Delivery | Horde and private bridge; mTLS AX enrollment | Preserve AX isolated workers and private bridge; no host Docker socket in application pods |
| Releases | Private service, acceptance/checkpoint keys, Cloud Build/Cloud Run adapters | Keep explicit publication and digest-based promotion; target owners supply scoped identities and real canaries |
| Signals | Private Signals and dedicated external ClickHouse | Preserve telemetry scope separation; permanent tenant/operator credentials remain a live gate |
| Sandboxes | AX/Substrate on a separate worker pool | Retain isolation; native SDK-to-AX sandbox transport is an explicit remaining gate |
| Foundations | Private GKE, managed Artifact Registry, versioned GCS WALGIT/backup/snapshot buckets | Reuse managed registry and bucket-scoped Workload Identity; Studio consumes an externally provisioned PostgreSQL database |

Studio's container is built from `apps/studio/Dockerfile`; its release identity
must be recorded as a full source commit and immutable registry digest. The
chart does not deploy an unqualified native image. Its organization execution
mapping must name the real native application revision and authorized tenant
and project identities. Existing backend APIs still enforce permissions;
chart access does not grant project access.

## Candidate changes

1. Add optional `applications.studio` configuration and a pinned Studio image
   under `applications.studio` in the image lock. Leave existing component
   resources, names, ports and PVCs unchanged when it is omitted.
2. Assemble Discovery-owned Studio templates into the existing chart. Studio
   listens on port 8080, uses a ClusterIP Service, and admits only explicitly
   labeled private gateway and native-agent pods. No Studio public ingress,
   load balancer, host mount or privileged container is created.
3. Bind Studio to its external PostgreSQL Secret and existing OAuth/integration
   Secret. Keep migrations in the application and disallow smoke identities in
   the cloud Secret. Validate the organization execution mapping against the
   selected private native origin before deployment. Retained legacy branch-agent
   conversations keep an explicitly supplied qualified private Adam session
   endpoint; Runs is not a native session endpoint.
4. Exercise actual Helm renders, invalid configuration and credential-contract
   regressions, then the existing repository checks. Deliver a separate tested
   commit for integration review. Do not provision or roll out live GCP resources.

## Native execution gate

The packaged native agent's authored sandbox definition uses the Adam SDK's
Docker backend. Its current default requires `adam-sandbox-base:latest`; the
qualified local distribution binds that SDK alias to a verified image. A pod
that starts is not proof of cloud sandbox isolation. This candidate does not
mount a node's Docker socket, disable sandboxing, or substitute an unverified
image. Before cloud native deployment, implement and qualify the SDK/native
transport to the existing isolated AX/Substrate execution pool (including
sandbox creation, scoped image identity, mounts, denied network access,
worker loss and session recovery). Rebuilding authored native configuration
requires a new legitimate deployment identity and the existing session
compatibility mechanism. Until that gate passes, supply only an independently
qualified private native endpoint; do not describe this profile as a complete
one-command cloud installation.

## Operator inputs and delivery order

Use `distribution/stack.example.json` and the image lock as the base; the
optional Studio fields are described in
[the cloud profile](../distribution/cloud/README.md). The operator supplies the
exact GCP project, zone, cluster and Kubernetes context; no command uses the
default project/context. Provision private routing to the Kubernetes API and
private HTTPS gateway, existing AX/Substrate, registry pull access, and
PostgreSQL first. Register the actual private Studio HTTPS origin and
`/auth/callback` with the Google web client. Create Secrets outside Git.

For a new infrastructure installation, `foundations/infra/gcp` supplies the
managed immutable-tag registry, private cluster, separate worker pool and
GCS/Workload Identity bindings. For the existing fleet, reconcile equivalent
bindings rather than replacing it. WALGIT must use its own bucket-scoped
identity and OIDC allowlist; run the [repository policy canary](walgit.md).
Delivery and native execution must use isolated workers. Keep existing SQLite
PVCs single-writer and back them up consistently before an upgrade.

Build and publish accepted application/helper images through explicit existing
publication destinations, record real digests and source receipts, render the
complete chart, and run `system cluster preflight` with the selected private
configuration. A render and preflight are distinct from qualification. Only
after the current readiness gates pass may an operator perform a reviewed
install and prove real Google sign-in, organization/project denial,
conversation recovery, Run/preview/revision/acceptance/release/finding/repair,
and target-scoped Cloud Run health and identity. Retain old artifacts and
consistent database/PVC backups for rollback. No GitHub-triggered promotion or
public Studio launch is introduced here.
