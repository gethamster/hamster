# Discovery

Discovery connects Studio and the native System agent to conversational execution. Adam is the independently maintained upstream runtime; System owns its installation bindings, private Runs connection, and public ingress policy.

## Sources and configuration

`compose/services.json` owns `discover` and `discover-runs`. `helm/` owns Adam's network policy, ingress, managed certificate, and backend health configuration. Shared chart inputs and assembly manifests live in `../distribution`; these files are assembled into one System chart, not released as a separate subchart. Existing service names, ports, environment variables, and volumes remain compatibility identities.

`compose/studio-candidate.json` owns this module's resources in the existing Studio workspace installation profile. Its shared networks and volumes live under `../distribution/compose/studio-candidate-shared.json`; the distribution assembler preserves the same scoped runtime identities.

`helm/studio.yaml` owns the optional private Studio application and its narrow
module access policies. The [cloud profile](../distribution/cloud/README.md)
binds an external PostgreSQL Secret and explicitly qualified private native and
legacy conversation endpoints; no public Studio ingress is added. The
[native AX transport gate](../docs/cloud-deployment-plan.md#native-execution-gate)
remains required before a complete cloud native installation.

## APIs and state

Studio owns authentication, organizations, workspace records, documents, decisions, and their database migrations. The native agent owns its authored agent deployment and sessions. Adam owns conversational execution and its runtime state. Connections use the existing versioned HTTP and agent APIs; System does not read or modify another component's database as an integration mechanism.

Discovery depends on Delivery for Runs, Releases for preview and release outcomes, Signals for findings, and Foundations for shared infrastructure. Consumers own their logical databases, credentials, and permissions even when a database server is shared. Only the full OIDC-protected Adam host may have public ingress; Runs and the other module services remain private.

## Verification

Run `../scripts/check.sh` from any working directory for the integrated checks. Studio's PostgreSQL and browser qualification and the native agent's package checks verify the actual application boundary. Composition regression tests verify resource ownership and baseline render equivalence; an ingress rollout alone does not qualify a tenant journey.
