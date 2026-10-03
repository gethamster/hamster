# Releases

Releases composes the independently maintained Releases service into System. It owns preview and promotion configuration, deployment identities, and target bindings. WALGIT is a storage dependency provided by Foundations; it is not the Releases API.

## Sources and configuration

`compose/services.json` owns the `release` service. `helm/` owns its ServiceAccount and network policy. Deployment values, target installation inputs, and the generated complete chart are assembled through `../distribution`. Existing runtime service names and signing identities are preserved.

`compose/studio-candidate.json` owns this module's resources in the existing Studio workspace installation profile. Its shared networks and volumes live under `../distribution/compose/studio-candidate-shared.json`; the distribution assembler preserves the same scoped runtime identities.

`compose/preview-forwarder.yaml` retains the existing private preview forwarding profile.

## APIs and state

Releases owns preview records, verified promotion decisions, and deployment state through its existing versioned API. Studio owns the human acceptance decision; Delivery owns implementation evidence. Releases promotes verified commits and image digests through its own API. GitHub events must not create an alternate promotion path.

Releases depends on Delivery for verified build evidence, Sandboxes for preview execution, and Foundations for WALGIT, registry, and object storage. Consumers retain ownership of logical databases, credentials, and target permissions. Releases remains private and uses explicit per-installation deployment identities.

## Verification

The root `../scripts/check.sh` validates composition and promotion regressions. Live qualification must demonstrate preview, revision, acceptance, verified release, stale-approval rejection, and restart recovery. Deployment success alone is not evidence of a verified release.
