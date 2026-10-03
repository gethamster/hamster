# Sandboxes

Sandboxes owns the execution and deployment Docker daemons, workspace mounting and isolation configuration, and AX/Substrate execution bindings. These are execution infrastructure, not another application or job runner.

## Sources and configuration

`compose/services.json` owns `sandbox-docker` and `deploy-docker`. `helm/ax-tunnels.yaml` owns the scoped AX management tunnel identities, role bindings, and projected tokens. Shared deployment inputs live in `../distribution`; native builder provisioning is under `../foundations/infra`.

`compose/studio-candidate.json` owns this module's resources in the existing Studio workspace installation profile. Its shared networks and volumes live under `../distribution/compose/studio-candidate-shared.json`; the distribution assembler preserves the same scoped runtime identities.

## APIs and state

Execution uses the existing Docker and AX/Substrate APIs. Delivery owns work and checkpoint records; Releases owns preview and promotion records. Sandboxes owns daemon storage and workspace mounts. Shared workspace/cache volume declarations are installation inputs, with consuming services declaring their mounts. Persistent data and credentials must remain outside the source checkout.

Sandboxes depends on Foundations for registry and storage, Delivery for execution requests, and Releases for preview deployments. Execution and deployment networks stay separate. Existing privileged daemon requirements, loopback published ports, mount identities, and scope isolation are preserved; this move does not widen permissions.

## Verification

The root `../scripts/check.sh` checks composition and execution regressions. Qualification must demonstrate real execution and preview isolation, exact target identities, restart recovery, and cross-organization denial. A successful daemon startup or Helm rollout does not qualify tenant execution.
