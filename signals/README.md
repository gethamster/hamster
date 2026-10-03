# Signals

Signals composes the independently maintained Signals investigation service with dedicated ClickHouse, ClickStack, and MongoDB dependencies. System adds installation configuration, investigation bindings, and telemetry probes.

## Sources and configuration

`compose/services.json` owns `signals`, `clickhouse`, `clickstack`, and `mongo`. `charts/clickhouse/` and `charts/clickstack/` retain their dedicated observability chart sources. `probes/clickstack-sdk-canary/` is the standalone Go SDK canary, including its dependency lock and tests. The System distribution binds these resources to explicit image digests and scopes.

`compose/studio-candidate.json` owns this module's resources in the existing Studio workspace installation profile. Its shared networks and volumes live under `../distribution/compose/studio-candidate-shared.json`; the distribution assembler preserves the same scoped runtime identities.

## APIs and state

Signals owns investigations and findings through its versioned API. Dedicated telemetry databases and ClickStack's application state belong to Signals. Studio and the native agent consume findings through existing adapters; they do not query downstream runtime databases as an integration mechanism. Authentication credentials and permissions belong to their consumers.

Signals depends on Discovery and Delivery telemetry and Foundations for shared storage where configured. Dedicated observability dependencies remain here even when other database servers are shared through Foundations. Services stay private; optional ClickStack does not create another public product frontend.

## Verification

Run `go test -race -cover ./...` in `probes/clickstack-sdk-canary/` for the telemetry client. The root `../scripts/check.sh` checks both observability charts and integrated Signals regressions. Live qualification verifies that a finding leads to a repair of the original Run and a new verified release.
