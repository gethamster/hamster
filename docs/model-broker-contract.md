# Hosted model broker protocol, version 1

The trusted broker in team systems is the only hosted component that exchanges Google identities for provider credentials. Dashboard backends and tenant Systems call it with current Studio authority. Sandbox guests receive neither its service credentials nor cloud or provider credentials. Guest model tools require a separate, bounded runtime-issued capability; direct guest access is not enabled by this implementation.

A Google issuer registration is reusable across Google Cloud projects. Platform inference uses the broker's dedicated Google service account. Customer-funded federated API connections require a tenant-specific Google identity and an exact, operator-enrolled provider binding. The broker may generate an ID token for that enrolled identity through IAM Credentials; its Google principal needs only the exact target identity-token permission. Wildcard impersonation and guest metadata access are prohibited. Customer OpenAI-compatible endpoints use their own API key and the address restrictions below.

## OpenAI-compatible endpoints

Studio stores the endpoint, `transport` (`chat` by default, or `responses`) and an
optional comma-separated `models` allowlist on the existing provider connection.
The key remains in its OpenShell provider profile. Selection metadata is not added
to the profile recipe, so existing sandbox-access versions accept the same profile.
Settings filters hosted compatible connections and the connection offer unless
`STUDIO_OPENAI_COMPATIBLE_ENDPOINTS=1`, credential export is configured and the
broker advertises both transports. The operator switch is a complete-runtime
rollout assertion; it must stay off until Studio, the agent and broker expansions
are published. Its prerequisites are `agent-harness` 5, `studio-agent-api` 33,
`studio-model-access` 3 and `model-broker-api` 4. The later oss-sre change owns
that assertion and outbound policy. Consumer level moves and activation follow
provider publication; this expansion leaves current consumer levels unchanged.
Direct installations retain existing Chat Completions connections; the new
Responses choice is hidden until the same operator switch is enabled.

Studio refuses a compatible connection to a host that the shipped sandbox policies name
(OpenRouter, Tuara, Anthropic, ChatGPT, Cursor and the global Vertex AI address), because
OpenShell starts no sandbox when two rules for one host differ. It refuses one to Bedrock or
a regional Vertex AI address only beside a connection that uses the same host, in either
order. Connections that are already stored are not changed.

Studio's model-selection expansion accepts `endpointCapable` and returns optional
`transport`. An agent without that capability cannot receive hosted endpoints or
Responses selections. The broker's claim expansion accepts `endpoint_capable`;
only that broker receives `provider_endpoint` with the existing `provider_credential`. An old broker
claiming an endpoint is refused before its permit is consumed. Fixed-provider
claims and selections retain their existing shape.

The agent gives OpenAI a digest of the signed-in person as `safety_identifier`, and
leaves it out for a compatible endpoint, which may refuse a field it does not know. An
older agent sends it as `safetyIdentifier` on every `openai` call; the broker renames it
for OpenAI and removes it for an endpoint, so the field never refuses a call.

Each Responses call carries the whole conversation. For a compatible endpoint the broker
completes the earlier items that a strict server cannot read: the model's own text gets
`"type":"message"`, and reasoning from a server that encrypts none goes back as `content`
instead of `summary`. OpenAI's own requests keep their exact bytes.

Compatible endpoints reuse the same credential relay as selected OpenRouter and
Anthropic providers: Studio resolves `OPENAI_API_KEY` through the installation's
credential source and passes it to the broker as `provider_credential`.
Standalone keeps `STUDIO_PROVIDER_CREDENTIALS_CONFIG` and its existing `Primary`
source unchanged.

For a Codex subscription, Studio requests the model list from sandbox access at
`POST /v1/codex/models`. Sandbox access uses the enrolled Studio's workspace and
the selected provider's access token to query the ChatGPT account. Only visible
model IDs and display names return to Studio. The token stays in sandbox access.
Discovery does not change which providers a deployment can run.

When discovery is unavailable, Studio uses the bundled list. A single-user
installation can set `STUDIO_CODEX_MODELS_CACHE` to the absolute path of the
Codex CLI's `models_cache.json` to try that file before the bundled list.
Leave it unset on shared servers because the file describes one account.
Reload the Models page to refresh the list.

Hosted operators set `STUDIO_PROVIDER_CREDENTIALS_SOURCE=sandbox-access` only after
publishing sandbox-access's `sandbox-access-provider-credentials` level 1 expansion.
The source uses Studio's existing sandbox-access URL, CA and tenant service identity;
it never receives the shared gateway's operator certificate. This opt-in expansion
leaves default consumers unchanged. SRE owns tenant activation after provider rollout.

`POST /v1/provider-credentials` accepts exactly `{"provider":"system-provider-<32 hex digits>",
"key":"OPENROUTER_API_KEY"}`. Other supported keys are `OPENAI_API_KEY`,
`ANTHROPIC_API_KEY` and `TUARA_API_KEY`. Sandbox access verifies the bearer identity,
requires the enrolled Studio role, and derives the workspace from its live enrollment;
the request cannot select a tenant or workspace. It reads only that key through the
primary gateway's credential export, asking for 300 seconds of remaining life.
The response is `{"value":"<credential>"}` with `Cache-Control: no-store`.
Credential errors carry fixed codes, never values or upstream error text.

Studio retains its existing connection authorization before and after export and its
bounded claim timeout. HTTP connections and identity tokens are reused; provider key
values are never cached. Rotation/deletion is checked on the next admitted call.
Saved OpenRouter Decisions keys and compatible model discovery use the same source.
The broker's existing claim contract and credential handling remain unchanged.

An operator-enrolled connection may replace `federation` or `google` with
`endpoint: {"base_url":"https://models.example/v1","api_key_file":"/run/models/key","transport":"chat"}`.
Exactly one credential source is required. `transport` is `chat` or `responses`;
the connection's existing `models` list remains an exact allowlist. The key file
has the same private-file requirements and reload behavior as authority files.
Endpoint connections are customer-funded: their usage settles in Studio, and
the broker creates no platform inference charge.

`GET` or `POST /capabilities`, authenticated with the enrolled Studio authority,
advertises `openaiCompatible.transports` and `publicAddressesOnly`. The same
authority may `POST /endpoints/models` with `base_url` and `api_key`; the broker
returns up to 500 model IDs from the endpoint's `/models`, with an eight-second
deadline and a one-MiB response limit. A model whose size the server states also
carries `contextWindowTokens`: llama.cpp's `meta.n_ctx`, which is the context of one
slot and so of one request, or vLLM's `max_model_len`. A missing, zero or absurd
value (under 4,096 or over 2,000,000) is left out. No key is returned.

For a selected connection, a new caller marks its Responses request with
`x-model-endpoint-capable: 1`; Chat Completions uses `/openai/v1/chat/completions`.
The broker then advertises `endpoint_capable` on its Studio claim. Only that
authenticated claim may return `provider_endpoint` beside `provider_credential`;
request bodies cannot choose an upstream. Ordinary fixed-provider calls retain
the prior claim shape for older Studio releases.

Every endpoint request requires HTTPS, resolves DNS once, refuses any non-public
answer, and pins the admitted addresses into a fresh client. Redirects and ambient
proxies are disabled. Private, metadata, loopback, special-use and translation
addresses are refused. The top-level operator setting `allow_loopback_endpoints`
defaults to false and permits local model servers only for a local installation;
hosted tenant configuration must leave it false. A tenant entry or a claim cannot
enable it. Studio must expose this feature only after the broker, agent and
credential path support it; hosted publication follows in the separate installation change.

## Tenant enrollment

