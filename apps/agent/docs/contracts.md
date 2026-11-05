# Native intelligence integration contract

The native application uses Studio's private owning-operation adapter:
`POST /internal/agent/conversations/{id}/operations` with `capability` and
`arguments`. A short-lived signed proof from the verified Adam session binds
organization, conversation, acting user, session and optional external grant.
The model cannot supply those claims. Studio derives the current project,
audience and policy revision and rechecks authorization on every operation.

`context` returns that execution context and the authored capability catalog.
Capability visibility aids routing; each owning operation still checks target
permissions, current versions, audience and applicable decision policy.

Mutations carry a stable `operationId`. Versioned edits include the observed
sequence or version. A timeout preserves that identity; retry reconciles its
existing receipt rather than dispatching replacement work. A native tool
approval cannot stand in for an assigned person's review of an immutable version.

Browser clients use the same operations through
`POST /api/v1/intelligence/operations`, authenticated by Studio's existing
session and CSRF checks. Background/channel brokers use a separate signed
service admission surface. This surface is not registered as a conversational
tool. Verified channel membership and revocable automation grants determine its
authority; email sender text supplies neither.

The parallel integration team owns external-agent OAuth/MCP/plugin connections,
grant attenuation and migration 0013. Intelligence owns additive migrations0014-0022 for knowledge, coordination,
application affinity, guidance, human continuity, semantic retrieval, exact work
proposals, durable model-call accounting and external native session binding. Applied checksums remain immutable.
Generic Adam MCP exports remain reusable. System-specific adapters belong in
this application rather than the branch-agent example.

Existing conversations retain their application and runtime affinity. New
conversations select the qualified application without replaying old messages.
Organization-level conversations need no repository binding. Delivery selects
an explicitly authorized project when that operation requires one.

## Native delivery entrypoints

New work uses `create_thread` through Studio's `team.delegate` operation.
The former native Run start, inspect, and question-answer shims are absent from
the catalog, and generic workspace actions do not expose Build. Studio rejects
fresh legacy Build commands before reservation, including maintenance dispatch.
Exact previously recorded commands may reconcile their original receipt;
historical Run, preview, and release reads retain their original identities.
`system_checkpoint_evidence` remains a scoped evidence read.

## Native execution and recovery

Native HTTP handlers require Adam to supply the callback's route channel name.
The application checks the exact route before dispatching; an absent channel
name is an admission failure, not a reason to remove the check. Model execution
wrapping and route metadata require the coordinated Adam candidate currently
pinned by this application's Cargo lockfile.

Native MCP lifecycle calls, including keyed start replay, require the original
Studio binding's application revision to match this runtime's installation-supplied
`ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON` entry for the verified organization.
The same mapping authorizes native admission and signed conversation requests.
Missing or changed revisions fail closed before SDK execution and publication;
existing roots continue through their originating runtime and configuration.

The broker persists an invocation, its owning conversation, and a lease before
native dispatch. Prewarming binds the original session before the input fence.
An expired lease can resume only a demonstrably unstarted stage after authority,
source, target, deadline and routine checks. Once the input fence is committed,
the dispatcher observes the original session instead of sending a replacement.
An exact recorded delivery identity can settle an uncertain response; unrelated
session activity cannot. Recovery preserves operation, attempt and budget
identities. Pausing a routine cancels its unfinished invocations durably.

Adam's transport command identity and channel stream delivery identity are
distinct. Keep both when the owning receipt supplies them; do not infer one
from the other. A retained terminal session may have released its continuation
hook. Its exact SDK ownership and terminal status can be observed without
reclaiming the address or sending input. Studio accepts that witness only for
the original, already confirmed dispatch after revalidating its authority.
Runtime termination alone leaves abstract work uncertain until its explicit
completion evidence is verified.

## Finding-triggered routines

A human proposal may request `trigger: {kind: "signals.finding.created.v1"}` with
routine intent and `agent.invoke`. It supplies no calendar fields, event cursor,
release identity, or execution principal. Studio freezes the owning work, Run,
verified release, sources and initial cursor before human authorization. Calendar
proposals retain their existing contract.

