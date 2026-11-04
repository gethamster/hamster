# Retained Horde Run bridge

This bridge serves the retained Run integration documented in [its module](../README.md). It is not the lifecycle owner of the native System/OpenShell application. System releases after v0.1.37 no longer build, package or install it, Horde or the Runs server on any target; the source remains for the retained `system local` and cluster interfaces. Keep its real API and persisted request identities intact there.

Native tenants can start before enrollment with `SYSTEM_SETUP_ONLY=1` and a
numeric loopback `HORDE_BRIDGE_LISTEN` address on an unprivileged port. The real
bridge process serves `GET`/`HEAD` `/healthz` with `setup_required`,
`configured:false`, and `execution_enabled:false`; all work returns HTTP503.
This mode does not load project grants, initialize Git access, or invoke Horde.
Remove the flag and restart with valid ordinary configuration after enrollment.

The bridge provides a private HTTP boundary for Adam while Horde keeps its Unix-socket daemon. It exposes only the allowlisted project operations at `POST /v1/projects/{project_id}/operations/{operation}` and checks a per-project bearer token before invoking the project-bound Horde CLI. The token never appears in a URL, log, or Horde arguments. `GET /healthz` checks the shared `/data/daemon.sock`.

Mount a Secret file as `HORDE_BRIDGE_CONFIG` with a JSON object such as:

```json
{"projects":[{"project_id":"example","token_sha256":"<64 lowercase hex characters>"}]}
```

Hash a randomly generated token with SHA-256 before placing it in the file; give the raw token only to Adam through its own Secret. Set `HORDE_BRIDGE_LISTEN=0.0.0.0:8090` inside the private Kubernetes Service and run the bridge as UID 10001 beside Horde with the same `/data` volume. The network policy must admit only Adam to port 8090. The image build requires a pinned `HORDE_IMAGE` argument so the bridge uses the matching Horde CLI. The bridge does not expose Horde's administrator operations or make Horde safe to put on a public network.

## HTTP contract

Discovery calls the versioned HTTP API; agent-facing MCP adapters use the same operations. Success JSON and operation paths remain unchanged. All bridge-generated errors use `Content-Type: application/json`, `Cache-Control: no-store`, and this envelope:

```json
{"schema_version":1,"error":{"code":"outcome_unknown","message":"Operation interrupted; reconcile its outcome before retrying","retryable":false}}
```

| HTTP status | Error code | Retryable |
|---|---|---|
| 400 | `invalid_request` | false |
| 401 | `unauthorized` | false |
| 403 | `project_scope_violation` | false |
| 404 | `not_found` | false |
| 405 | `method_not_allowed` | false |
| 415 | `unsupported_media_type` | false |
| 500 | `internal_error` | true |
| 502 | `upstream_failure`, `invalid_upstream_response` | false |
| 503 | `service_unavailable` (health check) | true |
| 504 | `outcome_unknown` | false |

An interrupted CLI call can leave a committed operation behind. A transport failure or malformed upstream response can also leave its outcome uncertain. Callers must reconcile existing task/Run state using the original stable mutation identity before attempting another mutation. A request correlation header alone does not provide idempotency. The bridge does not yet expose a durable asynchronous operation resource or generic mutation reconciliation endpoint; that requires follow-up work in Delivery and its callers. No automatic retry is safe solely because an operation returned 502 or 504.

`X-Request-ID` is accepted as a single value of 1–128 characters matching `[A-Za-z0-9][A-Za-z0-9._:-]*`. The bridge generates an opaque ID when absent and returns it on responses. Invalid or repeated correlation headers receive a generic 400 without echoing the rejected value. A single `traceparent` supports W3C version `00`, lowercase hexadecimal nonzero trace/span IDs, and hexadecimal flags. Valid correlation values enter the CLI execution context and safe failure logs. They are not injected into Horde arguments: the Unix-socket protocol has no trace-context propagation contract yet. Neither authorization, request bodies, CLI diagnostics, nor invalid correlation values are logged.

Read-only inspection, summary, event, worker-list, and main-head calls default to a 10-second deadline. Mutations retain the existing 30-minute budget so publishing and checkpoint work is not prematurely killed. `HORDE_BRIDGE_OPERATION_TIMEOUT` can set an explicit positive Go duration of at most `30m`. Discovery's current generic Horde client has a shorter timeout than long mutations; callers must handle that as an uncertain outcome until durable asynchronous command/status and reconciliation contracts are implemented. This change does not claim that timeout alignment is complete.

## Telemetry

Set `OTEL_EXPORTER_OTLP_ENDPOINT` to the Signals ingestion origin and
`SYSTEM_TELEMETRY_TOKEN_FILE` to a private mode-0600 producer token for the
delivery scope. The bridge emits bounded metadata-only request traces. It does
not export command bodies, Git content, or authorization headers. Queue and
transport failures are reported without interrupting bridge operations.
