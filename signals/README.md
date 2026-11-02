# Signals

Signals composes the independently maintained Signals investigation service with dedicated ClickHouse, ClickStack, and MongoDB dependencies. System adds installation configuration, investigation bindings, and telemetry probes.

## Sources and configuration

`compose/services.json` owns `signals`, `clickhouse`, `clickstack`, and `mongo`. `charts/clickhouse/` and `charts/clickstack/` retain their dedicated observability chart sources. `probes/clickstack-sdk-canary/` is the standalone Go SDK canary, including its dependency lock and tests. The System distribution binds these resources to explicit image digests and scopes.

`compose/studio-candidate.json` owns this module's resources in the existing Studio workspace installation profile. Its shared networks and volumes live under `../distribution/compose/studio-candidate-shared.json`; the distribution assembler preserves the same scoped runtime identities.

`native/hyperdx-loopback.cjs` is the native HyperDX API composition adapter. It binds only the configured API and OpAMP TCP ports to loopback while retaining upstream listener behavior elsewhere. Native packaging includes the actual HyperDX production API, standalone web assets, pinned Node runtime, and MongoDB. The selected catalog and its verified artifact receipts record the source revisions and build inputs.

## APIs and state

Signals owns investigations and findings through its versioned API. Dedicated telemetry databases and ClickStack's application state belong to Signals. Studio and the native agent consume findings through existing adapters; they do not query downstream runtime databases as an integration mechanism. Authentication credentials and permissions belong to their consumers.

Signals depends on Discovery and Delivery telemetry and Foundations for shared storage where configured. Dedicated observability dependencies remain here even when other database servers are shared through Foundations. Services stay private; optional ClickStack does not create another public product frontend.

## Verification

Run `node --test signals/tests/native_listeners.test.mjs` from the repository root to verify native private listeners, named pipes, and invalid configuration. Run `go test -race -cover ./...` in `probes/clickstack-sdk-canary/` for the telemetry client. The root `../scripts/check.sh` checks both observability charts and integrated Signals regressions. Live qualification verifies that a finding leads to a repair of the original Run and a new verified release.

## Resource ownership

The deployment resources in this module are generated from the exact
`oss-signals` revision in `bundle.lock.json`. Change their owning `bundle/`
files in Signals, commit them, then run
`python3 scripts/sync-signals-bundle.py --source /path/to/oss-signals`.
Run that command without `--source` to verify the imported hashes offline.
System owns the integration tests and installation bindings.

See [Telemetry and Signals](../docs/telemetry.md) for ingestion, producer identities, diagnosis authority, and qualification.