`MODEL_BROKER_CONFIG_FILE` names an absolute, private regular JSON file. `MODEL_BROKER_BIND_ADDRESS` defaults to loopback and `MODEL_BROKER_BIND_PORT` to 8080. `GET /healthz` is liveness. `GET /readyz` answers 200 whenever the broker answers: it loads its configuration before it binds the listener, and a configuration with zero tenants is valid, so readiness means that the process loaded a configuration and serves. It does not follow enrollment because the configuration changes while the broker runs: a reload that removed the last connection, or left out the last entry, would take the broker out of its Service; `packages/sandbox-preview`, which reads its configuration once at start, keeps the enrollment meaning on purpose. It says nothing about the provider; a call with an unknown ingress credential is refused. It is not a drain signal: the listener itself handles a stop request (below). Its body names what is loaded, and no tenant and no reason (see [Configuration reload](#configuration-reload) for the fields). `GET /version` names the component, its source commit and the process instance. The listener shares its port (`SO_REUSEPORT`), so a release can start the next broker before it stops this one. On SIGTERM the broker takes no new connection and lets calls in progress finish for `SYSTEM_SHUTDOWN_GRACE_SECONDS` (25 by default). When `SYSTEM_SHUTDOWN_HANDOVER_SECONDS` is set (at most 60), the broker first accepts and serves exactly as before for that time, and only then stops; set it where a rollout starts the next broker beside this one and still sends this one connections after the SIGTERM (a Kubernetes rolling update), give the stop more than the handover time plus the grace, and leave it unset on Standalone. Empty tenants/connections and unverified pending connections start in a default-deny state. Expose it only through a private authenticated TLS service. The binary does not terminate TLS. NetworkPolicy must permit only trusted callers and required Studio/provider/Google endpoints.

Configuration shape (identifiers are examples, not credentials):

```json
{
  "google_subject": "103490330938874148670",
  "google_email": "platform-models@example-project.iam.gserviceaccount.com",
  "tenants": [{
    "tenant_id": "example-tenant",
    "ingress_token_sha256": "<sha256 of independent tenant model ingress credential>",
    "studio_url": "https://<registered tenant Studio endpoint>/",
    "studio_ca_pem": "<pinned tenant certificate authority PEM>",
    "studio_authority_file": "/run/model-broker/example-tenant.authority",
    "connections": [{
      "id": "<Studio connection UUID>",
      "revision": 1,
      "verified": true,
      "models": ["<allowed provider model>"],
      "federation": {
        "tenant": "example-tenant",
        "owner": {"kind": "platform"},
        "google_subject": "103490330938874148670",
        "google_email": "platform-models@example-project.iam.gserviceaccount.com",
        "provider": {
          "kind": "openai",
          "identity_provider_id": "<provider ID>",
          "service_account_id": "<provider service account ID>"
        }
      }
    }]
  }]
}
```

A connection names exactly one credential source, `federation` or `google`. The other key may be left out or set to `null`; both mean the same and load the same tenant. A Google connection is `{"id": "<UUID>", "revision": 1, "verified": true, "google": {"project_id": "<the platform identity's project>", "location": "<location>"}, "models": ["<model>"]}`, as `model-broker-tenant-sync` in oss-sre renders it.

Claude federation uses the existing reusable library's `anthropic` provider shape: `organization_id`, `federation_rule_id`, `service_account_id`, and `workspace_id`. Customer ownership is `{"kind":"tenant","tenant":"example-tenant"}` with that tenant's dedicated Google subject/email. A customer identity cannot be shared across tenants or equal the platform identity.

Hosted instances run on AWS, where the default is Particle-1 through OpenRouter: the tenant manager applies `hosted_model_provider=openrouter`, the blueprint gives Studio `STUDIO_OPENROUTER_BINDING_JSON` with `STUDIO_MODEL_*`, and every call goes through `POST /openrouter/v1/chat/completions` below. Such an instance has no Vertex binding and asks for no Vertex session. An instance whose blueprint applies `hosted_model_provider=bedrock` works the same way with `STUDIO_BEDROCK_BINDING_JSON`. Studio takes exactly one of these bindings, and none of them beside a Vertex binding (`apps/studio/server/src/model_access/platform.rs`); it derives the connection's id as below, for the binding's own provider.

The brokered platform Vertex binding is for an instance whose blueprint applies `hosted_model_provider=vertex`, and for the self-hosted profile. For it (`STUDIO_VERTEX_TRANSPORT=broker`), Studio creates the connection row itself at the organization's first model call, with the derived id in [Native Vertex model access](native-vertex-models.md#hosted-and-self-hosted-installations), and nothing enrolls it; a hosted production or release-test broker entry carries that id at revision 1. An enrolled connection belongs to Studio's `STUDIO_MODEL_*` mode without one of these bindings ([Studio model admission](model-studio-admission.md#operator-configuration)); the hosted blueprint always sets a binding beside it. Whoever enrolls one must verify real exchange and inference, attest the matching Studio connection UUID/revision through `/internal/models/connections/enroll`, and mount the exact reviewed configuration. Nothing calls that route outside Studio's own tests. For every instance the platform job (oss-sre's tenant sync) renders, the broker's entry holds only that instance's derived platform connection, so the broker serves such an instance no operator-enrolled connection; an entry the job cannot render is kept as it was written. `verified:true` is an operator attestation, not a runtime self-check. Parent release/deployment gates must prevent unverified enrollment. Updating or revoking a Studio connection changes its revision; mismatched broker configuration denies access until reconciled. The broker loads a changed configuration without a restart (below), so a provisioner that rewrites the files the broker reads interrupts no tenant. A provisioner that restarts the broker after a change, as `scripts/release_tenant_setup.py` does, still works: the restart loads the file as at start, and ends the calls in progress as any restart does.

The tenant System ingress credential and broker-to-Studio authority credential are distinct random secrets. Only the trusted broker and owning Studio receive the latter. Rotate them independently through the runtime secret store. Secret files and the configuration must have no group/other permissions. Materialize projected Kubernetes Secret files as private regular files in a memory-backed volume before startup, and keep those copies current for a reload to see a change; final symlink paths are rejected. Replace each file whole, by rename: write a temporary file in the same directory, then rename it over the old one, as the tenant sync's materializer and Standalone's writer do. A file rewritten in place (truncated, then written) is not supported: a read that overlaps the rewrite can join the start of one version to the rest of the next, and such a join can still be valid JSON. The broker's own private directories (its runtime files and its outbox directories, mode 0700, written only by the broker, the copy step and the tenant sync) are trusted: anyone who can write inside them already holds every instance's credentials, so the broker does not defend against such a writer. Do not change those directories under a running broker: replacing an outbox directory by a symlink, or putting anything but the broker's own receipt files inside one, is not detected (below).

### Share of one tenant

One tenant may run 50 calls at once and start 1,000 a minute, across all routes. A call over
either gets 429 and no other tenant waits for it. Two optional top-level fields lower both
numbers for every tenant:

```json
{ "calls_at_once": 20, "calls_per_minute": 400, "tenants": [] }
```

- `calls_at_once` is 1 to 50, `calls_per_minute` 1 to 1,000. Any other value refuses the whole
  file. A higher number needs a new load test (`packages/model-broker/tests/share_load.rs`)
  and a release.
- They apply with the next reload, within 5 seconds and without a restart. Calls that already
  run go on, and count against the new number.
- A broker from before these fields refuses a file that has them. Add them only after the
  broker that reads them is out, and remove them before you go back to an older one.

They protect the broker. They are for the people who run it, not a setting in Hamster.

### Configuration reload

The broker loads every valid entry of its configuration and leaves out every entry involved in a failure, at start and at each reload:

- An entry that fails one of its own rules (its keys and types, its ingress digest, which is exactly 64 lower-case hex characters, its connections, its Studio URL, trust bundle and authority file, its billing, whose outbox directory is an absolute path in normal form: no `.` or `..` component and no repeated or trailing `/`) is left out alone.
- A rule between entries leaves out every entry in the conflict, so the result never depends on their order: one tenant id twice, one ingress digest twice, an authority whose SHA-256 equals any entry's ingress digest (both that entry and the entry whose ingress it equals), one authority for two tenants, a customer Google identity used by two tenants, and one outbox directory named twice (by two entries, or by one entry for both kinds of receipt). The keys of these rules are read from every entry, including an entry that fails its own rules. An ingress digest is compared in lower case without surrounding space, and an outbox directory with its `.` and `..` components and repeated or trailing `/` taken out as written, so an entry that spells either another way, and is left out for that, still takes its partner out. Tenant ids, authorities (by the SHA-256 of the trimmed token) and customer Google subjects are compared as written. Validation reads no directory, so two paths that reach one directory through a symlink are told apart only when the tenants start (next item).
- A tenant that cannot start (its outbox directory cannot be opened, a client cannot be built) is left out alone. So is a tenant that names an outbox directory another tenant, or the other kind of receipt, opened earlier in this process: a directory is known by the path it resolves to when the tenant starts, with every symlink on the way followed (a directory that is itself a symlink is its target), and belongs to its first owner until the process ends. When two entries of one file reach one directory by paths validation cannot compare (a symlink, a letter-case variant on a case-insensitive file system, or a derived completions directory), entry order decides: tenants start in file order, the first to open the directory owns it, and the later one is left out and counted, with its label and the rule `outbox directory belongs to another tenant in this process` (or `… holds the other kind of receipt in this process`). A directory a running tenant already holds keeps that owner whatever the order of a later file.

A left-out tenant's calls are refused as an unknown tenant; no other tenant is affected. Each load logs `configuration_loaded` with the file's digest, the tenants loaded and the entries left out, and one `tenant_skipped` line for each entry left out, with its tenant id (escaped, so a line break or a quote shows as `\n` or `\"`, and cut after 64 characters with `…`; or its position when the id cannot be read) and the rule. `/readyz` reports the count in `tenants_skipped`.

Only a fault in the file as a whole refuses it: a file the broker cannot read under the rules (missing, not a private regular file, readable by others, larger than 1 MiB), or a file read whole that is not JSON of the configuration's shape (bytes that are not UTF-8 are not JSON), whose platform identity is invalid, or that names more than 1,000 tenants. At start such a file refuses start. At reload the broker keeps the last loaded table and logs `configuration_rejected` with the reason. Only a file read whole is refused with a digest: the log line carries the file's digest, and `/readyz` reports it in `rejected_sha256`. A file the broker cannot read has no digest: it leaves `rejected_sha256` as it was, and `configuration_sha256` keeps naming the last loaded file. A writer learns of such a file only because the digest it reads is not the digest of the file it wrote, as the tenant sync's stale answer does. `rejected_sha256` names the last file refused as a whole, until another is refused.

Other components may rely on this answer from `GET /readyz`. A broker of this version answers it with 200 and no other status, and always with these three fields:

| Field | Type | Meaning for a writer |
|---|---|---|
| `configuration_sha256` | 64 lower-case hex characters | The SHA-256 of the configuration file's bytes that are loaded. Equal to the digest of the file you wrote: your file is loaded. |
| `tenants_skipped` | non-negative integer | Entries of the loaded file left out. 0: loaded in full; more than 0: loaded with entries left out, each named in a `tenant_skipped` log line. |
| `rejected_sha256` | 64 lower-case hex characters, or `null` | The last file refused as a whole in this process, or `null` while none has been. Equal to the digest of the file you wrote: your file was refused and the previous table serves. |

Because `/readyz` is 200 once any file is loaded, a broker that leaves entries out, even every entry, is ready. A rollout of a new broker image therefore replaces the serving broker even when the new image leaves out entries the old one loaded; before this answer, a broker that refused its list never became ready and the rollout kept the old one. After a broker image rollout, read `/readyz` and treat `tenants_skipped` above zero, or a `configuration_sha256` other than the digest of the file you mounted, as a failed rollout. The broker cannot refuse readiness for a list it partly skips without also hiding itself from the writer that could repair the list.

Every 5 seconds the broker reads the file again, with the same private, bounded read, and every authority file the file names. When any of those changed (the file's bytes, an authority file's bytes, or why an authority file cannot be read), it validates the file again, so an entry left out because its authority file was not there yet is loaded once that file appears, and a replaced authority file is read with the configuration unchanged. A file replaced by rename while the broker reads it loads whole or not at all: the read opens the old file or the new one. A file rewritten in place can load as a mixture of two versions when the joined bytes are valid JSON; `/readyz` reports the digest of the bytes loaded, so the release setup's and the tenant sync's digest comparison shows such a load as a digest that matches no file they wrote. Nothing else is retried: a tenant that could not start is tried again only when an input changes, or at a restart. Validation reads only those files and the completion outbox root, which the broker reads from `MODEL_BROKER_OUTBOX_DIR` once at start; it creates, opens and starts nothing. The configuration and the authority files are opened without waiting, so a path that would block when opened (a FIFO) is a file that cannot be read, and its entry is left out. Those reads, and the directories and clients a load starts, run on a thread of their own: a read of them that hangs anyway (a dead mount) holds only the next load, never a call, a delivery round or a stop request, and the process ends without waiting for it. Nothing bounds such a read; while it hangs, `/readyz` answers for the last loaded file. At start the file is read before the listener binds, so a read that hangs there holds the start. This does not hold for the files inside an outbox directory, a known limit: receipts are written, read, renamed and synced on the runtime that serves calls, during a delivery round and a call's settlement, so a FIFO or a dead mount inside an outbox directory holds every instance's delivery round and the stop request. A refusal is logged once for each distinct set of inputs. No log line carries a file's contents, a credential or an authority. Start and reload load through the same function, so a restart from the same files, in the same environment, loads the same table.

A reload never touches a call in progress: the call keeps the tenant it was admitted with. A tenant whose binding (its entry and the authority files it names) is unchanged is kept as it runs, with its limits, outboxes, clients and provider credential sources. A changed binding (a rotated authority, a new certificate, changed connections) starts new clients and credential sources for new calls, and keeps the tenant's concurrency and rate window, which belong to its tenant id for the life of the process. Each outbox directory has one outbox and one owner (a tenant id and a kind of receipt) for the life of the process, keyed by the directory its path resolves to when the tenant starts: a call in progress and the new table share it and never deliver one receipt twice, and no tenant ever delivers receipts another tenant wrote. A directory changed under the running broker is not detected: one replaced by a symlink to a directory the broker already holds under another path gets a second outbox, so a receipt can be delivered twice, and two instances can own one directory (each still delivers only the receipts that name it). A removed or left-out tenant's calls in progress finish and settle; its new calls are refused as an unknown tenant. Receipts still pending in its outboxes stay on disk and are not delivered: the broker delivers what the loaded tenants hold. They are delivered again if a later configuration gives the same directories to the same tenant id, and otherwise need reconciliation. A receipt file that names no tenant is never delivered and stays. A restart loads the file as at start.

The limits and the outbox registry keep one entry for each tenant id and each directory named during the life of the process; they never shrink. Each file names at most 1,000 tenants, so that is the bound per file, and over the process's life the bound is the number of distinct tenant ids and directories its files have named.

## Native reservation

Set all of the following in the trusted native runtime:

- `SYSTEM_AGENT_NATIVE_BUDGETS=1`
- `SYSTEM_AGENT_MODEL_BROKER_URL=https://<fixed private TLS broker>/`
- `SYSTEM_AGENT_MODEL_BROKER_TOKEN_FILE=/run/model-broker/token`
- `SYSTEM_AGENT_MODEL_BROKER_CA_FILE=/etc/platform/ca.crt`

The CA file is a bounded PEM bundle; all certificates are parsed into an exclusive, per-client trust store. TLS verification remains enabled, redirects and ambient proxies are disabled, and the configured endpoint is fixed. The service-token file contains the independent tenant ingress credential, exactly 64 hexadecimal characters (optional final newline). Hosted broker configuration is exclusive with direct `SYSTEM_AGENT_MODEL_FEDERATION_JSON`; development/mock mode is rejected. Absence preserves standalone authentication.

The native wrapper validates text-only bounded inputs and calls existing authenticated `/internal/agent/broker` with capability `budget.reserve`:

```json
{
  "scope": {"organizationId":"uuid","actorId":"uuid","conversationId":"uuid","sessionId":"session"},
  "hostedBroker": true,
  "callId": "uuid",
  "requestHash": "<SHA256 of abstract ModelRequest>",
  "provider": "openai.responses",
  "modelId": "<model>",
  "inputBytes": 123,
  "inputTokens": null,
  "requestedOutputTokens": 16384
}
```

The external-grant scope field remains supported. A scope that names a parent session or another agent (`parentSessionId`, `parentCallId`, `specialist`) is refused: System has two agents, Chief and a thread's delivery agent, and neither starts child sessions. Studio checks current Casbin authority, tenant placement, active grants, connection, and finite tenant/org aggregate and conversation budgets. An unset hosted policy denies; interactive `unmetered` never authorizes paid use. `strict_tokens` is rejected until separately authorized exact counting is implemented.

Successful reservation retains the existing response shape and adds a real opaque permit:

```json
{
  "callId":"uuid", "callPermit":"<opaque secret>",
  "connectionId":"uuid", "connectionRevision":1,
  "personalConnection":false, "personalModel":false,
  "outputTokens":4096, "outputBytes":65536,
  "policy":{"kind":"bounded_calls","deadlineUnixMs":123,"maxInputBytes":65536,"maxOutputBytes":65536}
}
```

`personalConnection` says the connection is a person's own, and `personalModel` that their own default chose the model. The agent reads both only to name whose provider failed; an earlier Studio sends neither.

`policy.maxInputBytes` is the call's input reservation, the request's own `inputBytes`; it is not a ceiling. The claim may raise the reservation to the measured wire size when the conversation and the instance have room, and refuses with 403 otherwise. The lease's `max_input_bytes` is the bound the broker enforces. The refusal is 403 like every other refused claim: the broker answers any claim Studio refuses (other than 502-504) with its own 403 and no lease, so nothing is sent or settled, and a 409 would reach the agent the same way.

Every permit, a retry's too, can be claimed for at least 60 seconds after it is issued, and an unclaimed permit expires at most 110 seconds after it is issued: a retry that replaces an earlier reservation takes over that reservation's expiry, which it does only when more than 60 seconds of it are left. Unknown reservations remain charged. The native client never settles broker calls, never retries a consumed permit, and never receives a provider credential. A fail-closed host credential source permits model resolution but cannot send a direct provider request; only the budget wrapper constructs the permitted broker client.

## Provider transport and claim

The provider routes are `POST /openai/v1/responses`,
`POST /anthropic/v1/messages`, `POST /openrouter/v1/chat/completions`, and
`POST /tuara/v1/chat/completions`. OpenRouter and Tuara use fixed provider
endpoints and accept their colon-suffixed model IDs. Requests carry:

- `Authorization: Bearer <opaque call permit>`
- `X-Model-Service-Authorization: Bearer <tenant model ingress credential>`

The broker derives the tenant from the service credential, not request JSON. It permits stateless streaming text and client-executed function tools. It rejects files, images, external state references, server tools, storage/background execution, unsupported fields, missing finite output caps, and other paths. No caller can select a destination, provider account, or Google identity.

Using its separate authority, the broker posts `/internal/models/claim`:

```json
{"tenant_id":"example-tenant","permit":"<opaque secret>","route":"openai.responses","model_id":"<model>","wire_sha256":"<actual raw request SHA256>","input_bytes":123,"max_output_tokens":4096}
```

Studio consumes the permit atomically and records the wire digest. This digest is separate from the abstract native request digest. Wire input bytes are checked and charged against the reserved allowance. A retry, lost claim response, or broker replacement never grants a second send. Response:

```json
{
  "tenant_id":"example-tenant","call_id":"uuid","lease_id":"uuid",
  "organization_id":"uuid","actor_id":"uuid","conversation_id":"uuid",
  "session_id":"session","invocation_id":null,
  "provider":"openai.responses","model_id":"<model>",
  "connection_id":"uuid","connection_revision":1,
  "budget_kind":"bounded_calls","deadline_unix_ms":123,
  "max_input_bytes":65536,"max_output_bytes":65536,"max_output_tokens":4096
}
```

Broker requires exact enrolled connection UUID/revision, provider, model allowlist, tenant, nonempty scope, and finite limits. Hard pilot maxima are 2 MiB request bytes, 16 MiB response bytes, 64,000 output tokens, 30 minutes per call, 50 calls at once per tenant, and 1,000 admitted attempts per tenant per minute. Operators can lower the last two without a release ([Share of one tenant](#share-of-one-tenant)). Incoming headers and internal credentials are stripped. Upstream provider auth is created inside the broker. One provider 401 refresh is allowed internally; other uncertain upstream sends are not retried.

A send the provider may have received without a response the broker can relay (a failure or cancellation after the connection was made, or a success without an event stream) gets 502 with the error type `model_relay_outcome_unknown` and settles `unknown`. The native client reports that call to Adam's harness as a failed call whose effect is `unknown`. Neither its wait nor the harness retry sends the same call again on its permit; the harness reissues the step as a new call with a new reservation (see [An outcome-unknown call is reissued](#an-outcome-unknown-call-is-reissued)). A provider error status (an overload, a 5xx), or a request that never left (no provider credential, not buildable, no connection), gets a plain 502 (`model_broker_error`) and settles `failed`; the harness may retry it with a fresh permit. Level 6 adds `error.class`: `credit` (provider 402, direct OpenAI's `insufficient_quota`, or direct Anthropic's 400 for a credit balance that is too low), `key` (401, or 403 except from OpenRouter, whose 403 refuses one request and is `other`), `busy` (a rate limit), `provider` (5xx or timeout), `model_not_found`, or `other`. The broker's own billing refusal stays HTTP 402 with `error.class` `billing`. An old client ignores `class` and keeps today's generic sentence. A new client does not retry a long-lasting class (`credit`, `key`, `model_not_found`). Level 9 adds `error.code` `context_length_exceeded` beside class `other` when the provider refused the request because it is longer than the model's context (a 400 or 413 with that code or with words the broker knows from Anthropic, Google, llama.cpp, vLLM and Ollama). A new client does not send that request again: the harness ends the turn as `conversation_too_long` or `model_context_too_small`, and a built-in coding session shortens its history. An old client reads only the class.

A provider rate limit gets a 429 typed `model_provider_rate_limited` and settles `failed`: a 429 (except direct OpenAI's `insufficient_quota`, which no wait clears), a 503 that sent `Retry-After`, or a 402 that sent `Retry-After` or is OpenRouter's `openrouter_in_flight_budget`. Rate-limit headers alone never make a 402 or a 503 a rate limit, so a 402 for credit used up stays a provider error. The wait is the provider's `Retry-After` (seconds or an HTTP date), else the `X-RateLimit-Reset` of a limit whose `X-RateLimit-Remaining` is 0 or absent (OpenRouter's own limits send these without `Retry-After`). The wait is cut to 121 seconds, just over the native client's whole budget of 120, so a reset further away fails the call at once instead of waiting two minutes first. When there is one, the body carries it as `error.retryAfterMs` and the broker sends its own `Retry-After`, rounded up to whole seconds; the body is what crosses the owner's relay. The broker adds no wait of its own. On each provider error it logs the status, the provider's error code and name, the rate-limit headers, and, for a rate limit from a named provider, the provider's message cut to 160 plain characters with any `Bearer` token, `sk-`, `sk_live_` or `AIza` key and `key=` or `token=` value masked, plus whether it is OpenRouter's new-account limit. The native client is the one layer that waits it out, reserving a fresh permit for each new send: it waits as long as the provider asked, and without a hint it draws each wait from the upper half of a ceiling that starts at 4 seconds, doubles and stops at 45 seconds. It waits at most 120 seconds in total and at most 8 times. A wait that does not fit fails the call at once. When the budget is used up the turn fails with `personFacingReason` `team_model_busy`, not retryable for the harness, so it neither retries nor reissues it; Studio tells the person the team's model is busy right now ([model admission](model-studio-admission.md)). The broker's own 429 (the tenant's 50 calls at once or 1,000 a minute, each refusal logged at info) is waited out the same way and fails with `team_model_calls_full`. So is its 429 of class `credit_held` (calls that still run hold the rest of the credit), which fails with `installation_credit_held`. This follows OpenRouter's guidance: honour `Retry-After` and otherwise back off exponentially ([errors](https://openrouter.ai/docs/api-reference/errors), [limits](https://openrouter.ai/docs/api-reference/limits)). A client from before this treats the 429 as it treated the 502: a provider error the harness retries.

Every admitted call ends with one `model_call` line at info level: `call_id`, `provider`, `model`, `outcome`, `error`, the provider's `status`, `generation_id`, `trace_id` (the trace id of the `traceparent` sent upstream), `retry_after_ms` and `elapsed_ms`. The inference span carries the same id as `gen_ai.response.id`, with `http.response.status_code` and `http.response.retry_after_ms`. The generation id is OpenRouter's `X-Generation-Id` header, or else the `id` of the first stream chunk or of the error body ([streaming](https://openrouter.ai/docs/api-reference/streaming)); for other providers it is the response or message id. It is the id OpenRouter's support and its [generation endpoint](https://openrouter.ai/docs/api-reference/get-a-generation) take. A provider error status also writes a `provider_error` warning with the status, the provider's error code (`error.metadata.provider_code` or `error_type`, never the message) and the trace id. Ids and codes are recorded only when they are 1 to 128 letters, digits, `-`, `_`, `.` or `:`.

A connection that breaks before response headers follows the same split as the relay owner's `is_connect`. Once the native client's connection to the broker (or to the sandbox relay) was made, the broker may have the call, so the client reports it as outcome unknown. If the connection was never made, nothing was sent, and the client waits it out with a fresh permit like a 503. Adam reports both as one network error, so each call uses its own client, which records whether its connection was made. The cost is that broker connections are not pooled: each hosted call opens its own connection and TLS session.

After response headers the same rule holds for the body. A failure the provider reports in its own event (`error`, `response.failed`, or a Google `error` that is not null) is relayed as written, the body ends cleanly, and the call settles `failed`; the client classifies it as the provider reported it, so the harness may retry an overload. An OpenAI `response.incomplete` (the output-token limit or a content filter) is not a failure: like `response.completed`, a Google `MAX_TOKENS` or an Anthropic `message_stop`, it is a terminal receipt. The body ends cleanly, the call settles `completed` with the usage the provider billed, and the client reads it as a finish with a length or content-filter reason, not as an error. Every other Google `finishReason` is a terminal receipt too, because the client reads any non-empty one as a finish: `SAFETY`, `RECITATION`, `BLOCKLIST`, `PROHIBITED_CONTENT`, `SPII` and `IMAGE_SAFETY` as a content filter, `MALFORMED_FUNCTION_CALL` as an error finish, any other as `Other`. So is a prompt Google blocked before any candidate (`promptFeedback.blockReason`). Google leaves out `candidatesTokenCount` when it generated nothing; the broker reads it as zero only when `totalTokenCount` proves it, so a blocked prompt settles `completed` with its billed input. Adam's own Google receipt still requires the count, so the client records no verified usage for such a call, though it reads it as a finish. Any other unfinished body (the upstream breaks or ends without a terminal receipt, revocation, the deadline) is interrupted with a body error and settles `unknown`, `failed` or `cancelled`. The native client cannot tell that from a dropped connection, so it reports the call as outcome unknown, and the harness reissues the step.

### A reply that reaches a limit

`max_output_bytes` limits what the model writes: its text, its reasoning (once, also when OpenRouter sends it under two names) and the names and arguments of its tool calls. The provider's framing does not count. The raw stream has a separate ceiling the broker works out from the lease, 1 MiB plus 1,024 bytes for each output token, which only a provider that sends events without content reaches. The broker checks both after each whole event, wherever the network split it.

When a reply crosses either limit, the broker relays the event that crossed it and then ends the body the way that provider ends a reply at its output limit: `finish_reason: "length"` and `[DONE]`, `stop_reason: "max_tokens"` and `message_stop`, `response.incomplete` with `max_output_tokens`, or `finishReason: "MAX_TOKENS"`. A tool call the stream had started is closed with a sentence in place of the rest of its arguments. The sentence is not JSON, so no client runs the call, and the model reads why. In a chat stream this holds for every call of the reply, because the stream does not say which calls are complete. The call settles `failed` with the bytes written and no token counts, and `output_budget_exceeded` as its error. Because the client reads a finished reply, it keeps the text and nothing is sent again. This needs no newer client: each one already reads these endings. A client beside an older broker still gets an interrupted body for an overrun and reports the call as outcome unknown.

The agent treats a length finish the same whoever ended the reply. Under a reply that stopped in its text it adds one sentence for the person, and it refuses a tool call that was cut before its first argument, which would otherwise read as a call without input.

Hosted Google long decode is not supported. A `CONTINUATION` finish settles that part `completed` with its usage like any other finish. The client then asks for the rest by sending the request again with a `continuationToken`, on the permit the first part already spent. The broker's Google policy admits no `continuationToken`, so it refuses that request with 400 before any claim, and neither Studio nor the provider sees it. The native client reports that call with the effect `done`: the provider finished and billed the first part, and only its reply cannot be used. The harness never makes a call again that was done, so it is not reissued and the first part is paid for once: a conversation parks the turn, and a task run fails with the failure as its output. The broker relays that billed first part in full, but the native client fails the call on the continuation error, so the turn or task stops with only that error; the first part's text may already have streamed as message deltas but is never kept in the conversation or the task result.

### An outcome-unknown call is reissued

Until [ADR 0014](adr/0014-failed-call-does-not-end-a-turn.md) this contract had the rule that an uncertain model send is never replayed. The native client failed an outcome-unknown call without an HTTP status in a conversation, which parked the turn, and with the status 425 in a task run, which failed the task. The rule protected against paying for one call twice. A person who sent "continue" caused the same second call, later and by hand, and from 15 to 18 November 2026 a lost reply ended 8 of 170 Chief turns on Foundry.

The rule now has two parts. The permit of a failed call is never used again. And the harness, not the person, makes the next call:

- The native client states how far the call got in Adam's failure type (`ModelError::CallFailed` with `effect`, `retryable` and `retry_after_ms`). An outcome-unknown call (the marked 502, a connection that broke after it was made, a broken body) has the effect `unknown`. The effect is no longer encoded in the presence or absence of an HTTP status, and the status 425 is no longer used.
- Adam's harness does not send the same call again. It reissues the step: a new model call on the same conversation, which ends with a framework note that the earlier call gave no reply and that the work before it stands. The new call has its own request hash, its own reservation and its own permit, so Studio claims and settles each call once and its accounting stays exact. The cost is at most one provider call paid twice for each reissue.
- Reissues share one budget for the turn: 5 recovered failures, or 3 minutes of waiting in total, with pauses that grow from 2 seconds. When the budget is used up, a conversation parks the turn (`turn.failed` with the failure envelope, then `session.waiting`; the session stays open), and a task run fails with the envelope as its output.
- This holds in a conversation and in a task run. The harness does not hand such a failure to Adam's durable step retry, so no second layer sends the call again.

The same holds for any other failure after headers that Adam cannot classify: a failure the provider reported (OpenAI's `error` or `response.failed`, a Google `error`) or one Adam's client raises itself (a malformed event). Nobody knows how far such a call got, so the harness takes its effect as unknown and reissues it inside the same budget. A retryable provider failure (an Anthropic overload) is first retried by the harness, as for any known failure, and reissued when those retries are used up.

A call that did not start is different. The client waits where waiting helps (a 503, a reservation Studio did not take), and reports a call Studio did not admit, or one the wait did not recover, with the effect `none` and not retryable. The harness neither retries nor reissues it: a second layer that also waits multiplies the delay.

A claim Studio cannot take (no connection, or a 502-504: from its proxy while its single replica restarts, or Studio's own 503 when it could not admit the claim in time) gets 503 and nothing is sent upstream. Studio gives a claim 4 seconds: if the provider credential or a budget row is not ready by then, it answers 503 and the permit stays unclaimed, so its answer never arrives after the broker has stopped waiting, and it logs `hosted model claim not taken in time` with the step it had reached. Any other claim failure gets 403, including Studio's own 500 and a claim with no reply within 5 seconds: Studio may already have committed that lease (a 500 can come from a failed commit), so a retry would strand its reservation. The native client waits up to 45 seconds for a 503, or for a reservation Studio did not take (no connection, or a 502-504 from the relay), and reserves a fresh permit for each attempt. It never reuses the earlier permit. When the wait runs out, the call fails as a call that did not start ("Studio did not answer, so the model call did not start. Try again in a few minutes."): its effect is `none` and it is not retryable, so the harness neither retries nor reissues it and does not start another wait. Any other reservation failure is not waited out, retried or reissued by the harness either. A refusal (4xx) other than 403 carries Studio's own reason unchanged, because Studio writes it for the person (for example, the organization has no hosted model turned on, or the model budget is used up). A 403 reads "Studio refused the model call for this session. Start the work again. If it fails again, ask your Supabuild administrator.", and Studio logs the refused check as `hosted model admission denied`. Any other failure reads "Studio could not start the model call. Start the work again. If it fails again, ask your Supabuild administrator."

The broker writes one warning for each call refused for one of three reasons the person cannot see:

| Line | When | Fields |
|---|---|---|
| `studio_unreachable` | A claim the instance's server could not take (the 503 above). | `tenant`, `server` (the Studio address from the entry), and `failure`: `certificate not trusted` (the server's certificate is not signed by the entry's pinned bundle, as after a renewal the list has not caught up with), `connection refused`, `timed out`, `Studio or its proxy answered 502` (or `503`, `504`: the status does not say which of the two answered), or `other`. |
| `claim_refused` | A claim that reached Studio and got no lease (the 403 above). | `tenant`, `server`, and `reason`: `Studio answered <status>`, `no reply within 5 seconds`, `the connection ended before the reply was complete`, or `the reply was not a lease`. For `Studio answered 403`, Studio's own `hosted model claim refused` line names the check. |
| `lease_connection_not_listed` | A lease from Studio names a connection id that the instance's entry does not list (403). | `tenant`, `connection_id` (the lease's), and `connections_listed` (how many connections the entry lists). |

Ids and addresses are escaped and cut after 64 characters, as in `tenant_skipped`; no line carries a token, a digest of one or a request body. Each comes after the per-tenant rate window (60 calls a minute), so a caller with a valid ingress credential can make the broker write at most one line per call it is allowed to make, and `lease_connection_not_listed` only for leases Studio itself issued.

These failures before any send do not end a session. The client waits out the 503 as above. When that wait runs out, and for the 403, a conversation parks the turn and a task run fails with the failure as its output. The harness does not reissue either, and Adam's durable step retry does not run the step again: the client already waited for a Studio that restarts, and a refused call would be refused the same way. A reservation for the same request (the same request hash) from the same session replaces that session's earlier unclaimed reservation for it when that reservation has more than 60 seconds left, and takes over its expiry, so an attempt of the client's wait adds no call count and never extends the hold. Otherwise the earlier reservation is not replaced: it keeps its call count and holds no more bytes, and the new one gets a fresh 110 seconds. A permit that is never claimed is never settled but expires on its own: it holds bytes only until its expiry (at most 110 seconds after it was issued) or its deadline, whichever is first, and uses one call count until it is replaced or its window ends. A lease Studio claimed but nothing settled charges its actual wire input and holds output bytes only until its deadline. A lease settled `failed` with no output byte (every refusal in this section after the claim) counts nothing: no call, no input and no output. All of this is in `apps/studio/server/src/model_access/permits.rs`: `permit_expires_at` on issue, the replacement in `reserve_owned`, `wire_input_bytes` on claim, and the usage query.

A platform-funded call then reserves payment with the billing authority. Its answer decides what the caller gets:

| Billing answers | The broker answers | Why |
|---|---|---|
| 402, or 409 with the code `no_credit` | 402, class `billing` | The person is told to add credit. |
| 409 with the code `credit_held` | 429, class `credit_held` | Model calls that still run hold the credit. It is free again when they end, so the client waits as for a full share, then fails the call as `installation_credit_held`. |
| 409 without a code whose `error` starts with "Add funds" | 429, class `credit_held`, while another call of the tenant holds credit, otherwise 402, class `billing` | An account site from before the codes does not say which of the two it is. |
| Any other 409, for example a reservation number it already has; 401, 404, 408, 429 | 503 | A fault of ours, not of the customer. The next try has a new number. |
| 403 with the code `billing_ended` | 403, class `billing_ended` | Billing has ended for an instance that still runs, and credit does not help. The client fails the call as `installation_billing_ended`. |
| Any other 4xx | 403 | The same call is refused again. |
| No connection, a late reply, a 5xx | 503 | The authority failed. |

Only the body of a 409 or a 403 is read, for at most one second and 16 KiB, and nothing of it is passed on; without a readable code or text it is "any other" one. Either way the claimed lease settles as failed with no output byte, which counts nothing, and nothing is sent upstream.

A platform-funded call that ends without verified terminal usage, for whatever reason, is not charged. The broker posts `{"resourceId":"<tenant>","reservationId":"<call id>"}` to `/api/internal/billing/reservations/release` of the same billing authority, through the billing outbox below, and the authority frees the credit it holds for the call. A release the authority refuses (a 4xx other than 401, 408 and 429, which say nothing about the release and leave it pending) is logged once and not sent again: it would be refused the same way, and the authority frees that hold itself, as below. A late reply to the reservation can hide a hold, and so can a proxy's 408, so a call refused for that reason is released too. A broker that dies with a call sends nothing; the authority releases such a hold itself once the call's 30 minutes are over.

Only on the direct transport is a late reservation not waited out: there the client's 75-second timeout already outlasts the 45-second wait. On the relay transport the host relay turns its own 30-second upstream timeout into 503 (`apps/agent/src/sandbox_owner/relay.rs`), and the guest relay answers 504 after 40 seconds with no reply (`apps/agent/src/system_relay.rs`). Neither can tell "not taken" from "taken, reply late", so a relayed late reservation is waited out and reserved again. That adds no call while the unclaimed permit has more than 60 seconds left: the next attempt sends the same request hash, which replaces it, as above. An attempt adds a call when its replacement runs, after Studio holds its locks, with 60 seconds (`CLAIM_FLOOR_SECONDS`) or less left on the earlier permit: more than 50 seconds into the first reservation's 110 (`UNCLAIMED_LIFETIME_SECONDS`), time spent waiting on a lock included.

Each attempt records its own inference telemetry observation, so one logical call during a Studio restart can show as several failed calls before the one that succeeds.

## Revocation and accounting

Every 20 seconds, including while waiting for upstream headers or stalled bodies, broker posts `/internal/models/authorize` with:

```json
{"tenant_id":"example-tenant","call_id":"uuid","lease_id":"uuid","connection_id":"uuid","connection_revision":1}
```

Only `{"authorized":true}` continues. Studio rechecks live Casbin authority, grant state, policy, deadline and connection revision. Authority requests, including their bodies, time out after five seconds. Denial/outage, hard deadline, a reached output limit, or client disconnect closes the upstream connection. The 20+5 second schedule remains within the 30-second requirement.

`POST /internal/models/complete` adds to the same binding:

```json
{"outcome":"completed","output_bytes":123,"input_tokens":12,"output_tokens":34}
```

`output_bytes` counts what the model wrote, and is 0 only when the provider sent no body byte. Outcomes are `completed`, `cancelled`, `failed`, or `unknown`; missing verified terminal usage is `null`. Complete is broker-authorized, idempotent and accepted after access revocation for the existing binding. Successful response is `{"settled":true}`. Only actual terminal provider receipts establish usage; no token estimates or refunds are fabricated. Studio retains conservative accounting when completion cannot be recorded. Broker replacement or unknown send requires operator reconciliation; automated replay is prohibited.

The completion receipt itself is sent again until Studio answers it, because Studio accepts the same receipt more than once. The broker first writes it to the tenant's completion outbox: a directory of the tenant's own under `MODEL_BROKER_OUTBOX_DIR`, or `completions` beside the tenant's billing outbox when that variable is not set. Every 5 seconds a delivery round sends each loaded tenant's pending receipts, all tenants at once, so a receipt outlasts a Studio restart and, where the directory outlasts the process, a broker restart. Where it does not (on hosted, the outbox directory is a volume that ends with the Pod), a receipt still pending when the process ends is lost. A tenant's share of a round stops at the first delivery its authority does not answer (no connection, a timeout, a 5xx): that receipt and the rest stay pending, so an authority that is down is not asked again in that round. It starts no new delivery after 10 seconds, so one stalled authority cannot hold the others for longer than that; a delivery in flight is never cut short. A receipt the authority refuses (a 4xx) does not stop the share: a completion receipt Studio refuses is not sent again and is logged for reconciliation, a refused release of a credit hold is logged and not sent again, and a usage receipt the billing authority refuses is logged for reconciliation against its own call once, when it is first refused (again only if its refusal status changes, and when the authority later takes it or it leaves the outbox), stays pending and is tried again, without holding back the receipts behind it. The broker remembers, in memory and per outbox, which billing receipts the authority refused in this process, and a share tries them after every receipt not known to be refused: receipts already known to be refused never hold back the others. After a restart nothing is known yet, so each refused receipt can take one request of a flush's budget once before it goes last: the first round may spend its 10 seconds on refused receipts, and when there are more of them than one round reaches (about 200 at 50 ms a request), the next rounds may too, until each has been tried once. Receipts known to be refused are still tried again, after the others, in every flush that has budget left: the round's flush, and also the flush each call runs when it writes its own billing receipt, which runs before the call's stream ends. So while an instance has about 200 or more refused billing receipts pending, each of its platform-funded calls can end about 30 seconds late, holding one of the instance's 50 concurrent call slots until then: writing its receipt waits for a round's flush already under way (up to 10 seconds, plus one delivery in flight of up to 5), and its own flush then takes as long again. One the authority later takes is delivered as usual. The broker never removes a refused billing receipt: an operator may remove it, once reconciled, from the entry's `billing.outbox_dir`, where each pending receipt is `<call id>.json` (a delivered one is kept as `<call id>.settled`). Removing reconciled refused receipts is what ends their cost to rounds and calls. Each instance's share has its own outbox, order and deadline, and the shares run at once, so one instance's refused receipts never take another's budget. They can make every round last its full 10 seconds, and the next round, for every instance, starts only after the slowest share and the 5-second pause. Before this broker, each outbox had a loop of its own with no time bound: a refused receipt also cost one request every 5 seconds, and every receipt behind it was still tried, however long that took. This broker is slower than that in two cases: the first rounds after a restart, until each refused receipt has been tried once; and a backlog of good receipts larger than one round reaches (about 200 at 50 ms a request), which drains over several rounds when no calls arrive, where the earlier loop's first flush sent it all. Every receipt names its tenant (a completion receipt its `tenant_id`, a billing receipt its `resourceId`), and a tenant delivers only receipts that name it: after a restart, a receipt left in a directory that the configuration now gives to another tenant stays pending until a tenant with the id it names owns that directory. A tenant with neither directory has no outbox: its receipt is sent again for up to 45 seconds and is lost with the process.

## Validation and release gates

Run the package tests, clippy and coverage with a shared bounded Cargo target. Native agent checks and integrated Studio database tests are also required. Qualification must include cross-tenant identity and connection confusion, repeated permit claims, revocation during stalled streams, current finite aggregate policy, output bounds, stripped credentials, provider errors, interrupted accounting, and both provider response parsers.

No provider console grant or cloud deployment is authorized by this code alone. Real inference requires separately approved provider grants, enrolled identities, tested private TLS/network policy, live provider qualification and the parent release candidate checks. Customer subscription login is separate from API federation: [ChatGPT requires an approved client](https://developers.openai.com/siwc/request-client-id); [Claude subscription credentials cannot be routed through a custom application](https://code.claude.com/docs/en/legal-and-compliance).

### Implementation checkpoint — October 28, 2026

- Broker package check script passed: 20 tests, formatting, all-target clippy with warnings denied, and documentation compilation.
- Package LLVM coverage: 88.53% lines and 88.93% regions, excluding the test source; both real 20-second revocation tests and unread/backpressured-body cancellation passed.
- Native agent library suite: 86 passed, three existing isolated smoke tests ignored in the parallel suite. The affected native budget smoke also passed separately. Four broker-specific native tests passed, including actual OpenAI and Claude SDK requests through a private TLS fixture, rejection of default trust, and a trusted certificate in the second PEM-bundle position.
- Agent formatting and all-target clippy passed. Broker `cargo audit` scanned 187 dependencies against 1,381 advisories without a vulnerability finding.
- Independent security review verified credential separation, atomic admission dependency, conservative accounting, connection/tenant confinement, private TLS, and stream cancellation. Storage-default and missing-terminal-usage regressions were observed failing before their fixes.

The parent release candidate still owns whole-repository checks, required CI integration, exact image publication, Studio database integration, provider grant approval, real inference and deployment qualification. These local fixtures do not claim a real provider connection or functioning customer sign-in. The active broker build cache is shared and bounded to 2.5 GiB; the initial worktree-local target was removed.

## Google Agent Platform transport

The broker also accepts native Gemini SSE at
`POST /google/v1/models/<model>:streamGenerateContent?alt=sse`, using the same
tenant ingress credential and single-use call permit. The corresponding Studio
provider is `google.vertex.chat`. The native Agent selects `vertex` and
`gemini-4-argon` with `SYSTEM_AGENT_MODEL_BROKER_URL` configured; its Google model
factory then uses only the private broker and does not contact metadata.

A Google connection replaces `federation` with an operator-owned
`google` object containing `project_id` and `location`. The broker requires its
configured service account to belong to that project, verifies the metadata
service-account email, and uses a short-lived OAuth token for the fixed
`aiplatform.googleapis.com` publisher endpoint. Tenant requests cannot supply
an endpoint, project, identity, or credential. Existing federation connections
retain their current behavior; exactly one credential source is permitted.

Only bounded text and client-executed function tools are accepted. Provider-side
retrieval, cached-content references, media, multiple candidates, and uncapped
output are rejected. Completion accounting includes prompt and tool-prompt
input tokens and generated plus thinking output tokens. Studio remains the
owner of the durable usage records and aggregate/conversation limits. This is
usage accounting, not a currency-pricing or invoicing ledger.

Google connections must pass the same real-inference enrollment requirement
before `verified:true` and administrator selection. Local simulated-provider
tests do not authorize activation. When paid calls are disallowed, keep the
connection pending and report that live inference remains unverified.

## Decision-model calls

Studio's decision calls (TypeSafe's Jev, used by chat engagement) go through the broker so
no tenant holds the platform key, and each call is billed to the calling instance.

- `POST /sessions/decision`, authenticated like `/sessions/vertex`: `Authorization: Bearer`
  with the tenant's Studio broker authority. No permit or claim. Studio reads it from
  `STUDIO_VERTEX_BROKER_AUTHORITY`, else from `STUDIO_MODEL_BROKER_AUTHORITY`.
- The body is TypeSafe's own request: a JSON object with `model`, a `state` string and a
  `questions` object, at most 64 KiB. `model` must be a pinned version, as TypeSafe
  (`jev-1.14.0`) or OpenRouter (`typesafe/jev-1.14`) names it; anything else, including a
  moving alias, is `400 invalid_request`. The broker forwards only `model`, `state` and
  `questions`, with the model as OpenRouter names it.
- Attribution: the request header `x-decision-attribution` carries a JSON object with
  `organization`, `project`, `channel` and `tier`, each a string of 1 to 512 bytes or null.
  Studio sends the organization and project ids, the chat channel and the tier (`addressee`
  or `ambient_engagement`). Any other key or value is `400 invalid_request`. Attribution
  goes on the billing receipt only, never upstream. It is a header so that a broker from
  before attribution, which forwards the body as sent, never passes it on. A call without
  it is billed with null tags.
- A team's own key: the request header `x-openrouter-key` carries the team's OpenRouter key
  (16 to 512 visible ASCII bytes, else `400 invalid_request`). The broker uses it instead of
  the platform key, with no credit check and no receipt: the team pays OpenRouter. Studio
  sends it when an organization stores a key for Jev.
- An install's own key: on a broker with no platform key, `MODEL_BROKER_INSTALL_OPENROUTER_API_KEY`
  (Standalone from its operator key file, local dev from `.env`) is the broker's key. Like a
  team key, it has no credit check and no receipt: the operator pays OpenRouter. The broker
  never infers this from a missing billing setting. Beside `MODEL_BROKER_OPENROUTER_API_KEY`,
  beside `MODEL_SESSION_BILLING_URL`, or for a tenant with a `billing` entry, the route answers
  `503 not_configured` and logs a warning, so a hosted broker cannot give free calls by mistake.
  A team key still wins over it. A connection with `openrouter: true` follows the same rule for
  its model calls: on the install's own key they reserve no credit and leave no billing receipt,
  and on the platform key the tenant is left out (`platform billing is required`) when the broker
  has no billing authority.
- App attribution: every call carries OpenRouter's app headers with an anonymous per-tenant
  id only: 16 hex characters of HMAC-SHA256(`MODEL_BROKER_ATTRIBUTION_SALT`, tenant id). On
  Standalone and local dev the tenant id is the install's own, so it is an opaque install id.
  `HTTP-Referer: https://<id>.apps.tryhamster.com/`, `X-OpenRouter-Title: tenant-<id>` and
  `X-OpenRouter-App-Visibility: hidden`, so a new app stays out of OpenRouter's public rankings.
  No tenant, organization or project name is sent. The salt is a long-lived broker secret (at
  least 32 visible bytes), generated once and never rotated with an OpenRouter key, so ids
  survive key rotation. Without a usable salt the broker sends no attribution headers and warns
  once; decisions still work.
- Studio's broker address: `STUDIO_VERTEX_BROKER_URL` (an origin; default the hosted
  `https://model-broker.platform-models.svc.cluster.local`) and `STUDIO_VERTEX_BROKER_CA_FILE`
  (default `/etc/platform/ca.crt`). `https` with any host, or `http` to a literal loopback
  address only (local dev, no CA read). A trailing `/` is dropped.
- Credits: on the platform key, before anything goes upstream, the broker runs the same read-only check as a
  Vertex session (`/api/internal/billing/model-session` for the tenant). Its answer is
  read as for a platform-funded model call: no credit is `402 payment_required`, credit held
  by running calls `429 credit_held`, ended billing `403 billing_ended`, any other refusal of
  the call `403 billing_refused`. No billing authority, one that does not answer, or one that refuses
  for a fault of ours is `503 billing_unavailable`. None is sent upstream or charged; Studio treats each as
  a failed decision, so the bot stays silent. The exceptions are `402 payment_required` and
  `503 not_configured` from the broker itself: Studio works as if it had no decision model,
  so deliveries still start.
- Upstream: the broker posts to `https://openrouter.ai/api/v1/systemone` with
  `Authorization: Bearer <MODEL_BROKER_OPENROUTER_API_KEY>` and adds
  `provider: {"zdr": true, "allow_fallbacks": false}`, so only zero-data-retention endpoints
  serve the call and OpenRouter never falls back to another model. OpenRouter's catalog
  (24 Nov 2026) lists `typesafe/jev-1.14` as snapshot `typesafe/jev-1.14-20261014` from
  provider TypeSafe, with a `typesafe/zdr` endpoint, at $0.042 per million input tokens and
  free output. Studio has no other path to Jev: no instance holds a Jev or OpenRouter key,
  and an installation without a broker has no Jev.
- It returns the upstream's status and JSON body, at most 256 KiB, with
  `cache-control: no-store` and `x-decision-upstream: openrouter`. OpenRouter's body
  carries `usage.cost` (USD).
- Billing: after an answered call on the platform key, the broker stores a receipt for the calling instance and
  returns its id in `x-billing-event-id`. The receipt is the billing authority's usage
  record: `resourceId` (the tenant id), `eventId` (a new UUID), `meter: decision`,
  `connectionOwnership: platform`, `units` (the cost in billionths of a USD: OpenRouter's
  `usage.cost`, else the input tokens at the catalog price), `attribution` and the call time
  as `periodStart` and `periodEnd`. It waits in
  `<MODEL_BROKER_OUTBOX_DIR>/decisions/<sha256 of the tenant id>` (or `<billing
  outbox>/decisions` for a tenant with its own billing) and the broker's delivery round
  posts it to `/api/internal/billing/usage` of the tenant's billing authority, as stored,
  until it is taken, then removes it. The authority records an event once. An upstream
  error is not billed. An answer that reports no usage stores no receipt and is logged for
  reconciliation.
- Without a key the route answers `503 not_configured`; the broker still starts and
  serves every other route. An unknown authority is `401`. The call counts against the
  tenant's share (50 at once, 1,000 a minute, across all routes).

## OpenShell sandbox transport

Bound Discovery and Delivery runtimes use the same broker through an
owner-authenticated OpenShell service forward. The guest posts to fixed loopback
routes; the owner streams requests and responses through the gateway. No guest
egress rule, broker service credential or provider credential is required.

The runtime reserves through its signed conversation callback with its current
Zitadel principal. Studio records the verified sandbox binding in the permit's
scope. Before forwarding, the owner calls `POST /internal/agent/model/authorize`
with its freshly issued binding token and `{ "permit": "..." }`. Studio rejects
another sandbox's permit. The broker's existing claim and periodic authorization
also recheck the recorded generation and underlying conversation/grant authority.
The owner's reply status says whether the broker may have the request. It answers
503 only when nothing was sent: Studio did not answer while the owner issued the
binding token or authorized the permit (no connection, a 5xx, a timeout, a reply cut
off mid-body); the identity service did not answer or serve the owner's own identity
calls (no connection, a timeout, any non-4xx error status, an oversized reply, a reply
that is not the expected JSON, a request or reply broken off); or no connection to the
broker was made. Neither step commits anything a retry would duplicate or strand:
authorize only reads the permit, which stays unclaimed and expires on its own, and the
token step records an expiring token. That differs from the broker's claim, where
Studio's 500 or a late reply may follow a committed lease. A revoked or stale binding,
a refused permit (a 4xx from Studio), a complete Studio reply the owner cannot read, an
identity service that rejects the owner's client (a 4xx, such as a 401 for
misconfigured client credentials), a failed TLS handshake with Studio or the identity
service (an untrusted certificate: a misconfiguration, not an outage), or an invalid
request gets 403 at once. Studio's own token exchange with its identity service reads
the service the same way, so an identity outage reaches the owner as Studio's 503 and
a refusal or failed TLS handshake as a 4xx. Once the broker may have received the request, a
failure gets 502 with the error type `model_relay_outcome_unknown`. The native client
reports that call, and a body interrupted after headers, with the effect `unknown`.
Neither its wait nor the harness retry sends the same call again on its permit; the
harness reissues the step as a new call with a new reservation
([An outcome-unknown call is reissued](#an-outcome-unknown-call-is-reissued)). Sandbox callbacks use
the same rule for the binding token (`sandbox_owner::relay::authority_unanswered`): a
refusal gets 403, and a token step Studio or the identity service did not answer gets
503. A forwarded callback Studio did not answer (no connection, a
timeout, a broken reply) also gets 503, because the owner cannot tell a restarting
Studio from a lost reply; a relayed reservation can therefore be retried (see above).

The owner reaches the guest relay through sandbox access `ForwardTcp` streams, one for
each connection. Sandbox access rechecks an open stream with the stream's token, and a
token lives 300 seconds at most. The owner therefore sends each stream a newer token
before the old one expires, when sandbox access says in its response headers that it
takes one ([stream token renewal](../packages/sandbox-access/README.md#stream-token-renewal)).
A response upload then stays open for as long as the response streams. Studio's
authorization check still applies at every recheck: a stream whose authorization is
revoked ends within 25 seconds.

A sandbox access older than that rule takes no newer token. It ends a stream at its first
recheck after the token that opened it expires. A poll that loses its stream polls again.
A response upload that loses its stream loses the call, so the owner sends each upload on
a new connection, whose stream opens with a token that has at least four fifths of its
lifetime left (240 seconds by default). With such a sandbox access a response that streams
for longer than that is still interrupted. Its outcome is unknown, so the harness reissues
the step as a new call.

The probe that tells the owner the guest's consumer is gone stops the broker
call only on the guest's own answer, or after five probes in a row got none.

A restart of sandbox access or of the owner must not end a call in progress, because the
provider may already have billed it and a reissue pays for it again. Both services therefore
wait on a stop request (SIGTERM), for
at most 45 seconds each:

- The owner tells sandbox access about each call: it holds `POST /v1/owner/model-calls`
  open from before it sends the request to the broker until the sandbox has the response
  or the failure. On a stop request, sandbox access keeps serving every caller and takes
  no new hold. It exits when the last hold ends. The owner answers a refused hold with
  503: nothing was sent, so the native client waits and sends the call later with a new
  permit. A sandbox access that does not answer the hold gets the same 503.
- On a stop request, the owner keeps its tunnels, callbacks and convergence running. Its
  model relay workers take no new request and finish the ones they have. It exits when
  the last one has answered its sandbox. A request a sandbox queues meanwhile waits in
  the guest relay for the next owner process. Studio accepts its permit for at least 60 seconds after issuing it.

A call that needs more than 45 seconds after the stop request is still interrupted, and
so is every other stream (polls, callbacks, previews, transcripts), which reconnects.
The stop timeout of the platform must be longer than the wait: `TimeoutStopSec` of the
Standalone units (120 seconds) and `terminationGracePeriodSeconds` of the Kubernetes
workloads (60 seconds). A restart of the OpenShell gateway still ends the calls in
progress, and so does a model broker that is stopped after its shutdown grace.

Each hop writes the reason a response was interrupted, because the model client only
reads a body that broke off:

| Where | Line | Says |
|---|---|---|
| Owner service log | `model relay request failed` | The hop that ended the response (`the model broker ended the response body`, `the connection to the guest relay through the sandbox tunnel ended`, `the guest relay answered ...`), milliseconds and bytes |
| Model broker service log | `hosted model stream ended early` | `ended_by` (the client, the provider, the broker's deadline or authorization check, the output byte reservation, the stream ceiling), bytes written (`output_bytes`), raw bytes (`stream_bytes`) and milliseconds |
| Sandbox access service log | `open stream ended: its authorization recheck failed` (warn), `open stream ended: its token is no longer accepted` (debug), `open stream kept its token: the newer one was not accepted` (warn) | Seconds the stream was open, the newer tokens it took (`renewals`) and the reason |
| Sandbox output | `relayed model response ended before it was complete`, `hosted model stream interrupted` | The guest relay's and the model client's view |

The owner and the broker write warnings and errors to standard error, and sandbox access
writes them to standard output; `RUST_LOG` changes the level. Studio also stores the broker's outcome for each call in
`model_call_permits.completion`.

For the operator-owned Vertex binding, `STUDIO_VERTEX_TRANSPORT=broker` selects
this transport and `STUDIO_VERTEX_BROKER_AUTHORITY` supplies independent broker
authority. The owner uses the existing `SYSTEM_AGENT_MODEL_BROKER_*` settings.
The boot file selects `SYSTEM_AGENT_MODEL_BROKER_RELAY=1`, which is legal only in
a bound sandbox with native budgets enabled and without direct broker credentials.
The current loopback routes support OpenAI Responses, Anthropic Messages,
OpenRouter and Tuara Chat Completions, and the pinned Gemini model. Selected
Provider Library connections use a host-only credential returned by Studio
after current selection and authority checks. The broker removes that key from
the lease before heartbeat and streaming tasks clone it. API-key Anthropic
calls use `x-api-key`; enrolled federated calls retain bearer authentication. Streaming input/output, concurrent calls and duration remain
bounded; client disconnects close the associated stream.

Owner-placed thread and team sandboxes use the operator-pinned policies that
sandbox access admits for each environment image (`thread-minion.yaml`,
`team-workspace.yaml`); policies are not rewritten to fit an unsupported backend.

## AWS Bedrock installation

An AWS installation sets `SYSTEM_AGENT_MODEL_PROVIDER=bedrock` and an explicit
`SYSTEM_AGENT_MODEL_ID` (the first qualification candidate is
`us.anthropic.claude-sonnet-5-5`). The agent uses the existing `anthropic.messages`
wire protocol and its existing single-use admission and usage accounting. This
protocol name identifies the request format; it does not select Anthropic's
public API. The trusted broker selects Bedrock from the enrolled connection.

A broker connection uses `"bedrock":{"region":"us-west-2"}` instead of `google`
or `federation`, with the exact approved model IDs in `models`. AWS-only broker
configuration omits `google_subject` and `google_email`. The broker constructs
`https://bedrock-runtime.<region>.amazonaws.com/model/<model-id>/invoke-with-response-stream`,
signs each request with service `bedrock`, and resolves refreshing credentials through the
AWS SDK's default provider chain, including EKS Pod Identity. The role requires
`bedrock:InvokeModel` and `bedrock:InvokeModelWithResponseStream`. No AWS credential, bearer token, or configurable
upstream URL is passed into an untrusted sandbox. The existing private relay
and its permit are the only model transport available there.

The broker moves the exact model ID into the native Invoke URL, removes `model`
and `stream` from the JSON body, and sets `anthropic_version` to
`bedrock-2023-05-31`. The AWS Smithy codec verifies event-frame checksums and
headers within bounded buffers. The broker decodes each base64 payload into the
existing Anthropic SSE contract, retaining tool events and usage. Native
exceptions become sanitized terminal errors; broken or truncated frames cannot
be counted as successful calls. This Invoke transport also supports Sonnet 4.6,
which does not support Bedrock's `/anthropic/v1/messages` endpoint.

Studio sets `STUDIO_BEDROCK_BINDING_JSON` to
`{"tenant_id":"example-tenant","platform_connection":"derived","binding":{"region":"us-west-2","model_id":"us.anthropic.claude-sonnet-5-5"}}`
and supplies the existing `STUDIO_MODEL_TENANT_ID`,
`STUDIO_MODEL_BROKER_AUTHORITY`, and `STUDIO_MODEL_INTERACTIVE_POLICY_JSON`.
Do not set a Vertex binding on this installation. The authority is a private
installation secret, distinct from System authority and broker ingress. Studio
creates the organization's platform-owned Amazon Bedrock connection from this
binding. Its derived ID uses the existing formula with provider
`anthropic.messages`; the broker must enroll that same ID and revision.

Shared billing on a private origin sets `MODEL_SESSION_BILLING_CA_FILE` to its
absolute PEM trust-bundle path alongside `MODEL_SESSION_BILLING_URL` and the
existing private token. Invalid or empty configured trust fails closed; it does
not fall back to public certificate roots. Tenant-specific billing bindings keep
their existing own trust bundles.

Changing provider transport does not remove finite budgets, credit reservation,
cancellation, cached-token accounting, terminal usage checks, or completion
outbox delivery. Qualify the selected model with real Chief and coding work on
the credited AWS account before launch; fixture tests do not prove account model
access or model quality. See [AWS native streaming API](https://docs.aws.amazon.com/bedrock/latest/APIReference/API_runtime_InvokeModelWithResponseStream.html)
and [endpoint authentication and permissions](https://docs.aws.amazon.com/bedrock/latest/userguide/endpoints.html).

### Local Bedrock transport check

The broker's production SDK build uses workload credentials and omits the SSO
client. For a local CLI profile that uses SSO, export its temporary credentials
only into the test child process. This check first requires the model agreement,
authorization, entitlement and region to be ready. It makes one small billed
request; run it only against the approved account.

```sh
AWS_PROFILE=approved-profile AWS_REGION=us-west-2 python3 - <<'PY'
import json, os, subprocess
profile, region = os.environ['AWS_PROFILE'], os.environ['AWS_REGION']
model = os.environ.get('BEDROCK_LIVE_MODEL_ID', 'us.anthropic.claude-sonnet-5-5')
command = ['aws', '--profile', profile, '--region', region]
ready = json.loads(subprocess.check_output(command + [
    'bedrock', 'get-foundation-model-availability', '--model-id', model.removeprefix('us.')]))
if not (ready['agreementAvailability']['status'] == 'AVAILABLE'
        and ready['authorizationStatus'] == 'AUTHORIZED'
        and ready['entitlementAvailability'] == 'AVAILABLE'
        and ready['regionAvailability'] == 'AVAILABLE'):
    raise SystemExit('Bedrock model access is not ready; no inference was sent.')
credentials = json.loads(subprocess.check_output(command + [
    'configure', 'export-credentials', '--format', 'process']))
child = dict(os.environ)
for name in ('AWS_PROFILE', 'AWS_DEFAULT_PROFILE'):
    child.pop(name, None)
child.update(AWS_ACCESS_KEY_ID=credentials['AccessKeyId'],
             AWS_SECRET_ACCESS_KEY=credentials['SecretAccessKey'],
             AWS_SESSION_TOKEN=credentials['SessionToken'],
             BEDROCK_LIVE_TEST='1', BEDROCK_LIVE_MODEL_ID=model)
subprocess.run(['cargo', 'test', '--locked', '--manifest-path',
                'packages/model-broker/Cargo.toml', 'live_bedrock_signed_stream',
                '--', '--ignored', '--test-threads=1'], env=child, check=True)
PY
```

The export is never written to a file or printed. A passing result proves this
signer and endpoint stream successfully; it is not the Chief/coding quality
qualification required for launch.