The native minute handler calls private `signals.ingest {limit:20}` before normal
work claims. Its response contains only scanned, queued, suppressed and deferred
counts. A ten-second ingestion timeout leaves ordinary claims available. Studio
reconciles committed owning events through its durable inbox and existing routine
occurrences; retries retain the original event, occurrence and invocation identities.
Signals' exact finding read and resolution read revalidate the owning record without
depending on the latest-200 list.

An admitted event permits investigation and feedback only within its approved
existing work and finding references. It cannot start another Run, broaden scope,
edit unrelated documents, contact people, accept a version, promote a release or
resolve a finding. Read-only proposals still prohibit feedback. Product acceptance,
promotion and verified finding resolution retain their separate authorities.

After an exact committed feedback operation changes the target version, the owning
application may allow only that invocation's bounded closing round and completion.
The original grant, audience, permission, expiry and budgets remain authoritative.
That phase admits no new sources or business tools. Native memory skips recall only
after fresh Studio context returns a grant and the exact finish/get capability
ceiling. It does not refresh the routine's original baseline for another event.

These interfaces require source and assembled-candidate qualification. A mock
event fixture is not evidence of a genuine production finding or a verified repair.

A browser question answer and an agent answer have distinct server-issued
origins. Agent answers require the actual owning question route to explicitly
permit nonhuman replies. An assignee or actor identifier alone cannot confer
human authority. Newly discovered retained Run questions are projected in the same
workspace response that obtains them.

## Retained execution ownership

An application upgrade keeps the retained runtime's URL, state and execution
profile available. Install the new package at a separate runtime URL and state
directory, then change Studio's default for new conversations. Existing
conversations continue using their stored URL and application revision. Do not
replace the retained runtime's revision map or replay messages into the new one.

Studio freezes each native invocation and routine's execution owner: runtime URL,
application ID/revision and execution namespace. An associated conversation
supplies its actual persisted owner. A legacy row without that association can
use only an explicit per-organization retained profile; it cannot inherit a
changed default. Routine occurrences copy the approved routine's owner.

Private broker assertions carry the listener's fixed runtime URL, application ID
and revision. Studio filters claims and direct lifecycle operations against the
stored owner before leases, dispatch, cancellation or budget effects. Returned
claims carry that owner; the native dispatcher verifies it before using its local
session endpoint. These fields are private transport metadata and are not model
arguments. Old broker binaries lacking these fields require explicit retained
profiles on Studio. Missing or foreign ownership fails closed.

The native listener needs an explicit public origin through `--public-url` or
`ADAM_PUBLIC_URL`, and a single package revision across its configured
organizations. SDK deployment compatibility alone does not establish Studio
application or runtime ownership. Parallel-runtime source/HTTP fixtures and a
live retained/new conversation canary are separate qualification gates.

## Studio integration identity rollout

New assertions use issuer `studio`, audience `adam-studio`, header
`x-studio-assertion`, and principal `studio:<organization>:<conversation>`.
The agent uses `studio-service` and `studio_*` attributes, tools audience
`studio-tools`, broker audience `studio-broker`, `ADAM_STUDIO_*` configuration,
`OPENROUTER_API_KEY` or `TUARA_API_KEY` for the corresponding native router, and
execution profile `studio`. In OpenShell those environment values are provider
placeholders; the gateway holds the actual keys.

Upgrade the Studio service, agent package, and installation configuration together.
Legacy network assertions are rejected. Installation converts the historical
`STUDIO_TUARA_API_KEY` and `FOUNDRY_TUARA_API_KEY` input names to
`TUARA_API_KEY`, rejecting conflicting values. Superseded executables retain
their original environment until their sessions finish. Persisted `studio` execution profiles map to the same Studio
execution configuration. New packages default to `studio`. Persisted authentication
contexts are used as stored; current code does not rewrite Studio identities into Studio identities.
An active turn's original authority remains unchanged. Settle active turns before
a coordinated identity namespace cutover and obtain fresh canonical Studio
assertions for new turns. Do not rewrite stored active-turn identities to bypass
that boundary. Public infrastructure project and service-account names remain
unchanged.
