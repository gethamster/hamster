# Local filesystem knowledge qualification

These opt-in fixtures use real System authorization, Postgres publication metadata,
RustFS object versions, System MCP, and Anthropic through OpenShell. They do not
use Yjs/Postgres document content. Horde owns later Run/attempt work and is not
executed by these scenarios.

Private configuration lives outside Git, for example at
`/tmp/supabuild-local-foundation-runtime`. `knowledge-env.json` contains the
explicit scratch `TEST_DATABASE_URL` and `SYSTEM_KNOWLEDGE_S3_*` configuration.
`mcp-service.env.json` contains `ADAM_FOUNDRY_SERVICE_SECRET` (at least 32 bytes).
Use private permissions. The fixture saves scoped grants in
`knowledge-fixture/clients.json`. On restart it requires that saved schema to
exist and preserves its identity; ordinary shutdown no longer drops it.

Build the `local_knowledge` server example. Build System's agent with the task's
absolute `local-cargo.toml` override and verify resolution with the umbrella
`local_dependencies.py` script. Compile its artifacts using `adam-compile` at the
source app root, then copy only `.adam` compiled artifacts into the private
`system-mcp/.adam` directory. `run_local_knowledge.py mcp` uses frozen artifacts
and keeps its stores outside the source tree.

```sh
python3 examples/run_local_knowledge.py fixture --runtime "$RUNTIME" \
  --binary target/debug/examples/local_knowledge
python3 examples/run_local_knowledge.py mcp --runtime "$RUNTIME" \
  --binary /absolute/task/repos/system/apps/agent/target/debug/system-agent
python3 examples/local_mcp_tls.py \
  --certificate "$RUNTIME/mcp-tls/server.pem" --key "$RUNTIME/mcp-tls/server.key"
```

Each service runs in a separate host terminal. Ports are 18780 (fixture), 18781
(MCP), 18784 (TLS ingress), and 18785 (OpenShell forwarding to Adam). They bind
host loopback. The TLS leaf must be signed by `mcp-tls/ca.pem`, be valid for
`host.docker.internal`, and have its private key retained only on the host.
`local_mcp_tls.py` forwards only `/eve/v1/mcp` to the fixed loopback MCP service.
No generic proxy, credentials in command arguments, or TLS verification bypass
is required. On native Linux, explicitly qualify host-service reachability;
the recorded proof uses OrbStack on macOS.

Build the Adam workload using its `examples/local-knowledge-agent/openshell`
recipe. Supply its immutable local image ID and the policy path to these commands:

```sh
python3 examples/qualify_local_knowledge.py --case FS-01 --runtime "$RUNTIME" \
  --cli "$OPENSHELL_CLI" --image "$IMAGE_ID" --policy "$POLICY" \
  --output "$RUNTIME/receipts/FS-01.json"
python3 examples/qualify_local_knowledge.py --case WR-01 --runtime "$RUNTIME" \
  --cli "$OPENSHELL_CLI" --image "$IMAGE_ID" --policy "$POLICY" \
  --output "$RUNTIME/receipts/WR-01.json"
python3 examples/qualify_local_knowledge.py --case AUTH-01 --runtime "$RUNTIME" \
  --cli "$OPENSHELL_CLI" --image "$IMAGE_ID" --policy "$POLICY" \
  --fs-result "$RUNTIME/receipts/FS-01.json" \
  --output "$RUNTIME/receipts/AUTH-01.json"
```

FS-01 requires an existing publication in the fixture. WR-01 adds a trigger only
inside the isolated fixture schema, waits until uploads have finished and the
metadata insertion is blocked, terminates that exact transaction backend, checks
that the old head is still readable, then retries and races two clients. It
removes the trigger in `finally`. Failed adapter attempts remain failures even
when a request completes after the observation error.

AUTH-01 deliberately revokes client A with the same advisory-lock ordering and
token invalidation used by System, then tests real MCP denial and model-driven
rehydration in the resumed session. This qualifies the authorization boundary;
it does not test the human browser revocation UI. Actual container mounts,
privilege/network mode and environment names are inspected without logging
credential values. The old grant stays revoked. For another trial, explicitly
run `renew_local_knowledge_client.py --runtime "$RUNTIME"`; it creates a distinct
fixture grant and preserves the previous private manifest.

Receipts contain required assertions, exact Git baselines plus dirty-tree hashes,
configuration and binary hashes, immutable workload identity, and hashed redacted
observations. Private model streams stay in `trial-*` directories. Copy each
receipt together with its `*-candidate.json` and `*-observations.json` evidence,
then use the umbrella `scripts/evaluate.py` validator. Its success validates the
receipt, not the truth of product assertions; inspect the adapter and observations.

No cloud changes, commits, pushes, release promotion or Horde builds are part of
this recipe. Runtime volumes and private state are retained for reconciliation.
