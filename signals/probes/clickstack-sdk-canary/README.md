# ClickStack operator SDK canary

This opt-in acceptance tool checks the official Go MCP SDK v1.3.1 against the
private ClickStack 2.39.1 operator endpoint. It initializes MCP, lists tools,
and calls `clickstack_search` once for an explicitly supplied source and known
observation. It prints one JSON verification summary and returns nonzero on
failure. It never prints keys, source configuration, observations, or raw
upstream errors. Ordinary tests use a local mocked MCP server and perform no
live reads.

## Run a bounded operator read

Use Go 1.26.1 or newer. Supply an existing personal API key in a regular file
with permissions exactly `0600`. The file contains only the raw key, optionally
ending in one newline (LF or CRLF); JSON, whitespace, and files over 4 KiB are
rejected. Keep it in a private directory outside the repository. Obtain the key
through an existing authorized operator procedure. This tool does not discover
credentials, log in, rotate keys, create grants, or bootstrap ClickStack.

Pass a private HTTPS endpoint ending exactly in `/api/mcp`. HTTP is accepted
only for loopback addresses, including an operator-managed localhost
port-forward. The tool does not start that port-forward. Google Cloud access
must use CLI tools with explicit project and Kubernetes context; never use a
browser or let this tool launch authentication.

```bash
cd scripts/clickstack-sdk-canary
go run -mod=readonly . --live \
  --endpoint https://private-clickstack.example/api/mcp \
  --key-file /private/operator/clickstack-key \
  --source-id '<known-24-character-lowercase-hex-source-id>' \
  --tenant '<expected-tenant>' --project '<expected-project>' \
  --observation-id '<known-32-character-lowercase-hex-observation-id>' \
  --start-time '<UTC-RFC3339-start>' --end-time '<UTC-RFC3339-end>'
```

The placeholders must be replaced with approved non-secret identifiers and a
window containing the known observation. Tenant/project identifiers accept only
ASCII letters, numbers, underscores, and hyphens, up to 128 characters. Both
timestamps must end in `Z`; the window must be positive, at most 24 hours, start
within seven days, and end no more than one minute in the future. No arbitrary
SQL, filters, columns, connection IDs, or source discovery are supported.

The query fixes `whereLanguage` to Lucene, selects `id,tenant_id,project_id`,
and adds literal equality predicates for all three supplied identifiers. It
requests exactly one result with denoising disabled and requires exactly one
matching row. Missing, additional, or mismatched identity fields fail the probe.

The total deadline defaults to 45 seconds; `--timeout` accepts 1 second through
1 minute. Each HTTP response body is capped at 1 MiB and headers at 16 KiB.
Environment proxies, redirects,
SDK reconnect retries, and standalone SSE GET are disabled. A fresh request ID
and W3C trace context are sent; the summary does not certify downstream trace
propagation. The client closes its session and idle connections on exit. It
leaves the operator-owned key file in place; remove it and stop any port-forward
when the investigation ends.

## Evidence and limits

Success requires server identity `clickstack 2.39.1-beta` and protocol
`2025-06-18`. A future server or protocol version requires a deliberate review
and update. Upstream tool discovery may include mutation tools; the canary calls
only search. The view and its database grants must already be scoped to the
approved tenant/project. Fixed query predicates and row checks do not establish
isolation against forged source mappings or broader database credentials.

The earlier temporary live probe passed against the private operator canary;
See [observability](../../../docs/observability.md) for current access and qualification boundaries.
That temporary probe also read the source catalog. This harness skips catalog
discovery and uses the operator's explicit known source, so its normal sequence
has four POSTs rather than the temporary probe's five.
This checked-in harness has separate mocked validation. It has not been rerun
against the live installation. Neither success certifies native System client
compatibility, worker permissions, a curated adapter, private TLS for workers,
or a feedback/release flow. Successful upstream reads can update ClickStack's
operator onboarding metadata.

## Offline validation

```bash
go test -mod=readonly -race -cover ./...
go vet -mod=readonly ./...
```

Repository `scripts/check.sh` runs these mocked checks. No key file or live flag
is needed for tests. The separate module pins its dependencies in `go.mod` and
`go.sum` and does not change the system bridge or product modules.
