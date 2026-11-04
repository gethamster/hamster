# Retained Run integration

Current System execution uses the native `system-agent` application and OpenShell. This directory retains the older project-scoped Run integration for historical reads and exact recorded-request reconciliation. Fresh legacy Build requests are rejected before new command reservation. It does not make a new Horde release a prerequisite for System changes. System releases after v0.1.37 no longer build, package or install Horde, this bridge, the Runs server or the Codex CLI on any target, and updates retire them from existing installations; these sources remain for the retained `system local` and cluster interfaces.

The retained adapter connects System to Horde, the independently maintained job runner. System adds the private project bridge and Git proxy, worker tooling overlay, registry admission, setup adapter, and operational exporter.

## Sources and configuration

`bridge/` is a standalone Go module with API, project-scope, configuration-security, and Git proxy tests. These Go sources implement the retained adapter; native runtime ownership lives in `apps/agent`.

`compose/services.json` owns `deliver`, `deliver-bridge`, `deliver-setup`, and `deliver-observations`. `helm/` owns the bridge Service and private network policy. Shared chart inputs remain under `../distribution`; Horde's workloads use the common chart renderer with their existing identities.

`compose/studio-candidate.json` owns this module's resources in the existing Studio workspace installation profile. Its shared networks and volumes live under `../distribution/compose/studio-candidate-shared.json`; the distribution assembler preserves the same scoped runtime identities.

## APIs and state

The bridge allows project-bound operations at `POST /v1/projects/{project_id}/operations/{operation}` and checks project tokens before invoking Horde. Its health endpoint is private. See `bridge/README.md` for error contracts and uncertain-outcome reconciliation. Within this retained integration, Horde owns Runs, tasks, worker checkpoints, and its runtime database. System owns bridge configuration, admission evidence, and installation bindings, not Horde's authoritative data.

Delivery depends on Sandboxes for isolated workspaces and execution, Foundations for registry and object storage, Releases for promotion, and Signals for telemetry. Existing project UUIDs, operation IDs, credentials, service names, volume names, and worker protocols are retained. Tokens and runtime state must stay outside the checkout.

## Verification

Run `go test ./...` in `bridge/` for its project and authorization boundary. The root `../scripts/check.sh` checks composition, and runs integration regressions. Full qualification must exercise implementation, preview, revision, acceptance, release, finding, and repair with restart and lost-response recovery.
