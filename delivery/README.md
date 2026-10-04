# Delivery

Delivery connects System to Horde, the independently maintained job runner. System adds the private project bridge and Git proxy, worker tooling overlay, registry admission, setup adapter, and operational exporter.

## Sources and configuration

`bridge/` is a standalone Go module with API, project-scope, configuration-security, and Git proxy tests. `containers/delivery-tools/` builds the worker overlay. `bin/` contains the `system-worker` and `system-admission` Rust entrypoints, built by the existing `system-setup` package in `../packages/system`.

`config/installer-preview.json` contains the qualified publication defaults for
the canonical Local and Foundry starter projects. The complete installer applies
these defaults through Horde; existing nonempty installation policy stays
authoritative.

`compose/services.json` owns `deliver`, `deliver-bridge`, `deliver-setup`, `registry-admission`, and `deliver-observations`. `helm/` owns the bridge Service and private network policy. Shared chart inputs remain under `../distribution`; Horde's workloads use the common chart renderer with their existing identities.

`compose/studio-candidate.json` owns this module's resources in the existing Studio workspace installation profile. Its shared networks and volumes live under `../distribution/compose/studio-candidate-shared.json`; the distribution assembler preserves the same scoped runtime identities.

## APIs and state

The bridge allows project-bound operations at `POST /v1/projects/{project_id}/operations/{operation}` and checks project tokens before invoking Horde. Its health endpoint is private. See `bridge/README.md` for error contracts and uncertain-outcome reconciliation. Horde owns Runs, tasks, worker checkpoints, and its runtime database. System owns bridge configuration, admission evidence, and installation bindings, not Horde's authoritative data.

Delivery depends on Sandboxes for isolated workspaces and execution, Foundations for registry and object storage, Releases for promotion, and Signals for telemetry. Existing project UUIDs, operation IDs, credentials, service names, volume names, and worker protocols are retained. Tokens and runtime state must stay outside the checkout.

## Verification

Run `go test ./...` in `bridge/` for its project and authorization boundary. The root `../scripts/check.sh` also builds the helper binaries, checks composition, and runs integration regressions. Full qualification must exercise implementation, preview, revision, acceptance, release, finding, and repair with restart and lost-response recovery.
