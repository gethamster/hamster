# Signals and operational observation

Signals owns operational observations and findings. Studio owns the permissions,
work records, and decisions that consume them. Telemetry transport or a visible
finding does not authorize an agent to investigate, modify source, or release.
Use the selected installation's scoped service identities and private endpoints.

ClickHouse stores Signals observations; its data and retention are separate from
Studio's PostgreSQL workspace data and Adam session state. The optional ClickStack
UI is an operator surface, with its own credentials and source mapping. See the
[ClickStack deployment inputs](../signals/charts/clickstack/README.md).

Agent access requires explicit source/tool grants and current resource permissions.
An operator probe does not qualify a native agent route. Verify the actual client,
private transport, allowed queries, denied sources, timeout behavior, and revocation
before enabling a connection. Keep telemetry credentials out of application
responses, model prompts, and committed examples.

A finding-triggered routine must preserve the original finding, invocation, source,
and release identities. Use the [native integration contract](../apps/agent/docs/contracts.md#finding-triggered-routines)
for admission and recovery. Emitting an observation or passing a health check does
not prove that the resulting repair was released or the finding resolved.

Historical cluster canaries and local SDK probes do not certify the current
installed artifacts. Qualification records must identify the exact source,
artifact, client, environment, and checks actually performed.

## Chief response timing

Studio logs `studio::timing` events for message admission. The native agent emits
`system_timing` events for Studio capability requests and model calls. Correlate
the conversation, session, turn, and call identifiers; these records contain
durations and outcome metadata, never prompts, output text, headers, or credentials.

For model calls, separate setup before dispatch, time until the provider stream
opens, first model event, first text, and terminal completion. `stream_ready`
means the model adapter returned a stream, not a measured first network byte.
These timings include the OpenShell proxy and upstream transport; they cannot
isolate the provider's internal queue or inference time.

Native records are in the canonical process output. Use
`openshell sandbox connect <sandbox>` to read retained output; Ctrl-D detaches
without terminating the process. `openshell logs` shows the gateway/supervisor
log, which does not include this application output. Studio records are in its
normal service log. A shared HTTP connection pool avoids rebuilding
transport for each capability request; credentials and current authorization
remain request-scoped. Memory recall and knowledge search run concurrently,
retaining their existing audience checks and memory-first output budget. Model
selection validates the current callback identity locally and reauthorizes at
its owning capability, avoiding an extra context round trip.

The chat stream resumes from the `streamCursor` returned with conversation history.
The cursor pairs `sessionId` with `nextIndex`; it must reset when the harness session
changes. Replaying a whole session on each send can make the live stream fall behind
history polling, presenting text in large jumps even while the model emits small
deltas. Compare event `meta.at` with browser arrival time to distinguish model cadence
from delivery delay; collect only timestamps and delta lengths, not response content.
Studio groups already-ready upstream chunks into bounded batches before revalidating
access. This avoids serial permission checks becoming a per-token throughput limit;
no timer is used to wait for a full batch and access is checked before forwarding.
