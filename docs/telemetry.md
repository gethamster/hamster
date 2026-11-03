# Telemetry and Signals

Signals owns the observability bundle and its Go service. System imports the
bundle from an immutable Signals image with
`scripts/sync-signals-bundle.py --image <image@sha256:digest>`. The image must be
available locally and carry its source-revision label. The importer checks every
resource against the bundled SHA256 manifest. `--source <checkout>` imports a
committed development candidate before release publication. Generated files under
`signals/` must be changed in the owning Signals repository.

## Data flow and ownership

Applications send OTLP HTTP or gRPC to the Studio origin. Studio forwards producer
authentication to Signals. The producer credential fixes tenant, project, scope
(`system`, `delivery`, or `product`), and environment. Payload attributes cannot
change that binding. The private collector batches exports, persists its bounded
queue, retries ClickHouse outages, and reports rejected/dropped exports. Accepted
ingestion means collector acceptance, not confirmed ClickHouse persistence.

ClickHouse retains OTLP data for 30 days. Signals' SQLite store retains issues,
occurrences, incident periods, investigation results, and existing release
verification history. Each ClickStack source uses a reader that can select only
its fixed, scoped ClickHouse views. Database filtering enforces isolation even
when a query contains a different filter.

Keep collector, database, ClickStack, and administrative listeners private.
Production ingress must preserve HTTP/2 for gRPC. If browser and gRPC ingress use separate origins, set `STUDIO_OTLP_GRPC_ORIGIN` to the HTTPS gRPC origin (HTTP loopback is also accepted). `system dev` forwards HTTP ingestion through Vite and advertises the direct Studio listener for gRPC. The local bundle binds its
operator listeners to loopback and does not configure production ingress.

## Studio setup

Connect the project to its existing backend tenant/project and Signals operator
grant. In Settings → Telemetry, select the project and environment, add an
application, and save the configuration immediately. Tokens are shown once. Both
HTTP and gRPC configurations use standard `OTEL_EXPORTER_OTLP_*` variables.
A received batch updates the credential's last-received time. Revocation rejects
subsequent exports; it does not delete historical telemetry.

Signals needs its private `CLICKSTACK_PROVISIONING_JSON` configuration and
ClickHouse administration connection. Studio creates an idempotent project
Thread for investigations, then provisions the restricted reader and ClickStack
sources before it issues a credential. An unavailable dependency leaves the
credential unissued and reports an error. Existing producers remain usable.

The Signals workspace view shows project, scope, and environment filters, issue
history, incident periods, and inference timings. Operator closure records a
reason independently of measured recovery. A release-verified fix remains a
separate canonical Releases receipt.

## Built-in producers

Run the bundled `signals/runtime/configure-telemetry.py` with a private operator
configuration containing `signals_url`, `token`, `tenant_id`, `project_id`, and
`environment`. Set `--output` to `<installation-state>/telemetry`. It creates
separate producer credentials for System, Studio, Adam, the model broker,
OpenShell, Delivery, Releases, and Signals, retaining existing credentials on
retries. Keep this directory and its token files private.

Native service launchers and `system dev` load only the permitted telemetry
variables from those files. `system dev` also writes OpenShell's OTLP trace
configuration. OpenShell security-event bodies are not enabled by this setup.
`signals/runtime/observe-openshell.py` can sample sandbox health every 60 seconds with a separate producer token; it performs no repairs. For individually managed processes, apply their producer environment through
their ordinary service manager. Signals and Studio use the endpoint and private
`SYSTEM_TELEMETRY_TOKEN_FILE`; the broker and Adam use the same variables.

The broker records admission, credential retrieval, upstream headers, first byte,
first visible content, stream gaps, downstream waits, bytes/tokens, and terminal
outcome. The upstream-header interval currently includes network connection
setup. Correlation uses existing conversation, invocation, session, and model-call
IDs. Studio also exports committed operation and model-accounting metadata.
Built-in producers exclude prompts, completions, tool bodies, and credentials.
Telemetry export failures do not stop application requests.
Sandboxed native inference exports through its existing signed Studio callback,
`telemetry.inference`, with a bounded asynchronous queue. Studio accepts only
fixed timing fields and supplies authenticated correlation identities; no
producer token enters the sandbox. The host dispatcher runs with native budget
admission enabled, while sandbox workers keep their own schedules disabled.
Native admission timing starts before the policy lookup; rejected admission is
also exported as a failed span, without a model-call identity or request payload.


## Diagnosis authority

A dedicated Signals service grant with `allowed_operations` equal to
`["investigations:execute"]` is separate from the project's operator/read token.
Configure it as `signalsDiagnosisToken` in the existing backend binding.
The investigator can claim its assigned job, query its fixed sources/time window,
and record bounded evidence and conclusions. It has no shell, repair, or release
authority. Queries are limited to 12 per investigation.

To schedule diagnosis, configure `STUDIO_SIGNALS_DIAGNOSIS_BINDINGS_JSON` with an
array containing `organization_id`, `actor_id`, `target_id` (the diagnostic
Thread), and `grant_id`. Each binding must reference an existing, authorized,
revocable `agent.invoke` grant for that actor/Thread using `bounded_calls`.
The scheduler rechecks permission, audience, expiry, and budget; it does not
create authority from configuration. It polls every 30 seconds and reserves at
most 8 model calls, 64 KiB input, 16 KiB output, 16,000 accounting tokens, and one
attempt per investigation. The grant must permit those bounds. Expired or
exhausted grants stop scheduling while investigation records remain durable.

Adam uses the `signals-investigator` specialist and the existing model/budget
path. The original investigation identity and invocation operation remain stable
across retries. A failed query is not recovery evidence. Incident recovery still
requires successful observations after the latest failure in the same affected
scope, regardless of an investigation's conclusion.

## Qualification status

Local qualification covers standard SDK HTTP/gRPC ingestion through Studio,
forged scope replacement, revoked tokens, restricted ClickHouse reads, collector
restart during a ClickHouse outage, and controlled detection/recovery/recurrence
through actual ClickStack MCP. These are separate from an actual provider-latency
capture or a live model-driven investigation.

Do not promote the System candidate until the required repository checks pass,
the Signals release image is published and pinned, and the target development
installation completes its runtime checks. Production installation requires its
own authorization.

`system dev` records the built workspace image ID with each workspace. A changed
image requests a successor through the normal lifecycle owner. The previous
workspace is stopped and retained, including its filesystem, after the successor
serves; the development owner does not delete it during qualification.

The development dispatcher routes queued work through Studio to the project's
current workspace (`SYSTEM_AGENT_WORKSPACE_WORK=1`). Studio validates the original
invocation and lease, signs the request for the active workspace binding, and
accepts only matching bind/fence callbacks. A missing workspace holds dispatch;
it does not start an alternate host execution.
